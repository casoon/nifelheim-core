use serde::{Deserialize, Serialize};

use crate::{job::JobState, path::PathError};

/// A feature an engine or model may support.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Capability {
    Tts,
    VoiceCloning,
    VoiceDesign,
    /// Built-in speakers of the model itself (manifest `fixed_voices`, ADR 0020).
    FixedVoice,
    /// Delivery direction as an inline cue in the text (ONML standard style and intensity,
    /// protocol v5): the model takes it from the request, not from a voice description.
    StylePrompt,
    VoiceConversion,
    Asr,
    Streaming,
}

/// Coarse error classification shared by all adapters (CLI, REST, MCP, GUI).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorClass {
    InvalidInput,
    UnsupportedCapability,
    ResourceExhausted,
    WorkerFailure,
    Cancelled,
}

impl ErrorClass {
    /// Whether retrying the same operation can reasonably succeed.
    pub const fn retryable(self) -> bool {
        matches!(self, Self::ResourceExhausted | Self::WorkerFailure)
    }
}

/// Domain error. Messages are static or enum-derived only: never user text or audio (NFR-08).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum DomainError {
    #[error("invalid input: {0}")]
    InvalidInput(&'static str),
    #[error("invalid path: {0}")]
    InvalidPath(#[from] PathError),
    #[error("illegal job state transition from {from:?} to {to:?}")]
    IllegalTransition { from: JobState, to: JobState },
    #[error("unsupported capability: {0:?}")]
    UnsupportedCapability(Capability),
    #[error("resource exhausted: {0}")]
    ResourceExhausted(&'static str),
    #[error("worker failure")]
    WorkerFailure,
    #[error("cancelled")]
    Cancelled,
}

impl DomainError {
    /// Classification of this error.
    pub const fn class(&self) -> ErrorClass {
        match self {
            Self::InvalidInput(_) | Self::InvalidPath(_) | Self::IllegalTransition { .. } => {
                ErrorClass::InvalidInput
            }
            Self::UnsupportedCapability(_) => ErrorClass::UnsupportedCapability,
            Self::ResourceExhausted(_) => ErrorClass::ResourceExhausted,
            Self::WorkerFailure => ErrorClass::WorkerFailure,
            Self::Cancelled => ErrorClass::Cancelled,
        }
    }

    /// Whether a retry can reasonably succeed.
    pub const fn retryable(&self) -> bool {
        self.class().retryable()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retryable_rule() {
        let cases = [
            (
                DomainError::InvalidInput("x"),
                ErrorClass::InvalidInput,
                false,
            ),
            (
                DomainError::InvalidPath(PathError::Empty),
                ErrorClass::InvalidInput,
                false,
            ),
            (
                DomainError::UnsupportedCapability(Capability::VoiceCloning),
                ErrorClass::UnsupportedCapability,
                false,
            ),
            (
                DomainError::ResourceExhausted("ram"),
                ErrorClass::ResourceExhausted,
                true,
            ),
            (DomainError::WorkerFailure, ErrorClass::WorkerFailure, true),
            (DomainError::Cancelled, ErrorClass::Cancelled, false),
        ];
        for (err, class, retryable) in cases {
            assert_eq!(err.class(), class);
            assert_eq!(err.retryable(), retryable);
            assert_eq!(class.retryable(), retryable);
        }
    }

    #[test]
    fn illegal_transition_is_invalid_input() {
        let err = DomainError::IllegalTransition {
            from: JobState::Completed,
            to: JobState::Running,
        };
        assert_eq!(err.class(), ErrorClass::InvalidInput);
        assert!(!err.retryable());
    }
}
