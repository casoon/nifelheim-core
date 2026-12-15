//! SQLite persistence for nifelheim: versioned migrations with automatic backup (NFR-06),
//! transactional job and asset repositories, the project index, crash recovery and an
//! exclusive single-writer lock. Errors and logs never contain user text or audio (NFR-08).

mod assets;
mod error;
mod jobs;
mod migrate;
mod projects;
mod store;
#[cfg(test)]
mod tests;

pub use assets::{Asset, NewAsset, Sha256Hex};
pub use error::StoreError;
pub use jobs::{Job, NewJob, RecoveryPolicy, RecoveryReport};
pub use migrate::{LATEST_SCHEMA_VERSION, MigrationReport};
pub use projects::{NewProject, ProjectRecord};
pub use store::{DB_FILE, LOCK_FILE, Store};

pub(crate) fn now_ms() -> i64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}
