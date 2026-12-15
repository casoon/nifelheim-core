use nifelheim_domain::{AssetId, JobId, ProjectId, SafePath};
use sqlx::{Row, sqlite::SqliteRow};

use crate::{Store, StoreError, now_ms, projects::parse_id};

/// Lowercase hex SHA-256 digest (64 characters).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Sha256Hex(String);

impl Sha256Hex {
    pub fn new(s: impl Into<String>) -> Result<Self, StoreError> {
        let s = s.into();
        if s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
            Ok(Self(s))
        } else {
            Err(StoreError::InvalidValue("sha256"))
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// A confirmed asset: the file was fully written and atomically moved into place
/// before it is registered here, so recovery keeps every row (JOB-03).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Asset {
    pub id: AssetId,
    pub project_id: ProjectId,
    pub job_id: Option<JobId>,
    /// Path relative to the project directory.
    pub rel_path: SafePath,
    pub sha256: Sha256Hex,
    pub size_bytes: u64,
    pub created_at_ms: i64,
}

/// Input for [`Store::register_asset`].
#[derive(Debug, Clone)]
pub struct NewAsset {
    pub project_id: ProjectId,
    pub job_id: Option<JobId>,
    pub rel_path: SafePath,
    pub sha256: Sha256Hex,
    pub size_bytes: u64,
}

fn from_row(r: &SqliteRow) -> Result<Asset, StoreError> {
    Ok(Asset {
        id: parse_id(r.get::<&str, _>("id"))?,
        project_id: parse_id(r.get::<&str, _>("project_id"))?,
        job_id: r
            .get::<Option<&str>, _>("job_id")
            .map(parse_id)
            .transpose()?,
        rel_path: SafePath::new(r.get::<String, _>("rel_path"))
            .map_err(|_| StoreError::Corrupt("path"))?,
        sha256: Sha256Hex::new(r.get::<String, _>("sha256"))
            .map_err(|_| StoreError::Corrupt("sha256"))?,
        size_bytes: u64::try_from(r.get::<i64, _>("size_bytes"))
            .map_err(|_| StoreError::Corrupt("size"))?,
        created_at_ms: r.get("created_at"),
    })
}

impl Store {
    /// Registers a finished asset. The project and (if given) job must exist, and the
    /// path must be unused within the project.
    pub async fn register_asset(&self, new: NewAsset) -> Result<Asset, StoreError> {
        let size = i64::try_from(new.size_bytes).map_err(|_| StoreError::InvalidValue("size"))?;
        let id = AssetId::new();
        sqlx::query(
            "INSERT INTO assets (id, project_id, job_id, rel_path, sha256, size_bytes, created_at) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        )
        .bind(id.to_string())
        .bind(new.project_id.to_string())
        .bind(new.job_id.map(|j| j.to_string()))
        .bind(new.rel_path.as_str())
        .bind(new.sha256.as_str())
        .bind(size)
        .bind(now_ms())
        .execute(&self.pool)
        .await?;
        self.get_asset(id).await
    }

    pub async fn get_asset(&self, id: AssetId) -> Result<Asset, StoreError> {
        let row = sqlx::query("SELECT * FROM assets WHERE id = ?1")
            .bind(id.to_string())
            .fetch_optional(&self.pool)
            .await?
            .ok_or(StoreError::NotFound("asset"))?;
        from_row(&row)
    }

    /// Assets produced by a job, in creation order.
    pub async fn list_assets_for_job(&self, job: JobId) -> Result<Vec<Asset>, StoreError> {
        sqlx::query("SELECT * FROM assets WHERE job_id = ?1 ORDER BY created_at, id")
            .bind(job.to_string())
            .fetch_all(&self.pool)
            .await?
            .iter()
            .map(from_row)
            .collect()
    }

    /// Assets of a project, in creation order.
    pub async fn list_assets_for_project(
        &self,
        project: ProjectId,
    ) -> Result<Vec<Asset>, StoreError> {
        sqlx::query("SELECT * FROM assets WHERE project_id = ?1 ORDER BY created_at, id")
            .bind(project.to_string())
            .fetch_all(&self.pool)
            .await?
            .iter()
            .map(from_row)
            .collect()
    }
}
