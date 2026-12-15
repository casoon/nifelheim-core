//! Job service for TTS jobs (JOB-01..05, SEC-03, NFR-05).
//!
//! A job consists of segments. Each segment is generated into a staging directory, read back,
//! written atomically into the project and only then registered in the store as a confirmed
//! asset (JOB-03). The boundary between segments is the safe point for pause and cancel;
//! the running segment is interrupted cooperatively through the engine and discarded.

use std::{
    collections::HashMap,
    fmt,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use nifelheim_audio::{describe_wav, read_wav, write_wav};
use nifelheim_domain::{
    AssetId, Capability, ErrorClass, JobId, JobState, ModelRef, ProjectId, SafePath, VoiceId,
};
use nifelheim_engine::{CancellationToken, Engine, EngineError, GenerateRequest, ensure_within};
use nifelheim_models::{
    CompatReason, Compatibility, FixedVoiceProvenance, LicenseMode, Manifest, check_compatibility,
};
use nifelheim_store::{Job, NewAsset, NewJob, Sha256Hex, StoreError};
use serde::{Deserialize, Serialize};
use tokio::sync::{mpsc, watch};

use crate::{Core, CoreError, Event, FixedVoiceError, Inner, STAGING_DIR, fsutil::resolve};

const JOB_KIND_TTS: &str = "tts";
const MAX_SEGMENTS: usize = 10_000;
const MAX_SEGMENT_CHARS: usize = 20_000;

/// Request for a TTS job. `segments` is user text; `Debug` only shows counts.
#[derive(Clone)]
pub struct NewTtsJob {
    pub project_id: ProjectId,
    /// Catalog id of the model (see `Core::list_models`).
    pub model_id: String,
    pub segments: Vec<String>,
    pub voice: Option<VoiceId>,
    /// Built-in speaker of the model (manifest `fixed_voices` id, ADR 0020). Excludes `voice`.
    /// Without either, a model with fixed voices uses its manifest default.
    pub fixed_voice: Option<String>,
    /// Output directory relative to the project; validated as [`SafePath`] (SEC-03).
    /// Defaults to `assets/<job id>`.
    pub output_dir: Option<String>,
}

impl fmt::Debug for NewTtsJob {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NewTtsJob")
            .field("project_id", &self.project_id)
            .field("model_id", &self.model_id)
            .field("segments", &self.segments.len())
            .field("voice", &self.voice)
            .field("fixed_voice", &self.fixed_voice)
            .field("custom_output_dir", &self.output_dir.is_some())
            .finish()
    }
}

/// Persisted parameters of a TTS job (`Job::params`). Contains user text: never log it.
#[derive(Clone, Serialize, Deserialize)]
pub struct TtsParams {
    pub model_id: String,
    pub segments: Vec<String>,
    pub voice: Option<VoiceId>,
    /// Frozen at submission (the manifest default if none was named); absent in jobs created
    /// before ADR 0020 and for models without fixed voices.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fixed_voice: Option<String>,
    pub output_dir: Option<SafePath>,
}

