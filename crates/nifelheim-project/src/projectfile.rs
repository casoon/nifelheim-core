//! Versioned `project.json` with migration and backup (PRO-01/02, NFR-06). Moved here from
//! `nifelheim-core` (ADR 0004); the schema and the migration are unchanged.

use std::path::{Path, PathBuf};

use nifelheim_domain::SafePath;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{error::ProjectError, fsutil::write_atomic};

/// Current `project.json` schema version.
///
/// v1: `{ schema_version, title, created_at_ms }`.
/// v2: `title` renamed to `name`, `asset_dir` added.
pub const PROJECT_SCHEMA_VERSION: u32 = 2;
pub const PROJECT_FILE: &str = "project.json";
const MAX_NAME_LEN: usize = 200;

/// Content of `project.json`. All paths are relative to the project directory.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectFile {
    pub schema_version: u32,
    pub name: String,
    pub created_at_ms: i64,
    pub asset_dir: SafePath,
}

/// A migration that was performed while opening a project.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectMigration {
    pub from_version: u32,
    pub to_version: u32,
    /// Copy of the original `project.json` taken before migrating (NFR-06).
    pub backup: PathBuf,
}

pub fn now_ms() -> i64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

pub fn validate_name(name: &str) -> Result<(), ProjectError> {
    if name.trim().is_empty() || name.chars().count() > MAX_NAME_LEN {
        return Err(ProjectError::InvalidInput("project name"));
    }
    Ok(())
}

fn migrate_value(value: &mut Value, from: u32) {
    if from < 2 {
        let obj = value.as_object_mut().expect("checked object");
        if let Some(title) = obj.remove("title") {
            obj.insert("name".into(), title);
        }
        obj.insert("asset_dir".into(), json!("assets"));
    }
    value["schema_version"] = json!(PROJECT_SCHEMA_VERSION);
}

/// Writes `project.json` atomically.
pub fn write_project_file(root: &Path, file: &ProjectFile) -> Result<(), ProjectError> {
    let bytes = serde_json::to_vec_pretty(file).map_err(|_| ProjectError::Invalid("serialize"))?;
    write_atomic(&root.join(PROJECT_FILE), &bytes)
}

/// Reads `project.json` in `root`, migrating older versions after taking a backup.
pub fn load_project_file(
    root: &Path,
) -> Result<(ProjectFile, Option<ProjectMigration>), ProjectError> {
    let path = root.join(PROJECT_FILE);
    let bytes = std::fs::read(&path)?;
    let mut value: Value =
        serde_json::from_slice(&bytes).map_err(|_| ProjectError::Invalid("malformed json"))?;
    if !value.is_object() {
        return Err(ProjectError::Invalid("not an object"));
    }
    let found = value
        .get("schema_version")
        .and_then(Value::as_u64)
        .and_then(|v| u32::try_from(v).ok())
        .filter(|v| *v >= 1)
        .ok_or(ProjectError::Invalid("schema_version"))?;
    if found > PROJECT_SCHEMA_VERSION {
        return Err(ProjectError::TooNew {
            found,
            supported: PROJECT_SCHEMA_VERSION,
        });
    }
    if found < PROJECT_SCHEMA_VERSION {
        let backup = root.join(format!(
            "{PROJECT_FILE}.bak-v{found}-to-v{PROJECT_SCHEMA_VERSION}-{}",
            now_ms()
        ));
        std::fs::write(&backup, &bytes)?;
        migrate_value(&mut value, found);
        let file: ProjectFile = serde_json::from_value(value)
            .map_err(|_| ProjectError::Invalid("fields after migration"))?;
        validate_name(&file.name)?;
        write_project_file(root, &file)?;
        let migration = ProjectMigration {
            from_version: found,
            to_version: PROJECT_SCHEMA_VERSION,
            backup,
        };
        return Ok((file, Some(migration)));
    }
    let file: ProjectFile =
        serde_json::from_value(value).map_err(|_| ProjectError::Invalid("fields"))?;
    validate_name(&file.name)?;
    Ok((file, None))
}
