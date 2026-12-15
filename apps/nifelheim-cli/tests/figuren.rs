//! `nifelheim onml figuren` end to end with a synthetic manuscript.

use std::{path::Path, process::Command};

use serde_json::Value;

const MANUSCRIPT: &str = "\
# Erstes Kapitel

Anna ging zum Leuchtturm. „Wer ist da?“, rief Anna.

„Niemand“, sagte Bertram. Bertram lachte leise.

Am Ufer wartete Anna auf das Boot, und Bertram sah ihr nach.
";

fn run(args: &[&str]) -> (i32, Value, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_nifelheim"))
        .arg("--json")
        .args(args)
        .output()
        .unwrap();
    let stdout = String::from_utf8(out.stdout).unwrap();
    (
        out.status.code().unwrap(),
        serde_json::from_str(stdout.lines().next().unwrap_or("null")).unwrap_or(Value::Null),
        String::from_utf8(out.stderr).unwrap(),
    )
}

fn setup(dir: &Path) -> String {
    let src = dir.join("buch.md");
    std::fs::write(&src, MANUSCRIPT).unwrap();
    src.to_str().unwrap().to_owned()
}

fn fig<'a>(src: &'a str, rest: &[&'a str]) -> (i32, Value, String) {
    let mut args = vec!["onml", "figuren", "--source", src];
    args.extend_from_slice(rest);
    run(&args)
}

