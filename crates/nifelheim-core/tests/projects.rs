mod common;

use std::time::Duration;

use common::*;
use nifelheim_core::{CoreError, PROJECT_SCHEMA_VERSION};

#[tokio::test]
async fn create_open_list_roundtrip() {
    let dir = tempfile::tempdir().unwrap();
    let f = open(dir.path(), Duration::ZERO, |_| {}).await;
    let second = f.core.create_project("Zweites Projekt").await.unwrap();
    let list = f.core.list_projects().await.unwrap();
    assert_eq!(list.len(), 2);
    let p = f.core.open_project(second.id).await.unwrap();
    assert_eq!(p.file.name, "Zweites Projekt");
    assert_eq!(p.file.schema_version, PROJECT_SCHEMA_VERSION);
    assert_eq!(p.file.asset_dir.as_str(), "assets");
    assert!(p.root.join("assets").is_dir());
    assert!(p.migration.is_none());
    assert!(f.core.create_project("   ").await.is_err());
}

#[tokio::test]
async fn older_project_json_is_migrated_with_backup() {
    let dir = tempfile::tempdir().unwrap();
    let f = open(dir.path(), Duration::ZERO, |_| {}).await;
    let legacy = dir.path().join("projects/legacy");
    std::fs::create_dir_all(&legacy).unwrap();
    let v1 = r#"{"schema_version":1,"title":"Altes Projekt","created_at_ms":42}"#;
    std::fs::write(legacy.join("project.json"), v1).unwrap();

    // Registering reads (and thereby migrates) the file; the original is kept as backup.
    let record = f.core.register_project_dir("legacy").await.unwrap();
    assert_eq!(record.project_json_version, PROJECT_SCHEMA_VERSION);
    let backups: Vec<_> = std::fs::read_dir(&legacy)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.to_string_lossy().contains(".bak-v1-to-v2-"))
        .collect();
    assert_eq!(backups.len(), 1);
    assert_eq!(std::fs::read_to_string(&backups[0]).unwrap(), v1);

    // Opening migrates too: an old file restored into a registered project is upgraded and
    // the index follows.
    std::fs::write(legacy.join("project.json"), v1).unwrap();
    let p = f.core.open_project(record.id).await.unwrap();
    let m = p.migration.expect("migrated");
    assert_eq!((m.from_version, m.to_version), (1, PROJECT_SCHEMA_VERSION));
    assert_eq!(std::fs::read_to_string(&m.backup).unwrap(), v1);
    assert_eq!(p.file.name, "Altes Projekt");
    assert_eq!(p.file.created_at_ms, 42);
    assert_eq!(p.record.project_json_version, PROJECT_SCHEMA_VERSION);
    let on_disk: serde_json::Value =
        serde_json::from_slice(&std::fs::read(legacy.join("project.json")).unwrap()).unwrap();
    assert_eq!(on_disk["schema_version"], PROJECT_SCHEMA_VERSION);
    assert!(on_disk.get("title").is_none());

    let again = f.core.open_project(record.id).await.unwrap();
    assert!(again.migration.is_none());
    assert!(temp_files(dir.path()).is_empty());
}

#[tokio::test]
async fn newer_or_broken_project_json_is_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let f = open(dir.path(), Duration::ZERO, |_| {}).await;
    for (name, content) in [
        ("newer", r#"{"schema_version":99,"name":"x"}"#),
        ("broken", "not json"),
        ("zero", r#"{"schema_version":0}"#),
        (
            "evilasset",
            r#"{"schema_version":2,"name":"x","created_at_ms":1,"asset_dir":"../out"}"#,
        ),
    ] {
        let p = dir.path().join("projects").join(name);
        std::fs::create_dir_all(&p).unwrap();
        std::fs::write(p.join("project.json"), content).unwrap();
        let err = f.core.register_project_dir(name).await.unwrap_err();
        if name == "newer" {
            assert!(matches!(err, CoreError::ProjectTooNew { found: 99, .. }));
        }
    }
    assert_eq!(f.core.list_projects().await.unwrap().len(), 1);
}
