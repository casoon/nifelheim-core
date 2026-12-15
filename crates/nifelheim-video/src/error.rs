use std::path::{Path, PathBuf};

use nifelheim_audio::AudioError;
use nifelheim_domain::ErrorClass;
use nifelheim_transcribe::TranscribeError;

const MAX_CODE_LEN: usize = 64;

/// Where an error happened, for the person at the command line: the line (or entry) of a
/// script, a short reason code, the path of the file concerned. Never script text. The path is
/// not part of `Display` or `Debug`; only the adapter that talks to the user prints it.
#[derive(Clone, PartialEq, Eq, Default)]
pub struct ErrorDetail {
    /// 1-based line of the script file.
    pub line: Option<u32>,
    /// 1-based number of the script entry (segment), where no line is known.
    pub entry: Option<u32>,
    /// Short reason, `[a-z0-9_]` (or the kind of an I/O error).
    pub reason: Option<String>,
    pub path: Option<PathBuf>,
}

impl std::fmt::Debug for ErrorDetail {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ErrorDetail")
            .field("line", &self.line)
            .field("entry", &self.entry)
            .field("reason", &self.reason)
            .finish_non_exhaustive()
    }
}

/// Error of the video crate: a coarse class and a short machine-readable code (`[a-z0-9_]`).
/// Never carries script text or audio (NFR-08); where it happened (line, reason, path) is in
/// [`ErrorDetail`], kept out of `Display` and `Debug` for the path.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("video error ({class:?}): {code}")]
pub struct VideoError {
    class: ErrorClass,
    code: String,
    detail: Option<Box<ErrorDetail>>,
}

impl VideoError {
    pub fn new(class: ErrorClass, code: &str) -> Self {
        let ok = !code.is_empty()
            && code.len() <= MAX_CODE_LEN
            && code
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_');
        Self {
            class,
            code: if ok { code } else { "invalid_code" }.to_owned(),
            detail: None,
        }
    }

    fn detail_mut(&mut self) -> &mut ErrorDetail {
        self.detail.get_or_insert_with(Default::default)
    }

    /// The error with the script line and a reason code.
    pub fn at_line(mut self, line: usize, reason: &str) -> Self {
        let d = self.detail_mut();
        d.line = u32::try_from(line).ok();
        d.reason = Some(reason.to_owned());
        self
    }

    /// The error with the number of the script entry and a reason code.
    pub fn at_entry(mut self, entry: usize, reason: &str) -> Self {
        let d = self.detail_mut();
        d.entry = u32::try_from(entry).ok().filter(|n| *n > 0);
        d.reason = Some(reason.to_owned());
        self
    }

    /// The error with the file it concerns (kept if one is set already).
    pub fn with_path(mut self, path: &Path) -> Self {
        let d = self.detail_mut();
        if d.path.is_none() {
            d.path = Some(path.to_owned());
        }
        self
    }

    /// An I/O error on `path`: code `io_error`, the kind of the error as reason.
    pub fn io_at(path: &Path, e: &std::io::Error) -> Self {
        let mut err = Self::failure(codes::IO_ERROR).with_path(path);
        let d = err.detail_mut();
        d.reason = Some(format!("{:?}", e.kind()));
        err
    }

    pub fn detail(&self) -> Option<&ErrorDetail> {
        self.detail.as_deref()
    }

    pub fn invalid(code: &str) -> Self {
        Self::new(ErrorClass::InvalidInput, code)
    }

    pub fn failure(code: &str) -> Self {
        Self::new(ErrorClass::WorkerFailure, code)
    }

    pub fn class(&self) -> ErrorClass {
        self.class
    }

    pub fn code(&self) -> &str {
        &self.code
    }

    pub fn retryable(&self) -> bool {
        self.class.retryable()
    }
}

impl From<AudioError> for VideoError {
    fn from(e: AudioError) -> Self {
        match e {
            AudioError::EncoderMissing => Self::failure(codes::ENCODER_MISSING),
            AudioError::Invalid(_) | AudioError::Unsupported => Self::invalid(codes::AUDIO_INVALID),
            AudioError::Io(_) => Self::failure(codes::IO_ERROR),
            _ => Self::failure(codes::AUDIO_FAILED),
        }
    }
}

impl From<TranscribeError> for VideoError {
    fn from(e: TranscribeError) -> Self {
        Self::new(e.class(), e.code())
    }
}

impl From<std::io::Error> for VideoError {
    fn from(_: std::io::Error) -> Self {
        Self::failure(codes::IO_ERROR)
    }
}

/// Codes this crate produces itself.
pub mod codes {
    pub const BINARY_MISSING: &str = "binary_missing";
    pub const ENCODER_MISSING: &str = "encoder_missing";
    pub const MEDIA_MISSING: &str = "media_missing";
    pub const MEDIA_UNREADABLE: &str = "media_unreadable";
    pub const MEDIA_CHANGED: &str = "media_changed";
    pub const CONTAINER_UNSUPPORTED: &str = "container_unsupported";
    pub const CODEC_UNSUPPORTED: &str = "codec_unsupported";
    pub const NO_VIDEO_STREAM: &str = "no_video_stream";
    pub const NO_AUDIO_STREAM: &str = "no_audio_stream";
    pub const DURATION_UNKNOWN: &str = "duration_unknown";
    pub const PROJECT_INVALID: &str = "project_invalid";
    pub const PROJECT_TOO_NEW: &str = "project_too_new";
    pub const PROJECT_MISSING: &str = "project_missing";
    pub const SCRIPT_INVALID: &str = "script_invalid";
    pub const SCRIPT_TOO_LARGE: &str = "script_too_large";
    pub const UNKNOWN_TRACK: &str = "unknown_track";
    pub const UNKNOWN_SEGMENT: &str = "unknown_segment";
    pub const UNKNOWN_SPEAKER: &str = "unknown_speaker";
    pub const UNKNOWN_REVIEW: &str = "unknown_review";
    pub const UNKNOWN_PROPOSAL: &str = "unknown_proposal";
    pub const TRACK_EXISTS: &str = "track_exists";
    pub const INVALID_LANGUAGE: &str = "invalid_language";
    pub const INVALID_TIME: &str = "invalid_time";
    pub const ORDER: &str = "order";
    pub const TEXT_EMPTY: &str = "text_empty";
    pub const TEXT_TOO_LONG: &str = "text_too_long";
    pub const INVALID_ID: &str = "invalid_id";
    pub const DUPLICATE_ID: &str = "duplicate_id";
    pub const RETIME_LIMIT: &str = "retime_limit";
    pub const NO_RETIME: &str = "no_retime";
    pub const SPEECH_MISSING: &str = "speech_missing";
    pub const STALE_RESULT: &str = "stale_result";
    pub const CONSENT_REQUIRED: &str = "consent_required";
    pub const TRANSLATION_FAILED: &str = "translation_failed";
    pub const PLAN_BLOCKED: &str = "plan_blocked";
    pub const RATE_MISMATCH: &str = "rate_mismatch";
    pub const SUBTITLES_INVALID: &str = "subtitles_invalid";
    pub const EXPORT_INVALID: &str = "export_invalid";
    pub const REQUEST_INVALID: &str = "request_invalid";
    pub const AUDIO_INVALID: &str = "audio_invalid";
    pub const AUDIO_FAILED: &str = "audio_failed";
    pub const SAMPLE_RATE_INVALID: &str = "sample_rate_invalid";
    pub const IO_ERROR: &str = "io_error";
}
