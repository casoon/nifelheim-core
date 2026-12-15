//! `nifelheim onml import` and `onml check` end to end with a synthetic manuscript.

use std::{path::Path, process::Command};

const MANUSCRIPT: &str = "\
# Erstes Kapitel

Der Leuchtturm stand allein am Rand der Welt.

Rosen rot und Veilchen blau,  
Zucker süß und du so schlau.

# Zweites Kapitel

„Wer ist da?“, rief der Wächter.

„Niemand“, sagte die Stimme.
";

fn run(args: &[&str]) -> (i32, String, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_nifelheim"))
        .args(args)
        .output()
        .unwrap();
    (
        out.status.code().unwrap(),
        String::from_utf8(out.stdout).unwrap(),
        String::from_utf8(out.stderr).unwrap(),
    )
}

fn p(path: &Path) -> &str {
    path.to_str().unwrap()
}

fn import(dir: &Path) -> (std::path::PathBuf, std::path::PathBuf) {
    let src = dir.join("buch.md");
    std::fs::write(&src, MANUSCRIPT).unwrap();
    let out = dir.join("buch.onml");
    let (code, stdout, err) = run(&["--json", "onml", "import", p(&src), "--out", p(&out)]);
    assert_eq!(code, 0, "{err}");
    let doc: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(doc["ok"], true);
    assert_eq!(doc["format"], "markdown");
    assert_eq!(doc["chapters"], 2);
    assert_eq!(doc["blocks"], 6);
    assert_eq!(doc["original_sha256"].as_str().unwrap().len(), 64);
    (src, out)
}

#[test]
fn import_writes_a_valid_document_and_map_that_check_accepts() {
    let dir = tempfile::tempdir().unwrap();
    let (src, out) = import(dir.path());
    assert!(dir.path().join("buch.sourcemap.json").is_file());
    let (code, stdout, _) = run(&["onml", "validate", p(&out)]);
    assert_eq!((code, stdout.trim()), (0, "valid"));

    let (code, stdout, _) = run(&["onml", "check", p(&out), "--source", p(&src)]);
    assert_eq!((code, stdout.trim()), (0, "complete"));
    let (code, stdout, _) = run(&["--json", "onml", "check", p(&out), "--source", p(&src)]);
    assert_eq!(code, 0);
    let doc: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(doc["complete"], true);
    assert_eq!(doc["findings"].as_array().unwrap().len(), 0);

    // Reproducible: a second import yields byte-identical files.
    let again = dir.path().join("zwei.onml");
    let (code, ..) = run(&["onml", "import", p(&src), "--out", p(&again)]);
    assert_eq!(code, 0);
    assert_eq!(std::fs::read(&out).unwrap(), std::fs::read(&again).unwrap());
    assert_eq!(
        std::fs::read(dir.path().join("buch.sourcemap.json")).unwrap(),
        std::fs::read(dir.path().join("zwei.sourcemap.json")).unwrap()
    );
}

#[test]
fn check_blocks_a_document_with_a_deleted_passage() {
    let dir = tempfile::tempdir().unwrap();
    let (src, out) = import(dir.path());
    let xml = std::fs::read_to_string(&out).unwrap();
    let kept: Vec<&str> = xml.lines().filter(|l| !l.contains("Niemand")).collect();
    assert_eq!(kept.len() + 1, xml.lines().count());
    std::fs::write(&out, kept.join("\n")).unwrap();

    let (code, stdout, stderr) = run(&["--json", "onml", "check", p(&out), "--source", p(&src)]);
    assert_eq!(code, 3);
    let doc: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(doc["complete"], false);
    assert_eq!(doc["findings"][0]["code"], "uncovered_source");
    assert_eq!(doc["findings"][0]["block"], "b0006");
    assert!(
        !stdout.contains("Niemand"),
        "reports carry no manuscript text"
    );
    assert!(stderr.contains("\"code\":\"source_mismatch\""), "{stderr}");

    let (code, stdout, _) = run(&["onml", "check", p(&out), "--source", p(&src)]);
    assert_eq!(code, 3);
    assert!(
        stdout.contains("uncovered_source element=- block=b0006 range=0..28"),
        "{stdout}"
    );
}

#[test]
fn check_refuses_a_changed_source_and_unknown_formats() {
    let dir = tempfile::tempdir().unwrap();
    let (src, out) = import(dir.path());
    std::fs::write(&src, format!("{MANUSCRIPT}\nEin neuer Absatz.\n")).unwrap();
    let (code, _, stderr) = run(&["--json", "onml", "check", p(&out), "--source", p(&src)]);
    assert_eq!(code, 3);
    assert!(
        stderr.contains("\"code\":\"manuscript_invalid\""),
        "{stderr}"
    );

    let pdf = dir.path().join("buch.pdf");
    std::fs::write(&pdf, b"%PDF").unwrap();
    let (code, _, stderr) = run(&[
        "onml",
        "import",
        p(&pdf),
        "--out",
        p(&dir.path().join("x.onml")),
    ]);
    assert_eq!(code, 3);
    assert!(stderr.contains("unsupported manuscript format"), "{stderr}");
    assert!(!stderr.contains("buch.pdf"));

    let bad = dir.path().join("kaputt.epub");
    std::fs::write(&bad, b"GEHEIM").unwrap();
    let (code, _, stderr) = run(&[
        "--json",
        "onml",
        "import",
        p(&bad),
        "--out",
        p(&dir.path().join("y.onml")),
    ]);
    assert_eq!(code, 3);
    assert!(
        stderr.contains("\"code\":\"import_invalid_epub\""),
        "{stderr}"
    );
    assert!(!stderr.contains("GEHEIM"));
}

#[test]
fn html_manuscript_imports_and_check_accepts() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("buch.html");
    std::fs::write(
        &src,
        "<html><body><h1>Erstes Kapitel</h1><p>Der Leuchtturm stand allein am Rand der Welt.\
         <p>Rosen rot und Veilchen blau,<br>Zucker s&uuml;&szlig; und du so schlau.\
         <h1>Zweites Kapitel</h1><p>&bdquo;Wer ist da?&ldquo;, rief der W&auml;chter.\
         <p>&bdquo;Niemand&ldquo;, sagte die <em>Stimme</em>.</body></html>",
    )
    .unwrap();
    let out = dir.path().join("buch.onml");
    let (code, stdout, err) = run(&["--json", "onml", "import", p(&src), "--out", p(&out)]);
    assert_eq!(code, 0, "{err}");
    let doc: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(doc["format"], "html");
    assert_eq!(doc["chapters"], 2);
    assert_eq!(doc["blocks"], 6);
    let (code, stdout, _) = run(&["onml", "check", p(&out), "--source", p(&src)]);
    assert_eq!((code, stdout.trim()), (0, "complete"));
}
