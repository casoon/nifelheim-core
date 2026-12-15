//! Versioned requests, responses, the unified error and the job events (ADR 0014).
//!
//! One format for REST, MCP and the CLI. Nothing here carries manuscript text, paths of the
//! user's machine or audio: only IDs, states, codes and technical figures (NFR-08). Requests
//! reject unknown fields, so a typo is an error and not a silently ignored option.

use nifelheim_core::{CoreError, Event};
use nifelheim_domain::{ErrorClass, JobId, JobState};
use nifelheim_store::Job;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Schema version of every document of this API.
pub const SCHEMA_VERSION: &str = "v1";

/// The five error classes, spelled as in the interface contract.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub enum ErrorClassName {
    InvalidInput,
    UnsupportedCapability,
    ResourceExhausted,
    WorkerFailure,
    Cancelled,
}

impl From<ErrorClass> for ErrorClassName {
    fn from(c: ErrorClass) -> Self {
        match c {
            ErrorClass::InvalidInput => Self::InvalidInput,
            ErrorClass::UnsupportedCapability => Self::UnsupportedCapability,
            ErrorClass::ResourceExhausted => Self::ResourceExhausted,
            ErrorClass::WorkerFailure => Self::WorkerFailure,
            ErrorClass::Cancelled => Self::Cancelled,
        }
    }
}

/// The unified error of REST, MCP and the gateway client. `message` is static or derived from
/// enums, never user text or a path.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ApiError {
    pub class: ErrorClassName,
    /// Machine-readable detail: a code of the core (`busy`, `voice_blocked_no_consent`,
    /// `checksum_mismatch`, `not_found`) or of the interface (`unauthorized`, `forbidden`).
    pub code: String,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub job_id: Option<String>,
    /// Only `approved_locked` carries it; its fields appear next to `class` and `code`.
    #[serde(flatten, default)]
    pub locked: Option<Box<LockedDetail>>,
}

/// What `approved_locked` adds to the error (ADR 0021): ids only, never text.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct LockedDetail {
    /// The locked parts, at most 20.
    pub parts: Vec<String>,
    /// How many parts are locked.
    pub count: usize,
    /// A fixed code naming the step that resolves the error (`unlock_approved`), never a
    /// sentence.
    pub hint: String,
}

impl ApiError {
    fn new(class: ErrorClassName, code: &str, message: &str) -> Self {
        Self {
            class,
            code: code.to_owned(),
            message: message.to_owned(),
            job_id: None,
            locked: None,
        }
    }

    pub fn invalid(code: &str, message: &str) -> Self {
        Self::new(ErrorClassName::InvalidInput, code, message)
    }

    pub fn unsupported(code: &str, message: &str) -> Self {
        Self::new(ErrorClassName::UnsupportedCapability, code, message)
    }

    pub fn exhausted(code: &str, message: &str) -> Self {
        Self::new(ErrorClassName::ResourceExhausted, code, message)
    }

    pub fn failure(code: &str, message: &str) -> Self {
        Self::new(ErrorClassName::WorkerFailure, code, message)
    }

    pub fn cancelled(code: &str, message: &str) -> Self {
        Self::new(ErrorClassName::Cancelled, code, message)
    }

    /// The request is not valid JSON of the expected shape.
    pub fn bad_request() -> Self {
        Self::invalid("invalid_request", "the request is not valid")
    }

    /// An argument that is not valid. `what` is a fixed name, never user text.
    pub fn invalid_argument(what: &str) -> Self {
        Self::invalid("invalid_input", &format!("invalid input: {what}"))
    }

    pub fn invalid_path() -> Self {
        Self::invalid("invalid_path", "the path is not allowed")
    }

    pub fn not_found(what: &str) -> Self {
        Self::invalid("not_found", &format!("{what} not found"))
    }

    pub fn unauthorized() -> Self {
        Self::invalid("unauthorized", "missing or invalid token")
    }

    pub fn forbidden() -> Self {
        Self::invalid("forbidden", "the request does not come from this machine")
    }

