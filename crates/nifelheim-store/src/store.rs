use std::{
    fs::{File, OpenOptions, TryLockError},
    path::{Path, PathBuf},
};

use sqlx::{
    SqlitePool,
    sqlite::{SqliteConnectOptions, SqlitePoolOptions},
};

use crate::{
    StoreError,
    migrate::{self, MIGRATIONS, MigrationReport},
};

/// File name of the database inside the data directory.
pub const DB_FILE: &str = "nifelheim.db";
/// File the store takes its exclusive lock on inside the data directory.
pub const LOCK_FILE: &str = "nifelheim.lock";

/// Handle to the application database. Holds the exclusive write lock for its lifetime,
/// so at most one core process writes (S. 34); a second `open` fails with [`StoreError::Locked`].
#[derive(Debug)]
pub struct Store {
    pub(crate) pool: SqlitePool,
    db_path: PathBuf,
    migration: MigrationReport,
    _lock: File,
}

pub(crate) fn connect_options(db_path: &Path) -> SqliteConnectOptions {
    SqliteConnectOptions::new()
        .filename(db_path)
        .create_if_missing(true)
        .foreign_keys(true)
        .busy_timeout(std::time::Duration::from_secs(5))
}

impl Store {
    /// Opens (creating if needed) the store in `dir`, takes the write lock and migrates
    /// the schema, backing up an existing database first (NFR-06).
    pub async fn open(dir: impl AsRef<Path>) -> Result<Self, StoreError> {
        Self::open_with(dir.as_ref(), MIGRATIONS).await
    }

    pub(crate) async fn open_with(dir: &Path, migrations: &[&str]) -> Result<Self, StoreError> {
        tokio::fs::create_dir_all(dir).await?;
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(dir.join(LOCK_FILE))?;
        lock.try_lock().map_err(|e| match e {
            TryLockError::WouldBlock => StoreError::Locked,
            TryLockError::Error(e) => e.into(),
        })?;

        let db_path = dir.join(DB_FILE);
        let migration = migrate::run(&db_path, migrations).await?;
        let pool = SqlitePoolOptions::new()
            .max_connections(4)
            .connect_with(connect_options(&db_path))
            .await?;
        Ok(Self {
            pool,
            db_path,
            migration,
            _lock: lock,
        })
    }

    /// Path of the database file.
    pub fn db_path(&self) -> &Path {
        &self.db_path
    }

    /// Result of the migration performed by `open` (version change and backup path).
    pub fn migration_report(&self) -> &MigrationReport {
        &self.migration
    }

    /// Current schema version of the open database.
    pub async fn schema_version(&self) -> Result<u32, StoreError> {
        let v: i64 = sqlx::query_scalar("PRAGMA user_version")
            .fetch_one(&self.pool)
            .await?;
        u32::try_from(v).map_err(|_| StoreError::Corrupt("schema version"))
    }

    /// Closes the pool and releases the write lock.
    pub async fn close(self) {
        self.pool.close().await;
    }
}