impl fmt::Debug for TtsParams {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TtsParams")
            .field("model_id", &self.model_id)
            .field("segments", &self.segments.len())
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Intent {
    None,
    Pause,
    Cancel,
}

/// Bookkeeping of the job task that currently owns the engine.
pub(crate) struct ActiveJob {
    token: CancellationToken,
    intent: Arc<Mutex<Intent>>,
    done: watch::Sender<bool>,
}

fn raise_intent(intent: &Mutex<Intent>, to: Intent) {
    let mut cur = intent.lock().expect("lock");
    if matches!(
        (*cur, to),
        (Intent::None, _) | (Intent::Pause, Intent::Cancel)
    ) {
        *cur = to;
    }
}

/// How a run of a job ended.
#[derive(Debug)]
enum Outcome {
    Completed,
    Paused(&'static str),
    Cancelled,
    Failed(ErrorClass, String),
}

impl<T: Into<CoreError>> From<T> for Outcome {
    fn from(e: T) -> Self {
        let e: CoreError = e.into();
        Outcome::Failed(e.class(), e.code())
    }
}

fn engine_outcome(e: &EngineError) -> Outcome {
    Outcome::Failed(e.class(), e.code().to_owned())
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Launch {
    Start,
    Resume,
}

/// Resolves the built-in speaker of a job (ADR 0020), shared by creation and every run.
///
/// Checks in this order: `voice` and `fixed_voice` exclude each other; a speaker needs a
/// model with fixed voices and must be one of them; a model with fixed voices and no choice
/// falls back to its manifest default, or the choice is required; unknown provenance blocks
/// in commercial mode. Returns `None` for a profile voice or a model without fixed voices.
fn resolve_fixed_voice(
    manifest: &Manifest,
    requested: Option<&str>,
    has_profile: bool,
    mode: LicenseMode,
) -> Result<Option<String>, CoreError> {
    if requested.is_some() && has_profile {
        return Err(CoreError::FixedVoice(FixedVoiceError::Conflict));
    }
    let has_fixed = manifest.capabilities.contains(&Capability::FixedVoice);
    let chosen = match requested {
        Some(id) => {
            if !has_fixed {
                return Err(CoreError::UnsupportedCapability {
                    model_id: manifest.id.clone(),
                    capability: Capability::FixedVoice,
                });
            }
            manifest
                .fixed_voice(id)
                .ok_or(CoreError::FixedVoice(FixedVoiceError::Unknown))?
        }
        None if has_fixed && !has_profile => manifest
            .default_fixed_voice()
            .ok_or(CoreError::FixedVoice(FixedVoiceError::Required))?,
        None => return Ok(None),
    };
    if chosen.provenance == FixedVoiceProvenance::Unknown {
        if mode == LicenseMode::Commercial {
            return Err(CoreError::FixedVoice(FixedVoiceError::BlockedProvenance));
        }
        tracing::info!(
            model_id = %manifest.id,
            fixed_voice = %chosen.id,
            "fixed voice provenance is unknown; allowed outside commercial mode"
        );
    }
    Ok(Some(chosen.id.clone()))
}

fn parse_params(job: &Job) -> Result<TtsParams, CoreError> {
    serde_json::from_value(job.params.clone()).map_err(|_| CoreError::InvalidInput("job params"))
}

impl<E: Engine + 'static> Inner<E> {
    fn emit_state(&self, job_id: JobId, state: JobState, detail: Option<&str>) {
        tracing::info!(%job_id, ?state, detail, "job state changed");
        self.bus.emit(Event::JobStateChanged {
            job_id,
            state,
            detail: detail.map(str::to_owned),
        });
    }

    /// Applies a transition with the current version, retrying on a concurrent change.
    async fn transition(
        &self,
        id: JobId,
        to: JobState,
        detail: Option<&str>,
    ) -> Result<Job, CoreError> {
        for _ in 0..3 {
            let job = self.store.get_job(id).await?;
            match self.store.transition_job(id, job.version, to).await {
                Err(StoreError::VersionConflict) => {}
                other => {
                    let job = other?;
                    self.emit_state(id, job.state, detail);
                    return Ok(job);
                }
            }
        }
        Err(StoreError::VersionConflict.into())
    }

    async fn fail(&self, id: JobId, class: ErrorClass, code: &str) -> Result<Job, CoreError> {
        for _ in 0..3 {
            let job = self.store.get_job(id).await?;
            match self.store.fail_job(id, job.version, class).await {
                Err(StoreError::VersionConflict) => {}
                other => {
                    let job = other?;
                    self.emit_state(id, job.state, Some(code));
                    return Ok(job);
                }
            }
        }
        Err(StoreError::VersionConflict.into())
    }

    /// Persists how a run ended. `Cancelling` always resolves to `Cancelled` (or `Completed`).
    async fn finish(&self, id: JobId, outcome: Outcome) -> Result<(), CoreError> {
        let state = self.store.get_job(id).await?.state;
        let cancelling = state == JobState::Cancelling;
        match outcome {
            Outcome::Completed => {
                self.transition(id, JobState::Completed, None).await?;
            }
            Outcome::Paused(_) | Outcome::Cancelled if cancelling => {
                self.transition(id, JobState::Cancelled, None).await?;
            }
            Outcome::Paused(reason) => {
                self.transition(id, JobState::Paused, Some(reason)).await?;
            }
            Outcome::Cancelled => {
                if state == JobState::Running {
                    self.transition(id, JobState::Cancelling, None).await?;
                }
                self.transition(id, JobState::Cancelled, None).await?;
            }
            Outcome::Failed(class, code) => {
                self.fail(id, class, &code).await?;
            }
        }
        Ok(())
    }

    fn project_root_of(&self, rel: &SafePath) -> std::path::PathBuf {
        resolve(&self.projects_root(), rel)
    }

    async fn run(self: Arc<Self>, id: JobId, token: CancellationToken, intent: Arc<Mutex<Intent>>) {
        let outcome = match self.execute(id, &token, &intent).await {
            Ok(()) => Outcome::Completed,
            Err(o) => o,
        };
        let _ =
            tokio::fs::remove_dir_all(self.data_dir().join(STAGING_DIR).join(id.to_string())).await;
        if let Err(e) = self.finish(id, outcome).await {
            tracing::error!(job_id = %id, error = %e, "could not persist job outcome");
        }
        let done = self.active.lock().expect("lock").remove(&id);
        if let Some(a) = done {
            let _ = a.done.send(true);
        }
    }

    async fn execute(
        &self,
        id: JobId,
        token: &CancellationToken,
        intent: &Mutex<Intent>,
    ) -> Result<(), Outcome> {
        let job = self.store.get_job(id).await?;
        let params = parse_params(&job)?;
        let manifest = self.registry.get(&params.model_id)?.clone();
        let model = manifest.model_ref()?;
        let project = self
            .store
            .get_project(
                job.project_id
                    .ok_or(CoreError::InvalidInput("job project"))?,
            )
            .await?;

        // JOB-04: not enough memory right now is a reason to wait, not to fail.
        match check_compatibility(
            &manifest,
            &*self.config.memory_probe,
            self.config.license_mode,
        ) {
            Compatibility::Blocked(CompatReason::InsufficientAvailableMemory { .. }) => {
                return Err(Outcome::Paused("memory_pressure"));
            }
            Compatibility::Blocked(reason) => {
                return Err(CoreError::ModelBlocked(reason).into());
            }
            _ => {}
        }
        match self.engine.load(&model).await {
            Ok(()) => {}
            Err(e) if e.class() == ErrorClass::ResourceExhausted => {
                return Err(Outcome::Paused("engine_resource_exhausted"));
            }
            Err(e) => return Err(engine_outcome(&e)),
        }
        // Jobs from before ADR 0020 carry no speaker: a CustomVoice model gets its default.
        let fixed_voice = resolve_fixed_voice(
            &manifest,
            params.fixed_voice.as_deref(),
            params.voice.is_some(),
            self.config.license_mode,
        )?;
        if fixed_voice.is_some() && params.fixed_voice.is_none() {
            tracing::info!(job_id = %id, "manifest default fixed voice assigned to an older job");
        }
        let result = self
            .segments(
                id,
                &job,
                &params,
                fixed_voice,
                &model,
                &project,
                token,
                intent,
            )
            .await;
        let _ = self.engine.unload(&model).await;
        result
    }

    #[allow(clippy::too_many_arguments)]
    async fn segments(
        &self,
        id: JobId,
        job: &Job,
        params: &TtsParams,
        fixed_voice: Option<String>,
        model: &ModelRef,
        project: &nifelheim_store::ProjectRecord,
        token: &CancellationToken,
        intent: &Mutex<Intent>,
    ) -> Result<(), Outcome> {
        let root = self.project_root_of(&project.rel_path);
        let total = u32::try_from(params.segments.len()).unwrap_or(u32::MAX);
        let out_dir = match &params.output_dir {
            Some(d) => d.as_str().to_owned(),
            None => format!("assets/{id}"),
        };
        let staging = SafePath::new(format!("{STAGING_DIR}/{id}")).map_err(CoreError::from)?;
        let confirmed: HashMap<String, _> = self
            .store
            .list_assets_for_job(id)
            .await?
            .into_iter()
            .map(|a| (a.rel_path.as_str().to_owned(), a))
            .collect();

        // Terms, consent or a reference may have changed since the job was created.
        crate::terms::ensure_accepted(self.data_dir())?;
        let voice = match params.voice {
            Some(v) => Some(self.production_voice(v).await?),
            None => None,
        };

        let mut done = 0u32;
        let mut durations: Vec<Duration> = Vec::new();
        let eta = |durations: &[Duration], remaining: f64| -> Option<u64> {
            let n = u32::try_from(durations.len()).ok().filter(|n| *n > 0)?;
            let avg = durations.iter().sum::<Duration>().as_secs_f64() / f64::from(n);
            Some((avg * remaining.max(0.0) * 1000.0) as u64)
        };

        for (index, text) in params.segments.iter().enumerate() {
            let rel = SafePath::new(format!("{out_dir}/seg-{:04}.wav", index + 1))
                .map_err(CoreError::from)?;
            if let Some(asset) = confirmed.get(rel.as_str()) {
                let (root, asset_id, path) = (root.clone(), asset.id, rel.clone());
                let described =
                    tokio::task::spawn_blocking(move || describe_wav(&root, asset_id, &path))
                        .await
                        .map_err(|_| CoreError::InvalidInput("task"))?;
                match described {
                    Ok(d) if d.sha256 == asset.sha256.as_str() => {
                        done += 1;
                        continue;
                    }
                    _ => {
                        return Err(Outcome::Failed(
                            ErrorClass::InvalidInput,
                            "asset_verification_failed".into(),
                        ));
                    }
                }
            }

            // Safe point between segments.
            match *intent.lock().expect("lock") {
                Intent::Pause => return Err(Outcome::Paused("user")),
                Intent::Cancel => return Err(Outcome::Cancelled),
                Intent::None => {}
            }
            if self.config.memory_probe.available_mb() < self.config.pause_below_available_mb {
                return Err(Outcome::Paused("memory_pressure"));
            }

            let remaining = f64::from(total - done);
            self.bus.emit(Event::JobProgress {
                job_id: id,
                segments_done: done,
                segments_total: total,
                step_completed: 0,
                step_total: 0,
                eta_ms: eta(&durations, remaining),
            });

            let started = Instant::now();
            let mut attempt = 0u32;
            loop {
                let _ = tokio::fs::remove_dir_all(resolve(self.data_dir(), &staging)).await;
                let request = GenerateRequest {
                    job_id: id,
                    model: model.clone(),
                    capability: Capability::Tts,
                    text: text.clone(),
                    voice: params.voice,
                    reference_audio_path: voice
                        .as_ref()
                        .and_then(|v| v.reference_audio_path.clone()),
                    reference_text: voice.as_ref().and_then(|v| v.reference_text.clone()),
                    voice_design_prompt: voice.as_ref().and_then(|v| v.voice_design_prompt.clone()),
                    speaker: fixed_voice.clone(),
                    style: None,
                    style_intensity: None,
                    output_dir: staging.clone(),
                };
                let (ptx, mut prx) = mpsc::unbounded_channel::<nifelheim_engine::Progress>();
                let forward = async {
                    while let Some(p) = prx.recv().await {
                        let fraction = if p.total > 0 {
                            f64::from(p.completed) / f64::from(p.total)
                        } else {
                            0.0
                        };
                        self.bus.emit(Event::JobProgress {
                            job_id: id,
                            segments_done: done,
                            segments_total: total,
                            step_completed: p.completed,
                            step_total: p.total,
                            eta_ms: eta(&durations, remaining - fraction),
                        });
                    }
                };
                let (res, ()) = tokio::join!(
                    self.engine.generate(request, token.clone(), Some(ptx)),
                    forward
                );
                match res {
                    Ok(out) => {
                        ensure_within(&staging, &out.audio_path).map_err(|e| engine_outcome(&e))?;
                        let (data_dir, root2, rel2) =
                            (self.data_dir().to_path_buf(), root.clone(), rel.clone());
                        let meta = out.meta;
                        let src = out.audio_path;
                        let written = tokio::task::spawn_blocking(move || {
                            let buffer = read_wav(&data_dir, &src).map_err(|_| "output_invalid")?;
                            if buffer.sample_rate != meta.sample_rate
                                || buffer.channels != meta.channels
                            {
                                return Err("output_mismatch");
                            }
                            write_wav(&root2, AssetId::new(), &rel2, &buffer)
                                .map_err(|_| "output_write_failed")
                        })
                        .await
                        .map_err(|_| CoreError::InvalidInput("task"))?;
                        let asset = written.map_err(|code| {
                            Outcome::Failed(ErrorClass::WorkerFailure, code.to_owned())
                        })?;
                        let size = tokio::fs::metadata(resolve(&root, &rel)).await?.len();
                        self.store
                            .register_asset(NewAsset {
                                project_id: project.id,
                                job_id: Some(job.id),
                                rel_path: rel.clone(),
                                sha256: Sha256Hex::new(asset.sha256).map_err(CoreError::from)?,
                                size_bytes: size,
                            })
                            .await?;
                        break;
                    }
                    Err(e) => match e.class() {
                        ErrorClass::Cancelled => {
                            return Err(match *intent.lock().expect("lock") {
                                Intent::Pause => Outcome::Paused("user"),
                                Intent::Cancel => Outcome::Cancelled,
                                Intent::None => engine_outcome(&EngineError::new(
                                    ErrorClass::WorkerFailure,
                                    "unexpected_cancel",
                                )),
                            });
                        }
                        ErrorClass::ResourceExhausted => {
                            return Err(Outcome::Paused("engine_resource_exhausted"));
                        }
                        _ if e.retryable() && attempt < self.config.max_retries => {
                            attempt += 1;
                            self.bus.emit(Event::JobRetry {
                                job_id: id,
                                attempt,
                                max_retries: self.config.max_retries,
                            });
                            tracing::warn!(job_id = %id, attempt, code = e.code(), "segment retry");
                            tokio::select! {
                                () = tokio::time::sleep(self.config.retry_backoff) => {}
                                () = token.cancelled() => {}
                            }
                        }
                        _ => return Err(engine_outcome(&e)),
                    },
                }
            }
            done += 1;
            durations.push(started.elapsed());
        }
        self.bus.emit(Event::JobProgress {
            job_id: id,
            segments_done: done,
            segments_total: total,
            step_completed: 0,
            step_total: 0,
            eta_ms: Some(0),
        });
        Ok(())
    }
}

impl<E: Engine + 'static> Core<E> {
    /// Creates a queued TTS job. Validates the model, its capability and license, the
    /// project and all path/text parameters; nothing runs yet.
    pub async fn create_tts_job(&self, new: NewTtsJob) -> Result<Job, CoreError> {
        let inner = &self.inner;
        crate::terms::ensure_accepted(inner.data_dir())?;
        if new.segments.is_empty() || new.segments.len() > MAX_SEGMENTS {
            return Err(CoreError::InvalidInput("segment count"));
        }
        if new.segments.iter().any(|s| {
            s.trim().is_empty() || s.chars().count() > MAX_SEGMENT_CHARS || s.contains('\0')
        }) {
            return Err(CoreError::InvalidInput("segment text"));
        }
        let output_dir = new.output_dir.as_deref().map(SafePath::new).transpose()?;
        let manifest = inner.registry.get(&new.model_id)?;
        if !manifest.capabilities.contains(&Capability::Tts) {
            return Err(
                nifelheim_domain::DomainError::UnsupportedCapability(Capability::Tts).into(),
            );
        }
        if let Compatibility::Blocked(
            reason @ (CompatReason::LicenseUnknown
            | CompatReason::LicenseNonCommercial
            | CompatReason::ExceedsTotalMemory { .. }),
        ) = check_compatibility(
            manifest,
            &*inner.config.memory_probe,
            inner.config.license_mode,
        ) {
            return Err(CoreError::ModelBlocked(reason));
        }
        // Fixed voice (ADR 0020): after the model checks, before any rights or worker work.
        let fixed_voice = resolve_fixed_voice(
            manifest,
            new.fixed_voice.as_deref(),
            new.voice.is_some(),
            inner.config.license_mode,
        )?;
        inner.store.get_project(new.project_id).await?;
        // Rights check before any worker call (VOI-03, SEC-05); repeated on every run.
        if let Some(voice) = new.voice {
            let production = inner.production_voice(voice).await?;
            // Capability check after the rights gate, before any worker start.
            let required = if production.reference_audio_path.is_some() {
                Some(Capability::VoiceCloning)
            } else if production.voice_design_prompt.is_some() {
                Some(Capability::VoiceDesign)
            } else {
                None
            };
            if let Some(capability) = required
                && !manifest.capabilities.contains(&capability)
            {
                return Err(CoreError::UnsupportedCapability {
                    model_id: manifest.id.clone(),
                    capability,
                });
            }
        }
        // Freeze the effective speech at submission, including for retries and resume.
        let rules = self.pronunciation_rules(Some(new.project_id)).await?;
        let segments = if rules.is_empty() {
            new.segments
        } else {
            new.segments
                .into_iter()
                .map(|text| {
                    let speech = crate::pronunciation::apply(&text, &rules).text;
                    if speech.trim().is_empty() || speech.chars().count() > MAX_SEGMENT_CHARS {
                        return Err(CoreError::InvalidInput("pronunciation result"));
                    }
                    Ok(speech)
                })
                .collect::<Result<Vec<_>, _>>()?
        };
        let params = TtsParams {
            model_id: new.model_id,
            segments,
            voice: new.voice,
            fixed_voice,
            output_dir,
        };
        let job = inner
            .store
            .create_job(NewJob {
                project_id: Some(new.project_id),
                kind: JOB_KIND_TTS.to_owned(),
                params: serde_json::to_value(&params)
                    .map_err(|_| CoreError::InvalidInput("job params"))?,
            })
            .await?;
        tracing::info!(job_id = %job.id, "job created");
        inner.bus.emit(Event::JobCreated { job_id: job.id });
        Ok(job)
    }

