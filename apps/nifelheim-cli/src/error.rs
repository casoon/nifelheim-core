//! CLI errors and exit codes. Messages are static or enum-derived: never user text or paths
//! (NFR-08).

use nifelheim_core::CoreError;
use nifelheim_domain::ErrorClass;
use nifelheim_models::ModelError;
use serde_json::json;

pub const EXIT_FAILURE: u8 = 1;
pub const EXIT_INVALID_INPUT: u8 = 3;
pub const EXIT_RESOURCES: u8 = 4;
pub const EXIT_LOCKED: u8 = 5;
pub const EXIT_INTEGRITY: u8 = 6;
pub const EXIT_CANCELLED: u8 = 7;
pub const EXIT_INTERRUPTED: u8 = 130;

#[derive(Debug)]
pub struct CliError {
    pub exit: u8,
    pub code: String,
    pub message: String,
    pub job_id: Option<String>,
}

impl CliError {
    pub fn new(exit: u8, code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            exit,
            code: code.into(),
            message: message.into(),
            job_id: None,
        }
    }

    pub fn invalid(message: impl Into<String>) -> Self {
        Self::new(EXIT_INVALID_INPUT, "invalid_input", message)
    }

    pub fn failure(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self::new(EXIT_FAILURE, code, message)
    }

    pub fn with_job(mut self, job_id: impl ToString) -> Self {
        self.job_id = Some(job_id.to_string());
        self
    }

    pub fn with_hint(mut self, hint: &str) -> Self {
        self.message = format!("{}; {hint}", self.message);
        self
    }

    /// True for a model that is missing or failed verification.
    pub fn is_integrity(&self) -> bool {
        self.exit == EXIT_INTEGRITY
    }

    pub fn report(&self, json: bool) {
        if json {
            let mut doc = json!({
                "ok": false,
                "error": {"code": self.code, "message": self.message, "exit_code": self.exit},
            });
            if let Some(id) = &self.job_id {
                doc["job_id"] = json!(id);
            }
            eprintln!("{doc}");
        } else {
            eprintln!("error: {}", self.message);
        }
    }
}

impl From<CoreError> for CliError {
    fn from(e: CoreError) -> Self {
        let exit = match &e {
            CoreError::Locked => EXIT_LOCKED,
            CoreError::Model(
                ModelError::UnexpectedFile
                | ModelError::ChecksumMismatch { .. }
                | ModelError::SizeMismatch { .. }
                | ModelError::MissingFile { .. }
                | ModelError::UnverifiableFile { .. },
            ) => EXIT_INTEGRITY,
            other => match other.class() {
                ErrorClass::InvalidInput | ErrorClass::UnsupportedCapability => EXIT_INVALID_INPUT,
                ErrorClass::ResourceExhausted => EXIT_RESOURCES,
                ErrorClass::WorkerFailure => EXIT_FAILURE,
                ErrorClass::Cancelled => EXIT_CANCELLED,
            },
        };
        // `ModelError` Display carries relative manifest file names only; keep the code and the
        // enum-derived text, never a path of the user's machine.
        let error = Self::new(exit, e.code(), e.to_string());
        if matches!(e, CoreError::TermsNotAccepted) {
            return error.with_hint(
                "read them with `nifelheim terms show`, accept with `nifelheim terms accept`",
            );
        }
        error
    }
}

impl From<ModelError> for CliError {
    fn from(e: ModelError) -> Self {
        CoreError::Model(e).into()
    }
}
