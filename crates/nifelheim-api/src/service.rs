//! The transport-neutral service behind REST and MCP (ADR 0014, 0015).
//!
//! Every operation is a thin step over [`nifelheim_core::Core`]: validate the request and its
//! paths, call the core, translate the result into a DTO and an error into the unified
//! [`ApiError`]. The rights check of voices, the model integrity check, the job states and the
//! pause, resume and cancel semantics are the core's; nothing here decides them again.

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::Arc,
};

use nifelheim_audio::{AudioBuffer, Samples, decode_wav, encode_wav};
use nifelheim_audiobook::{MAX_CASTING_BYTES, parse_casting};
use nifelheim_core::{
    Actor, Core, CoreError, Event, FixedVoiceError, NewTtsJob,
    audiobook::{MontageOptions, RenderRequest, RetryPolicy, RunOptions},
    locks::LockScope,
    manuscript::{ImportFormat, MAX_ORIGINAL_BYTES, import},
    voices::{DesignPreset, VoiceKind},
};
use nifelheim_domain::{
    Capability, ErrorClass, JobId, JobState, ModelRef, ProjectId, SafePath, VoiceId,
};
use nifelheim_engine::{CancellationToken, Engine, GenerateRequest, ensure_within};
use nifelheim_models::Compatibility as ModelCompat;
use nifelheim_onml::{Document, MAX_INPUT_BYTES, analyze_bytes, diagnostics_json};
use nifelheim_quality::{Severity, SignalLimits, check_signal};
use nifelheim_store::Job;
use nifelheim_transcribe::{
    FakeTranscriber, TranscribeError, TranscribeRequest, Transcriber, Transcript, WhisperCpp,
    is_language_code,
};
use nifelheim_video::{
    SynthRequest, Synthesizer, VideoError, VideoProject, automatic, build_segments, parse_script,
};
use serde_json::Value;
use tokio::sync::{Mutex, broadcast};

use crate::{
    dto::{
        ApiError, AssetDto, CheckQualityRequest, CheckQualityResponse, CloneVoiceRequest,
        Compatibility, DesignVoiceRequest, FixedVoiceDto, JobAssetsResponse, JobDto, JobEvent,
        JobRequest, LocksRequest, LocksResponse, ManuscriptSummary, ModelDto, PlanBookRequest,
        PlanBookResponse, ProductionStatusRequest, ProductionStatusResponse, ProjectDto,
        RelockRequest, RelockResponse, RenderBookRequest, RenderBookResponse, SCHEMA_VERSION,
        SpeechRequest, SpeechResult, TranscribeAudioRequest, TranscribeAudioResponse,
        TranscribedSegment, UnlockRequest, UnlockResponse, ValidateOnmlRequest,
        ValidateOnmlResponse, VideoDubRequest, VideoDubResponse, VoiceDto, plan_json,
    },
    paths::PathPolicy,
};

/// Largest accepted text of a speech request.
const MAX_TEXT_BYTES: usize = 2 << 20;
/// Largest audio file the interface reads (quality check, transcription).
const MAX_AUDIO_BYTES: u64 = 1 << 30;
/// Largest WAV the quality check decodes into memory.
const MAX_CHECK_WAV_BYTES: u64 = 256 << 20;
/// Largest script of a video request.
const MAX_SCRIPT_BYTES: usize = 8 << 20;
/// Staging directory of the engines below the data directory (as the core's job runner).
const STAGING: &str = "staging";

/// The recognizer behind the interface.
#[derive(Debug, Clone)]
pub enum AsrConfig {
    /// whisper.cpp binary and a local model file. Offline; nothing is downloaded.
    Whisper { binary: PathBuf, model: PathBuf },
    /// File name to transcript, answers instead of a model (testing).
    Fake(BTreeMap<String, String>),
}

#[derive(Debug, Clone, Default)]
pub struct ServiceOptions {
    /// Directories paths of requests may point into, besides the data directory.
    pub allowed_roots: Vec<PathBuf>,
    pub asr: Option<AsrConfig>,
    /// Name of the project jobs belong to when a request names none.
    pub project_name: Option<String>,
}

enum Asr {
    Whisper(WhisperCpp),
    Fake(FakeTranscriber),
}

impl Transcriber for Asr {
    async fn transcribe(&self, request: TranscribeRequest) -> Result<Transcript, TranscribeError> {
        match self {
            Self::Whisper(w) => w.transcribe(request).await,
            Self::Fake(f) => f.transcribe(request).await,
        }
    }
}

/// The service over one core. Cloning shares everything.
pub struct Service<E: Engine + 'static> {
    core: Core<E>,
    paths: Arc<PathPolicy>,
    asr: Option<Arc<AsrConfig>>,
    project_name: Arc<str>,
    project_lock: Arc<Mutex<()>>,
    /// Audiobook rendering and video dubbing run in the request and use the engine directly:
    /// one at a time.
    heavy: Arc<Mutex<()>>,
    /// Who the calls are made for (ADR 0021). An agent unless said otherwise: a missing
    /// identity never opens a lock.
    actor: Actor,
}

impl<E: Engine + 'static> Clone for Service<E> {
    fn clone(&self) -> Self {
        Self {
            core: self.core.clone(),
            paths: Arc::clone(&self.paths),
            asr: self.asr.clone(),
            project_name: Arc::clone(&self.project_name),
            project_lock: Arc::clone(&self.project_lock),
            heavy: Arc::clone(&self.heavy),
            actor: self.actor.clone(),
        }
    }
}

fn check_language(language: Option<&str>) -> Result<(), ApiError> {
    if language.is_some_and(|l| !is_language_code(l)) {
        return Err(ApiError::invalid_argument("language"));
    }
    Ok(())
}

/// Largest audio upload of `POST /v1/audio/transcriptions` (multipart).
pub const MAX_UPLOAD_BYTES: u64 = 100 << 20;
/// Longest WAV upload (read from its header). Compressed formats are bounded by the size only.
pub const MAX_UPLOAD_AUDIO_MS: u64 = 2 * 60 * 60 * 1000;
/// Leftovers of a crashed process older than this are swept when a new upload begins.
const UPLOAD_STALE: std::time::Duration = std::time::Duration::from_secs(60 * 60);

/// Audio format by content, never by the name the client gave: that name is not used at all.
fn sniff_audio(head: &[u8]) -> Option<&'static str> {
    if head.len() >= 12 && &head[0..4] == b"RIFF" && &head[8..12] == b"WAVE" {
        Some("wav")
    } else if head.starts_with(b"fLaC") {
        Some("flac")
    } else if head.starts_with(b"OggS") {
        Some("ogg")
    } else if head.starts_with(b"ID3")
        || (head.len() >= 2 && head[0] == 0xFF && head[1] & 0xE0 == 0xE0)
    {
        Some("mp3")
    } else {
        None
    }
}

