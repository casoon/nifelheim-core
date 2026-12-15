//! `nifelheim onml` end to end. Fixtures come from the `nifelheim-onml` crate.

use std::{path::PathBuf, process::Command};

fn fixture(kind: &str, name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../crates/nifelheim-onml/tests/fixtures")
        .join(kind)
        .join(name)
}

fn run(args: &[&str], file: Option<PathBuf>) -> (i32, String, String) {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_nifelheim"));
    cmd.args(args);
    if let Some(f) = file {
        cmd.arg(f);
    }
    let out = cmd.output().unwrap();
    (
        out.status.code().unwrap(),
        String::from_utf8(out.stdout).unwrap(),
        String::from_utf8(out.stderr).unwrap(),
    )
}

#[test]
fn validate_accepts_the_spec_example() {
    let (code, out, _) = run(
        &["onml", "validate"],
        Some(fixture("valid", "beispiel.onml")),
    );
    assert_eq!((code, out.trim()), (0, "valid"));
    let (code, out, _) = run(
        &["--json", "onml", "validate"],
        Some(fixture("valid", "beispiel.onml")),
    );
    assert_eq!(code, 0);
    assert_eq!(out.trim(), r#"{"ok":true,"valid":true,"diagnostics":[]}"#);
}

#[test]
fn validate_reports_structured_errors_with_exit_3() {
    let (code, out, err) = run(
        &["onml", "validate", "--json"],
        Some(fixture("invalid", "unknown_role.onml")),
    );
    assert_eq!(code, 3);
    for needle in [
        "\"valid\":false",
        "\"code\":\"unknown_role\"",
        "\"line\":9",
        "\"element_id\":\"s01\"",
        "\"element\":\"say\"",
    ] {
        assert!(out.contains(needle), "{needle} in {out}");
    }
    assert!(err.contains("\"code\":\"invalid_onml\""), "{err}");

    let (code, out, err) = run(
        &["onml", "validate"],
        Some(fixture("invalid", "xxe_file.onml")),
    );
    assert_eq!(code, 3);
    assert!(out.starts_with("2:1: dtd_forbidden"), "{out}");
    assert!(err.starts_with("error:"), "{err}");
}

#[test]
fn unreadable_input_is_invalid_input_without_echoing_the_path() {
    let (code, _, err) = run(&["onml", "validate", "/nonexistent/geheim.onml"], None);
    assert_eq!(code, 3);
    assert!(!err.contains("geheim"), "{err}");
    let (code, _, _) = run(&["onml", "validate", "/"], None);
    assert_eq!(code, 3);
}

#[test]
fn schema_json_lists_styles_ranges_and_elements() {
    let (code, out, _) = run(&["onml", "schema", "--json"], None);
    assert_eq!(code, 0);
    for needle in [
        "\"standard_styles\"",
        "\"whispered\"",
        "\"parameter_ranges\"",
        "\"elements\"",
        "\"error_codes\"",
        "\"urn:opennarration:onml:1\"",
    ] {
        assert!(out.contains(needle), "{needle}");
    }
    assert_eq!(out.lines().count(), 1);
}

#[test]
fn ssml_prints_document_and_loss_report() {
    let (code, out, err) = run(
        &["onml", "ssml"],
        Some(fixture("valid", "styles_extends.onml")),
    );
    assert_eq!(code, 0);
    assert!(out.contains("<speak version=\"1.1\""), "{out}");
    assert!(err.contains("[dropped] scene_dropped"), "{err}");

    let (code, out, _) = run(
        &["--json", "onml", "ssml"],
        Some(fixture("valid", "styles_extends.onml")),
    );
    assert_eq!(code, 0);
    assert!(out.contains("\"ssml\":\"<?xml"), "{out}");
    assert!(out.contains("\"loss_report\":[{"), "{out}");

    let (code, out, _) = run(
        &["onml", "ssml"],
        Some(fixture("invalid", "nested_scene.onml")),
    );
    assert_eq!(code, 3);
    assert!(out.contains("nested_scene"));
}

fn legacy_fixture(file: &str) -> PathBuf {
    fixture("legacy", file)
}

#[test]
fn legacy_formats_validate_with_a_warning_and_migrate_losslessly() {
    for (file, code_name) in [
        ("beispiel.nfml", "legacy_nfml"),
        ("beispiel.oaml", "legacy_oaml"),
    ] {
        let (code, out, err) = run(&["onml", "validate"], Some(legacy_fixture(file)));
        assert_eq!((code, out.trim()), (0, "valid"));
        assert!(err.contains(code_name), "{err}");
        let (code, out, _) = run(&["--json", "onml", "validate"], Some(legacy_fixture(file)));
        assert_eq!(code, 0);
        assert!(
            out.contains("\"warnings\"") && out.contains(code_name),
            "{out}"
        );

        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("neu.onml");
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_nifelheim"));
        cmd.args(["onml", "migrate"])
            .arg(legacy_fixture(file))
            .arg("--out")
            .arg(&target);
        let out = cmd.output().unwrap();
        assert_eq!(out.status.code(), Some(0), "{out:?}");
        let migrated = std::fs::read_to_string(&target).unwrap();
        assert!(
            migrated.contains("urn:opennarration:onml:1")
                && !migrated.contains("ordliva")
                && !migrated.contains("nfml")
        );
        let (code, _, err) = run(&["onml", "validate"], Some(target.clone()));
        assert_eq!(code, 0);
        assert!(!err.contains("legacy_"));
        // The migrated file equals the ONML original.
        let original = std::fs::read_to_string(fixture("valid", "beispiel.onml")).unwrap();
        assert_eq!(migrated, original_normalized(&original));
        // A second run refuses to overwrite.
        let again = Command::new(env!("CARGO_BIN_EXE_nifelheim"))
            .args(["onml", "migrate"])
            .arg(legacy_fixture(file))
            .arg("--out")
            .arg(&target)
            .output()
            .unwrap();
        assert_eq!(again.status.code(), Some(3));
    }
}

/// The writer's canonical form of the spec example (the fixture is hand-formatted).
fn original_normalized(src: &str) -> String {
    let dir = tempfile::tempdir().unwrap();
    let from = dir.path().join("a.onml");
    let to = dir.path().join("b.onml");
    std::fs::write(&from, src).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_nifelheim"))
        .args(["onml", "migrate"])
        .arg(&from)
        .arg("--out")
        .arg(&to)
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
    std::fs::read_to_string(to).unwrap()
}
