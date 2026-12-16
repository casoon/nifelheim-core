use nifelheim_domain::ErrorClass;

const MAX_CODE_LEN: usize = 64;

/// Error of a transcription: a coarse class and a short machine-readable code
/// (`[a-z0-9_]`, at most 64 characters). Never carries audio, text or paths (NFR-08).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("transcribe error ({class:?}): {code}")]
pub struct TranscribeError {
    class: ErrorClass,
    code: String,
}

impl TranscribeError {
    pub fn new(class: ErrorClass, code: &'static str) -> Self {
        Self {
            class,
            code: code.to_owned(),
        }
    }

    /// From an untrusted wire code; anything outside the code charset is replaced.
    pub fn from_wire(class: ErrorClass, code: &str) -> Self {
        let ok = !code.is_empty()
            && code.len() <= MAX_CODE_LEN
            && code
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_');
        Self {
            class,
            code: if ok { code } else { "invalid_code" }.to_owned(),
        }
    }

    pub(crate) fn invalid(code: &'static str) -> Self {
        Self::new(ErrorClass::InvalidInput, code)
    }

    pub(crate) fn worker(code: &'static str) -> Self {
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

/// Codes this crate produces itself. Workers may send others (sanitized).
pub mod codes {
    /// The model file is not on disk. Nothing is downloaded.
    pub const MODEL_MISSING: &str = "model_missing";
    /// The recognizer program was not found.
    pub const BINARY_MISSING: &str = "binary_missing";
    pub const AUDIO_MISSING: &str = "audio_missing";
    pub const AUDIO_UNSUPPORTED: &str = "audio_unsupported";
    pub const LANGUAGE_UNSUPPORTED: &str = "language_unsupported";
    pub const TIMEOUT: &str = "timeout";
    pub const WORKER_FAILED: &str = "worker_failed";
    pub const OUTPUT_INVALID: &str = "output_invalid";
    pub const PROTOCOL: &str = "protocol_error";
    /// `ffmpeg`, needed to cut long audio at pauses, was not found.
    pub const FFMPEG_MISSING: &str = "ffmpeg_missing";
    /// Finding pauses in or cutting the audio failed.
    pub const SEGMENT_FAILED: &str = "segment_failed";
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wire_code_is_sanitized() {
        assert_eq!(
            TranscribeError::from_wire(ErrorClass::WorkerFailure, "model_missing").code(),
            "model_missing"
        );
        for bad in ["", "Has Space", "a;b", &"a".repeat(65)] {
            assert_eq!(
                TranscribeError::from_wire(ErrorClass::InvalidInput, bad).code(),
                "invalid_code"
            );
        }
    }
}