/// One audio upload on its way to the recognizer: a file in a private (0700) temporary
/// directory that is removed on drop, also on every error path. The client's file name never
/// reaches the file system.
pub struct AudioUpload {
    dir: tempfile::TempDir,
    file: Option<tokio::fs::File>,
    written: u64,
}

impl AudioUpload {
    fn create(base: &std::path::Path) -> Result<Self, ApiError> {
        let internal = |_| ApiError::failure("internal", "the upload cannot be stored");
        std::fs::create_dir_all(base).map_err(internal)?;
        sweep_stale(base);
        let dir = tempfile::Builder::new()
            .prefix("upload-")
            .tempdir_in(base)
            .map_err(internal)?;
        let file = std::fs::File::create(dir.path().join("upload.part")).map_err(internal)?;
        Ok(Self {
            dir,
            file: Some(tokio::fs::File::from_std(file)),
            written: 0,
        })
    }

    /// Appends a chunk; more than [`MAX_UPLOAD_BYTES`] in total is refused.
    pub async fn push(&mut self, chunk: &[u8]) -> Result<(), ApiError> {
        use tokio::io::AsyncWriteExt;
        self.written += chunk.len() as u64;
        if self.written > MAX_UPLOAD_BYTES {
            return Err(ApiError::too_large());
        }
        let file = self.file.as_mut().ok_or_else(ApiError::bad_request)?;
        file.write_all(chunk)
            .await
            .map_err(|_| ApiError::failure("internal", "the upload cannot be stored"))
    }

    /// Checks the content, names the file by its real format and returns its path. The guard
    /// keeps the directory alive until the recognizer is done.
    async fn finish(mut self) -> Result<(PathBuf, tempfile::TempDir), ApiError> {
        use tokio::io::AsyncWriteExt;
        let mut file = self.file.take().ok_or_else(ApiError::bad_request)?;
        file.flush()
            .await
            .map_err(|_| ApiError::failure("internal", "the upload cannot be stored"))?;
        drop(file);
        let part = self.dir.path().join("upload.part");
        let path = tokio::task::spawn_blocking(move || {
            use std::io::Read;
            let mut head = [0u8; 12];
            let n = std::fs::File::open(&part)
                .and_then(|mut f| f.read(&mut head))
                .map_err(|_| ApiError::failure("internal", "the upload cannot be read"))?;
            let ext = sniff_audio(&head[..n]).ok_or_else(|| {
                ApiError::invalid("audio_unsupported", "the audio format is not supported")
            })?;
            let path = part.with_file_name(format!("audio.{ext}"));
            std::fs::rename(&part, &path)
                .map_err(|_| ApiError::failure("internal", "the upload cannot be stored"))?;
            if ext == "wav" {
                let ms = nifelheim_transcribe::wav_duration_ms(&path).map_err(|_| {
                    ApiError::invalid("audio_invalid", "the audio file is not readable")
                })?;
                if ms > MAX_UPLOAD_AUDIO_MS {
                    return Err(ApiError::invalid(
                        "audio_too_long",
                        "the audio exceeds the duration limit",
                    ));
                }
            }
            Ok::<_, ApiError>(path)
        })
        .await
        .map_err(|_| ApiError::failure("internal", "task failed"))??;
        Ok((path, self.dir))
    }
}

/// Removes upload directories a crashed process left behind (best effort).
fn sweep_stale(base: &std::path::Path) {
    let Ok(entries) = std::fs::read_dir(base) else {
        return;
    };
    for entry in entries.flatten() {
        let old = entry
            .metadata()
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.elapsed().ok())
            .is_some_and(|age| age > UPLOAD_STALE);
        if old && entry.file_name().to_string_lossy().starts_with("upload-") {
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
}

/// A finished speech job joined into one WAV.
pub struct Assembled {
    pub wav: Vec<u8>,
    pub audio_ms: u64,
    pub sample_rate: u32,
    pub channels: u16,
}

/// A speech request that finished.
pub struct SpeechOutcome {
    pub job: JobDto,
    pub audio: Assembled,
    pub assets: Vec<AssetDto>,
}

/// Segments of a text: blank lines separate them, line breaks inside a paragraph become spaces.
pub fn text_segments(text: &str) -> Result<Vec<String>, ApiError> {
    if text.len() > MAX_TEXT_BYTES {
        return Err(ApiError::too_large());
    }
    if text.contains('\0') {
        return Err(ApiError::invalid_argument("text"));
    }
    let mut out = Vec::new();
    let mut current: Vec<&str> = Vec::new();
    for line in text.lines().chain(std::iter::once("")) {
        if line.trim().is_empty() {
            if !current.is_empty() {
                out.push(current.join(" "));
                current.clear();
            }
        } else {
            current.push(line.trim());
        }
    }
    if out.is_empty() {
        return Err(ApiError::invalid_argument("text"));
    }
    Ok(out)
}

/// Hands the job event of `event` to `on_event` if it belongs to `job`.
fn forward(event: &Event, job: JobId, on_event: &mut impl FnMut(JobEvent)) {
    if let Some((id, dto, _)) = JobEvent::from_core(event)
        && id == job
    {
        on_event(dto);
    }
}

fn parse_job_id(s: &str) -> Result<JobId, ApiError> {
    s.parse().map_err(|_| ApiError::invalid_argument("job id"))
}

fn parse_project_id(s: &str) -> Result<ProjectId, ApiError> {
    s.parse()
        .map_err(|_| ApiError::invalid_argument("project id"))
}

fn exactly_one<'a>(inline: Option<&'a str>, path: Option<&'a str>) -> Result<(), ApiError> {
    match (inline, path) {
        (Some(_), None) | (None, Some(_)) => Ok(()),
        _ => Err(ApiError::invalid(
            "invalid_request",
            "pass exactly one of the document and its path",
        )),
    }
}

