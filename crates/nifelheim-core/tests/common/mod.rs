#![allow(dead_code)]

use std::{
    collections::VecDeque,
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use nifelheim_audio::{AudioBuffer, Samples, decode_wav, write_wav};
use nifelheim_core::{Core, CoreConfig, Event, NewTtsJob};
use nifelheim_domain::{AssetId, ErrorClass, JobId, JobState, ModelRef, ProjectId, SafePath};
use nifelheim_engine::{
    CancellationToken, CapabilityMatrix, Engine, EngineError, GenerateOutput, GenerateRequest,
    HealthReport, MockConfig, MockEngine, ProgressSender,
};
use nifelheim_models::{
    CommercialStatus, License, Manifest, ManifestFile, MemoryProbe, Registry, RuntimeRequirement,
    sha256_file,
};
use tokio::sync::broadcast::Receiver;

pub const MODEL_ID: &str = "mock-tts";
pub const WEIGHTS: &[u8] = b"mock model weights";

/// Mock engine that, like a real worker, writes the WAV into the requested output directory
/// below the data directory. Failures can be injected per `generate` call.
pub struct WavEngine {
    inner: MockEngine,
    data_dir: std::path::PathBuf,
    failures: Failures,
    /// Every request that reached the engine.
    pub requests: Requests,
}

pub type Requests = Arc<Mutex<Vec<GenerateRequest>>>;

pub type Failures = Arc<Mutex<VecDeque<ErrorClass>>>;

impl WavEngine {
    pub fn new(data_dir: &Path, per_job: Duration, failures: Failures) -> Self {
        let config = MockConfig {
            duration: per_job,
            steps: 4,
            ..MockConfig::default()
        };
        Self {
            inner: MockEngine::new(config),
            data_dir: data_dir.to_path_buf(),
            failures,
            requests: Requests::default(),
        }
    }
}

impl Engine for WavEngine {
    fn capabilities(&self) -> CapabilityMatrix {
        self.inner.capabilities()
    }

    async fn load(&self, model: &ModelRef) -> Result<(), EngineError> {
        self.inner.load(model).await
    }

    async fn unload(&self, model: &ModelRef) -> Result<(), EngineError> {
        self.inner.unload(model).await
    }

    async fn generate(
        &self,
        request: GenerateRequest,
        cancel: CancellationToken,
        progress: ProgressSender,
    ) -> Result<GenerateOutput, EngineError> {
        self.requests.lock().unwrap().push(request.clone());
        let injected = self.failures.lock().unwrap().pop_front();
        if let Some(class) = injected {
            return Err(EngineError::new(class, "injected_failure"));
        }
        // Directed previews need measurable, distinct audio. First attempt is silent.
        let directed =
            request.reference_audio_path.is_some() && request.voice_design_prompt.is_some();
        let count = self.requests.lock().unwrap().len();
        let out = self.inner.generate(request, cancel, progress).await?;
        let frames = (u64::from(out.meta.sample_rate) * out.meta.duration_ms / 1000) as usize;
        let buffer = AudioBuffer {
            sample_rate: out.meta.sample_rate,
            channels: out.meta.channels,
            samples: Samples::Pcm16(if directed && count > 1 {
                (0..frames)
                    .map(|i| {
                        if i % 12000 < 9000 {
                            ((i as f32 * count as f32 * 0.03).sin() * 2000.0 * count as f32) as i16
                        } else {
                            0
                        }
                    })
                    .collect()
            } else {
                vec![0; frames.max(1)]
            }),
        };
        write_wav(&self.data_dir, AssetId::new(), &out.audio_path, &buffer)
            .map_err(|_| EngineError::new(ErrorClass::WorkerFailure, "write_failed"))?;
        Ok(out)
    }

    async fn cancel(&self, job: JobId) -> Result<(), EngineError> {
        self.inner.cancel(job).await
    }

    async fn health(&self) -> Result<HealthReport, EngineError> {
        self.inner.health().await
    }
}

/// Memory probe whose reading tests can change.
#[derive(Clone)]
pub struct Probe(pub Arc<AtomicU64>);

impl Probe {
    pub fn new(available_mb: u64) -> Self {
        Self(Arc::new(AtomicU64::new(available_mb)))
    }

    pub fn set(&self, mb: u64) {
        self.0.store(mb, Ordering::SeqCst);
    }
}

impl MemoryProbe for Probe {
    fn total_mb(&self) -> u64 {
        16_000
    }

    fn available_mb(&self) -> u64 {
        self.0.load(Ordering::SeqCst)
    }
}

/// Places the mock model's files into the cache and returns its manifest.
pub async fn install_mock_model(data_dir: &Path, status: CommercialStatus) -> Manifest {
    let revision = "a".repeat(40);
    let dir = data_dir.join("models").join("mock--tts").join(&revision);
    tokio::fs::create_dir_all(&dir).await.unwrap();
    let file = dir.join("weights.bin");
    tokio::fs::write(&file, WEIGHTS).await.unwrap();
    Manifest {
        schema_version: 1,
        id: MODEL_ID.into(),
        variant: nifelheim_domain::ModelVariant::Base,
        quantization: "8bit".into(),
        display_name: "Mock".into(),
        source_repo: "mock/tts".into(),
        revision,
        files: vec![ManifestFile {
            path: SafePath::new("weights.bin").unwrap(),
            size_bytes: Some(WEIGHTS.len() as u64),
            sha256: Some(sha256_file(&file).await.unwrap()),
        }],
        size_bytes: Some(WEIGHTS.len() as u64),
        license: License {
            spdx: "Apache-2.0".into(),
            notice: String::new(),
        },
        commercial_status: status,
        languages: vec!["en".into()],
        capabilities: vec![
            nifelheim_domain::Capability::Tts,
            nifelheim_domain::Capability::VoiceCloning,
            nifelheim_domain::Capability::VoiceDesign,
        ],
        peak_ram_mb: 100,
        runtime: RuntimeRequirement {
            name: "mock".into(),
            tested_version: "1".into(),
        },
        min_macos: None,
        fixed_voices: Vec::new(),
        components: Vec::new(),
        remote: None,
    }
}

pub struct Fixture {
    pub core: Core<WavEngine>,
    pub probe: Probe,
    pub project: ProjectId,
    /// Failure classes the engine returns for its next `generate` calls.
    pub failures: Failures,
    /// Requests the engine received.
    pub requests: Requests,
}

pub fn config(data_dir: &Path, manifest: Manifest, probe: &Probe) -> CoreConfig {
    let mut config = CoreConfig::new(data_dir);
    config.registry = Registry::from_manifests(vec![manifest]).unwrap();
    config.memory_probe = Arc::new(probe.clone());
    config.retry_backoff = Duration::ZERO;
    config.resource_interval = None;
    config.model_base_url = "http://127.0.0.1:9".into();
    config
}

pub async fn open(
    data_dir: &Path,
    per_job: Duration,
    tweak: impl FnOnce(&mut CoreConfig),
) -> Fixture {
    let manifest = install_mock_model(data_dir, CommercialStatus::Allowed).await;
    let probe = Probe::new(8_000);
    let mut cfg = config(data_dir, manifest, &probe);
    tweak(&mut cfg);
    let failures = Failures::default();
    let engine = WavEngine::new(data_dir, per_job, failures.clone());
    let requests = engine.requests.clone();
    let core = Core::open(cfg, engine).await.unwrap();
    core.terms_accept(
        &nifelheim_core::Actor::human("test"),
        nifelheim_core::terms::TermsLang::De,
    )
    .unwrap();
    let project = core.create_project("Test").await.unwrap().id;
    Fixture {
        core,
        probe,
        project,
        failures,
        requests,
    }
}

/// Like [`open`], but the mock model only has the given capabilities.
pub async fn open_with_caps(
    data_dir: &Path,
    capabilities: Vec<nifelheim_domain::Capability>,
) -> Fixture {
    let mut manifest = install_mock_model(data_dir, CommercialStatus::Allowed).await;
    manifest.capabilities = capabilities;
    let probe = Probe::new(8_000);
    let cfg = config(data_dir, manifest, &probe);
    let failures = Failures::default();
    let engine = WavEngine::new(data_dir, Duration::ZERO, failures.clone());
    let requests = engine.requests.clone();
    let core = Core::open(cfg, engine).await.unwrap();
    core.terms_accept(
        &nifelheim_core::Actor::human("test"),
        nifelheim_core::terms::TermsLang::De,
    )
    .unwrap();
    let project = core.create_project("Test").await.unwrap().id;
    Fixture {
        core,
        probe,
        project,
        failures,
        requests,
    }
}

pub fn new_job(project: ProjectId, segments: usize) -> NewTtsJob {
    NewTtsJob {
        project_id: project,
        model_id: MODEL_ID.into(),
        segments: (0..segments)
            .map(|i| format!("segment number {i}"))
            .collect(),
        voice: None,
        fixed_voice: None,
        output_dir: None,
    }
}

/// Waits for an event matching `pred`.
pub async fn wait_event(rx: &mut Receiver<Event>, pred: impl Fn(&Event) -> bool) -> Event {
    tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            match rx.recv().await {
                Ok(e) if pred(&e) => return e,
                Ok(_) | Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                Err(_) => panic!("event bus closed"),
            }
        }
    })
    .await
    .expect("timed out waiting for event")
}

