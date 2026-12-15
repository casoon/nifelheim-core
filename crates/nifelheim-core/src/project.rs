//! Portable project directories with a versioned `project.json` (PRO-01/02, NFR-06).

use std::path::PathBuf;

use nifelheim_domain::{ProjectId, SafePath};
use nifelheim_engine::Engine;
pub use nifelheim_project::{PROJECT_FILE, PROJECT_SCHEMA_VERSION, ProjectFile, ProjectMigration};
use nifelheim_project::{now_ms, validate_name, write_project_file};
use nifelheim_store::{NewProject, ProjectRecord};

use crate::{Core, CoreError, fsutil::resolve};

/// An opened project.
#[derive(Debug, Clone)]
pub struct Project {
    pub record: ProjectRecord,
    pub file: ProjectFile,
    /// Absolute project directory.
    pub root: PathBuf,
    pub migration: Option<ProjectMigration>,
}

/// Reads `project.json` in `root`, migrating older versions after taking a backup.
pub(crate) async fn load_project_file(
    root: &std::path::Path,
) -> Result<(ProjectFile, Option<ProjectMigration>), CoreError> {
    let root = root.to_path_buf();
    tokio::task::spawn_blocking(move || nifelheim_project::load_project_file(&root))
        .await
        .map_err(|_| CoreError::InvalidInput("task"))?
        .map_err(CoreError::from)
}

impl<E: Engine + 'static> Core<E> {
    /// Creates a project directory `projects/p-<uuid>` with `project.json` and indexes it.
    /// The name is display text only and never used as a path.
    pub async fn create_project(&self, name: &str) -> Result<ProjectRecord, CoreError> {
        validate_name(name)?;
        let rel = SafePath::new(format!("p-{}", ProjectId::new()))?;
        let root = resolve(&self.inner.projects_root(), &rel);
        let file = ProjectFile {
            schema_version: PROJECT_SCHEMA_VERSION,
            name: name.trim().to_owned(),
            created_at_ms: now_ms(),
            asset_dir: SafePath::new("assets")?,
        };
        tokio::fs::create_dir_all(resolve(&root, &file.asset_dir)).await?;
        let (dir, to_write) = (root.clone(), file.clone());
        tokio::task::spawn_blocking(move || write_project_file(&dir, &to_write))
            .await
            .map_err(|_| CoreError::InvalidInput("task"))??;
        let record = self
            .inner
            .store
            .register_project(NewProject {
                name: file.name.clone(),
                rel_path: rel,
                project_json_version: PROJECT_SCHEMA_VERSION,
            })
            .await?;
        tracing::info!(project_id = %record.id, "project created");
        Ok(record)
    }

    /// Opens an indexed project; an older `project.json` is migrated with a backup first.
    pub async fn open_project(&self, id: ProjectId) -> Result<Project, CoreError> {
        let record = self.inner.store.get_project(id).await?;
        let root = resolve(&self.inner.projects_root(), &record.rel_path);
        let (file, migration) = load_project_file(&root).await?;
        let mut record = record;
        if migration.is_some() {
            self.inner
                .store
                .set_project_json_version(id, file.schema_version)
                .await?;
            record.project_json_version = file.schema_version;
            tracing::info!(project_id = %id, "project.json migrated");
        }
        Ok(Project {
            record,
            file,
            root,
            migration,
        })
    }

    /// Indexes an existing project directory below `projects/`. `rel_path` is validated as a
    /// [`SafePath`]: traversal, absolute paths and shell metacharacters are rejected (SEC-03).
    pub async fn register_project_dir(&self, rel_path: &str) -> Result<ProjectRecord, CoreError> {
        let rel = SafePath::new(rel_path)?;
        if self
            .inner
            .store
            .list_projects()
            .await?
            .iter()
            .any(|p| p.rel_path == rel)
        {
            return Err(CoreError::InvalidInput("project already registered"));
        }
        let root = resolve(&self.inner.projects_root(), &rel);
        let (file, _) = load_project_file(&root).await?;
        let record = self
            .inner
            .store
            .register_project(NewProject {
                name: file.name,
                rel_path: rel,
                project_json_version: file.schema_version,
            })
            .await?;
        tracing::info!(project_id = %record.id, "project registered");
        Ok(record)
    }

    pub async fn list_projects(&self) -> Result<Vec<ProjectRecord>, CoreError> {
        Ok(self.inner.store.list_projects().await?)
    }
}