impl<E: Engine + 'static> Service<E> {
    /// `options.allowed_roots` are added to the data directory of the core.
    pub fn new(core: Core<E>, options: ServiceOptions) -> Result<Self, ApiError> {
        let roots = std::iter::once(core.data_dir().to_path_buf()).chain(options.allowed_roots);
        Ok(Self {
            paths: Arc::new(PathPolicy::new(roots)?),
            core,
            asr: options.asr.map(Arc::new),
            project_name: options
                .project_name
                .unwrap_or_else(|| "nifelheim-api".to_owned())
                .into(),
            project_lock: Arc::default(),
            heavy: Arc::default(),
            actor: Actor::agent("rest"),
        })
    }

    /// The same service for calls made by `actor`. REST and MCP clients are agents; only the
    /// CLI and the Studio act as a person, and they do not go through the service.
    #[must_use]
    pub fn acting_as(&self, actor: Actor) -> Self {
        Self {
            actor,
            ..self.clone()
        }
    }

    pub fn core(&self) -> &Core<E> {
        &self.core
    }

    pub fn paths(&self) -> &PathPolicy {
        &self.paths
    }

    /// Subscribes to the core's event bus.
    pub fn subscribe(&self) -> broadcast::Receiver<Event> {
        self.core.subscribe()
    }

    // ---- catalog ----------------------------------------------------------------------

    pub async fn list_models(&self) -> Vec<ModelDto> {
        self.core
            .list_models()
            .await
            .into_iter()
            .map(|e| {
                let m = e.manifest;
                let (status, reason) = match e.compatibility {
                    ModelCompat::Compatible => ("compatible", None),
                    ModelCompat::Warning(r) => ("warning", Some(r.to_string())),
                    ModelCompat::Blocked(r) => ("blocked", Some(r.to_string())),
                };
                ModelDto {
                    id: m.id,
                    display_name: m.display_name,
                    source_repo: m.source_repo,
                    revision: m.revision,
                    variant: serde_json::to_value(m.variant)
                        .ok()
                        .and_then(|v| v.as_str().map(str::to_owned))
                        .unwrap_or_default(),
                    quantization: m.quantization,
                    capabilities: m
                        .capabilities
                        .iter()
                        .filter_map(|c| serde_json::to_value(c).ok())
                        .filter_map(|v| v.as_str().map(str::to_owned))
                        .collect(),
                    languages: m.languages,
                    installed: e.installed,
                    commercial_status: serde_json::to_value(m.commercial_status)
                        .ok()
                        .and_then(|v| v.as_str().map(str::to_owned))
                        .unwrap_or_default(),
                    compatibility: Compatibility {
                        status: status.to_owned(),
                        reason,
                    },
                    peak_ram_mb: m.peak_ram_mb,
                    size_bytes: m.size_bytes,
                    fixed_voices: m
                        .fixed_voices
                        .into_iter()
                        .map(|v| FixedVoiceDto {
                            id: v.id,
                            display_name: v.display_name,
                            languages: v.languages,
                            gender: v.gender,
                            default: v.default,
                            provenance: serde_json::to_value(v.provenance)
                                .ok()
                                .and_then(|v| v.as_str().map(str::to_owned))
                                .unwrap_or_default(),
                        })
                        .collect(),
                }
            })
            .collect()
    }

    fn voice_dto(v: &nifelheim_core::voices::Voice) -> VoiceDto {
        let block = v.production_block();
        VoiceDto {
            id: v.id.to_string(),
            name: v.name.clone(),
            kind: match v.kind {
                VoiceKind::Clone => "clone",
                VoiceKind::Design => "design",
            }
            .to_owned(),
            references: v.references.len(),
            production_ready: block.is_none(),
            block: block.map(|b| b.code().to_owned()),
        }
    }

    pub async fn list_voices(&self) -> Result<Vec<VoiceDto>, ApiError> {
        Ok(self
            .core
            .list_voices()
            .await?
            .iter()
            .map(Self::voice_dto)
            .collect())
    }

    /// Imports a reference recording as a clone profile. The profile stays locked for
    /// production: the confirmation of the rights can only be given by a person
    /// (CLI or studio), never through this interface.
    pub async fn clone_voice(&self, req: CloneVoiceRequest) -> Result<VoiceDto, ApiError> {
        let wav = self.paths.file(&req.path, MAX_CHECK_WAV_BYTES)?;
        let (voice, _) = self
            .core
            .import_voice(&req.name, VoiceKind::Clone, &wav)
            .await?;
        Ok(Self::voice_dto(&voice))
    }

    /// Creates a voice design profile (locked for production until a person documents it).
    pub async fn design_voice(&self, req: DesignVoiceRequest) -> Result<VoiceDto, ApiError> {
        let preset = match req.preset.as_deref() {
            None => DesignPreset::Nonfiction,
            Some(p) => {
                DesignPreset::parse(p).ok_or_else(|| ApiError::invalid_argument("preset"))?
            }
        };
        let voice = self
            .core
            .create_design_voice(&req.name, preset, &req.description, BTreeMap::new())
            .await?;
        Ok(Self::voice_dto(&voice))
    }

    pub async fn create_project(&self, name: &str) -> Result<ProjectDto, ApiError> {
        let p = self.core.create_project(name).await?;
        Ok(ProjectDto {
            id: p.id.to_string(),
            name: p.name,
            created_at_ms: p.created_at_ms,
        })
    }

    pub async fn list_projects(&self) -> Result<Vec<ProjectDto>, ApiError> {
        Ok(self
            .core
            .list_projects()
            .await?
            .into_iter()
            .map(|p| ProjectDto {
                id: p.id.to_string(),
                name: p.name,
                created_at_ms: p.created_at_ms,
            })
            .collect())
    }

    async fn default_project(&self) -> Result<ProjectId, ApiError> {
        let _guard = self.project_lock.lock().await;
        if let Some(p) = self
            .core
            .list_projects()
            .await?
            .into_iter()
            .find(|p| p.name == *self.project_name)
        {
            return Ok(p.id);
        }
        Ok(self.core.create_project(&self.project_name).await?.id)
    }

    // ---- jobs -------------------------------------------------------------------------

    pub async fn job_dto(&self, job: &Job) -> Result<JobDto, ApiError> {
        let confirmed = self.core.job_assets(job.id).await?.len();
        Ok(JobDto::build(job, confirmed))
    }

    pub async fn list_jobs(&self) -> Result<Vec<JobDto>, ApiError> {
        let mut jobs = self.core.jobs(None).await?;
        jobs.sort_by_key(|j| j.created_at_ms);
        let mut out = Vec::with_capacity(jobs.len());
        for job in &jobs {
            out.push(self.job_dto(job).await?);
        }
        Ok(out)
    }

    pub async fn get_job(&self, id: &str) -> Result<JobDto, ApiError> {
        let job = self.core.job(parse_job_id(id)?).await?;
        self.job_dto(&job).await
    }

    /// Pauses at the next safe point. Only a job that runs in this process can be paused.
    pub async fn pause_job(&self, id: &str) -> Result<JobDto, ApiError> {
        let id = parse_job_id(id)?;
        let job = self
            .core
            .pause_job(id)
            .await
            .map_err(|e| ApiError::from(e).with_job(id))?;
        self.job_dto(&job).await
    }

    /// Runs a paused (or retryable failed) job on; returns while it runs.
    pub async fn resume_job(&self, id: &str) -> Result<JobDto, ApiError> {
        let id = parse_job_id(id)?;
        let job = self
            .core
            .resume_job(id)
            .await
            .map_err(|e| ApiError::from(e).with_job(id))?;
        self.job_dto(&job).await
    }

    /// Cancels a job. Confirmed assets, the project and the voices stay.
    pub async fn cancel_job(&self, id: &str) -> Result<JobDto, ApiError> {
        let id = parse_job_id(id)?;
        let job = self
            .core
            .cancel_job(id)
            .await
            .map_err(|e| ApiError::from(e).with_job(id))?;
        self.job_dto(&job).await
    }

    /// The state of a job and the events after it: subscribed first, read second, so no event
    /// between the two is lost.
    pub async fn watch_job(
        &self,
        id: &str,
    ) -> Result<(JobId, JobDto, broadcast::Receiver<Event>), ApiError> {
        let id = parse_job_id(id)?;
        let rx = self.core.subscribe();
        let job = self.core.job(id).await?;
        Ok((id, self.job_dto(&job).await?, rx))
    }

    /// Splits the voice fields of a request into a library profile and a built-in speaker
    /// (ADR 0020, section 7). A bare `voice` is, in this order: a library id, `fixed:<id>`, or
    /// an id of the requested model's `fixed_voices` (case-insensitive). Nothing else is
    /// accepted (`invalid_input`, as for any malformed voice): there is no silent mapping of
    /// names such as `alloy`.
    async fn tts_voice(
        &self,
        model: &str,
        voice: Option<&str>,
        fixed_voice: Option<&str>,
    ) -> Result<(Option<VoiceId>, Option<String>), ApiError> {
        let Some(voice) = voice else {
            return Ok((None, fixed_voice.map(str::to_owned)));
        };
        if fixed_voice.is_some() {
            return Err(CoreError::FixedVoice(FixedVoiceError::Conflict).into());
        }
        if let Ok(id) = voice.parse::<VoiceId>() {
            return Ok((Some(id), None));
        }
        let unknown = || ApiError::invalid_argument("voice");
        let wanted = voice.to_ascii_lowercase();
        if let Some(id) = wanted.strip_prefix("fixed:") {
            return Ok((None, Some(id.to_owned())));
        }
        let entries = self.core.list_models().await;
        let entry = entries
            .iter()
            .find(|e| e.manifest.id == model)
            .ok_or_else(|| CoreError::Model(nifelheim_models::ModelError::UnknownModel))?;
        entry
            .manifest
            .fixed_voice(&wanted)
            .map(|v| (None, Some(v.id.clone())))
            .ok_or_else(unknown)
    }

    async fn create_tts(
        &self,
        model: String,
        input: &str,
        voice: Option<&str>,
        fixed_voice: Option<&str>,
        project: Option<&str>,
    ) -> Result<Job, ApiError> {
        let segments = text_segments(input)?;
        let (voice, fixed_voice) = self.tts_voice(&model, voice, fixed_voice).await?;
        let project_id = match project {
            Some(p) => parse_project_id(p)?,
            None => self.default_project().await?,
        };
        Ok(self
            .core
            .create_tts_job(NewTtsJob {
                project_id,
                model_id: model,
                segments,
                voice,
                fixed_voice,
                output_dir: None,
            })
            .await?)
    }

    async fn start(&self, job: &Job) -> Result<Job, ApiError> {
        self.core
            .start_job(job.id)
            .await
            .map_err(|e| ApiError::from(e).with_job(job.id))
    }

    /// `POST /v1/jobs`: creates and starts a TTS job and returns while it runs.
    pub async fn submit_job(&self, req: JobRequest) -> Result<JobDto, ApiError> {
        if req.kind != "tts" {
            return Err(ApiError::unsupported(
                "unsupported_job_kind",
                "only tts jobs can be created",
            ));
        }
        let job = self
            .create_tts(
                req.model,
                &req.input,
                req.voice.as_deref(),
                req.fixed_voice.as_deref(),
                req.project_id.as_deref(),
            )
            .await?;
        let running = self.start(&job).await?;
        self.job_dto(&running).await
    }

    /// `POST /v1/audio/speech` with `"async": true`.
    pub async fn submit_speech(&self, req: SpeechRequest) -> Result<JobDto, ApiError> {
        check_speech_options(&req)?;
        let job = self
            .create_tts(
                req.model,
                &req.input,
                req.voice.as_deref(),
                req.fixed_voice.as_deref(),
                req.project_id.as_deref(),
            )
            .await?;
        let running = self.start(&job).await?;
        self.job_dto(&running).await
    }

    /// Runs the job and waits for it. A job that does not complete is an error of the class
    /// the job recorded; the job stays and can be looked at, resumed or cancelled.
    pub async fn speak(&self, req: SpeechRequest) -> Result<SpeechOutcome, ApiError> {
        self.speak_watched(req, |_| {}).await
    }

    /// Like [`Self::speak`], and hands every event of this job (state, progress, retry) to
    /// `on_event` in the order the core emitted them, before the result is returned.
    pub async fn speak_watched<F>(
        &self,
        req: SpeechRequest,
        mut on_event: F,
    ) -> Result<SpeechOutcome, ApiError>
    where
        F: FnMut(JobEvent) + Send,
    {
        check_speech_options(&req)?;
        // Subscribed before the job exists: nothing between create and start is lost.
        let mut rx = self.subscribe();
        let job = self
            .create_tts(
                req.model,
                &req.input,
                req.voice.as_deref(),
                req.fixed_voice.as_deref(),
                req.project_id.as_deref(),
            )
            .await?;
        self.start(&job).await?;
        let wait = self.core.wait_job(job.id);
        tokio::pin!(wait);
        let done = loop {
            tokio::select! {
                done = &mut wait => break done?,
                event = rx.recv() => match event {
                    Ok(event) => forward(&event, job.id, &mut on_event),
                    Err(broadcast::error::RecvError::Lagged(_)) => {}
                    Err(broadcast::error::RecvError::Closed) => break wait.await?,
                },
            }
        };
        while let Ok(event) = rx.try_recv() {
            forward(&event, job.id, &mut on_event);
        }
        match done.state {
            JobState::Completed => {}
            JobState::Paused => {
                return Err(
                    ApiError::exhausted("job_paused", "the job was paused").with_job(job.id)
                );
            }
            JobState::Cancelled | JobState::Cancelling => {
                return Err(
                    ApiError::cancelled("cancelled", "the job was cancelled").with_job(job.id)
                );
            }
            _ => {
                let class = done.last_error_class.unwrap_or(ErrorClass::WorkerFailure);
                let mut e = ApiError::failure("job_failed", "the job failed").with_job(job.id);
                e.class = class.into();
                return Err(e);
            }
        }
        let audio = self.assemble(&done).await?;
        let assets = self
            .core
            .job_assets(done.id)
            .await?
            .into_iter()
            .map(|a| AssetDto {
                path: a.rel_path.as_str().to_owned(),
                sha256: a.sha256.as_str().to_owned(),
                size_bytes: a.size_bytes,
            })
            .collect();
        Ok(SpeechOutcome {
            job: self.job_dto(&done).await?,
            audio,
            assets,
        })
    }

    /// `generate_speech` of MCP: like [`Self::speak`], but the result names the assets and
    /// carries no audio.
    pub async fn generate_speech(&self, req: SpeechRequest) -> Result<SpeechResult, ApiError> {
        self.generate_speech_watched(req, |_| {}).await
    }

    /// [`Self::generate_speech`] with `on_event` seeing the job's events (MCP progress).
    pub async fn generate_speech_watched<F>(
        &self,
        req: SpeechRequest,
        on_event: F,
    ) -> Result<SpeechResult, ApiError>
    where
        F: FnMut(JobEvent) + Send,
    {
        let out = self.speak_watched(req, on_event).await?;
        Ok(SpeechResult {
            schema_version: SCHEMA_VERSION.to_owned(),
            job: out.job,
            assets: out.assets,
            audio_ms: out.audio.audio_ms,
            sample_rate: out.audio.sample_rate,
            channels: out.audio.channels,
        })
    }

    /// The job and its confirmed assets (path, hash, size), ordered by path.
    pub async fn job_assets(&self, id: &str) -> Result<JobAssetsResponse, ApiError> {
        let job = self.core.job(parse_job_id(id)?).await?;
        let mut assets: Vec<AssetDto> = self
            .core
            .job_assets(job.id)
            .await?
            .into_iter()
            .map(|a| AssetDto {
                path: a.rel_path.as_str().to_owned(),
                sha256: a.sha256.as_str().to_owned(),
                size_bytes: a.size_bytes,
            })
            .collect();
        assets.sort_by(|a, b| a.path.cmp(&b.path));
        Ok(JobAssetsResponse {
            schema_version: SCHEMA_VERSION.to_owned(),
            job: JobDto::build(&job, assets.len()),
            assets,
        })
    }

    /// The audio of a completed speech job, joined into one WAV.
    pub async fn job_audio(&self, id: &str) -> Result<Assembled, ApiError> {
        let job = self.core.job(parse_job_id(id)?).await?;
        if job.kind != "tts" || job.state != JobState::Completed {
            return Err(ApiError::invalid(
                "job_not_completed",
                "the job has no finished audio",
            ));
        }
        self.assemble(&job).await
    }

    async fn assemble(&self, job: &Job) -> Result<Assembled, ApiError> {
        let params: nifelheim_core::TtsParams = serde_json::from_value(job.params.clone())
            .map_err(|_| ApiError::failure("job_params", "job parameters are unreadable"))?;
        let project = self
            .core
            .open_project(
                job.project_id
                    .ok_or_else(|| ApiError::failure("job_params", "job has no project"))?,
            )
            .await?;
        let mut assets = self.core.job_assets(job.id).await?;
        assets.sort_by(|a, b| a.rel_path.cmp(&b.rel_path));
        if assets.len() != params.segments.len() {
            return Err(ApiError::failure(
                "assets_incomplete",
                "confirmed assets are incomplete",
            ));
        }
        let root = project.root;
        let paths: Vec<SafePath> = assets.into_iter().map(|a| a.rel_path).collect();
        tokio::task::spawn_blocking(move || join_wavs(&root, &paths))
            .await
            .map_err(|_| ApiError::failure("internal", "task failed"))?
    }

    // ---- documents --------------------------------------------------------------------

    fn onml_bytes(&self, inline: Option<&str>, path: Option<&str>) -> Result<Vec<u8>, ApiError> {
        exactly_one(inline, path)?;
        match (inline, path) {
            (Some(text), _) => {
                if text.len() > MAX_INPUT_BYTES {
                    return Err(ApiError::too_large());
                }
                Ok(text.as_bytes().to_vec())
            }
            (_, Some(p)) => self.paths.read(p, MAX_INPUT_BYTES as u64),
            _ => unreachable!("checked above"),
        }
    }

    fn load_document(
        &self,
        inline: Option<&str>,
        path: Option<&str>,
    ) -> Result<Document, ApiError> {
        let bytes = self.onml_bytes(inline, path)?;
        match analyze_bytes(&bytes) {
            (Some(doc), diags) if diags.is_empty() => Ok(doc),
            _ => Err(ApiError::invalid(
                "invalid_onml",
                "the ONML document is invalid; validate it first",
            )),
        }
    }

    /// Validates an ONML document. Findings are the result, not an error.
    pub fn validate_onml(
        &self,
        req: ValidateOnmlRequest,
    ) -> Result<ValidateOnmlResponse, ApiError> {
        let bytes = self.onml_bytes(req.onml.as_deref(), req.path.as_deref())?;
        let (doc, diags) = analyze_bytes(&bytes);
        let diagnostics: Vec<Value> =
            match serde_json::from_str(&diagnostics_json(&diags).to_string()) {
                Ok(Value::Array(items)) => items,
                _ => Vec::new(),
            };
        Ok(ValidateOnmlResponse {
            schema_version: SCHEMA_VERSION.to_owned(),
            valid: doc.is_some() && diags.is_empty(),
            diagnostics,
            warnings: match &doc {
                Some(d) if diags.is_empty() => d
                    .legacy
                    .0
                    .map(|kind| {
                        serde_json::json!({
                            "code": kind.warning_code(),
                            "message": kind.warning_message(),
                        })
                    })
                    .into_iter()
                    .collect(),
                _ => Vec::new(),
            },
        })
    }

    /// Imports a manuscript and reports its structure and hashes (no text).
    pub async fn analyze_manuscript(
        &self,
        req: crate::dto::AnalyzeManuscriptRequest,
    ) -> Result<ManuscriptSummary, ApiError> {
        exactly_one(req.text.as_deref(), req.path.as_deref())?;
        let format = match (&req.format, &req.path) {
            (Some(f), _) => ImportFormat::from_extension(f),
            (None, Some(p)) => Path::new(p)
                .extension()
                .and_then(|e| e.to_str())
                .and_then(ImportFormat::from_extension),
            (None, None) => None,
        }
        .ok_or_else(|| ApiError::invalid_argument("format"))?;
        let bytes = match (&req.text, &req.path) {
            (Some(text), _) => {
                if text.len() > MAX_ORIGINAL_BYTES {
                    return Err(ApiError::too_large());
                }
                if format == ImportFormat::Epub {
                    return Err(ApiError::invalid_argument("format"));
                }
                text.as_bytes().to_vec()
            }
            (_, Some(p)) => self.paths.read(p, MAX_ORIGINAL_BYTES as u64)?,
            _ => unreachable!("checked above"),
        };
        let manuscript = tokio::task::spawn_blocking(move || import(format, &bytes))
            .await
            .map_err(|_| ApiError::failure("internal", "task failed"))?
            .map_err(CoreError::from)?;
        Ok(ManuscriptSummary {
            schema_version: SCHEMA_VERSION.to_owned(),
            format: serde_json::to_value(format)
                .ok()
                .and_then(|v| v.as_str().map(str::to_owned))
                .unwrap_or_default(),
            chapters: manuscript.chapters.len(),
            blocks: manuscript.blocks.len(),
            original_sha256: manuscript.original_sha256,
            extraction_sha256: manuscript.extraction_sha256,
        })
    }

    /// The render plan of a book for a casting, without a project (dry run).
    pub async fn plan_audiobook(&self, req: PlanBookRequest) -> Result<PlanBookResponse, ApiError> {
        let doc = self.load_document(req.onml.as_deref(), req.onml_path.as_deref())?;
        let casting_bytes = match (&req.casting, &req.casting_path) {
            (Some(v), None) => serde_json::to_vec(v).map_err(|_| ApiError::bad_request())?,
            (None, Some(p)) => self.paths.read(p, MAX_CASTING_BYTES)?,
            _ => {
                return Err(ApiError::invalid(
                    "invalid_request",
                    "pass exactly one of the casting and its path",
                ));
            }
        };
        if casting_bytes.len() as u64 > MAX_CASTING_BYTES {
            return Err(ApiError::too_large());
        }
        let (casting, _) = parse_casting(&casting_bytes)
            .map_err(|_| ApiError::invalid("invalid_casting", "invalid casting"))?;
        let plan = self
            .core
            .render_plan_for(&casting, &doc, None, montage(req.chapter_gap_ms))
            .await?;
        Ok(PlanBookResponse {
            schema_version: SCHEMA_VERSION.to_owned(),
            ready: plan.ready(),
            plan: plan_json(&plan),
        })
    }

    fn asr(&self) -> Result<Option<Asr>, ApiError> {
        let Some(config) = &self.asr else {
            return Ok(None);
        };
        Ok(Some(match config.as_ref() {
            AsrConfig::Whisper { binary, model } => Asr::Whisper(WhisperCpp::new(binary, model)?),
            AsrConfig::Fake(map) => {
                let mut fake = FakeTranscriber::new();
                for (k, v) in map {
                    fake = fake.with(k, v);
                }
                Asr::Fake(fake)
            }
        }))
    }

    fn heavy(&self) -> Result<tokio::sync::OwnedMutexGuard<()>, ApiError> {
        Arc::clone(&self.heavy)
            .try_lock_owned()
            .map_err(|_| ApiError::exhausted("busy", "another render or dubbing run is active"))
    }

    /// Renders what the plan needs (runs inside the request). Findings, segments in review and
    /// failures are in the answer, not an error.
    pub async fn render_audiobook(
        &self,
        req: RenderBookRequest,
    ) -> Result<RenderBookResponse, ApiError> {
        self.render_audiobook_watched(req, |_, _| {}).await
    }

    /// [`Self::render_audiobook`] with `on_progress(done, total)` for the speech parts finished
    /// of those planned (MCP progress), called in order while the render runs.
    pub async fn render_audiobook_watched<F>(
        &self,
        req: RenderBookRequest,
        mut on_progress: F,
    ) -> Result<RenderBookResponse, ApiError>
    where
        F: FnMut(u32, u32) + Send,
    {
        let project = parse_project_id(&req.project_id)?;
        let mut rx = self.subscribe();
        let run = self.render_audiobook_run(req);
        tokio::pin!(run);
        let result = loop {
            tokio::select! {
                result = &mut run => break result,
                event = rx.recv() => {
                    if let Ok(Event::ProductionProgress {
                        project_id,
                        segments_done,
                        segments_total,
                        ..
                    }) = event
                        && project_id == project
                    {
                        on_progress(segments_done, segments_total);
                    }
                }
            }
        };
        while let Ok(Event::ProductionProgress {
            project_id,
            segments_done,
            segments_total,
            ..
        }) = rx.try_recv()
        {
            if project_id == project {
                on_progress(segments_done, segments_total);
            }
        }
        result
    }

    async fn render_audiobook_run(
        &self,
        req: RenderBookRequest,
    ) -> Result<RenderBookResponse, ApiError> {
        let project = parse_project_id(&req.project_id)?;
        let doc = self.load_document(req.onml.as_deref(), req.onml_path.as_deref())?;
        let attempts = req.max_attempts.unwrap_or(3);
        if attempts == 0 || attempts > 20 {
            return Err(ApiError::invalid_argument("max_attempts"));
        }
        let asr = self.asr()?;
        if asr.is_some() && !req.quality_check {
            return Err(ApiError::invalid(
                "invalid_request",
                "the transcript comparison needs quality_check",
            ));
        }
        let request = RenderRequest {
            run: RunOptions {
                quality_check: req.quality_check,
                retry: RetryPolicy {
                    max_attempts: attempts,
                },
                allow_replace: req.allow_replace.into_iter().collect(),
                rerender: req.rerender.into_iter().collect(),
                retry_failed: req.retry_failed,
            },
            montage: montage(req.chapter_gap_ms),
            actor: self.actor.clone(),
            ..RenderRequest::default()
        };
        let _guard = self.heavy()?;
        let out = match &asr {
            Some(asr) => {
                self.core
                    .audiobook_render(project, &doc, &request, Some(asr))
                    .await?
            }
            None => {
                self.core
                    .audiobook_render::<Asr>(project, &doc, &request, None)
                    .await?
            }
        };
        let ok = out.awaiting.is_empty()
            && out
                .report
                .as_ref()
                .is_some_and(|r| r.review.is_empty() && r.failed.is_none() && !r.interrupted);
        Ok(RenderBookResponse {
            schema_version: SCHEMA_VERSION.to_owned(),
            ok,
            plan: plan_json(&out.plan),
            report: serde_json::to_value(&out.report).unwrap_or(Value::Null),
            awaiting: serde_json::to_value(&out.awaiting).unwrap_or(Value::Null),
            skipped_locked: out.skipped_locked,
        })
    }

    /// The production state of a book: progress per work, chapter, role, model and pass, and
    /// the state of every part. Reads only.
    pub async fn production_status(
        &self,
        req: ProductionStatusRequest,
    ) -> Result<ProductionStatusResponse, ApiError> {
        let project = parse_project_id(&req.project_id)?;
        let doc = self.load_document(req.onml.as_deref(), req.onml_path.as_deref())?;
        let status = self
            .core
            .production_status(project, &doc, montage(req.chapter_gap_ms))
            .await?;
        Ok(ProductionStatusResponse {
            schema_version: SCHEMA_VERSION.to_owned(),
            export_ready: status.export_ready,
            status: serde_json::to_value(&status).unwrap_or(Value::Null),
        })
    }

    /// The lock state of a book: per part, chapter and work. Reads only.
    pub async fn production_locks(&self, req: LocksRequest) -> Result<LocksResponse, ApiError> {
        let project = parse_project_id(&req.project_id)?;
        let doc = self.load_document(req.onml.as_deref(), req.onml_path.as_deref())?;
        let report = self
            .core
            .production_locks(project, &doc, montage(req.chapter_gap_ms))
            .await?;
        Ok(LocksResponse::new(&report))
    }

    /// Lifts the lock of approved parts as an explicit step of its own (ADR 0021).
    pub async fn unlock_approved(&self, req: UnlockRequest) -> Result<UnlockResponse, ApiError> {
        let project = parse_project_id(&req.project_id)?;
        let doc = self.load_document(req.onml.as_deref(), req.onml_path.as_deref())?;
        let scope = LockScope::parse(&req.scope).map_err(ApiError::from)?;
        let out = self
            .core
            .production_unlock(
                project,
                &doc,
                montage(req.chapter_gap_ms),
                scope,
                &self.actor,
                &req.reason,
            )
            .await?;
        Ok(UnlockResponse {
            schema_version: SCHEMA_VERSION.to_owned(),
            count: out.unlocked.len(),
            unlocked: out.unlocked,
            already: out.already,
            open: out.open,
            unknown: out.unknown,
            snapshot: out.snapshot,
        })
    }

    /// Sets the lock again for parts that are unchanged since the unlock.
    pub async fn relock_approved(&self, req: RelockRequest) -> Result<RelockResponse, ApiError> {
        let project = parse_project_id(&req.project_id)?;
        let doc = self.load_document(req.onml.as_deref(), req.onml_path.as_deref())?;
        let scope = LockScope::parse(&req.scope).map_err(ApiError::from)?;
        let out = self
            .core
            .production_relock(
                project,
                &doc,
                montage(req.chapter_gap_ms),
                scope,
                &self.actor,
            )
            .await?;
        Ok(RelockResponse {
            schema_version: SCHEMA_VERSION.to_owned(),
            count: out.relocked.len(),
            relocked: out.relocked,
            already: out.already,
            changed: out.changed,
            unknown: out.unknown,
        })
    }

    // ---- audio ------------------------------------------------------------------------

    pub async fn transcribe_audio(
        &self,
        req: TranscribeAudioRequest,
    ) -> Result<TranscribeAudioResponse, ApiError> {
        check_language(req.language.as_deref())?;
        let asr = self.recognizer()?;
        let path = self.paths.file(&req.path, MAX_AUDIO_BYTES)?;
        Self::run_asr(&asr, path, req.language.as_deref()).await
    }

    fn recognizer(&self) -> Result<Asr, ApiError> {
        self.asr()?.ok_or_else(|| {
            ApiError::unsupported(
                "asr_not_configured",
                "no recognizer is configured for this gateway",
            )
        })
    }

    async fn run_asr(
        asr: &Asr,
        path: PathBuf,
        language: Option<&str>,
    ) -> Result<TranscribeAudioResponse, ApiError> {
        let transcript = asr
            .transcribe(TranscribeRequest::new(path, language))
            .await?;
        Ok(TranscribeAudioResponse {
            schema_version: SCHEMA_VERSION.to_owned(),
            language: transcript.language.clone(),
            text: transcript.text(),
            segments: transcript
                .segments
                .into_iter()
                .map(|s| TranscribedSegment {
                    start_ms: s.start_ms,
                    end_ms: s.end_ms,
                    text: s.text,
                })
                .collect(),
        })
    }

    /// Opens the receiver of one audio upload (multipart transcription). Fails before any byte
    /// is written when no recognizer is configured. The upload lives in a private temporary
    /// directory below `staging/uploads` of the data directory and is removed when dropped.
    pub async fn begin_upload(&self) -> Result<AudioUpload, ApiError> {
        self.recognizer()?;
        let base = self.paths.roots()[0].join(STAGING).join("uploads");
        tokio::task::spawn_blocking(move || AudioUpload::create(&base))
            .await
            .map_err(|_| ApiError::failure("internal", "task failed"))?
    }

    /// Transcribes a finished upload. `language` is checked like in [`Self::transcribe_audio`].
    pub async fn transcribe_upload(
        &self,
        upload: AudioUpload,
        language: Option<&str>,
    ) -> Result<TranscribeAudioResponse, ApiError> {
        check_language(language)?;
        let asr = self.recognizer()?;
        let (path, _guard) = upload.finish().await?;
        Self::run_asr(&asr, path, language).await
    }

    /// Signal checks of a WAV file (level, clipping, silence, duration).
    pub async fn check_audio_quality(
        &self,
        req: CheckQualityRequest,
    ) -> Result<CheckQualityResponse, ApiError> {
        let bytes = self.paths.read(&req.path, MAX_CHECK_WAV_BYTES)?;
        let expected = req.expected_chars;
        tokio::task::spawn_blocking(move || {
            let buffer = decode_wav(&bytes).map_err(|_| {
                ApiError::invalid("audio_invalid", "the file is not a supported WAV")
            })?;
            let (measure, findings) = check_signal(&buffer, expected, &SignalLimits::default());
            Ok(CheckQualityResponse {
                schema_version: SCHEMA_VERSION.to_owned(),
                passed: findings.iter().all(|f| f.severity != Severity::Error),
                metrics: serde_json::to_value(&measure).unwrap_or(Value::Null),
                findings: findings
                    .iter()
                    .filter_map(|f| serde_json::to_value(f).ok())
                    .collect(),
            })
        })
        .await
        .map_err(|_| ApiError::failure("internal", "task failed"))?
    }

    // ---- video ------------------------------------------------------------------------

    /// *Automatik* of a video project: assigns the script, renders missing speech, prepares
    /// the subtitles and collects overlength in the review list (runs inside the request).
    pub async fn dub_video(&self, req: VideoDubRequest) -> Result<VideoDubResponse, ApiError> {
        self.dub_video_watched(req, &|_| {}).await
    }

    /// [`Self::dub_video`] with `on_segment(n)` after the n-th synthesized line (MCP progress;
    /// the total is not known up front: lines the dubbing reuses are not counted).
    pub async fn dub_video_watched(
        &self,
        req: VideoDubRequest,
        on_segment: &(dyn Fn(u32) + Send + Sync),
    ) -> Result<VideoDubResponse, ApiError> {
        let dir = self.paths.dir(&req.dir)?;
        let (model, manifest) = self.tts_model(&req.model).await?;
        let mut project = VideoProject::load(&dir)?;
        let script = match &req.script {
            Some(text) => {
                if text.len() > MAX_SCRIPT_BYTES {
                    return Err(ApiError::too_large());
                }
                let speaker = req.speaker.as_deref().unwrap_or("Sprecher");
                Some(build_segments(
                    &parse_script(text)?,
                    project.media.duration_ms,
                    speaker,
                )?)
            }
            None => None,
        };
        // Voice profiles (id or exact name) are checked for terms, rights and model fit before
        // the model is loaded: a blocked or unfit voice fails before any speech.
        let mut voices = std::collections::BTreeMap::new();
        for reference in project
            .track(&req.track)
            .map(|t| {
                t.speakers
                    .values()
                    .filter_map(|s| s.voice.clone())
                    .collect::<std::collections::BTreeSet<_>>()
            })
            .unwrap_or_default()
        {
            let production = self.core.voice_for_model(&reference, &manifest).await?;
            voices.insert(reference, production);
        }
        let _guard = self.heavy()?;
        let engine = self.core.engine();
        engine.load(&model).await?;
        let synth = CoreSynth {
            engine,
            data_dir: self.core.data_dir(),
            model: model.clone(),
            voices,
            done: std::sync::atomic::AtomicU32::new(0),
            on_segment,
        };
        let report = automatic(&mut project, &dir, &req.track, script, &synth).await;
        let _ = engine.unload(&model).await;
        // The project is saved even if a later step failed: finished takes are kept.
        project.save(&dir)?;
        let report = report?;
        Ok(VideoDubResponse {
            schema_version: SCHEMA_VERSION.to_owned(),
            review_open: report.review_items > 0
                || report.proposals > 0
                || report.subtitle_problem.is_some(),
            report: serde_json::to_value(&report).unwrap_or(Value::Null),
            voice_profiles_not_applied: 0,
        })
    }

    /// A catalog model that can speak, may run here and is installed.
    async fn tts_model(
        &self,
        id: &str,
    ) -> Result<(ModelRef, nifelheim_models::Manifest), ApiError> {
        let entry = self
            .core
            .list_models()
            .await
            .into_iter()
            .find(|m| m.manifest.id == id)
            .ok_or_else(|| ApiError::not_found("model"))?;
        if !entry.manifest.capabilities.contains(&Capability::Tts) {
            return Err(ApiError::unsupported(
                "unsupported_capability",
                "the model cannot speak",
            ));
        }
        if let ModelCompat::Blocked(reason) = entry.compatibility {
            return Err(CoreError::ModelBlocked(reason).into());
        }
        if !entry.installed {
            return Err(ApiError::not_found("model files"));
        }
        let model = entry.manifest.model_ref().map_err(CoreError::Model)?;
        Ok((model, entry.manifest))
    }
}

