//! Fixtures shared by the tests of `nifelheim-api`, `nifelheim-mcp` and `nifelheim-bench`
//! (`#[path]`-included): a tiny installed model, an engine that writes tone audio, voices,
//! a book with its casting. Synthetic text, synthetic audio; no network, no model.
#![allow(dead_code)]

use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};

use nifelheim_audio::{AudioBuffer, Samples, encode_wav, write_wav};
use nifelheim_core::{
    Core, CoreConfig,
    casting::{Mode, Target},
    voices::{ConsentInput, VoiceKind},
};
use nifelheim_domain::{
    AssetId, Capability, ErrorClass, JobId, ModelRef, ModelVariant, ProjectId, SafePath, VoiceId,
};
use nifelheim_engine::{
    CancellationToken, CapabilityMatrix, Engine, EngineError, GenerateOutput, GenerateRequest,
    HealthReport, MockConfig, MockEngine, ProgressSender,
};
use nifelheim_models::{
    CommercialStatus, FixedMemoryProbe, License, Manifest, ManifestFile, Registry,
    RuntimeRequirement, sha256_file,
};

pub const MODEL_ID: &str = "mock-tts";
pub const REVISION: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
pub const WEIGHTS: &[u8] = b"mock model weights";

pub const BOOK: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<book xmlns="urn:opennarration:onml:1" version="1.0" lang="de-DE">
  <meta><title>Probebuch</title><author>Test Autor</author></meta>
  <roles><role id="narrator" name="Erzaehler"/><role id="anna" name="Anna"/></roles>
  <body>
    <chapter id="c1" title="Eins">
      <say id="s1" role="narrator">Der erste Satz des Buchs.</say>
      <pause ms="400"/>
      <say id="s2" role="anna">Und der zweite Satz.</say>
    </chapter>
    <chapter id="c2" title="Zwei">
      <say id="s3" role="narrator">Der dritte Satz kommt nun.</say>
    </chapter>
  </body>
</book>"#;

pub const BAD_BOOK: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<book xmlns="urn:opennarration:onml:1" version="1.0" lang="de-DE">
  <body><chapter id="c1" title="Eins"><say id="s1" role="nobody">Text.</say></chapter></body>
</book>"#;

/// Mock engine that writes tone audio into the requested directory, like a worker. A failure
/// class can be queued for the next `generate`.
pub struct WavEngine {
    inner: MockEngine,
    data_dir: PathBuf,
    /// Class and number of calls that fail (a retryable class is retried by the core).
    pub fail_next: Arc<Mutex<Option<(ErrorClass, u32)>>>,
    pub calls: Arc<Mutex<Vec<String>>>,
}

impl WavEngine {
    pub fn new(data_dir: &Path, per_job: Duration) -> Self {
        Self {
            inner: MockEngine::new(MockConfig {
                duration: per_job,
                steps: 4,
                ..MockConfig::default()
            }),
            data_dir: data_dir.to_path_buf(),
            fail_next: Arc::default(),
            calls: Arc::default(),
        }
    }
}