    /// `Queued -> Running`: verifies the model files once, then runs the job in the background.
    pub async fn start_job(&self, id: JobId) -> Result<Job, CoreError> {
        self.launch(id, Launch::Start).await
    }

    /// `Paused | Failed{retryable} -> Running`. Confirmed segments are skipped. Resuming a
    /// failed job is limited to `max_retries` times (JOB-05).
    pub async fn resume_job(&self, id: JobId) -> Result<Job, CoreError> {
        self.launch(id, Launch::Resume).await
    }

    async fn launch(&self, id: JobId, mode: Launch) -> Result<Job, CoreError> {
        let inner = &self.inner;
        let job = inner.store.get_job(id).await?;
        let allowed = match (mode, job.state) {
            (Launch::Start, JobState::Queued) | (Launch::Resume, JobState::Paused) => true,
            (Launch::Resume, JobState::Failed { retryable: true }) => {
                if job.retry_count >= inner.config.max_retries {
                    return Err(CoreError::RetryLimit);
                }
                true
            }
            _ => false,
        };
        if !allowed {
            return Err(CoreError::IllegalState(job.state));
        }
        let params = parse_params(&job)?;
        let manifest = inner.registry.get(&params.model_id)?.clone();
        inner.cache.check_for_start(&manifest).await?;

        let token = CancellationToken::new();
        let intent = Arc::new(Mutex::new(Intent::None));
        let (done, _) = watch::channel(false);
        {
            let mut active = inner.active.lock().expect("lock");
            if !active.is_empty() {
                return Err(CoreError::Busy);
            }
            active.insert(
                id,
                ActiveJob {
                    token: token.clone(),
                    intent: Arc::clone(&intent),
                    done,
                },
            );
        }
        let running = match inner.transition(id, JobState::Running, None).await {
            Ok(j) => j,
            Err(e) => {
                inner.active.lock().expect("lock").remove(&id);
                return Err(e);
            }
        };
        tokio::spawn(Arc::clone(inner).run(id, token, intent));
        Ok(running)
    }