fn check_speech_options(req: &SpeechRequest) -> Result<(), ApiError> {
    if req.response_format.as_deref().is_some_and(|f| f != "wav") {
        return Err(ApiError::unsupported(
            "unsupported_format",
            "only response_format wav is supported",
        ));
    }
    if req.speed.is_some_and(|s| (s - 1.0).abs() > f64::EPSILON) {
        return Err(ApiError::unsupported(
            "unsupported_speed",
            "speed is not supported",
        ));
    }
    Ok(())
}

fn montage(gap: Option<u32>) -> MontageOptions {
    let mut m = MontageOptions::default();
    if let Some(g) = gap {
        m.chapter_gap_ms = g;
    }
    m
}

/// Joins the confirmed segment WAVs in order into one WAV.
fn join_wavs(root: &Path, paths: &[SafePath]) -> Result<Assembled, ApiError> {
    let mut joined: Option<AudioBuffer> = None;
    for rel in paths {
        let part = nifelheim_audio::read_wav(root, rel).map_err(|_| {
            ApiError::failure("asset_unreadable", "a confirmed asset cannot be read")
        })?;
        match &mut joined {
            None => joined = Some(part),
            Some(j) if j.sample_rate == part.sample_rate && j.channels == part.channels => {
                match (&mut j.samples, part.samples) {
                    (Samples::Pcm16(a), Samples::Pcm16(b)) => a.extend(b),
                    (Samples::Float32(a), Samples::Float32(b)) => a.extend(b),
                    _ => {
                        return Err(ApiError::failure(
                            "asset_mismatch",
                            "segments differ in sample format",
                        ));
                    }
                }
            }
            Some(_) => {
                return Err(ApiError::failure(
                    "asset_mismatch",
                    "segments differ in format",
                ));
            }
        }
    }
    let buffer = joined.ok_or_else(|| ApiError::failure("assets_incomplete", "no segments"))?;
    let audio_ms = buffer.frames() * 1000 / u64::from(buffer.sample_rate.max(1));
    Ok(Assembled {
        audio_ms,
        sample_rate: buffer.sample_rate,
        channels: buffer.channels,
        wav: encode_wav(&buffer)?,
    })
}

