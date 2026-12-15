use std::{
    collections::{HashMap, HashSet},
    sync::Mutex,
    time::Duration,
};

use nifelheim_domain::{Capability, ErrorClass, JobId, ModelRef, ModelVariant, SafePath};

use crate::{
    AudioMeta, CancellationToken, CapabilityMatrix, Engine, EngineError, GenerateOutput,
    GenerateRequest, HealthReport, Progress, ProgressSender, protocol::ensure_within,
};

/// Behaviour of the `MockEngine`.
#[derive(Debug, Clone)]
pub struct MockConfig {
    pub capabilities: CapabilityMatrix,
    /// Total simulated duration of one `generate` call, spread over `steps`.
    pub duration: Duration,
    pub steps: u32,
    pub fail_load: Option<ErrorClass>,
    pub fail_generate: Option<ErrorClass>,
    pub healthy: bool,
}

impl Default for MockConfig {
    fn default() -> Self {
        Self {
            capabilities: CapabilityMatrix::new()
                .with(
                    "mock/tts",
                    ModelVariant::Base,
                    &[Capability::Tts, Capability::Streaming],
                )
                .with(
                    "mock/tts",
                    ModelVariant::VoiceDesign,
                    &[Capability::Tts, Capability::VoiceDesign],
                )
                .with(
                    "mock/tts",
                    ModelVariant::CustomVoice,
                    &[Capability::Tts, Capability::FixedVoice],
                ),
            duration: Duration::ZERO,
            steps: 4,
            fail_load: None,
            fail_generate: None,
            healthy: true,
        }
    }
}

/// Deterministic in-memory engine. It never touches the file system: `generate` only returns the
/// target path (`<output_dir>/<job_id>.wav`) and metadata; the caller writes the file.
#[derive(Debug)]
pub struct MockEngine {
    config: MockConfig,
    loaded: Mutex<HashSet<ModelRef>>,
    active: Mutex<HashMap<JobId, CancellationToken>>,
}

impl Default for MockEngine {
    fn default() -> Self {
        Self::new(MockConfig::default())
    }
}

impl MockEngine {
    pub fn new(config: MockConfig) -> Self {
        Self {
            config,
            loaded: Mutex::default(),
            active: Mutex::default(),
        }
    }

    /// A model that the default configuration supports for TTS.
    pub fn default_model() -> ModelRef {
        ModelRef::new("mock/tts", ModelVariant::Base, "r1").expect("valid model ref")
    }

    fn err(class: ErrorClass, code: &'static str) -> EngineError {
        EngineError::new(class, code)
    }

    async fn run(
        &self,
        request: &GenerateRequest,
        cancel: &CancellationToken,
        job_token: &CancellationToken,
        progress: &ProgressSender,
    ) -> Result<GenerateOutput, EngineError> {
        let steps = self.config.steps.max(1);
        let per_step = self.config.duration / steps;
        for completed in 1..=steps {
            if cancel.is_cancelled() || job_token.is_cancelled() {
                return Err(Self::err(ErrorClass::Cancelled, "cancelled"));
            }
            tokio::select! {
                () = tokio::time::sleep(per_step) => {}
                () = cancel.cancelled() => return Err(Self::err(ErrorClass::Cancelled, "cancelled")),
                () = job_token.cancelled() => return Err(Self::err(ErrorClass::Cancelled, "cancelled")),
            }
            if let Some(tx) = progress {
                // A dropped receiver only means nobody listens.
                let _ = tx.send(Progress {
                    job_id: request.job_id,
                    completed,
                    total: steps,
                });
            }
        }
        let path = SafePath::new(format!("{}/{}.wav", request.output_dir, request.job_id))
            .map_err(|_| Self::err(ErrorClass::InvalidInput, "invalid_path"))?;
        ensure_within(&request.output_dir, &path)?;
        Ok(GenerateOutput {
            audio_path: path,
            meta: AudioMeta {
                sample_rate: 24_000,
                channels: 1,
                duration_ms: (request.text.chars().count() as u64 * 60).max(1),
            },
        })
    }
}

impl Engine for MockEngine {
    fn capabilities(&self) -> CapabilityMatrix {
        self.config.capabilities.clone()
    }

    async fn load(&self, model: &ModelRef) -> Result<(), EngineError> {
        if let Some(class) = self.config.fail_load {
            return Err(Self::err(class, "injected_failure"));
        }
        if self.config.capabilities.capabilities_for(model).is_empty() {
            return Err(Self::err(ErrorClass::InvalidInput, "unknown_model"));
        }
        self.loaded.lock().expect("lock").insert(model.clone());
        Ok(())
    }

    async fn unload(&self, model: &ModelRef) -> Result<(), EngineError> {
        self.loaded.lock().expect("lock").remove(model);
        Ok(())
    }