    /// Requests a pause at the next safe point and waits until the job stopped.
    /// Returns the persisted job (`Paused`, or `Completed`/`Failed` if it ended first).
    pub async fn pause_job(&self, id: JobId) -> Result<Job, CoreError> {
        let (token, intent) = self.active_handles(id)?;
        raise_intent(&intent, Intent::Pause);
        token.cancel();
        self.wait_job(id).await
    }

    /// Cooperative cancel: persists `Cancelling`, interrupts the running segment and waits for
    /// `Cancelled`. A queued or paused job is cancelled immediately. Confirmed assets stay.
    pub async fn cancel_job(&self, id: JobId) -> Result<Job, CoreError> {
        let inner = &self.inner;
        let handles = self.active_handles(id);
        let job = inner.store.get_job(id).await?;
        match handles {
            Ok((token, intent)) => {
                if job.state == JobState::Running {
                    inner.transition(id, JobState::Cancelling, None).await?;
                }
                raise_intent(&intent, Intent::Cancel);
                token.cancel();
                self.wait_job(id).await
            }
            Err(_) => {
                for _ in 0..3 {
                    let job = inner.store.get_job(id).await?;
                    match inner.store.request_cancel_job(id, job.version).await {
                        Err(StoreError::VersionConflict) => {}
                        other => {
                            let job = other?;
                            inner.emit_state(id, job.state, None);
                            return Ok(job);
                        }
                    }
                }
                Err(StoreError::VersionConflict.into())
            }
        }
    }