    pub fn too_large() -> Self {
        Self::invalid("payload_too_large", "the request is too large")
    }

    pub fn with_job(mut self, id: JobId) -> Self {
        self.job_id = Some(id.to_string());
        self
    }

    /// HTTP status of the error (ADR 0014).
    pub fn http_status(&self) -> u16 {
        match (self.class, self.code.as_str()) {
            (_, "unauthorized") => 401,
            (_, "forbidden") => 403,
            (_, "payload_too_large") => 413,
            (ErrorClassName::InvalidInput, "approved_locked") => 409,
            (ErrorClassName::InvalidInput, "approve_requires_human" | "adopt_requires_human") => {
                403
            }
            (ErrorClassName::InvalidInput, "not_found") => 404,
            (
                ErrorClassName::InvalidInput,
                "checksum_mismatch" | "size_mismatch" | "missing_file" | "unverifiable_file"
                | "unexpected_file",
            ) => 422,
            (ErrorClassName::InvalidInput, _) => 400,
            (ErrorClassName::UnsupportedCapability, _) => 501,
            (ErrorClassName::ResourceExhausted, _) => 429,
            (ErrorClassName::WorkerFailure, "locked") => 503,
            (ErrorClassName::WorkerFailure, _) => 500,
            (ErrorClassName::Cancelled, _) => 409,
        }
    }
}

impl std::fmt::Display for ApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:?} ({}): {}", self.class, self.code, self.message)
    }
}

impl std::error::Error for ApiError {}

impl From<CoreError> for ApiError {
    fn from(e: CoreError) -> Self {
        let locked = match &e {
            CoreError::ApprovedLocked { parts, count } => Some(Box::new(LockedDetail {
                parts: parts.clone(),
                count: *count,
                hint: "unlock_approved".to_owned(),
            })),
            _ => None,
        };
        Self {
            class: e.class().into(),
            code: e.code(),
            message: e.to_string(),
            job_id: None,
            locked,
        }
    }
}

impl From<nifelheim_engine::EngineError> for ApiError {
    fn from(e: nifelheim_engine::EngineError) -> Self {
        Self::new(e.class().into(), e.code(), &format!("engine: {}", e.code()))
    }
}

impl From<nifelheim_video::VideoError> for ApiError {
    fn from(e: nifelheim_video::VideoError) -> Self {
        Self::new(e.class().into(), e.code(), &format!("video: {}", e.code()))
    }
}

impl From<nifelheim_transcribe::TranscribeError> for ApiError {
    fn from(e: nifelheim_transcribe::TranscribeError) -> Self {
        Self::new(e.class().into(), e.code(), &format!("asr: {}", e.code()))
    }
}

impl From<nifelheim_audio::AudioError> for ApiError {
    fn from(e: nifelheim_audio::AudioError) -> Self {
        CoreError::Audio(e).into()
    }
}

/// Body of an error response.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ErrorBody {
    pub schema_version: String,
    pub error: ApiError,
}

impl From<ApiError> for ErrorBody {
    fn from(error: ApiError) -> Self {
        Self {
            schema_version: SCHEMA_VERSION.to_owned(),
            error,
        }
    }
}

fn version() -> String {
    SCHEMA_VERSION.to_owned()
}

/// `(name, retryable)` of a job state: the names shared by CLI, REST and MCP.
pub fn state_parts(state: JobState) -> (&'static str, Option<bool>) {
    match state {
        JobState::Queued => ("queued", None),
        JobState::Running => ("running", None),
        JobState::Paused => ("paused", None),
        JobState::Cancelling => ("cancelling", None),
        JobState::Cancelled => ("cancelled", None),
        JobState::Failed { retryable } => ("failed", Some(retryable)),
        JobState::Completed => ("completed", None),
    }
}

/// States a job stays in until somebody acts: the end of an event stream.
pub fn is_resting(state: JobState) -> bool {
    matches!(
        state,
        JobState::Paused | JobState::Completed | JobState::Cancelled | JobState::Failed { .. }
    )
}

