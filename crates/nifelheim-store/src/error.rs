use nifelheim_domain::DomainError;

/// Store error. Display strings are static: no user text, paths or audio (NFR-08).
#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("database error")]
    Database(#[from] sqlx::Error),
    #[error("i/o error: {0:?}")]
    Io(std::io::ErrorKind),
    #[error("another nifelheim core process holds the write lock")]
    Locked,
    #[error("database schema v{found} is newer than supported v{supported}")]
    SchemaTooNew { found: u32, supported: u32 },
    #[error("{0} not found")]
    NotFound(&'static str),
    #[error("job was modified concurrently (version mismatch)")]
    VersionConflict,
    #[error("invalid value: {0}")]
    InvalidValue(&'static str),
    #[error("stored data is corrupt: {0}")]
    Corrupt(&'static str),
    #[error(transparent)]
    Domain(#[from] DomainError),
}

impl From<std::io::Error> for StoreError {
    fn from(e: std::io::Error) -> Self {
        Self::Io(e.kind())
    }
}
