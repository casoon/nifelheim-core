//! Typst import and the package `nifelheim` end to end. Synthetic fixtures only.

use std::{path::Path, process::Command};

use nifelheim_project::{TypstMap, import_typst};

const SOURCE: &str = "\
#import \"@local/nifelheim:1.0.0\": *
#role(\"anna\", \"Anna\")

= Erstes Kapitel

Der Leuchtturm stand allein am Rand der Welt. #say(\"anna\")[„Wer ist da?“] #pause(500)

Rosen rot und Veilchen blau, \\
Zucker süß und du so schlau.

#read(\"GEHEIME-DATEI.txt\")

= Zweites Kapitel

Niemand antwortete.#footnote[Eine Anmerkung.]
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

fn repo_root() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .unwrap()
}

#[test]
fn import_and_check_a_typst_manuscript() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("buch.typ");
    std::fs::write(&src, SOURCE).unwrap();
    let out = dir.path().join("buch.onml");
    let (code, stdout, err) = run(&["--json", "onml", "import", p(&src), "--out", p(&out)]);
    assert_eq!(code, 0, "{err}");
    let doc: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(doc["format"], "typst");
    assert_eq!(doc["chapters"], 2);
    assert_eq!(doc["blocks"], 6);
    assert_eq!(doc["package_version"], "1.0.0");
    let codes: Vec<&str> = doc["findings"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["code"].as_str().unwrap())
        .collect();
    // The direction is mapped; only the forbidden `#read` is left.
    assert_eq!(codes, ["unsupported_construct"]);
    assert_eq!(doc["evaluated"], false);
    assert!(doc["findings"][0]["byte"].as_u64().unwrap() > 0);
    assert!(!stdout.contains("GEHEIME") && !stdout.contains("Leuchtturm"));

    // The second sidecar belongs to the extraction and to the `.typ` file.
    let map_bytes = std::fs::read(dir.path().join("buch.typst-map.json")).unwrap();
    let map = TypstMap::from_json(&map_bytes).unwrap();
    let t = import_typst(SOURCE.as_bytes(), "buch.typ").unwrap();
    map.validate(&t.manuscript, SOURCE.as_bytes()).unwrap();
    assert_eq!(map, t.map);
    // The draft carries the direction: the quoted speech is a `say` of `anna` with a pause.
    let xml = std::fs::read_to_string(&out).unwrap();
    assert!(
        xml.contains("role=\"anna\"") && xml.contains("<pause ms=\"500\"/>"),
        "{xml}"
    );
    assert_eq!(map.entries[0].file, "buch.typ");
    assert!(dir.path().join("buch.sourcemap.json").is_file());

    let (code, stdout, _) = run(&["onml", "validate", p(&out)]);
    assert_eq!((code, stdout.trim()), (0, "valid"));
    let (code, stdout, _) = run(&["onml", "check", p(&out), "--source", p(&src)]);
    assert_eq!((code, stdout.trim()), (0, "complete"));

    // Same input, same files.
    let again = dir.path().join("zwei.onml");
    let (code, ..) = run(&["onml", "import", p(&src), "--out", p(&again)]);
    assert_eq!(code, 0);
    assert_eq!(std::fs::read(&out).unwrap(), std::fs::read(&again).unwrap());
    assert_eq!(
        std::fs::read(dir.path().join("buch.sourcemap.json")).unwrap(),
        std::fs::read(dir.path().join("zwei.sourcemap.json")).unwrap()
    );
    assert_eq!(
        map_bytes,
        std::fs::read(dir.path().join("zwei.typst-map.json")).unwrap()
    );

    // A deleted passage is found.
    let xml = std::fs::read_to_string(&out).unwrap();
    let kept: Vec<&str> = xml.lines().filter(|l| !l.contains("Niemand")).collect();
    std::fs::write(&out, kept.join("\n")).unwrap();
    let (code, stdout, _) = run(&["--json", "onml", "check", p(&out), "--source", p(&src)]);
    assert_eq!(code, 3);
    assert!(stdout.contains("uncovered_source"), "{stdout}");
    assert!(!stdout.contains("Niemand"));
}

#[test]
fn text_output_lists_findings_without_text() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("buch.typ");
    std::fs::write(&src, SOURCE).unwrap();
    let (code, stdout, _) = run(&[
        "onml",
        "import",
        p(&src),
        "--out",
        p(&dir.path().join("b.onml")),
    ]);
    assert_eq!(code, 0);
    assert!(
        stdout.starts_with("imported 6 blocks in 2 chapters"),
        "{stdout}"
    );
    assert_eq!(stdout.matches("finding ").count(), 1, "{stdout}");
    assert!(stdout.contains("finding unsupported_construct byte="));
    assert!(!stdout.contains("GEHEIME"));
}

#[test]
fn a_syntax_error_aborts_without_echoing_the_source() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("kaputt.typ");
    std::fs::write(&src, "= GEHEIMTITEL\n\n#f[nicht zu").unwrap();
    let (code, stdout, stderr) = run(&[
        "--json",
        "onml",
        "import",
        p(&src),
        "--out",
        p(&dir.path().join("x.onml")),
    ]);
    assert_eq!(code, 3, "{stdout}");
    assert!(stderr.contains("import_invalid_typst"), "{stderr}");
    assert!(!stderr.contains("GEHEIM") && !stderr.contains("kaputt"));
    assert!(!dir.path().join("x.onml").exists());
}

