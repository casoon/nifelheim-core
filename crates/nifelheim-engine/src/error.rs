use nifelheim_domain::ErrorClass;

const MAX_CODE_LEN: usize = 64;

/// Engine error: a coarse class plus a short machine-readable code (`[a-z0-9_]`, <= 64 chars).
/// Never carries user text or audio data (NFR-08).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("engine error ({class:?}): {code}")]
pub struct EngineError {
    class: ErrorClass,
    code: String,
}

impl EngineError {
    pub fn new(class: ErrorClass, code: &'static str) -> Self {
        Self {
            class,
            code: code.to_owned(),
        }
    }

    /// Builds an error from an untrusted wire code; anything outside the code charset is replaced.
    pub(crate) fn from_wire(class: ErrorClass, code: &str) -> Self {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wire_code_is_sanitized() {
        let ok = EngineError::from_wire(ErrorClass::WorkerFailure, "out_of_memory");
        assert_eq!(ok.code(), "out_of_memory");
        for bad in ["", "Has Space", "a;b", &"a".repeat(65)] {
            assert_eq!(
                EngineError::from_wire(ErrorClass::InvalidInput, bad).code(),
                "invalid_code"
            );
        }
    }

    #[test]
    fn retryable_follows_class() {
        assert!(EngineError::worker("x").retryable());
        assert!(!EngineError::new(ErrorClass::Cancelled, "x").retryable());
    }
}