#[test]
fn build_a_bible_by_hand_and_check_it() {
    let dir = tempfile::tempdir().unwrap();
    let src = setup(dir.path());

    // Suggestions never touch the bible.
    let (code, doc, err) = fig(&src, &["suggest"]);
    assert_eq!(code, 0, "{err}");
    let names: Vec<&str> = doc["candidates"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["Anna", "Bertram"], "{doc}");
    assert!(!dir.path().join("buch.figuren.json").exists());

    let (code, doc, err) = fig(&src, &["add", "Anna", "--speech", "spricht knapp"]);
    assert_eq!((code, doc["figure"].as_str()), (0, Some("f0001")), "{err}");
    let (code, doc, _) = fig(
        &src,
        &["add", "Bertram", "--uncertain", "Alias im Kapitel 3 unklar"],
    );
    assert_eq!((code, doc["figure"].as_str()), (0, Some("f0002")));
    assert_eq!(fig(&src, &["alias", "Anna", "Annchen"]).0, 0);
    assert_eq!(fig(&src, &["relate", "f0001", "Bertram", "Freund"]).0, 0);
    let (code, _, err) = fig(
        &src,
        &[
            "evidence", "Anna", "--block", "b0002", "--start", "0", "--end", "4",
        ],
    );
    assert_eq!(code, 0, "{err}");
    assert_eq!(fig(&src, &["set", "Bertram", "--certain"]).0, 0);
    assert_eq!(fig(&src, &["set", "Bertram", "--role", "narrator"]).0, 0);

    let (code, doc, _) = fig(&src, &["list"]);
    assert_eq!(code, 0);
    let list = doc["characters"].as_array().unwrap();
    assert_eq!(list.len(), 2);
    assert_eq!(list[0]["aliases"][0], "Annchen");
    assert_eq!(list[0]["relations"][0]["to"], "f0002");
    assert_eq!(list[0]["evidence"][0]["block"], "b0002");
    assert!(list[1].get("uncertain").is_none());
    assert_eq!(list[1]["role"], "narrator");

    let (code, doc, err) = fig(&src, &["check"]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(doc["ok"], true);

    // Known names disappear from the suggestions.
    let (_, doc, _) = fig(&src, &["suggest"]);
    assert!(doc["candidates"].as_array().unwrap().is_empty(), "{doc}");

    let (code, _, _) = run(&["onml", "figuren", "--source", &src, "list"]);
    assert_eq!(code, 0);
    let file = std::fs::read_to_string(dir.path().join("buch.figuren.json")).unwrap();
    assert!(file.contains("\"version\": 1"));
    assert!(std::fs::read_dir(dir.path()).unwrap().all(|e| {
        !e.unwrap()
            .file_name()
            .to_string_lossy()
            .ends_with(".nifelheim-tmp")
    }));
}

#[test]
fn edits_are_refused_with_codes_and_leave_the_file_alone() {
    let dir = tempfile::tempdir().unwrap();
    let src = setup(dir.path());
    fig(&src, &["add", "Anna"]);
    fig(&src, &["add", "Bertram"]);
    let file = dir.path().join("buch.figuren.json");
    let before = std::fs::read(&file).unwrap();

    for (args, code) in [
        (vec!["add", "anna"], "name_taken"),
        (vec!["alias", "Bertram", "ANNA"], "name_taken"),
        (vec!["relate", "Anna", "Nobody", "x"], "unknown_character"),
        (vec!["relate", "Anna", "Anna", "x"], "self_relation"),
        (
            vec!["evidence", "Anna", "--block", "b9999"],
            "unknown_block",
        ),
        (
            vec!["evidence", "Anna", "--block", "b0002", "--end", "9999"],
            "invalid_range",
        ),
    ] {
        let (exit, _, err) = fig(&src, &args);
        assert_eq!(exit, 3, "{args:?}");
        assert!(
            err.contains(&format!("\"code\":\"{code}\"")),
            "{args:?} {err}"
        );
        assert!(!err.contains("Leuchtturm"));
    }
    assert_eq!(std::fs::read(&file).unwrap(), before);
}

#[test]
fn check_reports_findings_with_exit_3_and_no_manuscript_text() {
    let dir = tempfile::tempdir().unwrap();
    let src = setup(dir.path());
    let (code, _, err) = fig(&src, &["check"]);
    assert_eq!(code, 3);
    assert!(err.contains("\"code\":\"no_bible\""), "{err}");

    fig(&src, &["add", "Anna"]);
    fig(&src, &["add", "Bertram"]);
    let file = dir.path().join("buch.figuren.json");
    let mut bible: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    bible["characters"][0]["aliases"] = serde_json::json!(["bertram"]);
    bible["characters"][0]["relations"] = serde_json::json!([{"to": "f0042", "kind": "Freund"}]);
    bible["characters"][1]["evidence"] =
        serde_json::json!([{"block": "b0002", "start": 3, "end": 99999}]);
    std::fs::write(&file, bible.to_string()).unwrap();

    let (code, doc, err) = fig(&src, &["check"]);
    assert_eq!(code, 3);
    assert!(err.contains("\"code\":\"bible_findings\""), "{err}");
    let codes: Vec<&str> = doc["findings"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["code"].as_str().unwrap())
        .collect();
    assert_eq!(
        codes,
        [
            "unknown_relation_target",
            "duplicate_name",
            "evidence_range_invalid"
        ]
    );
    assert_eq!(doc["findings"][2]["block"], "b0002");
    let raw = doc.to_string();
    assert!(!raw.contains("Leuchtturm") && !raw.contains("Ufer"));

    let (code, stdout, _) = {
        let out = Command::new(env!("CARGO_BIN_EXE_nifelheim"))
            .args(["onml", "figuren", "--source", &src, "check"])
            .output()
            .unwrap();
        (
            out.status.code().unwrap(),
            String::from_utf8(out.stdout).unwrap(),
            (),
        )
    };
    assert_eq!(code, 3);
    assert!(
        stdout.contains("evidence_range_invalid figure=f0002 other=- block=b0002 range=3..99999"),
        "{stdout}"
    );
}

#[test]
fn a_changed_manuscript_invalidates_the_bible() {
    let dir = tempfile::tempdir().unwrap();
    let src = setup(dir.path());
    fig(&src, &["add", "Anna"]);
    std::fs::write(&src, format!("{MANUSCRIPT}\nEin neuer Absatz.\n")).unwrap();

    let (code, doc, _) = fig(&src, &["check"]);
    assert_eq!(code, 3);
    assert_eq!(doc["findings"][0]["code"], "extraction_mismatch");
    let (code, _, err) = fig(&src, &["add", "Bertram"]);
    assert_eq!(code, 3);
    assert!(err.contains("\"code\":\"extraction_mismatch\""), "{err}");
}

#[test]
fn a_bible_file_of_a_newer_version_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let src = setup(dir.path());
    fig(&src, &["add", "Anna"]);
    let file = dir.path().join("buch.figuren.json");
    let mut bible: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    bible["version"] = 2.into();
    std::fs::write(&file, bible.to_string()).unwrap();
    let (code, _, err) = fig(&src, &["list"]);
    assert_eq!(code, 3);
    assert!(err.contains("\"code\":\"manuscript_invalid\""), "{err}");
}
