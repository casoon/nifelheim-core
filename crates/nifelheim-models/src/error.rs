/// Errors of the models crate. Messages never contain user text or audio (NFR-08).
#[derive(Debug, thiserror::Error)]
pub enum ModelError {
    #[error("i/o error: {0}")]
    Io(#[from] std::io::Error),
    #[error("http error: {0}")]
    Http(#[from] reqwest::Error),
    #[error("unexpected http status {0}")]
    HttpStatus(u16),
    #[error("server sent an unusable range response")]
    BadRange,
    #[error("manifest json: {0}")]
    Json(#[from] serde_json::Error),
    #[error("unsupported manifest schema version {0}")]
    UnsupportedSchema(u32),
    #[error("invalid manifest: {0}")]
    InvalidManifest(&'static str),
    #[error("unknown model id")]
    UnknownModel,
    #[error("checksum mismatch for {path}")]
    ChecksumMismatch { path: String },
    #[error("size mismatch for {path}")]
    SizeMismatch { path: String },
    #[error("no known checksum for {path}: cannot verify")]
    UnverifiableFile { path: String },
    #[error("model snapshot contains an unexpected entry")]
    UnexpectedFile,
    #[error("model file missing: {path}")]
    MissingFile { path: String },
}