#[test]
fn help_and_errors_name_typst() {
    let (code, stdout, _) = run(&["onml", "import", "--help"]);
    assert_eq!(code, 0);
    assert!(stdout.contains(".typ"), "{stdout}");
    let dir = tempfile::tempdir().unwrap();
    let pdf = dir.path().join("a.pdf");
    std::fs::write(&pdf, b"%PDF").unwrap();
    let (code, _, stderr) = run(&["onml", "check", p(&pdf), "--source", p(&pdf)]);
    assert_eq!(code, 3);
    let (_, _, stderr2) = run(&[
        "onml",
        "import",
        p(&pdf),
        "--out",
        p(&dir.path().join("o.onml")),
    ]);
    assert!(stderr2.contains(".typ"), "{stderr} {stderr2}");
}

#[test]
fn typst_package_command_writes_the_checked_in_package() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("pakete");
    let (code, stdout, err) = run(&["--json", "onml", "typst-package", p(&target)]);
    assert_eq!(code, 0, "{err}");
    let doc: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(doc["version"], "1.0.0");
    let written = target.join("local/nifelheim/1.0.0");
    let checked_in = repo_root().join("packages/typst/nifelheim/1.0.0");
    for f in ["typst.toml", "nifelheim.typ"] {
        assert_eq!(
            std::fs::read(written.join(f)).unwrap(),
            std::fs::read(checked_in.join(f)).unwrap(),
            "{f}"
        );
    }
    // Never overwrites.
    let (code, _, stderr) = run(&["onml", "typst-package", p(&target)]);
    assert_eq!(code, 3);
    assert!(stderr.contains("already exists"), "{stderr}");
}

