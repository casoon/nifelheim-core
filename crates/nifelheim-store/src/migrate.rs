use std::path::{Path, PathBuf};

use sqlx::{Connection, SqliteConnection};

use crate::{StoreError, now_ms};

/// Embedded, ordered migrations; index + 1 is the schema version (`PRAGMA user_version`).
pub(crate) const MIGRATIONS: &[&str] = &[
    include_str!("../migrations/0001_init.sql"),
    include_str!("../migrations/0002_job_error_class.sql"),
];

/// Schema version produced by the embedded migrations.
pub const LATEST_SCHEMA_VERSION: u32 = MIGRATIONS.len() as u32;

/// Outcome of a migration run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MigrationReport {
    pub from_version: u32,
    pub to_version: u32,
    /// Backup taken before migrating an existing database; `None` for fresh databases
    /// and when nothing was pending.
    pub backup: Option<PathBuf>,
}

pub(crate) async fn run(
    db_path: &Path,
    migrations: &[&str],
) -> Result<MigrationReport, StoreError> {
    let mut conn = SqliteConnection::connect_with(&super::store::connect_options(db_path)).await?;
    let from: i64 = sqlx::query_scalar("PRAGMA user_version")
        .fetch_one(&mut conn)
        .await?;
    let from = u32::try_from(from).map_err(|_| StoreError::Corrupt("schema version"))?;
    let latest = migrations.len() as u32;
    if from > latest {
        return Err(StoreError::SchemaTooNew {
            found: from,
            supported: latest,
        });
    }

    let mut backup = None;
    if from > 0 && from < latest {
        let target = backup_path(db_path, from, latest);
        sqlx::query("VACUUM INTO ?1")
            .bind(target.to_string_lossy().into_owned())
            .execute(&mut conn)
            .await?;
        backup = Some(target);
    }

    if from < latest {
        let mut tx = conn.begin().await?;
        for (idx, sql) in migrations.iter().enumerate().skip(from as usize) {
            // Migrations are compiled-in constants, never user input.
            sqlx::raw_sql(sqlx::AssertSqlSafe(*sql))
                .execute(&mut *tx)
                .await?;
            // `idx` is a loop counter, not external input.
            sqlx::query(sqlx::AssertSqlSafe(format!(
                "PRAGMA user_version = {}",
                idx + 1
            )))
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
    }
    conn.close().await?;

    Ok(MigrationReport {
        from_version: from,
        to_version: latest,
        backup,
    })
}

fn backup_path(db_path: &Path, from: u32, to: u32) -> PathBuf {
    let mut name = db_path.file_name().unwrap_or_default().to_os_string();
    name.push(format!(".bak-v{from}-to-v{to}-{}", now_ms()));
    db_path.with_file_name(name)
}
