//! `nifelheim cast` end to end: casting next to the document, rights check, capability check,
//! Automatik and Bearbeiten across processes. Only synthetic audio and text.

mod common;

use std::{
    path::Path,
    process::{Command, Stdio},
};

use nifelheim_audio::{AudioBuffer, Samples, encode_wav};
use serde_json::Value;

const BOOK: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<book xmlns="urn:opennarration:onml:1" version="1.0" lang="de-DE">
  <meta><title>Probe</title></meta>
  <roles>
    <role id="narrator" name="Erzaehler"/>
    <role id="anna" name="Anna"/>
  </roles>
  <body>
    <chapter id="c1" title="Eins">
      <skip id="t1" type="toc" reason="navigation">Inhalt</skip>
      <say id="s1" role="narrator">Der erste Satz.</say>
      <pause ms="400"/>
      <say id="s2" role="anna" style="whispered">Psst.</say>
    </chapter>
  </body>
</book>"#;

fn run_in(data: &Path, args: &[&str]) -> (i32, Value, String, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_nifelheim"))
        .arg("--json")
        .arg("--data-dir")
        .arg(data)
        .args(args)
        .stdin(Stdio::null())
        .output()
        .unwrap();
    let stdout = String::from_utf8(out.stdout).unwrap();
    (
        out.status.code().unwrap(),
        serde_json::from_str(stdout.lines().next().unwrap_or("null")).unwrap_or(Value::Null),
        stdout,
        String::from_utf8(out.stderr).unwrap(),
    )
}

fn tone(dir: &Path, name: &str) -> String {
    let rate = 24_000u32;
    let samples = (0..rate as usize * 6)
        .map(|i| (2.0 * std::f32::consts::PI * 220.0 * i as f32 / rate as f32).sin() * 0.4)
        .collect();
    let p = dir.join(name);
    std::fs::write(
        &p,
        encode_wav(&AudioBuffer {
            sample_rate: rate,
            channels: 1,
            samples: Samples::Float32(samples),
        })
        .unwrap(),
    )
    .unwrap();
    p.to_str().unwrap().to_owned()
}

fn voice(data: &Path, dir: &Path, name: &str, consent: bool) -> String {
    let wav = tone(dir, &format!("{name}.wav"));
    let mut args = vec!["voices", "import", &wav, "--name", name];
    if consent {
        args.extend([
            "--subject",
            "Synthetic test voice",
            "--origin",
            "generated sine tones",
            "--authorization",
            "own test material",
        ]);
    }
    let (code, doc, _, err) = run_in(data, &args);
    assert_eq!(code, 0, "{err}");
    doc["voice"]["id"].as_str().unwrap().to_owned()
}

async fn project(data: &Path) -> String {
    let core = common::open_core(data).await;
    core.create_project("Buch").await.unwrap().id.to_string()
}

fn codes(doc: &Value, list: &str) -> Vec<String> {
    doc["check"][list]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["code"].as_str().unwrap().to_owned())
        .collect()
}

