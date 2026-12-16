use nifelheim_audio::AudioError;
use nifelheim_audiobook::{Blocker, BookError, CastingError, dialog::DialogError};
use nifelheim_domain::{Capability, DomainError, ErrorClass, JobState, PathError};
use nifelheim_engine::EngineError;
use nifelheim_models::{CompatReason, ModelError};
use nifelheim_project::{ImportError, ProjectError};
use nifelheim_store::StoreError;
use nifelheim_transcribe::TranscribeError;

use crate::voices::VoiceBlock;

/// Why a fixed voice (built-in speaker, ADR 0020) selection is refused. Static messages only.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum FixedVoiceError {
    /// `voice` (library profile) and `fixed_voice` are mutually exclusive.
    #[error("voice and fixed_voice are mutually exclusive")]
    Conflict,
    /// The model has no speaker with this id.
    #[error("the model has no such fixed voice")]
    Unknown,
    /// The model has fixed voices but no default, and the job named none.
    #[error("the model needs an explicit fixed voice")]
    Required,
    /// The speaker's provenance is unknown; blocked in commercial mode.
    #[error("fixed voice provenance is unknown; blocked in commercial mode")]
    BlockedProvenance,
}

impl FixedVoiceError {
    /// Short machine-readable code.
    pub const fn code(self) -> &'static str {
        match self {
            Self::Conflict => "voice_conflict",
            Self::Unknown => "fixed_voice_unknown",
            Self::Required => "fixed_voice_required",
            Self::BlockedProvenance => "fixed_voice_blocked_provenance",
        }
    }
}

