//! Errors. Display strings are static: never manuscript text, paths or names (NFR-08).

use nifelheim_project::ProjectError;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CastingError {
    #[error("i/o error: {0:?}")]
    Io(std::io::ErrorKind),
    #[error("casting is invalid: {0}")]
    Invalid(&'static str),
    #[error("casting.json v{found} is newer than supported v{supported}")]
    TooNew { found: u32, supported: u32 },
}

impl CastingError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::Io(_) => "casting_io",
            Self::Invalid(_) => "casting_invalid",
            Self::TooNew { .. } => "casting_too_new",
        }
    }
}

impl From<std::io::Error> for CastingError {
    fn from(e: std::io::Error) -> Self {
        Self::Io(e.kind())
    }
}

impl From<ProjectError> for CastingError {
    fn from(e: ProjectError) -> Self {
        match e {
            ProjectError::Io(kind) => Self::Io(kind),
            _ => Self::Invalid("write"),
        }
    }
}

/// Errors of the render state (`audiobook/state.json`, segment assets). Static strings only.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum BookError {
    #[error("i/o error: {0:?}")]
    Io(std::io::ErrorKind),
    #[error("audiobook state is invalid: {0}")]
    Invalid(&'static str),
    #[error("audiobook state v{found} is newer than supported v{supported}")]
    TooNew { found: u32, supported: u32 },
    #[error("no such segment or version")]
    NotFound,
    /// The release of a segment would be overwritten without explicit permission.
    #[error("segment is approved")]
    Approved,
}

impl BookError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::Io(_) => "book_io",
            Self::Invalid(_) => "book_invalid",
            Self::TooNew { .. } => "book_too_new",
            Self::NotFound => "book_not_found",
            Self::Approved => "segment_approved",
        }
    }
}

impl From<std::io::Error> for BookError {
    fn from(e: std::io::Error) -> Self {
        Self::Io(e.kind())
    }
}

impl From<ProjectError> for BookError {
    fn from(e: ProjectError) -> Self {
        match e {
            ProjectError::Io(kind) => Self::Io(kind),
            _ => Self::Invalid("write"),
        }
    }
}

impl From<nifelheim_audio::AudioError> for BookError {
    fn from(e: nifelheim_audio::AudioError) -> Self {
        match e {
            nifelheim_audio::AudioError::Io(kind) => Self::Io(kind),
            _ => Self::Invalid("audio"),
        }
    }
}
