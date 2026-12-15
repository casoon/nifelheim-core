//! Control of an external worker process speaking the line protocol from `protocol`.

use std::{
    ffi::OsString,
    path::PathBuf,
    process::Stdio,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use nifelheim_domain::{JobId, ModelRef, SafePath};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    process::{Child, ChildStdin, ChildStdout, Command},
    sync::Mutex,
};

use crate::{
    CancellationToken, CapabilityMatrix, Engine, EngineError, FIXED_VOICE_PROTOCOL_VERSION,
    GenerateOutput, GenerateRequest, HealthReport, HostMessage, MAX_LINE_BYTES,
    MIN_PROTOCOL_VERSION, MODEL_DIR_PROTOCOL_VERSION, PROTOCOL_VERSION, ProgressSender,
    STYLE_PROTOCOL_VERSION, VOICE_REFERENCE_PROTOCOL_VERSION, WorkerMessage, decode_line,
    encode_line, ensure_within,
};

/// Tells the engine where the verified files of a model live, relative to the worker's working
/// directory (`None`: the worker uses its own model source). Sent as `model_dir` in `load`.
pub type ModelDirResolver = Arc<dyn Fn(&ModelRef) -> Option<SafePath> + Send + Sync>;

/// How to start a worker. The worker's stderr is discarded.
#[derive(Clone)]
pub struct WorkerConfig {
    pub program: PathBuf,
    pub args: Vec<OsString>,
    pub handshake_timeout: Duration,
    /// Time a worker gets to exit after its stdin was closed before it is killed.
    pub shutdown_grace: Duration,
    /// Working directory of the worker process (the worker resolves relative output paths against it).
    pub cwd: Option<PathBuf>,
    /// Resolves the model directory sent with `load` (protocol v2). Requires a worker that
    /// announces version 2 or higher, otherwise `load` fails with `model_dir_unsupported`.
    pub model_dir: Option<ModelDirResolver>,
}

impl std::fmt::Debug for WorkerConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WorkerConfig")
            .field("program", &self.program)
            .field("args", &self.args)
            .field("handshake_timeout", &self.handshake_timeout)
            .field("shutdown_grace", &self.shutdown_grace)
            .field("cwd", &self.cwd)
            .field("model_dir", &self.model_dir.is_some())
            .finish()
    }
}

impl WorkerConfig {
    pub fn new(program: impl Into<PathBuf>) -> Self {
        Self {
            program: program.into(),
            args: Vec::new(),
            handshake_timeout: Duration::from_secs(30),
            shutdown_grace: Duration::from_secs(5),
            cwd: None,
            model_dir: None,
        }
    }
}

struct Reader {
    inner: BufReader<ChildStdout>,
    /// Kept across calls so a cancelled read never loses partially received bytes.
    buf: Vec<u8>,
}

impl Reader {
    async fn next(&mut self) -> Result<WorkerMessage, EngineError> {
        loop {
            let limit = (MAX_LINE_BYTES + 2).saturating_sub(self.buf.len()) as u64;
            let n = (&mut self.inner)
                .take(limit)
                .read_until(b'\n', &mut self.buf)
                .await
                .map_err(|_| EngineError::worker("worker_io_failed"))?;
            if self.buf.last() == Some(&b'\n') {
                let line = std::mem::take(&mut self.buf);
                let text = std::str::from_utf8(&line[..line.len() - 1])
                    .map_err(|_| EngineError::worker("protocol_violation"))?;
                if text.trim().is_empty() {
                    continue;
                }
                return decode_line(text).map_err(|_| EngineError::worker("protocol_violation"));
            }
            if self.buf.len() > MAX_LINE_BYTES {
                return Err(EngineError::worker("protocol_violation"));
            }
            if n == 0 {
                return Err(EngineError::worker("worker_exited"));
            }
        }
    }
}

struct WorkerChild {
    child: Child,
    #[cfg(unix)]
    group: Option<rustix::process::Pid>,
}

#[cfg(unix)]
impl Drop for WorkerChild {
    fn drop(&mut self) {
        if let Some(group) = self.group.take() {
            let _ = rustix::process::kill_process_group(group, rustix::process::Signal::KILL);
        }
    }
}