    async fn generate(
        &self,
        request: GenerateRequest,
        cancel: CancellationToken,
        progress: ProgressSender,
    ) -> Result<GenerateOutput, EngineError> {
        if !self.loaded.lock().expect("lock").contains(&request.model) {
            return Err(Self::err(ErrorClass::InvalidInput, "model_not_loaded"));
        }
        if !self
            .config
            .capabilities
            .supports(&request.model, request.capability)
        {
            return Err(Self::err(
                ErrorClass::UnsupportedCapability,
                "unsupported_capability",
            ));
        }
        if request.text.trim().is_empty() {
            return Err(Self::err(ErrorClass::InvalidInput, "empty_text"));
        }
        if request.speaker.is_some() {
            if request.has_voice_reference() {
                return Err(Self::err(ErrorClass::InvalidInput, "speaker_conflict"));
            }
            if !self
                .config
                .capabilities
                .supports(&request.model, Capability::FixedVoice)
            {
                return Err(Self::err(
                    ErrorClass::UnsupportedCapability,
                    "speaker_unsupported",
                ));
            }
        }
        if request.style.is_some() || request.style_intensity.is_some() {
            if request.style.is_none() {
                return Err(Self::err(ErrorClass::InvalidInput, "invalid_style"));
            }
            if !self
                .config
                .capabilities
                .supports(&request.model, Capability::StylePrompt)
            {
                return Err(Self::err(
                    ErrorClass::UnsupportedCapability,
                    "style_unsupported",
                ));
            }
        }
        if let Some(class) = self.config.fail_generate {
            return Err(Self::err(class, "injected_failure"));
        }
        let job_token = CancellationToken::new();
        self.active
            .lock()
            .expect("lock")
            .insert(request.job_id, job_token.clone());
        let result = self.run(&request, &cancel, &job_token, &progress).await;
        self.active.lock().expect("lock").remove(&request.job_id);
        result
    }

    async fn cancel(&self, job: JobId) -> Result<(), EngineError> {
        if let Some(token) = self.active.lock().expect("lock").get(&job) {
            token.cancel();
        }
        Ok(())
    }

