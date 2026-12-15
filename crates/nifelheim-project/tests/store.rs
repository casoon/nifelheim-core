mod common;

use common::*;
use nifelheim_project::{
    EXTRACTED_FILE, ImportFormat, MANUSCRIPT_DIR, PROJECT_SCHEMA_VERSION, ProjectError, check,
    import, load_manuscript, load_project_file, load_source_map, save_manuscript, save_source_map,
    verify_original,
};

#[test]
fn archive_keeps_original_bytes_and_reloads_identically() {
    let dir = tempfile::tempdir().unwrap();
    let original = REFERENCE_MD.as_bytes();
    let m = import(ImportFormat::Markdown, original).unwrap();
    save_manuscript(dir.path(), &m, original).unwrap();

    let stored = std::fs::read(dir.path().join(MANUSCRIPT_DIR).join("original.md")).unwrap();
    assert_eq!(stored, original);
    let back = load_manuscript(dir.path()).unwrap();
    assert_eq!(back, m);
    verify_original(dir.path(), &back).unwrap();

    // The archived text is the frozen text.
    let text =
        std::fs::read_to_string(dir.path().join(MANUSCRIPT_DIR).join(EXTRACTED_FILE)).unwrap();
    assert_eq!(text, m.text);

    // No second import over the first one.
    assert_eq!(
        save_manuscript(dir.path(), &m, original),
        Err(ProjectError::Manuscript("already imported"))
    );
}

#[test]
fn epub_original_is_archived_byte_identical() {
    let dir = tempfile::tempdir().unwrap();
    let epub = epub_of(&[("a.xhtml", xhtml("<h1>Titel</h1><p>Text.</p>"))]);
    let m = import(ImportFormat::Epub, &epub).unwrap();
    save_manuscript(dir.path(), &m, &epub).unwrap();
    assert_eq!(
        std::fs::read(dir.path().join(MANUSCRIPT_DIR).join("original.epub")).unwrap(),
        epub
    );
    verify_original(dir.path(), &load_manuscript(dir.path()).unwrap()).unwrap();
}

#[test]
fn tampering_is_detected() {
    let dir = tempfile::tempdir().unwrap();
    let original = REFERENCE_MD.as_bytes();
    let m = import(ImportFormat::Markdown, original).unwrap();
    // Wrong original bytes are refused at save time.
    assert!(save_manuscript(dir.path(), &m, b"other").is_err());
    save_manuscript(dir.path(), &m, original).unwrap();

    let mdir = dir.path().join(MANUSCRIPT_DIR);
    std::fs::write(mdir.join("original.md"), b"changed").unwrap();
    assert_eq!(
        verify_original(dir.path(), &m),
        Err(ProjectError::Manuscript("original hash mismatch"))
    );
    std::fs::write(mdir.join(EXTRACTED_FILE), "geändert").unwrap();
    assert_eq!(
        load_manuscript(dir.path()).unwrap_err(),
        ProjectError::Manuscript("extraction hash mismatch")
    );
}

#[test]
fn source_map_is_stored_next_to_the_manuscript() {
    let dir = tempfile::tempdir().unwrap();
    let m = import(ImportFormat::Markdown, REFERENCE_MD.as_bytes()).unwrap();
    save_manuscript(dir.path(), &m, REFERENCE_MD.as_bytes()).unwrap();
    let (map, segs) = annotate(&m);
    save_source_map(dir.path(), &m, &map).unwrap();
    let m = load_manuscript(dir.path()).unwrap();
    let back = load_source_map(dir.path(), &m).unwrap();
    // Stored with the line anchors of the blocks (version 2).
    let mut anchored = map.clone();
    anchored.anchor_lines(&m);
    assert_eq!(back, anchored);
    assert!(check(&m, &back, &segs).unwrap().is_complete());

    // A map for another extraction is not stored.
    let other = import(ImportFormat::Txt, b"Anderer Text.").unwrap();
    let (other_map, _) = annotate(&other);
    assert!(save_source_map(dir.path(), &m, &other_map).is_err());
}

#[test]
fn existing_v2_project_file_still_loads_and_v1_migrates() {
    let dir = tempfile::tempdir().unwrap();
    let v2 = r#"{"schema_version":2,"name":"Projekt","created_at_ms":7,"asset_dir":"assets"}"#;
    std::fs::write(dir.path().join("project.json"), v2).unwrap();
    let (file, migration) = load_project_file(dir.path()).unwrap();
    assert_eq!(file.name, "Projekt");
    assert!(migration.is_none());

    let v1 = r#"{"schema_version":1,"title":"Alt","created_at_ms":3}"#;
    std::fs::write(dir.path().join("project.json"), v1).unwrap();
    let (file, migration) = load_project_file(dir.path()).unwrap();
    assert_eq!(file.name, "Alt");
    let m = migration.unwrap();
    assert_eq!((m.from_version, m.to_version), (1, PROJECT_SCHEMA_VERSION));
    assert_eq!(std::fs::read_to_string(m.backup).unwrap(), v1);

    std::fs::write(dir.path().join("project.json"), r#"{"schema_version":9}"#).unwrap();
    assert_eq!(
        load_project_file(dir.path()).unwrap_err(),
        ProjectError::TooNew {
            found: 9,
            supported: PROJECT_SCHEMA_VERSION
        }
    );
}
