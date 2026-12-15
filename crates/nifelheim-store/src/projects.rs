use nifelheim_domain::{ProjectId, SafePath};
use sqlx::{Row, sqlite::SqliteRow};

use crate::{Store, StoreError, now_ms};

const MAX_NAME_LEN: usize = 200;

/// Project index entry; the project directory itself holds `project.json`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectRecord {
    pub id: ProjectId,
    pub name: String,
    /// Project directory relative to the workspace root.
    pub rel_path: SafePath,
    /// Version of the `project.json` format found in that directory.
    pub project_json_version: u32,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

/// Input for [`Store::register_project`].
#[derive(Debug, Clone)]
pub struct NewProject {
    pub name: String,
    pub rel_path: SafePath,
    pub project_json_version: u32,
}

pub(crate) fn parse_id<T: std::str::FromStr>(s: &str) -> Result<T, StoreError> {
    s.parse().map_err(|_| StoreError::Corrupt("identifier"))
}

fn from_row(r: &SqliteRow) -> Result<ProjectRecord, StoreError> {
    Ok(ProjectRecord {
        id: parse_id(r.get::<&str, _>("id"))?,
        name: r.get("name"),
        rel_path: SafePath::new(r.get::<String, _>("rel_path"))
            .map_err(|_| StoreError::Corrupt("path"))?,
        project_json_version: u32::try_from(r.get::<i64, _>("project_json_version"))
            .map_err(|_| StoreError::Corrupt("project.json version"))?,
        created_at_ms: r.get("created_at"),
        updated_at_ms: r.get("updated_at"),
    })
}

impl Store {
    /// Adds a project to the index.
    pub async fn register_project(&self, new: NewProject) -> Result<ProjectRecord, StoreError> {
        if new.name.trim().is_empty() || new.name.chars().count() > MAX_NAME_LEN {
            return Err(StoreError::InvalidValue("project name"));
        }
        let id = ProjectId::new();
        let now = now_ms();
        sqlx::query(
            "INSERT INTO projects (id, name, rel_path, project_json_version, created_at, updated_at) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?5)",
        )
        .bind(id.to_string())
        .bind(&new.name)
        .bind(new.rel_path.as_str())
        .bind(i64::from(new.project_json_version))
        .bind(now)
        .execute(&self.pool)
        .await?;
        self.get_project(id).await
    }

    pub async fn get_project(&self, id: ProjectId) -> Result<ProjectRecord, StoreError> {
        let row = sqlx::query("SELECT * FROM projects WHERE id = ?1")
            .bind(id.to_string())
            .fetch_optional(&self.pool)
            .await?
            .ok_or(StoreError::NotFound("project"))?;
        from_row(&row)
    }

    /// All indexed projects, oldest first.
    pub async fn list_projects(&self) -> Result<Vec<ProjectRecord>, StoreError> {
        sqlx::query("SELECT * FROM projects ORDER BY created_at, id")
            .fetch_all(&self.pool)
            .await?
            .iter()
            .map(from_row)
            .collect()
    }

    /// Records the `project.json` version after the project directory was migrated.
    pub async fn set_project_json_version(
        &self,
        id: ProjectId,
        version: u32,
    ) -> Result<(), StoreError> {
        let n = sqlx::query(
            "UPDATE projects SET project_json_version = ?2, updated_at = ?3 WHERE id = ?1",
        )
        .bind(id.to_string())
        .bind(i64::from(version))
        .bind(now_ms())
        .execute(&self.pool)
        .await?
        .rows_affected();
        if n == 0 {
            return Err(StoreError::NotFound("project"));
        }
        Ok(())
    }

    /// Removes a project from the index, including its jobs and asset records.
    /// Files on disk are not touched.
    pub async fn remove_project(&self, id: ProjectId) -> Result<(), StoreError> {
        let n = sqlx::query("DELETE FROM projects WHERE id = ?1")
            .bind(id.to_string())
            .execute(&self.pool)
            .await?
            .rows_affected();
        if n == 0 {
            return Err(StoreError::NotFound("project"));
        }
        Ok(())
    }
}
