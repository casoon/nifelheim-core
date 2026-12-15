//! `nifelheim terms` end to end (ADR 0024).

use std::{
    io::Write,
    path::Path,
    process::{Command, Stdio},
};

use serde_json::Value;

fn run(data: &Path, args: &[&str], stdin: &str) -> (i32, Value, String) {
    let mut child = Command::new(env!("CARGO_BIN_EXE_nifelheim"))
        .arg("--json")
        .arg("--data-dir")
        .arg(data)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(stdin.as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    let stdout = String::from_utf8(out.stdout).unwrap();
    (
        out.status.code().unwrap(),
        serde_json::from_str(stdout.lines().next().unwrap_or("null")).unwrap_or(Value::Null),
        String::from_utf8(out.stderr).unwrap(),
    )
}

#[test]
fn show_status_accept_and_the_gate() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path();

    let (code, doc, _) = run(data, &["terms", "show", "--lang", "en"], "");
    assert_eq!(code, 0);
    assert_eq!(doc["terms"]["lang"], "en");
    assert_eq!(doc["terms"]["sha256"].as_str().unwrap().len(), 64);
    assert!(doc["terms"]["text"].as_str().unwrap().contains("Draft"));

    let (code, doc, _) = run(data, &["terms", "status"], "");
    assert_eq!(code, 0);
    assert_eq!(doc["terms"]["accepted"], false);

    // Without the acceptance a voice cannot be created.
    let wav = data.join("x.wav");
    std::fs::write(&wav, b"RIFF").unwrap();
    let (code, _, err) = run(
        data,
        &["voices", "import", wav.to_str().unwrap(), "--name", "A"],
        "",
    );
    assert_eq!(code, 3);
    assert!(err.contains("terms_not_accepted"), "{err}");

    // A refusal at the prompt accepts nothing; a yes does.
    let (code, _, _) = run(data, &["terms", "accept"], "no\n");
    assert_eq!(code, 3);
    assert!(!data.join("terms.jsonl").exists());
    let (code, doc, err) = run(data, &["terms", "accept", "--by", "jo"], "yes\n");
    assert_eq!(code, 0, "{err}");
    assert_eq!(doc["record"]["actor"], "human:jo");

    let (_, doc, _) = run(data, &["terms", "status"], "");
    assert_eq!(doc["terms"]["accepted"], true);
    assert_eq!(doc["terms"]["accepted_record"]["lang"], "de");
}
