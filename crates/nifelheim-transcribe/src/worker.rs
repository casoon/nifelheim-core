//! Host and worker ends of the protocol over any pair of async streams, plus the host's
//! child-process adapter.

use std::{ffi::OsString, path::PathBuf, process::Stdio, time::Duration};

use nifelheim_domain::ErrorClass;
use tokio::{
    io::{AsyncBufRead, AsyncBufReadExt, AsyncWrite, AsyncWriteExt, BufReader},
    process::{Child, ChildStdin, ChildStdout, Command},
    sync::Mutex,
};

use crate::{
    TranscribeError, TranscribeRequest, Transcriber, Transcript, codes,
    protocol::{
        HostMessage, MAX_LINE_BYTES, PROTOCOL_VERSION, WorkerMessage, decode_line, encode_line,
    },
};

/// Reads one line of at most `MAX_LINE_BYTES`; `None` at end of stream.
async fn read_line<R: AsyncBufRead + Unpin>(
    reader: &mut R,
) -> Result<Option<String>, TranscribeError> {
    let mut buf = Vec::new();
    loop {
        let chunk = reader
            .fill_buf()
            .await
            .map_err(|_| TranscribeError::worker(codes::PROTOCOL))?;
        if chunk.is_empty() {
            return if buf.is_empty() {
                Ok(None)
            } else {
                Err(TranscribeError::worker(codes::PROTOCOL))
            };
        }
        match chunk.iter().position(|b| *b == b'\n') {
            Some(i) => {
                buf.extend_from_slice(&chunk[..i]);
                reader.consume(i + 1);
                break;
            }
            None => {
                let n = chunk.len();
                buf.extend_from_slice(chunk);
                reader.consume(n);
            }
        }
        if buf.len() > MAX_LINE_BYTES {
            return Err(TranscribeError::worker(codes::PROTOCOL));
        }
    }
    String::from_utf8(buf)
        .map(Some)
        .map_err(|_| TranscribeError::worker(codes::PROTOCOL))
}

async fn send<W: AsyncWrite + Unpin, T: serde::Serialize>(
    writer: &mut W,
    message: &T,
) -> Result<(), TranscribeError> {
    let line = encode_line(message)?;
    writer
        .write_all(line.as_bytes())
        .await
        .map_err(|_| TranscribeError::worker(codes::WORKER_FAILED))?;
    writer
        .flush()
        .await
        .map_err(|_| TranscribeError::worker(codes::WORKER_FAILED))
}

/// The worker end: answers the handshake and then one request after the other with `engine`
/// until `shutdown` or end of input. A worker program is `serve` around its recognizer.
pub async fn serve<T, R, W>(
    transcriber: &T,
    name: &str,
    languages: &[&str],
    mut reader: R,
    mut writer: W,
) -> Result<(), TranscribeError>
where
    T: Transcriber,
    R: AsyncBufRead + Unpin,
    W: AsyncWrite + Unpin,
{
    while let Some(line) = read_line(&mut reader).await? {
        match decode_line::<HostMessage>(&line)? {
            HostMessage::Hello { protocol_version } => {
                send(
                    &mut writer,
                    &WorkerMessage::Hello {
                        protocol_version: protocol_version.min(PROTOCOL_VERSION),
                        worker: name.to_owned(),
                        languages: languages.iter().map(|l| (*l).to_owned()).collect(),
                    },
                )
                .await?;
            }
            HostMessage::Transcribe {
                id,
                audio_path,
                language,
            } => {
                let request =
                    TranscribeRequest::new(PathBuf::from(audio_path), language.as_deref());
                let reply = match transcriber.transcribe(request).await {
                    Ok(transcript) => WorkerMessage::Result { id, transcript },
                    Err(e) => WorkerMessage::error(id, &e),
                };
                send(&mut writer, &reply).await?;
            }
            HostMessage::Shutdown => break,
        }
    }
    Ok(())
}

/// The host end over a pair of streams. One request at a time.
pub struct WorkerClient<R, W> {
    io: Mutex<Io<R, W>>,
    timeout: Duration,
    worker: String,
    languages: Vec<String>,
}

struct Io<R, W> {
    reader: R,
    writer: W,
    next_id: u64,
}

impl<R: AsyncBufRead + Unpin + Send, W: AsyncWrite + Unpin + Send> WorkerClient<R, W> {
    /// Performs the handshake. `timeout` bounds the handshake and every request.
    pub async fn connect(
        mut reader: R,
        mut writer: W,
        timeout: Duration,
    ) -> Result<Self, TranscribeError> {
        let hello = async {
            send(
                &mut writer,
                &HostMessage::Hello {
                    protocol_version: PROTOCOL_VERSION,
                },
            )
            .await?;
            match read_line(&mut reader).await? {
                Some(line) => decode_line::<WorkerMessage>(&line),
                None => Err(TranscribeError::worker(codes::WORKER_FAILED)),
            }
        };
        let reply = tokio::time::timeout(timeout, hello)
            .await
            .map_err(|_| TranscribeError::worker(codes::TIMEOUT))??;
        match reply {
            WorkerMessage::Hello {
                protocol_version,
                worker,
                languages,
            } if (1..=PROTOCOL_VERSION).contains(&protocol_version) => Ok(Self {
                io: Mutex::new(Io {
                    reader,
                    writer,
                    next_id: 1,
                }),
                timeout,
                worker,
                languages,
            }),
            _ => Err(TranscribeError::worker(codes::PROTOCOL)),
        }
    }