/// Core error. Display strings are static or enum-derived: never user text, paths or audio (NFR-08).
#[derive(Debug, thiserror::Error)]
pub enum CoreError {
    #[error("another nifelheim core process uses this data directory")]
    Locked,
    #[error("store error: {0}")]
    Store(StoreError),
    #[error("model error: {0}")]
    Model(#[from] ModelError),
    #[error(transparent)]
    Domain(#[from] DomainError),
    #[error(transparent)]
    Engine(#[from] EngineError),
    #[error("audio error: {0}")]
    Audio(#[from] AudioError),
    #[error("i/o error: {0:?}")]
    Io(std::io::ErrorKind),
    #[error("invalid input: {0}")]
    InvalidInput(&'static str),
    #[error("{0} not found")]
    NotFound(&'static str),
    #[error("project.json schema v{found} is newer than supported v{supported}")]
    ProjectTooNew { found: u32, supported: u32 },
    #[error("project.json is invalid: {0}")]
    ProjectInvalid(&'static str),
    #[error(transparent)]
    Import(#[from] ImportError),
    #[error("manuscript: {0}")]
    Manuscript(&'static str),
    #[error("model blocked: {0}")]
    ModelBlocked(CompatReason),
    /// The chosen model lacks a capability the job requires (clone, voice design).
    #[error("model {model_id} does not support {capability:?}")]
    UnsupportedCapability {
        model_id: String,
        capability: Capability,
    },
    #[error("fixed voice: {0}")]
    FixedVoice(FixedVoiceError),
    #[error("voice profile is invalid: {0}")]
    VoiceInvalid(&'static str),
    /// A person has not accepted the current terms of use (ADR 0024).
    #[error("the terms of use are not accepted")]
    TermsNotAccepted,
    #[error("voice is blocked for production: {0}")]
    VoiceBlocked(VoiceBlock),
    #[error(transparent)]
    Casting(#[from] CastingError),
    #[error(transparent)]
    Book(#[from] BookError),
    #[error(transparent)]
    Dialog(#[from] DialogError),
    /// The replacement workflow needs the notice acknowledged first (`VC-03`).
    #[error("the notice must be acknowledged first: {0}")]
    NoticeRequired(&'static str),
    /// The casting check has open findings: nothing is rendered or exported.
    #[error("casting has {0} open finding(s)")]
    PlanBlocked(usize),
    /// The standard export refuses unchecked, outdated or faulty segments (AUD-05).
    #[error("export blocked by {} segment(s)", .0.len())]
    ExportBlocked(Vec<Blocker>),
    /// The book check found errors that nobody released (ADR 0028). Finding keys only
    /// (`<rule>@<scope>`), at most 50.
    #[error("{} check finding(s) block the export", .0.len())]
    CheckBlocked(Vec<String>),
    /// A check profile file is unusable; the reason is the profile error code.
    #[error("check profile: {0}")]
    CheckProfile(&'static str),
    #[error(transparent)]
    Transcribe(#[from] TranscribeError),
    /// An agent tried to change approved parts that are locked (ADR 0021). Ids only, at most
    /// 20; `count` is the number of parts.
    #[error("{count} approved part(s) are locked")]
    ApprovedLocked { parts: Vec<String>, count: usize },
    /// What only a person decides: `approve`, `adopt` (released parts of a manuscript
    /// correction) or `setting`.
    #[error("only a person may do this: {0}")]
    HumanRequired(&'static str),
    /// An agent lifted the lock too often (`client`) or lifted it for the whole work twice
    /// within the hour (`all`).
    #[error("too many lock lifts: {0}")]
    UnlockRateLimited(&'static str),
    /// The output folder of an export is unusable; the reason is `not_absolute`, `missing`,
    /// `not_a_directory`, `system_folder` or `not_writable`.
    #[error("output folder: {0}")]
    OutputDir(&'static str),
    /// Files of an export exist in the output folder and may not be replaced. Names only, at
    /// most 20.
    #[error("{} file(s) exist in the output folder", .files.len())]
    OutputExists { files: Vec<String> },
    #[error("another job is already running")]
    Busy,
    #[error("operation not allowed in job state {0:?}")]
    IllegalState(JobState),
    #[error("retry limit reached")]
    RetryLimit,
}

impl CoreError {
    /// Coarse classification for adapters (CLI, REST, MCP, GUI).
    pub fn class(&self) -> ErrorClass {
        match self {
            Self::Domain(e) => e.class(),
            Self::UnsupportedCapability { .. } => ErrorClass::UnsupportedCapability,
            Self::Engine(e) => e.class(),
            Self::Busy | Self::UnlockRateLimited(_) => ErrorClass::ResourceExhausted,
            Self::ModelBlocked(
                CompatReason::InsufficientAvailableMemory { .. } | CompatReason::TightMemory { .. },
            ) => ErrorClass::ResourceExhausted,
            Self::Transcribe(e) => e.class(),
            Self::Casting(CastingError::Io(_))
            | Self::Book(BookError::Io(_))
            | Self::Locked
            | Self::Store(_)
            | Self::Audio(_)
            | Self::Io(_) => ErrorClass::WorkerFailure,
            _ => ErrorClass::InvalidInput,
        }
    }

    /// Short machine-readable code for events and logs.
    pub fn code(&self) -> String {
        match self {
            Self::Locked => "locked".into(),
            Self::Store(_) => "store_error".into(),
            Self::Model(e) => crate::models::model_error_code(e).into(),
            Self::Domain(_) => "domain_error".into(),
            Self::Engine(e) => e.code().to_owned(),
            Self::Audio(AudioError::EncoderMissing) => "encoder_missing".into(),
            Self::Audio(_) => "audio_error".into(),
            Self::Io(_) => "io_error".into(),
            Self::InvalidInput(_) => "invalid_input".into(),
            Self::NotFound(_) => "not_found".into(),
            Self::ProjectTooNew { .. } | Self::ProjectInvalid(_) => "project_invalid".into(),
            Self::Import(e) => e.code().into(),
            Self::Manuscript(_) => "manuscript_invalid".into(),
            Self::ModelBlocked(_) => "model_blocked".into(),
            Self::UnsupportedCapability { .. } => "unsupported_capability".into(),
            Self::VoiceInvalid(_) => "voice_invalid".into(),
            Self::FixedVoice(e) => e.code().into(),
            Self::Casting(e) => e.code().into(),
            Self::Book(e) => e.code().into(),
            Self::Dialog(e) => e.code.as_str().into(),
            Self::NoticeRequired(_) => "notice_required".into(),
            Self::PlanBlocked(_) => "plan_findings".into(),
            Self::ExportBlocked(_) => "export_blocked".into(),
            Self::CheckBlocked(_) => "check_blocked".into(),
            Self::CheckProfile(code) => (*code).into(),
            Self::Transcribe(e) => e.code().to_owned(),
            Self::TermsNotAccepted => "terms_not_accepted".into(),
            Self::VoiceBlocked(b) => format!("voice_blocked_{}", b.code()),
            Self::ApprovedLocked { .. } => "approved_locked".into(),
            Self::HumanRequired(what) => format!("{what}_requires_human"),
            Self::UnlockRateLimited(_) => "unlock_rate_limited".into(),
            Self::OutputDir(why) => format!("output_dir_{why}"),
            Self::OutputExists { .. } => "output_exists".into(),
            Self::Busy => "busy".into(),
            Self::IllegalState(_) => "illegal_state".into(),
            Self::RetryLimit => "retry_limit".into(),
        }
    }
}

impl From<StoreError> for CoreError {
    fn from(e: StoreError) -> Self {
        match e {
            StoreError::Locked => Self::Locked,
            StoreError::NotFound(what) => Self::NotFound(what),
            other => Self::Store(other),
        }
    }
}

impl From<ProjectError> for CoreError {
    fn from(e: ProjectError) -> Self {
        match e {
            ProjectError::Io(kind) => Self::Io(kind),
            ProjectError::InvalidInput(what) => Self::InvalidInput(what),
            ProjectError::TooNew { found, supported } => Self::ProjectTooNew { found, supported },
            ProjectError::Invalid(what) => Self::ProjectInvalid(what),
            ProjectError::Import(e) => Self::Import(e),
            ProjectError::Manuscript(what)
            | ProjectError::SourceMap(what)
            | ProjectError::Bible(what) => Self::Manuscript(what),
        }
    }
}

impl From<std::io::Error> for CoreError {
    fn from(e: std::io::Error) -> Self {
        Self::Io(e.kind())
    }
}

impl From<PathError> for CoreError {
    fn from(e: PathError) -> Self {
        Self::Domain(e.into())
    }
}