#[tokio::test]
async fn casting_check_modes_and_fallback_end_to_end() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    let onml = dir.path().join("buch.onml");
    std::fs::write(&onml, BOOK).unwrap();
    let onml = onml.to_str().unwrap();
    let project = project(&data).await;
    let free = voice(&data, dir.path(), "frei", true);
    let locked = voice(&data, dir.path(), "gesperrt", false);
    let cast = |args: &[&str]| {
        let mut full = vec!["cast", "--project", project.as_str()];
        full.extend_from_slice(args);
        run_in(&data, &full)
    };
    let cast_doc = |args: &[&str]| {
        let mut full = vec!["--onml", onml];
        full.extend_from_slice(args);
        cast(&full)
    };

    // Model and mode; the clone model has no style prompt.
    let (code, doc, _, err) = cast(&["options", "--model", "qwen3-tts-1.7b-base-8bit"]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(doc["casting"]["unsupportedStyle"], "review");
    assert_eq!(cast(&["mode", "ensemble"]).0, 0);
    assert_eq!(cast_doc(&["set", "role:narrator", &free]).0, 0);
    assert_eq!(cast_doc(&["set", "role:anna", &locked]).0, 0);

    // The rights check, the unsupported style and the unsupported pause-free segment: exit 3,
    // codes and ids only.
    let (code, doc, stdout, err) = cast_doc(&["check"]);
    assert_eq!(code, 3, "{err}");
    assert_eq!(doc["ok"], false);
    let findings = codes(&doc, "findings");
    assert!(
        findings.contains(&"voice_blocked".to_owned()),
        "{findings:?}"
    );
    assert!(
        findings.contains(&"style_unsupported".to_owned()),
        "{findings:?}"
    );
    assert!(err.contains("casting_findings"));
    for text in ["Der erste Satz", "Psst", "Inhalt"] {
        assert!(!stdout.contains(text) && !err.contains(text));
    }
    let blocked = doc["check"]["findings"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["code"] == "voice_blocked")
        .unwrap();
    assert_eq!(blocked["detail"], "no_consent");
    assert_eq!(blocked["role"], "anna");
    assert_eq!(doc["check"]["locked_styles"][0], "whispered");

    // Consent lifts the lock; the style stays a finding until it is decided.
    let (code, ..) = run_in(
        &data,
        &[
            "voices",
            "consent",
            &locked,
            "--subject",
            "Synthetic test voice",
            "--origin",
            "generated sine tones",
            "--authorization",
            "own test material",
        ],
    );
    assert_eq!(code, 0);
    let (code, doc, ..) = cast_doc(&["check"]);
    assert_eq!(code, 3);
    assert_eq!(codes(&doc, "findings"), ["style_unsupported"]);

    // Controlled fallback: ready, reported, same voices; omissions stay on the review list.
    assert_eq!(cast(&["options", "--unsupported-style", "fallback"]).0, 0);
    let (code, doc, _, err) = cast_doc(&["check"]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(doc["ok"], true);
    let review = codes(&doc, "review");
    for expected in ["source_skipped", "fallback_applied", "muted_source"] {
        assert!(review.contains(&expected.to_owned()), "{review:?}");
    }
    let (_, plan, ..) = cast_doc(&["plan"]);
    let s2 = &plan["segments"][1];
    assert_eq!(s2["id"], "s2");
    assert_eq!(s2["voice"], locked.as_str());
    assert_eq!(s2["requested_style"], "whispered");
    assert_eq!(s2["style"]["style"], "narrative");

    // Switching to the single narrator and back changes no role id and not the document.
    assert_eq!(cast_doc(&["set", "single", &free]).0, 0);
    assert_eq!(cast(&["mode", "single_narrator"]).0, 0);
    let (_, plan, ..) = cast_doc(&["plan"]);
    assert!(
        plan["segments"]
            .as_array()
            .unwrap()
            .iter()
            .all(|s| s["voice"] == free.as_str())
    );
    let roles: Vec<_> = plan["segments"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["role"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(roles, ["narrator", "anna"]);
    assert_eq!(cast(&["mode", "ensemble"]).0, 0);
    assert_eq!(std::fs::read(onml).unwrap(), BOOK.as_bytes());
    let (_, shown, ..) = cast(&["show"]);
    assert_eq!(shown["casting"]["mode"], "ensemble");
    assert_eq!(shown["casting"]["voices"]["anna"], locked.as_str());
    assert_eq!(shown["casting"]["singleVoice"], free.as_str());
}

#[tokio::test]
async fn automatik_keeps_pins_and_collects_the_unclear_for_the_review() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    let onml = dir.path().join("buch.onml");
    std::fs::write(&onml, BOOK).unwrap();
    let onml = onml.to_str().unwrap();
    let project = project(&data).await;
    let a = voice(&data, dir.path(), "a", true);
    let b = voice(&data, dir.path(), "b", true);
    let cast = |args: &[&str]| {
        let mut full = vec!["cast", "--project", project.as_str(), "--onml", onml];
        full.extend_from_slice(args);
        run_in(&data, &full)
    };
    assert_eq!(cast(&["mode", "ensemble"]).0, 0);

    // Two usable voices: nothing is guessed, both roles are open questions.
    let (code, doc, _, err) = cast(&["auto"]);
    assert_eq!(code, 0, "{err}");
    let notes: Vec<_> = doc["outcome"]["notes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| (n["code"].as_str().unwrap(), n["target"].as_str().unwrap()))
        .collect();
    assert_eq!(
        notes,
        [
            ("ambiguous_voice", "role:narrator"),
            ("ambiguous_voice", "role:anna")
        ]
    );
    let (code, doc, ..) = cast(&["review"]);
    assert_eq!(code, 0);
    let review: Vec<_> = doc["review"]["review"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["code"].as_str().unwrap())
        .collect();
    assert_eq!(
        review.iter().filter(|c| **c == "ambiguous_voice").count(),
        2
    );
    assert!(review.contains(&"source_skipped"));

    // Bearbeiten: the user decides. The pin survives a later automatic run in a new process.
    assert_eq!(cast(&["set", "role:anna", &a]).0, 0);
    let suggestion = format!("role:anna={b}");
    let (code, doc, ..) = cast(&["auto", "--suggest", &suggestion]);
    assert_eq!(code, 0);
    assert_eq!(doc["outcome"]["kept"][0], "role:anna");
    let (_, shown, ..) = cast(&["show"]);
    assert_eq!(shown["casting"]["voices"]["anna"], a.as_str());

    // Explicit adoption replaces it.
    let (code, doc, ..) = cast(&["auto", "--suggest", &suggestion, "--adopt", "role:anna"]);
    assert_eq!(code, 0);
    assert_eq!(doc["outcome"]["adopted"][0], "role:anna");
    let (_, shown, ..) = cast(&["show"]);
    assert_eq!(shown["casting"]["voices"]["anna"], b.as_str());

    // Release the pin; the next run may change the binding.
    assert_eq!(cast(&["pin", "role:anna", "--release"]).0, 0);
    assert_eq!(cast(&["pin", "role:anna", "--release"]).0, 3);
    let back = format!("role:anna={a}");
    let (_, doc, ..) = cast(&["auto", "--suggest", &back]);
    assert_eq!(doc["outcome"]["applied"][0], "role:anna");
}

#[tokio::test]
async fn bad_arguments_are_exit_3_without_echoing_input() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    let onml = dir.path().join("buch.onml");
    std::fs::write(&onml, BOOK).unwrap();
    let onml = onml.to_str().unwrap();
    let project = project(&data).await;
    let v = voice(&data, dir.path(), "a", true);
    let cast = |args: &[&str]| {
        let mut full = vec!["cast", "--project", project.as_str()];
        full.extend_from_slice(args);
        run_in(&data, &full)
    };
    for args in [
        vec!["set", "role:ghost", &v, "--onml", onml],
        vec!["set", "anna", &v, "--onml", onml],
        vec!["set", "single", "not-a-voice", "--onml", onml],
        vec!["set", "single", &v],
        vec!["check"],
    ] {
        let (code, _, _, err) = cast(&args);
        assert_eq!(code, 3, "{args:?}: {err}");
        assert!(!err.contains("ghost") || err.contains("unknown role"));
    }
    let (code, ..) = run_in(&data, &["cast", "--project", "nope", "show"]);
    assert_eq!(code, 3);
    // Nothing was written by the failed calls.
    let (_, shown, ..) = cast(&["show"]);
    assert_eq!(shown["casting"]["revision"], 0);
}