/// Technical summary of a job; never the text (NFR-08).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct JobDto {
    pub job_id: String,
    pub project_id: Option<String>,
    pub kind: String,
    pub model: Option<String>,
    pub segments: Option<usize>,
    pub segments_confirmed: usize,
    pub retry_count: u32,
    pub last_error_class: Option<ErrorClassName>,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
    /// `queued`, `running`, `paused`, `cancelling`, `cancelled`, `failed`, `completed`.
    pub state: String,
    /// Only for `failed`: whether a resume is allowed.
    pub retryable: Option<bool>,
    /// The voice the job speaks with, ids only: `profile:<id>` or `fixed:<id>`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub voice: Option<String>,
}

impl JobDto {
    pub fn build(job: &Job, segments_confirmed: usize) -> Self {
        let params: Option<nifelheim_core::TtsParams> =
            serde_json::from_value(job.params.clone()).ok();
        let (state, retryable) = state_parts(job.state);
        Self {
            job_id: job.id.to_string(),
            project_id: job.project_id.map(|p| p.to_string()),
            kind: job.kind.clone(),
            model: params.as_ref().map(|p| p.model_id.clone()),
            segments: params.as_ref().map(|p| p.segments.len()),
            segments_confirmed,
            retry_count: job.retry_count,
            last_error_class: job.last_error_class.map(Into::into),
            created_at_ms: job.created_at_ms,
            updated_at_ms: job.updated_at_ms,
            state: state.to_owned(),
            retryable,
            voice: params
                .as_ref()
                .and_then(|p| match (&p.voice, &p.fixed_voice) {
                    (Some(v), _) => Some(format!("profile:{v}")),
                    (None, Some(f)) => Some(format!("fixed:{f}")),
                    (None, None) => None,
                }),
        }
    }
}

impl JobDto {
    /// The job stays in this state until somebody acts (paused, completed, failed, cancelled).
    pub fn is_resting(&self) -> bool {
        matches!(
            self.state.as_str(),
            "paused" | "completed" | "failed" | "cancelled"
        )
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct JobResponse {
    pub schema_version: String,
    pub job: JobDto,
}

impl JobResponse {
    pub fn new(job: JobDto) -> Self {
        Self {
            schema_version: version(),
            job,
        }
    }
}

/// A job and the assets it confirmed so far (`GET /v1/jobs/{id}/assets`, `get_job_assets`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct JobAssetsResponse {
    pub schema_version: String,
    pub job: JobDto,
    /// Ordered by path; relative to the project directory, never the audio itself.
    pub assets: Vec<AssetDto>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct JobsResponse {
    pub schema_version: String,
    pub jobs: Vec<JobDto>,
}

impl JobsResponse {
    pub fn new(jobs: Vec<JobDto>) -> Self {
        Self {
            schema_version: version(),
            jobs,
        }
    }
}

/// Event of a job stream (SSE `event:` name = `type`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum JobEvent {
    /// State at the time of the subscription: nothing between snapshot and live events is lost.
    Snapshot {
        job: JobDto,
    },
    Created {
        job_id: String,
    },
    State {
        job_id: String,
        state: String,
        retryable: Option<bool>,
        /// Short code such as `user`, `memory_pressure` or an error code.
        detail: Option<String>,
    },
    Progress {
        job_id: String,
        segments_done: u32,
        segments_total: u32,
        step_completed: u32,
        step_total: u32,
        eta_ms: Option<u64>,
    },
    Retry {
        job_id: String,
        attempt: u32,
        max_retries: u32,
    },
}

impl JobEvent {
    pub fn name(&self) -> &'static str {
        match self {
            Self::Snapshot { .. } => "snapshot",
            Self::Created { .. } => "created",
            Self::State { .. } => "state",
            Self::Progress { .. } => "progress",
            Self::Retry { .. } => "retry",
        }
    }