/// `Engine` backed by an external worker process. One request is in flight at a time
/// (`health` therefore waits for a running `generate`); `cancel` can be sent at any time.
pub struct ProcessEngine {
    child: Mutex<WorkerChild>,
    stdin: Mutex<Option<ChildStdin>>,
    reader: Mutex<Reader>,
    /// Serializes request/response exchanges.
    request_lock: Mutex<()>,
    next_id: AtomicU64,
    capabilities: CapabilityMatrix,
    worker_name: String,
    shutdown_grace: Duration,
    pid: Option<u32>,
    protocol_version: u32,
    model_dir: Option<ModelDirResolver>,
}

impl std::fmt::Debug for ProcessEngine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProcessEngine")
            .field("worker_name", &self.worker_name)
            .field("protocol_version", &self.protocol_version)
            .finish_non_exhaustive()
    }
}

impl ProcessEngine {
    /// Spawns the worker and performs the handshake (protocol version check and capability
    /// announcement). On any failure the child is killed and a `WorkerFailure` is returned.
    pub async fn spawn(config: WorkerConfig) -> Result<Self, EngineError> {
        let mut command = Command::new(&config.program);
        command.args(&config.args);
        if let Some(cwd) = &config.cwd {
            command.current_dir(cwd);
        }
        #[cfg(unix)]
        command.process_group(0);
        let child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .map_err(|_| EngineError::worker("spawn_failed"))?;
        let pid = child.id();
        let mut worker = WorkerChild {
            child,
            #[cfg(unix)]
            group: pid.and_then(|pid| rustix::process::Pid::from_raw(pid as i32)),
        };
        let child = &mut worker.child;
        let (Some(stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
            return Err(EngineError::worker("spawn_failed"));
        };
        let mut stdin = stdin;
        let mut reader = Reader {
            inner: BufReader::new(stdout),
            buf: Vec::new(),
        };

        let hello = tokio::time::timeout(config.handshake_timeout, async {
            write_message(
                &mut stdin,
                &HostMessage::Hello {
                    protocol_version: PROTOCOL_VERSION,
                },
            )
            .await?;
            reader.next().await
        })
        .await;
        let hello = match hello {
            Ok(Ok(msg)) => msg,
            Ok(Err(e)) => {
                return Err(e);
            }
            Err(_) => {
                return Err(EngineError::worker("handshake_timeout"));
            }
        };
        let (capabilities, worker_name, protocol_version) = match hello {
            WorkerMessage::Hello {
                protocol_version: version @ MIN_PROTOCOL_VERSION..=PROTOCOL_VERSION,
                worker,
                capabilities,
            } => (capabilities, worker, version),
            WorkerMessage::Hello { .. } => {
                return Err(EngineError::worker("protocol_version_mismatch"));
            }
            _ => {
                return Err(EngineError::worker("handshake_failed"));
            }
        };
        Ok(Self {
            child: Mutex::new(worker),
            stdin: Mutex::new(Some(stdin)),
            reader: Mutex::new(reader),
            request_lock: Mutex::new(()),
            next_id: AtomicU64::new(1),
            capabilities,
            worker_name,
            shutdown_grace: config.shutdown_grace,
            pid,
            protocol_version,
            model_dir: config.model_dir,
        })
    }

    /// OS process id of the worker, if it was available at spawn time.
    pub fn pid(&self) -> Option<u32> {
        self.pid
    }

    /// Protocol version the worker answered with in its handshake.
    pub fn protocol_version(&self) -> u32 {
        self.protocol_version
    }

    /// Name the worker announced in its handshake.
    pub fn worker_name(&self) -> &str {
        &self.worker_name
    }

    /// Closes the worker's stdin, waits up to the grace period for it to exit, then kills it.
    pub async fn shutdown(&self) -> Result<(), EngineError> {
        self.stdin.lock().await.take();
        let mut worker = self.child.lock().await;
        let waited = tokio::time::timeout(self.shutdown_grace, worker.child.wait()).await;
        let failed = |_| EngineError::worker("kill_failed");
        #[cfg(unix)]
        if let Some(group) = worker.group {
            use rustix::process::{Signal, kill_process_group};
            match kill_process_group(group, Signal::TERM) {
                Ok(()) => {
                    // The launcher may exit before a child that ignores TERM.
                    tokio::time::sleep(self.shutdown_grace).await;
                    match kill_process_group(group, Signal::KILL) {
                        Ok(()) | Err(rustix::io::Errno::SRCH) => {}
                        Err(_) => return Err(EngineError::worker("kill_failed")),
                    }
                }
                Err(rustix::io::Errno::SRCH) => {}
                Err(_) => return Err(EngineError::worker("kill_failed")),
            }
            worker.group = None;
        }
        match waited {
            Ok(status) => {
                status.map_err(failed)?;
            }
            Err(_) => {
                #[cfg(not(unix))]
                worker.child.start_kill().map_err(failed)?;
                worker.child.wait().await.map_err(failed)?;
            }
        }
        Ok(())
    }

    fn next_id(&self) -> u64 {
        self.next_id.fetch_add(1, Ordering::Relaxed)
    }

    async fn send(&self, msg: &HostMessage) -> Result<(), EngineError> {
        match self.stdin.lock().await.as_mut() {
            Some(stdin) => write_message(stdin, msg).await,
            None => Err(EngineError::worker("worker_exited")),
        }
    }

    /// Sends a request and waits for its terminal reply, skipping nothing: any message that does
    /// not belong to this request is a protocol violation.
    async fn call(
        &self,
        build: impl FnOnce(u64) -> HostMessage,
    ) -> Result<WorkerMessage, EngineError> {
        let _guard = self.request_lock.lock().await;
        let id = self.next_id();
        self.send(&build(id)).await?;
        let mut reader = self.reader.lock().await;
        match reader.next().await? {
            WorkerMessage::Error {
                id: reply_id,
                class,
                code,
            } if reply_id.is_none_or(|r| r == id) => Err(EngineError::from_wire(class, &code)),
            msg @ (WorkerMessage::Result { id: reply, .. }
            | WorkerMessage::Health { id: reply, .. })
                if reply == id =>
            {
                Ok(msg)
            }
            _ => Err(EngineError::worker("protocol_violation")),
        }
    }

    async fn call_ack(&self, build: impl FnOnce(u64) -> HostMessage) -> Result<(), EngineError> {
        match self.call(build).await? {
            WorkerMessage::Result { output: None, .. } => Ok(()),
            _ => Err(EngineError::worker("protocol_violation")),
        }
    }
}

async fn write_message(stdin: &mut ChildStdin, msg: &HostMessage) -> Result<(), EngineError> {
    let mut line = encode_line(msg).map_err(|_| EngineError::worker("protocol_violation"))?;
    line.push('\n');
    stdin
        .write_all(line.as_bytes())
        .await
        .map_err(|_| EngineError::worker("worker_exited"))?;
    stdin
        .flush()
        .await
        .map_err(|_| EngineError::worker("worker_exited"))
}

impl Engine for ProcessEngine {
    fn capabilities(&self) -> CapabilityMatrix {
        self.capabilities.clone()
    }