/// The checked-in package is the output of `scripts/gen-typst-package.py` for the current
/// schema (drift test). The package version is the ONML version plus a patch.
#[test]
fn checked_in_package_matches_the_generator() {
    let script = repo_root().join("scripts/gen-typst-package.py");
    let out = Command::new("python3")
        .args(["-I", p(&script), "--check", env!("CARGO_BIN_EXE_nifelheim")])
        .output()
        .expect("python3 is needed for the package drift test");
    assert!(
        out.status.success(),
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let (_, schema, _) = run(&["onml", "schema", "--json"]);
    let schema: serde_json::Value = serde_json::from_str(&schema).unwrap();
    let toml =
        std::fs::read_to_string(repo_root().join("packages/typst/nifelheim/1.0.0/typst.toml"))
            .unwrap();
    let version = schema["version"].as_str().unwrap();
    assert!(
        toml.contains(&format!("version = \"{version}.0\"")),
        "{toml}"
    );
    assert_eq!(version, nifelheim_project::TYPST_PACKAGE_MAJOR_MINOR);
}

/// The importer's built-in function table equals the ONML schema (names, parameters, ranges).
#[test]
fn importer_function_table_matches_the_schema() {
    let (_, schema, _) = run(&["onml", "schema", "--json"]);
    let s: serde_json::Value = serde_json::from_str(&schema).unwrap();
    let elements = s["elements"].as_array().unwrap();
    let sigs = nifelheim_project::typst_function_signatures();
    let names: Vec<&str> = sigs.iter().map(|(n, ..)| *n).collect();
    let mut table: Vec<&str> = nifelheim_project::TYPST_FUNCTIONS.to_vec();
    let mut sorted = names.clone();
    sorted.sort_unstable();
    table.sort_unstable();
    assert_eq!(sorted, table);
    for (name, pos, named, has_content) in sigs {
        let el = elements.iter().find(|e| e["name"] == name).unwrap();
        let mut expect_pos = Vec::new();
        let mut expect_named = Vec::new();
        for a in el["attributes"].as_array().unwrap() {
            let an = a["name"].as_str().unwrap();
            if an == "src" || (an == "id" && !matches!(name, "role" | "style")) {
                continue;
            }
            if a["required"].as_bool().unwrap() {
                expect_pos.push(an);
            } else {
                expect_named.push(an);
            }
        }
        assert_eq!(pos, expect_pos, "{name}");
        assert_eq!(named, expect_named, "{name}");
        // `pause` and the declarations have no content; everything else has.
        assert_eq!(
            has_content,
            el["content"].as_str().unwrap() != "empty",
            "{name}"
        );
    }
    for r in s["parameter_ranges"].as_array().unwrap() {
        let (_, lo, hi) = *nifelheim_project::TYPST_PARAMETER_RANGES
            .iter()
            .find(|(n, ..)| *n == r["name"].as_str().unwrap())
            .unwrap();
        assert_eq!(
            (lo, hi),
            (r["min"].as_f64().unwrap(), r["max"].as_f64().unwrap())
        );
    }
    assert_eq!(nifelheim_project::TYPST_PARAMETER_RANGES.len(), 4);
    assert_eq!(
        (
            s["pause_ms"]["min"].as_i64().unwrap(),
            s["pause_ms"]["max"].as_i64().unwrap()
        ),
        nifelheim_project::TYPST_PAUSE_MS
    );
    let levels: Vec<&str> = s["em_levels"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    assert_eq!(levels, nifelheim_project::TYPST_EM_LEVELS);
}

/// With a `typst` binary at hand the package must compile; without one this is skipped (like
/// the ffmpeg gates). The package is installed into a scratch package path, nothing is fetched.
#[test]
fn package_compiles_with_typst_if_installed() {
    if Command::new("typst").arg("--version").output().is_err() {
        eprintln!("typst not installed; skipped");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let pk = dir.path().join("pk");
    let (code, ..) = run(&["onml", "typst-package", p(&pk)]);
    assert_eq!(code, 0);
    let doc = dir.path().join("t.typ");
    std::fs::write(
        &doc,
        "#import \"@local/nifelheim:1.0.0\": *\n= T\nText #say(\"anna\", rate: 1.2)[Hallo] #pause(5) #em(level: \"strong\")[x] #pronounce(\"a\")[b] #skip(\"note\", \"r\")[s] #verse[a \\ b] #direction[n]\n#role(\"anna\", \"Anna\")\n#style(\"s\", extends: \"sad\")\n",
    )
    .unwrap();
    let out = Command::new("typst")
        .args([
            "compile",
            "--package-path",
            p(&pk),
            p(&doc),
            p(&dir.path().join("t.pdf")),
        ])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    // The same manuscript imports statically, without the package.
    let src = std::fs::read(&doc).unwrap();
    let i = import_typst(&src, "t.typ").unwrap();
    assert!(i.findings.is_empty(), "{:?}", i.findings);
}

/// `--evaluate` runs `typst eval` in the sandbox; without `typst` or `sandbox-exec` it is skipped.
#[test]
fn evaluate_reads_macros_and_several_files() {
    if Command::new("typst").arg("--version").output().is_err()
        || !Path::new("/usr/bin/sandbox-exec").exists()
    {
        eprintln!("SKIPPED: typst and sandbox-exec are needed");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("root");
    std::fs::create_dir(&root).unwrap();
    let a = root.join("buch.typ");
    let b = root.join("kap2.typ");
    std::fs::write(
        &a,
        "#import \"@local/nifelheim:1.0.0\": *\n#role(\"anna\", \"Anna\")\n#let dlg(w, t) = say(w)[#t]\n= Eins\n\nWelle #dlg(\"anna\")[Hallo] #pause(300)\n\n#for i in range(2) [Zeile #i. ]\n",
    )
    .unwrap();
    std::fs::write(&b, "= Zwei\n\nZweiter Text.\n").unwrap();
    let out = dir.path().join("buch.onml");
    let args = [
        "--json",
        "onml",
        "import",
        p(&a),
        "--evaluate",
        "--root",
        p(&root),
        "--file",
        p(&b),
        "--out",
        p(&out),
    ];
    let (code, stdout, err) = run(&args);
    assert_eq!(code, 0, "{stdout} {err}");
    let doc: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(doc["evaluated"], true);
    assert_eq!(doc["files"], 2);
    assert_eq!(doc["chapters"], 2);
    assert!(doc["typst_version"].as_str().unwrap().starts_with("0."));
    let xml = std::fs::read_to_string(&out).unwrap();
    assert!(
        xml.contains("Zeile 0. Zeile 1.") && xml.contains("role=\"anna\""),
        "{xml}"
    );
    let map = std::fs::read_to_string(dir.path().join("buch.typst-map.json")).unwrap();
    assert!(
        map.contains("\"version\": 2")
            && map.contains("\"evaluated\": true")
            && map.contains("kap2.typ")
    );
    let (code, stdout, _) = run(&["onml", "validate", p(&out)]);
    assert_eq!((code, stdout.trim()), (0, "valid"));
    let (code, stdout, err) = run(&[
        "onml",
        "check",
        p(&out),
        "--source",
        p(&a),
        "--evaluate",
        "--root",
        p(&root),
        "--file",
        p(&b),
    ]);
    assert_eq!((code, stdout.trim()), (0, "complete"), "{err}");
    // The static source alone does not match the evaluated draft.
    let (code, ..) = run(&["onml", "check", p(&out), "--source", p(&a)]);
    assert_ne!(code, 0);
    // Not a .typ manuscript: the options are refused.
    let md = dir.path().join("x.md");
    std::fs::write(&md, "# A\n\nText.\n").unwrap();
    let (code, ..) = run(&[
        "onml",
        "import",
        p(&md),
        "--evaluate",
        "--out",
        p(&dir.path().join("x.onml")),
    ]);
    assert_eq!(code, 3);
    // A file outside the root is refused.
    let outside = dir.path().join("aussen.typ");
    std::fs::write(&outside, "Text.\n").unwrap();
    let (code, ..) = run(&[
        "onml",
        "import",
        p(&outside),
        "--evaluate",
        "--root",
        p(&root),
        "--out",
        p(&dir.path().join("y.onml")),
    ]);
    assert_eq!(code, 3);
}