    async fn health(&self) -> Result<HealthReport, EngineError> {
        let mut loaded: Vec<ModelRef> = self.loaded.lock().expect("lock").iter().cloned().collect();
        loaded.sort_by(|a, b| (a.id(), a.revision()).cmp(&(b.id(), b.revision())));
        Ok(HealthReport {
            ok: self.config.healthy,
            loaded,
            rss_mb: None,
            phys_footprint_bytes: None,
            mlx_active_bytes: None,
            mlx_peak_bytes: None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::run_contract_suite;

    fn request(model: &ModelRef, capability: Capability, text: &str) -> GenerateRequest {
        GenerateRequest {
            job_id: JobId::new(),
            model: model.clone(),
            capability,
            text: text.into(),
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
    async fn passes_contract_suite() {
        run_contract_suite(&MockEngine::default()).await.unwrap();
    }

    #[tokio::test]
    async fn output_is_deterministic() {
        let engine = MockEngine::default();
        let model = MockEngine::default_model();
        engine.load(&model).await.unwrap();
        let req = request(&model, Capability::Tts, "hello");
        let a = engine
            .generate(req.clone(), CancellationToken::new(), None)
            .await
            .unwrap();
        let b = engine
            .generate(req.clone(), CancellationToken::new(), None)
            .await
            .unwrap();
        assert_eq!(a, b);
        assert_eq!(a.audio_path.as_str(), format!("out/{}.wav", req.job_id));
        assert_eq!(a.meta.duration_ms, 300);
    }

    #[tokio::test]
    async fn emits_progress() {
        let engine = MockEngine::default();
        let model = MockEngine::default_model();
        engine.load(&model).await.unwrap();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        engine
            .generate(
                request(&model, Capability::Tts, "x"),
                CancellationToken::new(),
                Some(tx),
            )
            .await
            .unwrap();
        let mut seen = Vec::new();
        while let Ok(p) = rx.try_recv() {
            seen.push((p.completed, p.total));
        }
        assert_eq!(seen, vec![(1, 4), (2, 4), (3, 4), (4, 4)]);
    }

    #[tokio::test]
    async fn injected_failures() {
        let model = MockEngine::default_model();
        let engine = MockEngine::new(MockConfig {
            fail_load: Some(ErrorClass::ResourceExhausted),
            ..MockConfig::default()
        });
        let e = engine.load(&model).await.unwrap_err();
        assert_eq!(e.class(), ErrorClass::ResourceExhausted);
        assert!(e.retryable());

        let engine = MockEngine::new(MockConfig {
            fail_generate: Some(ErrorClass::WorkerFailure),
            ..MockConfig::default()
        });
        engine.load(&model).await.unwrap();
        let e = engine
            .generate(
                request(&model, Capability::Tts, "x"),
                CancellationToken::new(),
                None,
            )
            .await
            .unwrap_err();
        assert_eq!(e.class(), ErrorClass::WorkerFailure);
    }

    #[tokio::test]
    async fn cancel_via_engine_interrupts_long_job() {
        let engine = MockEngine::new(MockConfig {
            duration: Duration::from_secs(30),
            ..MockConfig::default()
        });
        let model = MockEngine::default_model();
        engine.load(&model).await.unwrap();
        let req = request(&model, Capability::Tts, "x");
        let job = req.job_id;
        let (res, ()) = tokio::join!(
            engine.generate(req, CancellationToken::new(), None),
            async {
                tokio::time::sleep(Duration::from_millis(30)).await;
                engine.cancel(job).await.unwrap();
            }
        );
        assert_eq!(res.unwrap_err().class(), ErrorClass::Cancelled);
        assert!(engine.active.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn cancel_via_token_interrupts_long_job() {
        let engine = MockEngine::new(MockConfig {
            duration: Duration::from_secs(30),
            ..MockConfig::default()
        });
        let model = MockEngine::default_model();
        engine.load(&model).await.unwrap();
        let token = CancellationToken::new();
        let t2 = token.clone();
        let (res, ()) = tokio::join!(
            engine.generate(request(&model, Capability::Tts, "x"), token, None),
            async move {
                tokio::time::sleep(Duration::from_millis(30)).await;
                t2.cancel();
            }
        );
        assert_eq!(res.unwrap_err().class(), ErrorClass::Cancelled);
    }

    #[tokio::test]
    async fn speaker_needs_the_fixed_voice_capability() {
        let engine = MockEngine::default();
        let tok = CancellationToken::new;
        let plain = MockEngine::default_model();
        let custom = ModelRef::new("mock/tts", ModelVariant::CustomVoice, "r1").unwrap();
        engine.load(&plain).await.unwrap();
        engine.load(&custom).await.unwrap();

        let mut req = request(&plain, Capability::Tts, "x");
        req.speaker = Some("serena".into());
        let e = engine.generate(req, tok(), None).await.unwrap_err();
        assert_eq!(e.class(), ErrorClass::UnsupportedCapability);
        assert_eq!(e.code(), "speaker_unsupported");

        let mut req = request(&custom, Capability::Tts, "x");
        req.speaker = Some("serena".into());
        engine.generate(req.clone(), tok(), None).await.unwrap();
        req.voice_design_prompt = Some("warm".into());
        let e = engine.generate(req, tok(), None).await.unwrap_err();
        assert_eq!(e.code(), "speaker_conflict");
    }

    #[tokio::test]
    async fn style_needs_the_style_prompt_capability() {
        let engine = MockEngine::default();
        let plain = MockEngine::default_model();
        engine.load(&plain).await.unwrap();
        let mut req = request(&plain, Capability::Tts, "x");
        req.style = Some("whispered".into());
        let e = engine
            .generate(req, CancellationToken::new(), None)
            .await
            .unwrap_err();
        assert_eq!(e.class(), ErrorClass::UnsupportedCapability);
        assert_eq!(e.code(), "style_unsupported");
    }

    #[tokio::test]
    async fn rejects_misuse() {
        let engine = MockEngine::default();
        let model = MockEngine::default_model();
        let tok = CancellationToken::new;
        let e = engine
            .generate(request(&model, Capability::Tts, "x"), tok(), None)
            .await
            .unwrap_err();
        assert_eq!(e.code(), "model_not_loaded");
        engine.load(&model).await.unwrap();
        let e = engine
            .generate(request(&model, Capability::Asr, "x"), tok(), None)
            .await
            .unwrap_err();
        assert_eq!(e.class(), ErrorClass::UnsupportedCapability);
        let e = engine
            .generate(request(&model, Capability::Tts, "  "), tok(), None)
            .await
            .unwrap_err();
        assert_eq!(e.code(), "empty_text");
        let unknown = ModelRef::new("nope", ModelVariant::Base, "r1").unwrap();
        assert_eq!(
            engine.load(&unknown).await.unwrap_err().class(),
            ErrorClass::InvalidInput
        );
    }

    #[tokio::test]
    async fn health_reports_loaded_models() {
        let engine = MockEngine::new(MockConfig {
            healthy: false,
            ..MockConfig::default()
        });
        let model = MockEngine::default_model();
        engine.load(&model).await.unwrap();
        let h = engine.health().await.unwrap();
        assert!(!h.ok);
        assert_eq!(h.loaded, vec![model.clone()]);
        engine.unload(&model).await.unwrap();
        assert!(engine.health().await.unwrap().loaded.is_empty());
    }
}