    async fn load(&self, model: &ModelRef) -> Result<(), EngineError> {
        let model_dir = self.model_dir.as_ref().and_then(|resolve| resolve(model));
        if model_dir.is_some() && self.protocol_version < MODEL_DIR_PROTOCOL_VERSION {
            return Err(EngineError::worker("model_dir_unsupported"));
        }
        self.call_ack(|id| HostMessage::Load {
            id,
            model: model.clone(),
            model_dir,
        })
        .await
    }

    async fn unload(&self, model: &ModelRef) -> Result<(), EngineError> {
        self.call_ack(|id| HostMessage::Unload {
            id,
            model: model.clone(),
        })
        .await
    }

    async fn generate(
        &self,
        request: GenerateRequest,
        cancel: CancellationToken,
        progress: ProgressSender,
    ) -> Result<GenerateOutput, EngineError> {
        let _guard = self.request_lock.lock().await;
        if cancel.is_cancelled() {
            return Err(EngineError::new(
                nifelheim_domain::ErrorClass::Cancelled,
                "cancelled",
            ));
        }
        if request.has_voice_reference() && self.protocol_version < VOICE_REFERENCE_PROTOCOL_VERSION
        {
            return Err(EngineError::worker("voice_reference_unsupported"));
        }
        if request.speaker.is_some() {
            if request.has_voice_reference() {
                return Err(EngineError::new(
                    nifelheim_domain::ErrorClass::InvalidInput,
                    "speaker_conflict",
                ));
            }
            // Never fall back to a default speaker on an older worker.
            if self.protocol_version < FIXED_VOICE_PROTOCOL_VERSION {
                return Err(EngineError::new(
                    nifelheim_domain::ErrorClass::UnsupportedCapability,
                    "speaker_unsupported",
                ));
            }
        }
        if (request.style.is_some() || request.style_intensity.is_some())
            && self.protocol_version < STYLE_PROTOCOL_VERSION
        {
            // Never render without the direction on an older worker.
            return Err(EngineError::new(
                nifelheim_domain::ErrorClass::UnsupportedCapability,
                "style_unsupported",
            ));
        }
        let id = self.next_id();
        let job_id = request.job_id;
        let output_dir = request.output_dir.clone();
        self.send(&HostMessage::Generate { id, request }).await?;
        let mut reader = self.reader.lock().await;
        let mut cancel_sent = false;
        loop {
            let msg = tokio::select! {
                () = cancel.cancelled(), if !cancel_sent => {
                    cancel_sent = true;
                    let cancel_id = self.next_id();
                    self.send(&HostMessage::Cancel { id: cancel_id, job_id }).await?;
                    continue;
                }
                msg = reader.next() => msg?,
            };
            match msg {
                WorkerMessage::Progress {
                    id: pid,
                    progress: p,
                } if pid == id => {
                    if let Some(tx) = &progress {
                        let _ = tx.send(p);
                    }
                }
                WorkerMessage::Result {
                    id: rid,
                    output: Some(out),
                } if rid == id => {
                    ensure_within(&output_dir, &out.audio_path)?;
                    return Ok(out);
                }
                WorkerMessage::Error {
                    id: eid,
                    class,
                    code,
                } if eid.is_none_or(|e| e == id) => {
                    return Err(EngineError::from_wire(class, &code));
                }
                _ => return Err(EngineError::worker("protocol_violation")),
            }
        }
    }