    /// Name the worker announced.
    pub fn worker(&self) -> &str {
        &self.worker
    }

    pub fn languages(&self) -> &[String] {
        &self.languages
    }

    /// Asks the worker to exit.
    pub async fn shutdown(&self) -> Result<(), TranscribeError> {
        let mut io = self.io.lock().await;
        send(&mut io.writer, &HostMessage::Shutdown).await
    }
}

impl<R: AsyncBufRead + Unpin + Send, W: AsyncWrite + Unpin + Send> Transcriber
    for WorkerClient<R, W>
{
    async fn transcribe(&self, request: TranscribeRequest) -> Result<Transcript, TranscribeError> {
        let audio_path = request
            .audio
            .to_str()
            .filter(|p| !p.is_empty() && !p.chars().any(char::is_control))
            .ok_or_else(|| TranscribeError::invalid(codes::AUDIO_MISSING))?
            .to_owned();
        let mut io = self.io.lock().await;
        let id = io.next_id;
        io.next_id += 1;
        let exchange = async {
            send(
                &mut io.writer,
                &HostMessage::Transcribe {
                    id,
                    audio_path,
                    language: request.language,
                },
            )
            .await?;
            match read_line(&mut io.reader).await? {
                Some(line) => decode_line::<WorkerMessage>(&line),
                None => Err(TranscribeError::worker(codes::WORKER_FAILED)),
            }
        };
        let reply = tokio::time::timeout(self.timeout, exchange)
            .await
            .map_err(|_| TranscribeError::worker(codes::TIMEOUT))??;
        match reply {
            WorkerMessage::Result {
                id: got,
                transcript,
            } if got == id => Ok(transcript),
            WorkerMessage::Error {
                id: got,
                class,
                code,
            } if got == id => Err(TranscribeError::from_wire(class, &code)),
            _ => Err(TranscribeError::worker(codes::PROTOCOL)),
        }
    }
}

/// How to start a worker process.
#[derive(Debug, Clone)]
pub struct WorkerConfig {
    pub program: OsString,
    pub args: Vec<OsString>,
    pub cwd: Option<PathBuf>,
    /// Bound for the handshake and each request.
    pub timeout: Duration,
}

impl WorkerConfig {
    pub fn new(program: impl Into<OsString>) -> Self {
        Self {
            program: program.into(),
            args: Vec::new(),
            cwd: None,
            timeout: Duration::from_secs(600),
        }
    }
}

/// A transcription worker as a child process. It is killed when this value is dropped.
pub struct ProcessTranscriber {
    client: WorkerClient<BufReader<ChildStdout>, ChildStdin>,
    child: Mutex<Child>,
}

impl ProcessTranscriber {
    /// Starts the worker and performs the handshake. The worker gets offline hints in its
    /// environment (`HF_HUB_OFFLINE`, `TRANSFORMERS_OFFLINE`); enforcement of "no network" is
    /// the job of the offline run of `nifelheim-acceptance`, not of this adapter.
    pub async fn spawn(config: WorkerConfig) -> Result<Self, TranscribeError> {
        let mut command = Command::new(&config.program);
        command
            .args(&config.args)
            .env("HF_HUB_OFFLINE", "1")
            .env("TRANSFORMERS_OFFLINE", "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        if let Some(cwd) = &config.cwd {
            command.current_dir(cwd);
        }
        let mut child = command.spawn().map_err(|e| match e.kind() {
            std::io::ErrorKind::NotFound => {
                TranscribeError::new(ErrorClass::InvalidInput, codes::BINARY_MISSING)
            }
            _ => TranscribeError::worker(codes::WORKER_FAILED),
        })?;
        let stdin = child
            .stdin
            .take()
            .ok_or(TranscribeError::worker(codes::WORKER_FAILED))?;
        let stdout = child
            .stdout
            .take()
            .ok_or(TranscribeError::worker(codes::WORKER_FAILED))?;
        let client = WorkerClient::connect(BufReader::new(stdout), stdin, config.timeout).await?;
        Ok(Self {
            client,
            child: Mutex::new(child),
        })
    }

    pub fn worker(&self) -> &str {
        self.client.worker()
    }

    /// Asks the worker to exit and waits for it (the child is killed after `grace`).
    pub async fn shutdown(&self, grace: Duration) -> Result<(), TranscribeError> {
        let _ = self.client.shutdown().await;
        let mut child = self.child.lock().await;
        if tokio::time::timeout(grace, child.wait()).await.is_err() {
            let _ = child.kill().await;
        }
        Ok(())
    }
}

impl Transcriber for ProcessTranscriber {
    async fn transcribe(&self, request: TranscribeRequest) -> Result<Transcript, TranscribeError> {
        self.client.transcribe(request).await
    }
}