pub fn state_is(job: JobId, state: JobState) -> impl Fn(&Event) -> bool {
    move |e| matches!(e, Event::JobStateChanged { job_id, state: s, .. } if *job_id == job && *s == state)
}

/// All `.wav` files below `dir`, recursively.
pub fn wav_files(dir: &Path) -> Vec<std::path::PathBuf> {
    let mut out = Vec::new();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return out;
    };
    for e in entries.flatten() {
        let p = e.path();
        if p.is_dir() {
            out.extend(wav_files(&p));
        } else if p.extension().is_some_and(|x| x == "wav")
            && !e.file_name().to_string_lossy().starts_with('.')
        {
            out.push(p);
        }
    }
    out
}

/// Every WAV below `dir` decodes completely (no truncated or half-written file).
pub fn assert_all_wavs_decode(dir: &Path) {
    for p in wav_files(dir) {
        decode_wav(&std::fs::read(&p).unwrap()).expect("complete wav");
    }
}

/// Files whose name marks them as leftovers of an interrupted atomic write.
pub fn temp_files(dir: &Path) -> Vec<std::path::PathBuf> {
    let mut out = Vec::new();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return out;
    };
    for e in entries.flatten() {
        let p = e.path();
        if p.is_dir() {
            out.extend(temp_files(&p));
        } else if p.to_string_lossy().ends_with(".nifelheim-tmp") {
            out.push(p);
        }
    }
    out
}