/// The engine of the core as the speech synthesizer of the video crate.
struct CoreSynth<'a, E: Engine> {
    engine: &'a E,
    data_dir: &'a Path,
    model: ModelRef,
    /// Cleared voice profiles by the reference the project holds (id or name).
    voices: std::collections::BTreeMap<String, nifelheim_core::voices::ProductionVoice>,
    /// Lines synthesized so far.
    done: std::sync::atomic::AtomicU32,
    on_segment: &'a (dyn Fn(u32) + Send + Sync),
}

impl<E: Engine> Synthesizer for CoreSynth<'_, E> {
    async fn synthesize(&self, request: SynthRequest) -> Result<AudioBuffer, VideoError> {
        let job = JobId::new();
        let staging = SafePath::new(format!("{STAGING}/video-{job}"))
            .map_err(|_| VideoError::failure(nifelheim_video::codes::IO_ERROR))?;
        let voice = request.voice.as_deref().and_then(|v| self.voices.get(v));
        let out = self
            .engine
            .generate(
                GenerateRequest {
                    job_id: job,
                    model: self.model.clone(),
                    capability: Capability::Tts,
                    text: request.text,
                    voice: voice.map(|v| v.voice.id),
                    reference_audio_path: voice.and_then(|v| v.reference_audio_path.clone()),
                    reference_text: voice.and_then(|v| v.reference_text.clone()),
                    voice_design_prompt: voice.and_then(|v| v.voice_design_prompt.clone()),
                    speaker: None,
                    style: None,
                    style_intensity: None,
                    output_dir: staging.clone(),
                },
                CancellationToken::new(),
                None,
            )
            .await
            .map_err(|e| VideoError::new(e.class(), e.code()))?;
        ensure_within(&staging, &out.audio_path)
            .map_err(|e| VideoError::new(e.class(), e.code()))?;
        let abs = out
            .audio_path
            .components()
            .fold(self.data_dir.to_path_buf(), |p, c| p.join(c));
        let buffer = std::fs::read(&abs)
            .map_err(VideoError::from)
            .and_then(|b| decode_wav(&b).map_err(VideoError::from));
        let _ = std::fs::remove_dir_all(self.data_dir.join(STAGING).join(format!("video-{job}")));
        if buffer.is_ok() {
            let n = self.done.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
            (self.on_segment)(n);
        }
        buffer
    }
}