    fn active_handles(
        &self,
        id: JobId,
    ) -> Result<(CancellationToken, Arc<Mutex<Intent>>), CoreError> {
        self.inner
            .active
            .lock()
            .expect("lock")
            .get(&id)
            .map(|a| (a.token.clone(), Arc::clone(&a.intent)))
            .ok_or(CoreError::NotFound("running job"))
    }

    /// Waits until the job is no longer running in this core and returns its persisted state.
    pub async fn wait_job(&self, id: JobId) -> Result<Job, CoreError> {
        let rx = self
            .inner
            .active
            .lock()
            .expect("lock")
            .get(&id)
            .map(|a| a.done.subscribe());
        if let Some(mut rx) = rx {
            while !*rx.borrow() {
                if rx.changed().await.is_err() {
                    break;
                }
            }
        }
        Ok(self.inner.store.get_job(id).await?)
    }

    pub async fn job(&self, id: JobId) -> Result<Job, CoreError> {
        Ok(self.inner.store.get_job(id).await?)
    }

    pub async fn jobs(&self, project: Option<ProjectId>) -> Result<Vec<Job>, CoreError> {
        Ok(self.inner.store.list_jobs(project).await?)
    }

    /// Confirmed assets of a job, in creation order.
    pub async fn job_assets(&self, id: JobId) -> Result<Vec<nifelheim_store::Asset>, CoreError> {
        Ok(self.inner.store.list_assets_for_job(id).await?)
    }
}