    /// The job event of a core event, with the job it belongs to and the state if it is one.
    pub fn from_core(event: &Event) -> Option<(JobId, Self, Option<JobState>)> {
        Some(match event {
            Event::JobCreated { job_id } => (
                *job_id,
                Self::Created {
                    job_id: job_id.to_string(),
                },
                None,
            ),
            Event::JobStateChanged {
                job_id,
                state,
                detail,
            } => {
                let (name, retryable) = state_parts(*state);
                (
                    *job_id,
                    Self::State {
                        job_id: job_id.to_string(),
                        state: name.to_owned(),
                        retryable,
                        detail: detail.clone(),
                    },
                    Some(*state),
                )
            }
            Event::JobProgress {
                job_id,
                segments_done,
                segments_total,
                step_completed,
                step_total,
                eta_ms,
            } => (
                *job_id,
                Self::Progress {
                    job_id: job_id.to_string(),
                    segments_done: *segments_done,
                    segments_total: *segments_total,
                    step_completed: *step_completed,
                    step_total: *step_total,
                    eta_ms: *eta_ms,
                },
                None,
            ),
            Event::JobRetry {
                job_id,
                attempt,
                max_retries,
            } => (
                *job_id,
                Self::Retry {
                    job_id: job_id.to_string(),
                    attempt: *attempt,
                    max_retries: *max_retries,
                },
                None,
            ),
            _ => return None,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HealthResponse {
    pub schema_version: String,
    pub status: String,
    pub version: String,
}

impl HealthResponse {
    pub fn ok() -> Self {
        Self {
            schema_version: version(),
            status: "ok".to_owned(),
            version: env!("CARGO_PKG_VERSION").to_owned(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Compatibility {
    /// `compatible`, `warning` or `blocked`.
    pub status: String,
    /// Plain-language reason for a warning or a block.
    pub reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct FixedVoiceDto {
    /// Value for `fixed_voice` (or `fixed:<id>` in `voice`).
    pub id: String,
    pub display_name: String,
    pub languages: Vec<String>,
    pub gender: Option<String>,
    /// Used when a request names no voice at all.
    pub default: bool,
    /// `vendor_synthetic`, `vendor_licensed` or `unknown` (`unknown` blocks commercial mode).
    pub provenance: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ModelDto {
    pub id: String,
    pub display_name: String,
    pub source_repo: String,
    pub revision: String,
    pub variant: String,
    pub quantization: String,
    pub capabilities: Vec<String>,
    pub languages: Vec<String>,
    pub installed: bool,
    pub commercial_status: String,
    pub compatibility: Compatibility,
    pub peak_ram_mb: u32,
    pub size_bytes: Option<u64>,
    /// Built-in speakers of the model (ADR 0020); empty for models without.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fixed_voices: Vec<FixedVoiceDto>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ModelsResponse {
    pub schema_version: String,
    pub models: Vec<ModelDto>,
}

impl ModelsResponse {
    pub fn new(models: Vec<ModelDto>) -> Self {
        Self {
            schema_version: version(),
            models,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct VoiceDto {
    pub id: String,
    pub name: String,
    /// `clone` or `design`.
    pub kind: String,
    pub references: usize,
    /// The rights to the voice are confirmed (VOI-03, ADR 0024).
    pub production_ready: bool,
    /// Why the profile is locked: `no_consent`, `no_reference`, `no_design`.
    pub block: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct VoicesResponse {
    pub schema_version: String,
    pub voices: Vec<VoiceDto>,
}

impl VoicesResponse {
    pub fn new(voices: Vec<VoiceDto>) -> Self {
        Self {
            schema_version: version(),
            voices,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct VoiceResponse {
    pub schema_version: String,
    pub voice: VoiceDto,
}

impl VoiceResponse {
    pub fn new(voice: VoiceDto) -> Self {
        Self {
            schema_version: version(),
            voice,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProjectDto {
    pub id: String,
    pub name: String,
    pub created_at_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProjectsResponse {
    pub schema_version: String,
    pub projects: Vec<ProjectDto>,
}

impl ProjectsResponse {
    pub fn new(projects: Vec<ProjectDto>) -> Self {
        Self {
            schema_version: version(),
            projects,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProjectResponse {
    pub schema_version: String,
    pub project: ProjectDto,
}

impl ProjectResponse {
    pub fn new(project: ProjectDto) -> Self {
        Self {
            schema_version: version(),
            project,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateProjectRequest {
    pub name: String,
}

/// `POST /v1/audio/speech`: the OpenAI-compatible subset plus `project_id` and `async`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct SpeechRequest {
    /// Catalog model id (`GET /v1/models`).
    pub model: String,
    /// Text to speak. Blank lines separate segments (pause/resume granularity).
    pub input: String,
    /// Voice profile id (`GET /v1/voices`), or a built-in speaker of the model: `fixed:<id>` or
    /// the bare id from `GET /v1/models` (`fixed_voices`). Anything else is `400`: names such as
    /// `alloy` are never mapped. Without `voice` and `fixed_voice` the model's default speaker
    /// speaks.
    #[serde(default)]
    pub voice: Option<String>,
    /// Built-in speaker of the model (`fixed_voices` of `GET /v1/models`); excludes `voice`.
    #[serde(default)]
    pub fixed_voice: Option<String>,
    /// Only `wav`.
    #[serde(default)]
    pub response_format: Option<String>,
    /// Only `1.0`.
    #[serde(default)]
    pub speed: Option<f64>,
    /// Project the job belongs to; default: the project of the interface.
    #[serde(default)]
    pub project_id: Option<String>,
    /// Do not wait: answer `202` with the job.
    #[serde(default, rename = "async")]
    pub run_async: Option<bool>,
}

/// `POST /v1/jobs`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct JobRequest {
    /// Only `tts`.
    pub kind: String,
    pub model: String,
    pub input: String,
    /// Voice profile id; same forms as in `SpeechRequest`.
    #[serde(default)]
    pub voice: Option<String>,
    /// Built-in speaker of the model; excludes `voice`.
    #[serde(default)]
    pub fixed_voice: Option<String>,
    #[serde(default)]
    pub project_id: Option<String>,
}

/// A WAV asset a finished job produced (inside the project, never as bytes in a result).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct AssetDto {
    /// Path relative to the project directory.
    pub path: String,
    pub sha256: String,
    pub size_bytes: u64,
}

/// What `generate_speech` reports: the job and where its audio is.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SpeechResult {
    pub schema_version: String,
    pub job: JobDto,
    pub assets: Vec<AssetDto>,
    pub audio_ms: u64,
    pub sample_rate: u32,
    pub channels: u16,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct ValidateOnmlRequest {
    /// The document itself (at most 32 MiB) ...
    #[serde(default)]
    pub onml: Option<String>,
    /// ... or the path of a file below an allowed root.
    #[serde(default)]
    pub path: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ValidateOnmlResponse {
    pub schema_version: String,
    pub valid: bool,
    /// Findings with code, line, column and element id (as `nifelheim onml validate --json`).
    pub diagnostics: Vec<Value>,
    /// Non-blocking notes, e.g. `legacy_nfml` or `legacy_oaml` for a document in an old namespace.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct AnalyzeManuscriptRequest {
    /// `txt`, `md` or `epub`; default: from the extension of `path`.
    #[serde(default)]
    pub format: Option<String>,
    /// The text of a `txt` or `md` manuscript ...
    #[serde(default)]
    pub text: Option<String>,
    /// ... or the path of a file below an allowed root.
    #[serde(default)]
    pub path: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ManuscriptSummary {
    pub schema_version: String,
    pub format: String,
    pub chapters: usize,
    pub blocks: usize,
    pub original_sha256: String,
    pub extraction_sha256: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct PlanBookRequest {
    #[serde(default)]
    pub onml: Option<String>,
    #[serde(default)]
    pub onml_path: Option<String>,
    /// The casting (`casting.json` format) ...
    #[serde(default)]
    pub casting: Option<Value>,
    /// ... or the path of a casting file below an allowed root.
    #[serde(default)]
    pub casting_path: Option<String>,
    /// Pause between chapters in ms.
    #[serde(default)]
    pub chapter_gap_ms: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct PlanBookResponse {
    pub schema_version: String,
    /// No casting finding blocks the release.
    pub ready: bool,
    /// Ids, fingerprints and structure; no manuscript text (as `nifelheim audiobook plan --json`).
    pub plan: Value,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct RenderBookRequest {
    pub project_id: String,
    #[serde(default)]
    pub onml: Option<String>,
    #[serde(default)]
    pub onml_path: Option<String>,
    /// Check every new segment (signal checks, transcript comparison if the gateway has a recognizer).
    #[serde(default)]
    pub quality_check: bool,
    #[serde(default)]
    pub max_attempts: Option<u32>,
    #[serde(default)]
    pub allow_replace: Vec<String>,
    #[serde(default)]
    pub rerender: Vec<String>,
    #[serde(default)]
    pub retry_failed: bool,
    #[serde(default)]
    pub chapter_gap_ms: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct RenderBookResponse {
    pub schema_version: String,
    /// Rendered, nothing in review, nothing failed, not interrupted.
    pub ok: bool,
    pub plan: Value,
    /// `null` if casting findings blocked the run before anything was rendered.
    pub report: Value,
    /// Models that are not installed: their parts were skipped. The gateway never downloads;
    /// install the model with the CLI or the Studio, then run again.
    #[serde(default)]
    pub awaiting: Value,
    /// Approved parts left out because they are locked for this client (ADR 0021). Lift the
    /// lock with `unlock_approved` if the change is intended.
    #[serde(default)]
    pub skipped_locked: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct ProductionStatusRequest {
    pub project_id: String,
    #[serde(default)]
    pub onml: Option<String>,
    #[serde(default)]
    pub onml_path: Option<String>,
    #[serde(default)]
    pub chapter_gap_ms: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ProductionStatusResponse {
    pub schema_version: String,
    /// Every part is released: the standard export is open.
    pub export_ready: bool,
    /// Progress of the work, per chapter, role, model and pass, and the state of every part.
    /// Ids, percentages (weighted by characters of the spoken text) and codes; no text.
    pub status: Value,
}

/// Input of `get_locks`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct LocksRequest {
    pub project_id: String,
    #[serde(default)]
    pub onml: Option<String>,
    #[serde(default)]
    pub onml_path: Option<String>,
    #[serde(default)]
    pub chapter_gap_ms: Option<u32>,
}

/// Input of `unlock_approved`. There is no default scope: say what to unlock.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct UnlockRequest {
    pub project_id: String,
    #[serde(default)]
    pub onml: Option<String>,
    #[serde(default)]
    pub onml_path: Option<String>,
    #[serde(default)]
    pub chapter_gap_ms: Option<u32>,
    /// `segment:<id>`, `chapter:<id>`, `pass:<id>` or `all`.
    pub scope: String,
    /// Why the approved parts are to be changed (required, up to 200 characters). It goes to
    /// the protocol and to the Studio notice.
    pub reason: String,
}

/// Input of `relock_approved`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct RelockRequest {
    pub project_id: String,
    #[serde(default)]
    pub onml: Option<String>,
    #[serde(default)]
    pub onml_path: Option<String>,
    #[serde(default)]
    pub chapter_gap_ms: Option<u32>,
    /// `segment:<id>`, `chapter:<id>`, `pass:<id>` or `all`.
    pub scope: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct PartLockDto {
    pub segment: String,
    pub chapter: String,
    /// `locked`, `unlocked` or `open` (not approved).
    pub state: String,
    pub version: Option<u32>,
    /// The approved audio no longer matches the plan (text, casting or model changed).
    pub approved_affected: bool,
    /// The part was unlocked and changed since: the lock cannot be set again.
    pub broken_unlock: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ChapterLockDto {
    pub chapter: String,
    /// `locked`, `unlocked`, `open` or `partial`.
    pub state: String,
    pub locked: usize,
    pub unlocked: usize,
    pub open: usize,
}

/// Lock state of a book. Ids, states and counts; no text.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct LocksResponse {
    pub schema_version: String,
    /// `locked`, `unlocked`, `open` or `partial`.
    pub work: String,
    pub locked: usize,
    pub unlocked: usize,
    pub open: usize,
    pub approved_affected: usize,
    pub chapters: Vec<ChapterLockDto>,
    pub parts: Vec<PartLockDto>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct UnlockResponse {
    pub schema_version: String,
    pub unlocked: Vec<String>,
    /// Unlocked before.
    pub already: Vec<String>,
    /// Not approved: nothing to unlock.
    pub open: Vec<String>,
    /// Ids of the scope that are not in the book.
    pub unknown: Vec<String>,
    pub count: usize,
    /// The snapshot of the text state taken before; `null` if nothing was unlocked.
    pub snapshot: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct RelockResponse {
    pub schema_version: String,
    pub relocked: Vec<String>,
    pub already: Vec<String>,
    /// Changed since the unlock: they need a new approval by a person.
    pub changed: Vec<String>,
    pub unknown: Vec<String>,
    pub count: usize,
}

impl LocksResponse {
    pub fn new(r: &nifelheim_core::locks::LockReport) -> Self {
        Self {
            schema_version: SCHEMA_VERSION.to_owned(),
            work: r.work.as_str().to_owned(),
            locked: r.locked,
            unlocked: r.unlocked,
            open: r.open,
            approved_affected: r.approved_affected,
            chapters: r
                .chapters
                .iter()
                .map(|c| ChapterLockDto {
                    chapter: c.chapter.clone(),
                    state: c.state.as_str().to_owned(),
                    locked: c.locked,
                    unlocked: c.unlocked,
                    open: c.open,
                })
                .collect(),
            parts: r
                .parts
                .iter()
                .map(|p| PartLockDto {
                    segment: p.segment.clone(),
                    chapter: p.chapter.clone(),
                    state: p.state.as_str().to_owned(),
                    version: p.version,
                    approved_affected: p.approved_affected,
                    broken_unlock: p.broken_unlock,
                })
                .collect(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct TranscribeAudioRequest {
    /// Audio file (WAV, MP3, FLAC, Ogg) below an allowed root; never the audio itself.
    pub path: String,
    /// Language code such as `de`; default: detected by the recognizer.
    #[serde(default)]
    pub language: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct TranscribedSegment {
    pub start_ms: u64,
    pub end_ms: u64,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct TranscribeAudioResponse {
    pub schema_version: String,
    pub language: String,
    pub text: String,
    pub segments: Vec<TranscribedSegment>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct CheckQualityRequest {
    /// WAV file below an allowed root.
    pub path: String,
    /// Characters of the text the audio should speak: enables the duration-per-text check.
    #[serde(default)]
    pub expected_chars: Option<usize>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct CheckQualityResponse {
    pub schema_version: String,
    /// No finding of severity error.
    pub passed: bool,
    pub metrics: Value,
    pub findings: Vec<Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct VideoDubRequest {
    /// Video project directory below an allowed root (`nifelheim video import`).
    pub dir: String,
    /// Language track.
    pub track: String,
    /// Catalog model id.
    pub model: String,
    /// New script (Markdown with time marks, SRT or WebVTT) to assign before rendering.
    #[serde(default)]
    pub script: Option<String>,
    /// Speaker for script lines without one.
    #[serde(default)]
    pub speaker: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct VideoDubResponse {
    pub schema_version: String,
    /// Open review items, proposals or a subtitle problem remain.
    pub review_open: bool,
    pub report: Value,
    /// Always 0: voice profiles are sent to the engine (kept for older clients).
    pub voice_profiles_not_applied: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CloneVoiceRequest {
    pub name: String,
    /// Reference recording (WAV) below an allowed root.
    pub path: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DesignVoiceRequest {
    pub name: String,
    /// Description of the voice.
    pub description: String,
    /// `tutorial`, `sachbuch` (default) or `erzaehlung`.
    #[serde(default)]
    pub preset: Option<String>,
}

/// Render plan of the core without manuscript text: ids, fingerprints and structure (NFR-08).
/// One implementation for CLI, REST and MCP.
pub fn plan_json(plan: &nifelheim_core::audiobook::RenderPlan) -> Value {
    let segments: Vec<_> = plan
        .speech_nodes()
        .map(|n| {
            serde_json::json!({
                "segment": n.segment,
                "chapter": n.chapter,
                "role": n.role,
                "voice": n.voice,
                "style": n.style,
                "speech": n.fingerprint.speech,
                "transition": n.fingerprint.transition,
            })
        })
        .collect();
    serde_json::json!({
        "model": plan.model,
        "speech_id": plan.speech_id,
        "montage_id": plan.montage_id,
        "chapters": plan.chapters,
        "segments": segments,
        "findings": plan.findings,
        "review": plan.review,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classes_are_spelled_as_in_the_contract() {
        for (class, name) in [
            (ErrorClass::InvalidInput, "InvalidInput"),
            (ErrorClass::UnsupportedCapability, "UnsupportedCapability"),
            (ErrorClass::ResourceExhausted, "ResourceExhausted"),
            (ErrorClass::WorkerFailure, "WorkerFailure"),
            (ErrorClass::Cancelled, "Cancelled"),
        ] {
            let json = serde_json::to_value(ErrorClassName::from(class)).unwrap();
            assert_eq!(json, name);
        }
    }

    #[test]
    fn error_body_has_the_versioned_shape_and_no_job_id_by_default() {
        let doc = serde_json::to_value(ErrorBody::from(ApiError::unauthorized())).unwrap();
        assert_eq!(doc["schema_version"], "v1");
        assert_eq!(doc["error"]["class"], "InvalidInput");
        assert_eq!(doc["error"]["code"], "unauthorized");
        assert!(doc["error"].get("job_id").is_none());
    }

    #[test]
    fn http_status_follows_class_and_code() {
        assert_eq!(ApiError::unauthorized().http_status(), 401);
        assert_eq!(ApiError::forbidden().http_status(), 403);
        assert_eq!(ApiError::not_found("job").http_status(), 404);
        assert_eq!(ApiError::bad_request().http_status(), 400);
        assert_eq!(ApiError::unsupported("x", "y").http_status(), 501);
        assert_eq!(ApiError::exhausted("busy", "y").http_status(), 429);
        assert_eq!(ApiError::failure("locked", "y").http_status(), 503);
        assert_eq!(ApiError::failure("x", "y").http_status(), 500);
        assert_eq!(ApiError::cancelled("x", "y").http_status(), 409);
        assert_eq!(ApiError::invalid("approved_locked", "y").http_status(), 409);
        assert_eq!(
            ApiError::invalid("approve_requires_human", "y").http_status(),
            403
        );
        assert_eq!(
            ApiError::exhausted("unlock_rate_limited", "y").http_status(),
            429
        );
        assert_eq!(
            ApiError::invalid("checksum_mismatch", "y").http_status(),
            422
        );
    }

    #[test]
    fn requests_reject_unknown_fields() {
        let bad = serde_json::from_str::<SpeechRequest>(r#"{"model":"m","input":"i","loud":1}"#);
        assert!(bad.is_err());
        let ok = serde_json::from_str::<SpeechRequest>(
            r#"{"model":"m","input":"i","async":true,"response_format":"wav"}"#,
        )
        .unwrap();
        assert_eq!(ok.run_async, Some(true));
    }

    #[test]
    fn job_state_names_match_the_cli() {
        assert_eq!(
            state_parts(JobState::Failed { retryable: true }),
            ("failed", Some(true))
        );
        assert_eq!(state_parts(JobState::Completed), ("completed", None));
        assert!(is_resting(JobState::Paused));
        assert!(!is_resting(JobState::Running));
        assert!(!is_resting(JobState::Cancelling));
    }
}