impl Engine for WavEngine {
    fn capabilities(&self) -> CapabilityMatrix {
        self.inner.capabilities()
    }
    async fn load(&self, m: &ModelRef) -> Result<(), EngineError> {
        self.inner.load(m).await
    }
    async fn unload(&self, m: &ModelRef) -> Result<(), EngineError> {
        self.inner.unload(m).await
    }
    async fn generate(
        &self,
        request: GenerateRequest,
        cancel: CancellationToken,
        progress: ProgressSender,
    ) -> Result<GenerateOutput, EngineError> {
        self.calls.lock().unwrap().push(request.text.clone());
        let injected = {
            let mut slot = self.fail_next.lock().unwrap();
            match slot.as_mut() {
                Some((class, n)) if *n > 0 => {
                    *n -= 1;
                    Some(*class)
                }
                _ => None,
            }
        };
        if let Some(class) = injected {
            return Err(EngineError::new(class, "injected_failure"));
        }
        let out = self.inner.generate(request, cancel, progress).await?;
        let frames = (u64::from(out.meta.sample_rate) * out.meta.duration_ms / 1000) as usize;
        let samples = (0..frames)
            .map(|i| {
                let t = i as f32 / out.meta.sample_rate as f32;
                let gate = if (t * 4.0).fract() < 0.85 { 1.0 } else { 0.0 };
                ((2.0 * std::f32::consts::PI * 180.0 * t).sin() * gate * 0.4 * 32767.0) as i16
            })
            .collect();
        let buffer = AudioBuffer {
            sample_rate: out.meta.sample_rate,
            channels: 1,
            samples: Samples::Pcm16(samples),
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

/// A data directory with the mock model installed.
pub struct Env {
    pub dir: tempfile::TempDir,
    pub data: PathBuf,
    pub manifest: Manifest,
    /// Further catalog models (see [`Env::add_model`]).
    pub extra: Vec<Manifest>,
}

impl Env {
    pub async fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        let model_dir = data.join("models/mock--tts").join(REVISION);
        std::fs::create_dir_all(&model_dir).unwrap();
        let weights = model_dir.join("weights.bin");
        std::fs::write(&weights, WEIGHTS).unwrap();
        let manifest = Manifest {
            schema_version: 1,
            id: MODEL_ID.into(),
            variant: ModelVariant::Base,
            quantization: "8bit".into(),
            display_name: "Mock".into(),
            source_repo: "mock/tts".into(),
            revision: REVISION.into(),
            files: vec![ManifestFile {
                path: SafePath::new("weights.bin").unwrap(),
                size_bytes: Some(WEIGHTS.len() as u64),
                sha256: Some(sha256_file(&weights).await.unwrap()),
            }],
            size_bytes: Some(WEIGHTS.len() as u64),
            license: License {
                spdx: "Apache-2.0".into(),
                notice: String::new(),
            },
            commercial_status: CommercialStatus::Allowed,
            languages: vec!["en".into()],
            capabilities: vec![Capability::Tts, Capability::VoiceCloning],
            peak_ram_mb: 100,
            runtime: RuntimeRequirement {
                name: "mock".into(),
                tested_version: "1".into(),
            },
            min_macos: None,
            fixed_voices: Vec::new(),
            components: Vec::new(),
            remote: None,
        };
        Self {
            dir,
            data,
            manifest,
            extra: Vec::new(),
        }
    }

    /// Another model with its own files; `installed` false leaves the files out.
    pub async fn add_model(&mut self, id: &str, status: CommercialStatus, installed: bool) {
        // The mock engine knows the repository `mock/tts`; models differ by revision.
        let revision = format!("{:0>40x}", 0xb + self.extra.len());
        let dir = self.data.join("models").join("mock--tts").join(&revision);
        let weights = dir.join("weights.bin");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(&weights, WEIGHTS).unwrap();
        let mut manifest = self.manifest.clone();
        manifest.id = id.into();
        manifest.revision = revision;
        manifest.display_name = id.into();
        manifest.commercial_status = status;
        manifest.files[0].sha256 = Some(sha256_file(&weights).await.unwrap());
        if !installed {
            std::fs::remove_file(&weights).unwrap();
        }
        self.extra.push(manifest);
    }

    pub fn weights(&self) -> PathBuf {
        self.data
            .join("models/mock--tts")
            .join(REVISION)
            .join("weights.bin")
    }

    pub async fn core(&self, per_job: Duration) -> Core<WavEngine> {
        let mut config = CoreConfig::new(&self.data);
        config.registry = Registry::from_manifests(
            std::iter::once(self.manifest.clone())
                .chain(self.extra.iter().cloned())
                .collect(),
        )
        .unwrap();
        config.memory_probe = Arc::new(FixedMemoryProbe {
            total_mb: 16_000,
            available_mb: 8_000,
        });
        config.retry_backoff = Duration::ZERO;
        config.resource_interval = None;
        config.model_base_url = "http://127.0.0.1:9".into();
        let core = Core::open(config, WavEngine::new(&self.data, per_job))
            .await
            .unwrap();
        core.terms_accept(
            &nifelheim_core::Actor::human("test"),
            nifelheim_core::terms::TermsLang::De,
        )
        .unwrap();
        core
    }

    /// A directory outside the data directory (for files the API must not reach).
    pub fn outside(&self) -> PathBuf {
        let p = self.dir.path().join("outside");
        std::fs::create_dir_all(&p).unwrap();
        p
    }
}

pub fn tone_wav_bytes(seconds: usize) -> Vec<u8> {
    let rate = 24_000u32;
    let samples = (0..rate as usize * seconds)
        .map(|i| (2.0 * std::f32::consts::PI * 220.0 * i as f32 / rate as f32).sin() * 0.4)
        .collect();
    encode_wav(&AudioBuffer {
        sample_rate: rate,
        channels: 1,
        samples: Samples::Float32(samples),
    })
    .unwrap()
}

/// A clone profile; with `consent` it may be used for production.
pub async fn voice(core: &Core<WavEngine>, dir: &Path, name: &str, consent: bool) -> VoiceId {
    let wav = dir.join(format!("{name}.wav"));
    std::fs::write(&wav, tone_wav_bytes(6)).unwrap();
    let (v, _) = core
        .import_voice(name, VoiceKind::Clone, &wav)
        .await
        .unwrap();
    if consent {
        core.set_voice_consent(
            v.id,
            ConsentInput {
                subject: "Synthetic test voice".into(),
                origin: "generated sine tones".into(),
                authorization: "own test material".into(),
            },
        )
        .await
        .unwrap();
    }
    v.id
}

/// A project with the book's casting (narrator and Anna); returns the project and the casting
/// as the JSON document of `casting.json`.
pub async fn book(
    core: &Core<WavEngine>,
    dir: &Path,
    anna_consented: bool,
) -> (ProjectId, serde_json::Value) {
    let doc = nifelheim_onml::parse(BOOK).unwrap();
    let project = core.create_project("Buch").await.unwrap().id;
    let model = ModelRef::new("mock/tts", ModelVariant::Base, REVISION).unwrap();
    core.set_casting_model(project, Some(model)).await.unwrap();
    core.set_casting_mode(project, Mode::Ensemble)
        .await
        .unwrap();
    let narrator = voice(core, dir, "erzaehler", true).await;
    let anna = voice(core, dir, "anna", anna_consented).await;
    core.assign_casting_voice(project, &doc, Target::Role("narrator".into()), narrator)
        .await
        .unwrap();
    let casting = core
        .assign_casting_voice(project, &doc, Target::Role("anna".into()), anna)
        .await
        .unwrap();
    let json = serde_json::from_slice(&casting.to_json().unwrap()).unwrap();
    (project, json)
}

/// Digest of every file below `dir` (names and contents), without SQLite journal files that
/// change on any open.
pub fn tree_digest(dir: &Path) -> Vec<(String, Vec<u8>)> {
    use sha2::{Digest, Sha256};
    fn walk(root: &Path, dir: &Path, out: &mut Vec<(String, Vec<u8>)>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for e in entries.flatten() {
            let p = e.path();
            if p.is_dir() {
                walk(root, &p, out);
            } else {
                let name = p.strip_prefix(root).unwrap().to_string_lossy().into_owned();
                if name.ends_with("-wal") || name.ends_with("-shm") || name.ends_with(".lock") {
                    continue;
                }
                let bytes = std::fs::read(&p).unwrap_or_default();
                out.push((name, Sha256::digest(bytes).to_vec()));
            }
        }
    }
    let mut out = Vec::new();
    walk(dir, dir, &mut out);
    out.sort();
    out
}