    async fn cancel(&self, job: JobId) -> Result<(), EngineError> {
        let id = self.next_id();
        self.send(&HostMessage::Cancel { id, job_id: job }).await
    }

    async fn health(&self) -> Result<HealthReport, EngineError> {
        match self.call(|id| HostMessage::Health { id }).await? {
            WorkerMessage::Health { report, .. } => Ok(report),
            _ => Err(EngineError::worker("protocol_violation")),
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use nifelheim_domain::{Capability, ErrorClass, ModelVariant, SafePath};

    use super::*;

    const HELLO: &str = r#"printf '%s\n' '{"type":"hello","protocol_version":1,"worker":"t","capabilities":{"entries":[{"model_id":"org/m","variant":"base","capabilities":["tts"]}]}}'"#;

    fn sh(script: &str) -> WorkerConfig {
        let mut c = WorkerConfig::new("/bin/sh");
        c.args = vec!["-c".into(), script.into()];
        c.handshake_timeout = Duration::from_secs(5);
        c.shutdown_grace = Duration::from_secs(2);
        c
    }

    fn model() -> ModelRef {
        ModelRef::new("org/m", ModelVariant::Base, "r1").unwrap()
    }

    fn request() -> GenerateRequest {
        GenerateRequest {
            job_id: JobId::new(),
            model: model(),
            capability: Capability::Tts,
            text: "hi".into(),
            voice: None,
            reference_audio_path: None,
            reference_text: None,
            voice_design_prompt: None,
            speaker: None,
            style: None,
            style_intensity: None,
            output_dir: SafePath::new("out").unwrap(),
        }
    }

    #[tokio::test]
    async fn handshake_exposes_capabilities() {
        let engine = ProcessEngine::spawn(sh(&format!("{HELLO}; cat >/dev/null")))
            .await
            .unwrap();
        assert_eq!(engine.worker_name(), "t");
        assert_eq!(engine.protocol_version(), 1);
        assert!(engine.capabilities().supports(&model(), Capability::Tts));
        engine.shutdown().await.unwrap();
    }

    const HELLO_V2: &str = r#"printf '%s\n' '{"type":"hello","protocol_version":2,"worker":"t2","capabilities":{"entries":[]}}'"#;

    fn with_model_dir(mut cfg: WorkerConfig) -> WorkerConfig {
        cfg.model_dir = Some(Arc::new(|_| {
            Some(SafePath::new("models/org--m/r1").unwrap())
        }));
        cfg
    }

    #[tokio::test]
    async fn load_sends_model_dir_to_v2_worker() {
        // The worker only acknowledges a load that carries the expected `model_dir`.
        let script = format!(
            r#"{HELLO_V2}; read a; read b
case "$b" in *'"model_dir":"models/org--m/r1"'*) printf '%s\n' '{{"type":"result","id":1,"output":null}}';; *) printf '%s\n' '{{"type":"error","id":1,"class":"invalid_input","code":"no_model_dir"}}';; esac
cat >/dev/null"#
        );
        let engine = ProcessEngine::spawn(with_model_dir(sh(&script)))
            .await
            .unwrap();
        assert_eq!(engine.protocol_version(), 2);
        engine.load(&model()).await.unwrap();
        engine.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn load_without_resolver_omits_model_dir() {
        let script = format!(
            r#"{HELLO_V2}; read a; read b
case "$b" in *model_dir*) printf '%s\n' '{{"type":"error","id":1,"class":"invalid_input","code":"unexpected"}}';; *) printf '%s\n' '{{"type":"result","id":1,"output":null}}';; esac
cat >/dev/null"#
        );
        let engine = ProcessEngine::spawn(sh(&script)).await.unwrap();
        engine.load(&model()).await.unwrap();
        engine.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn model_dir_is_refused_for_v1_worker() {
        let engine = ProcessEngine::spawn(with_model_dir(sh(&format!("{HELLO}; cat >/dev/null"))))
            .await
            .unwrap();
        let e = engine.load(&model()).await.unwrap_err();
        assert_eq!(e.class(), ErrorClass::WorkerFailure);
        assert_eq!(e.code(), "model_dir_unsupported");
        engine.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn voice_reference_is_refused_for_older_worker() {
        let engine = ProcessEngine::spawn(sh(&format!("{HELLO_V2}; cat >/dev/null")))
            .await
            .unwrap();
        let mut req = request();
        req.reference_audio_path = Some(SafePath::new("voices/v/refs/r.wav").unwrap());
        let e = engine
            .generate(req, CancellationToken::new(), None)
            .await
            .unwrap_err();
        assert_eq!(e.class(), ErrorClass::WorkerFailure);
        assert_eq!(e.code(), "voice_reference_unsupported");
        engine.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn voice_reference_reaches_a_v3_worker() {
        let good = r#"{"type":"result","id":1,"output":{"audio_path":"out/job1/a.wav","meta":{"sample_rate":24000,"channels":1,"duration_ms":5}}}"#;
        let hello = HELLO_V2.replace(r#""protocol_version":2"#, r#""protocol_version":3"#);
        // The worker only answers if the request carries the reference field.
        let script = format!(
            r#"{hello}; read a; read b
case "$b" in *reference_audio_path*) printf '%s\n' '{good}';; *) printf '%s\n' '{{"type":"error","id":1,"class":"invalid_input","code":"unexpected"}}';; esac
cat >/dev/null"#
        );
        let engine = ProcessEngine::spawn(sh(&script)).await.unwrap();
        assert_eq!(engine.protocol_version(), 3);
        let mut req = request();
        req.reference_audio_path = Some(SafePath::new("voices/v/refs/r.wav").unwrap());
        req.reference_text = Some("secret-reference".into());
        engine
            .generate(req, CancellationToken::new(), None)
            .await
            .unwrap();
        engine.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn speaker_is_refused_for_older_worker() {
        for hello in [
            HELLO_V2.to_owned(),
            HELLO_V2.replace(r#""protocol_version":2"#, r#""protocol_version":3"#),
        ] {
            let engine = ProcessEngine::spawn(sh(&format!("{hello}; cat >/dev/null")))
                .await
                .unwrap();
            let mut req = request();
            req.speaker = Some("serena".into());
            let e = engine
                .generate(req, CancellationToken::new(), None)
                .await
                .unwrap_err();
            assert_eq!(e.class(), ErrorClass::UnsupportedCapability);
            assert_eq!(e.code(), "speaker_unsupported");
            engine.shutdown().await.unwrap();
        }
    }

    #[tokio::test]
    async fn speaker_reaches_a_v4_worker_and_excludes_references() {
        let good = r#"{"type":"result","id":1,"output":{"audio_path":"out/job1/a.wav","meta":{"sample_rate":24000,"channels":1,"duration_ms":5}}}"#;
        let hello = HELLO_V2.replace(r#""protocol_version":2"#, r#""protocol_version":4"#);
        // The worker only answers if the request carries the speaker field.
        let script = format!(
            r#"{hello}; read a; read b
case "$b" in *'"speaker":"serena"'*) printf '%s\n' '{good}';; *) printf '%s\n' '{{"type":"error","id":1,"class":"invalid_input","code":"unexpected"}}';; esac
cat >/dev/null"#
        );
        let engine = ProcessEngine::spawn(sh(&script)).await.unwrap();
        assert_eq!(engine.protocol_version(), 4);
        let mut req = request();
        req.speaker = Some("serena".into());
        let mut both = req.clone();
        both.voice_design_prompt = Some("warm".into());
        let e = engine
            .generate(both, CancellationToken::new(), None)
            .await
            .unwrap_err();
        assert_eq!(e.class(), ErrorClass::InvalidInput);
        assert_eq!(e.code(), "speaker_conflict");
        engine
            .generate(req, CancellationToken::new(), None)
            .await
            .unwrap();
        engine.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn style_is_refused_for_older_worker_and_reaches_a_v5_worker() {
        let engine = ProcessEngine::spawn(sh(&format!("{HELLO_V2}; cat >/dev/null")))
            .await
            .unwrap();
        let mut req = request();
        req.style = Some("whispered".into());
        let e = engine
            .generate(req, CancellationToken::new(), None)
            .await
            .unwrap_err();
        assert_eq!(e.class(), ErrorClass::UnsupportedCapability);
        assert_eq!(e.code(), "style_unsupported");
        engine.shutdown().await.unwrap();

        let good = r#"{"type":"result","id":1,"output":{"audio_path":"out/job1/a.wav","meta":{"sample_rate":24000,"channels":1,"duration_ms":5}}}"#;
        let hello = HELLO_V2.replace(r#""protocol_version":2"#, r#""protocol_version":5"#);
        let script = format!(
            r#"{hello}; read a; read b
case "$b" in *'"style":"whispered"'*'"style_intensity":0.8'*) printf '%s\n' '{good}';; *) printf '%s\n' '{{"type":"error","id":1,"class":"invalid_input","code":"unexpected"}}';; esac
cat >/dev/null"#
        );
        let engine = ProcessEngine::spawn(sh(&script)).await.unwrap();
        assert_eq!(engine.protocol_version(), 5);
        let mut req = request();
        req.style = Some("whispered".into());
        req.style_intensity = Some(0.8);
        engine
            .generate(req, CancellationToken::new(), None)
            .await
            .unwrap();
        engine.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn health_reports_optional_rss() {
        let script = format!(
            r#"{HELLO_V2}; read a; read b
printf '%s\n' '{{"type":"health","id":1,"report":{{"ok":true,"loaded":[],"rss_mb":6400}}}}'
read c
printf '%s\n' '{{"type":"health","id":2,"report":{{"ok":true,"loaded":[]}}}}'
cat >/dev/null"#
        );
        let engine = ProcessEngine::spawn(sh(&script)).await.unwrap();
        assert_eq!(engine.health().await.unwrap().rss_mb, Some(6400));
        assert_eq!(engine.health().await.unwrap().rss_mb, None);
        engine.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn handshake_timeout() {
        let mut cfg = sh("sleep 5");
        cfg.handshake_timeout = Duration::from_millis(100);
        let e = ProcessEngine::spawn(cfg).await.unwrap_err();
        assert_eq!(e.class(), ErrorClass::WorkerFailure);
        assert_eq!(e.code(), "handshake_timeout");
    }

    #[tokio::test]
    async fn handshake_version_mismatch() {
        let script = r#"printf '%s\n' '{"type":"hello","protocol_version":99,"worker":"t","capabilities":{"entries":[]}}'; cat >/dev/null"#;
        let e = ProcessEngine::spawn(sh(script)).await.unwrap_err();
        assert_eq!(e.code(), "protocol_version_mismatch");
    }

    #[tokio::test]
    async fn handshake_garbage_and_early_exit() {
        let e = ProcessEngine::spawn(sh("echo not-json; cat >/dev/null"))
            .await
            .unwrap_err();
        assert_eq!(e.code(), "protocol_violation");
        let e = ProcessEngine::spawn(sh("exit 0")).await.unwrap_err();
        assert_eq!(e.class(), ErrorClass::WorkerFailure);
    }

    #[tokio::test]
    async fn spawn_failure() {
        let e = ProcessEngine::spawn(WorkerConfig::new("/nonexistent/worker"))
            .await
            .unwrap_err();
        assert_eq!(e.code(), "spawn_failed");
    }

    #[tokio::test]
    async fn load_roundtrip_and_error_mapping() {
        let script = format!(
            r#"{HELLO}; read a; read b; printf '%s\n' '{{"type":"result","id":1,"output":null}}'
read c; printf '%s\n' '{{"type":"error","id":2,"class":"resource_exhausted","code":"out_of_memory"}}'
read d; printf '%s\n' '{{"type":"error","id":3,"class":"invalid_input","code":"Some User Text"}}'
cat >/dev/null"#
        );
        let engine = ProcessEngine::spawn(sh(&script)).await.unwrap();
        engine.load(&model()).await.unwrap();
        let e = engine.load(&model()).await.unwrap_err();
        assert_eq!(e.class(), ErrorClass::ResourceExhausted);
        assert_eq!(e.code(), "out_of_memory");
        let e = engine.unload(&model()).await.unwrap_err();
        assert_eq!(e.code(), "invalid_code");
        engine.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn worker_crash_is_worker_failure() {
        let engine = ProcessEngine::spawn(sh(&format!("{HELLO}; exit 3")))
            .await
            .unwrap();
        let e = engine.load(&model()).await.unwrap_err();
        assert_eq!(e.class(), ErrorClass::WorkerFailure);
        let e = engine
            .generate(request(), CancellationToken::new(), None)
            .await
            .unwrap_err();
        assert_eq!(e.class(), ErrorClass::WorkerFailure);
        assert!(engine.health().await.is_err());
    }

    #[tokio::test]
    async fn generate_progress_and_path_validation() {
        let good = r#"{"type":"result","id":1,"output":{"audio_path":"out/a.wav","meta":{"sample_rate":24000,"channels":1,"duration_ms":5}}}"#;
        let script = format!(
            r#"{HELLO}; read a; read b
printf '%s\n' '{good}'
read c
printf '%s\n' '{}'
cat >/dev/null"#,
            good.replace("out/a.wav", "elsewhere/a.wav")
                .replace(r#""id":1"#, r#""id":2"#)
        );
        let engine = ProcessEngine::spawn(sh(&script)).await.unwrap();
        let out = engine
            .generate(request(), CancellationToken::new(), None)
            .await
            .unwrap();
        assert_eq!(out.audio_path.as_str(), "out/a.wav");
        let e = engine
            .generate(request(), CancellationToken::new(), None)
            .await
            .unwrap_err();
        assert_eq!(e.code(), "output_outside_dir");
    }

    #[tokio::test]
    async fn cancel_token_sends_cancel_message() {
        // Worker answers the generate only after it has seen a cancel line.
        let script = format!(
            r#"{HELLO}; read a; read b; read c
case "$c" in *'"type":"cancel"'*) printf '%s\n' '{{"type":"error","id":1,"class":"cancelled","code":"cancelled"}}';; esac
cat >/dev/null"#
        );
        let engine = ProcessEngine::spawn(sh(&script)).await.unwrap();
        let token = CancellationToken::new();
        let t2 = token.clone();
        let (res, ()) = tokio::join!(engine.generate(request(), token, None), async move {
            tokio::time::sleep(Duration::from_millis(50)).await;
            t2.cancel();
        });
        assert_eq!(res.unwrap_err().class(), ErrorClass::Cancelled);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn shutdown_removes_descendants_after_launcher_exits() {
        let mut cfg = sh(&format!(
            "(trap '' TERM; exec sleep 60) & {HELLO}; read line; cat >/dev/null"
        ));
        cfg.shutdown_grace = Duration::from_millis(100);
        let engine = ProcessEngine::spawn(cfg).await.unwrap();
        let group = rustix::process::Pid::from_raw(engine.pid().unwrap() as i32).unwrap();
        engine.shutdown().await.unwrap();
        tokio::time::timeout(Duration::from_secs(2), async {
            while rustix::process::test_kill_process_group(group).is_ok() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn shutdown_kills_stubborn_worker() {
        let mut cfg = sh(&format!(
            "{HELLO}; trap '' TERM; while true; do sleep 1; done"
        ));
        cfg.shutdown_grace = Duration::from_millis(100);
        let engine = ProcessEngine::spawn(cfg).await.unwrap();
        engine.shutdown().await.unwrap();
    }
}
