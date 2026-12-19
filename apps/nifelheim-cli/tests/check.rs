//! `nifelheim check onml` and `check audio` end to end, on synthetic files (ADR 0028).

use std::{path::Path, process::Command};

use nifelheim_audio::{AudioBuffer, Samples, encode_wav};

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

const LONG: &str = "Eins zwei drei. Vier fünf sechs. Sieben acht neun.";

fn write_onml(dir: &Path, says: &str) -> std::path::PathBuf {
    let path = dir.join("book.onml");
    std::fs::write(
        &path,
        format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<book xmlns="urn:opennarration:onml:1" version="1.0" lang="de">
<meta><title>T</title></meta>
<roles><role id="narrator" name="N"/><role id="oren" name="O"/></roles>
<body><chapter id="c1" title="K">{says}</chapter></body></book>"#
        ),
    )
    .unwrap();
    path
}

#[test]
fn check_onml_names_rules_scopes_and_numbers_and_never_text() {
    let d = tempfile::tempdir().unwrap();
    let f = write_onml(
        d.path(),
        &format!(r#"<say id="a" role="narrator">{LONG}</say>"#),
    );
    let (code, out, _) = run(&["--json", "check", "onml", p(&f), "--genre", "drama"]);
    assert_eq!(code, 0, "hints do not fail");
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["passed"], true);
    assert_eq!(v["profile"]["genre"], "drama");
    let first = &v["findings"][0];
    assert_eq!(first["rule"], "O-01");
    assert_eq!(first["scope"], "say:a");
    assert_eq!(first["severity"], "hint");
    assert!(!out.contains("Sieben"));
    let (code, text, _) = run(&["check", "onml", p(&f), "--genre", "drama"]);
    assert_eq!(code, 0);
    assert!(text.contains("hint O-01 say:a"), "{text}");
    assert!(text.trim_end().ends_with("passed"));
}

#[test]
fn a_profile_overlay_can_turn_a_rule_into_an_error_that_fails_the_command() {
    let d = tempfile::tempdir().unwrap();
    let f = write_onml(
        d.path(),
        &format!(r#"<say id="a" role="narrator">{LONG}</say>"#),
    );
    let overlay = d.path().join("profile.json");
    std::fs::write(&overlay, r#"{"rules":{"O-01":{"severity":"error"}}}"#).unwrap();
    let (code, out, err) = run(&[
        "--json",
        "check",
        "onml",
        p(&f),
        "--genre",
        "drama",
        "--profile",
        p(&overlay),
    ]);
    assert_eq!(code, 3);
    assert!(out.contains("\"blocking\":1"), "{out}");
    assert!(err.contains("check_failed"), "{err}");
    // A broken overlay is refused with its code.
    std::fs::write(&overlay, r#"{"rules":{"Z-99":{"source":"guess"}}}"#).unwrap();
    let (code, _, err) = run(&["--json", "check", "onml", p(&f), "--profile", p(&overlay)]);
    assert_eq!(code, 3);
    assert!(err.contains("profile_unknown_rule"), "{err}");
}

/// Bursts of a 200 Hz tone, `gap_ms` of silence between them.
fn speech_wav(path: &Path, bursts: usize, gap_ms: usize) {
    let rate = 16_000usize;
    let mut x: Vec<f32> = Vec::new();
    for _ in 0..bursts {
        for i in 0..rate * 2 {
            let t = i as f32 / rate as f32;
            let syllable = 0.5 - 0.5 * (2.0 * std::f32::consts::PI * 6.0 * t).cos();
            x.push(0.3 * (0.15 + 0.85 * syllable) * (2.0 * std::f32::consts::PI * 200.0 * t).sin());
        }
        x.extend(std::iter::repeat_n(0.0, rate * gap_ms / 1000));
    }
    let wav = encode_wav(&AudioBuffer {
        sample_rate: rate as u32,
        channels: 1,
        samples: Samples::Float32(x),
    })
    .unwrap();
    std::fs::write(path, wav).unwrap();
}

#[test]
fn check_audio_measures_a_wav_and_fails_on_a_missing_pause() {
    let d = tempfile::tempdir().unwrap();
    let wav = d.path().join("c.wav");
    speech_wav(&wav, 12, 250);
    let overlay = d.path().join("profile.json");
    std::fs::write(&overlay, r#"{"measure":{"min_scope_seconds":10}}"#).unwrap();
    let (code, out, err) = run(&[
        "--json",
        "check",
        "audio",
        p(&wav),
        "--profile",
        p(&overlay),
    ]);
    assert_eq!(code, 3, "{err}");
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    let a01 = v["findings"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["rule"] == "A-01")
        .unwrap();
    assert_eq!(
        (a01["severity"].as_str(), a01["limit"].as_f64()),
        (Some("error"), Some(2.0))
    );
    assert_eq!(a01["source"], "measured");
    assert_eq!(v["scopes"][0]["evaluated"], true);
    // Long pauses are enough for A-01.
    speech_wav(&wav, 12, 1500);
    let (code, out, _) = run(&[
        "--json",
        "check",
        "audio",
        p(&wav),
        "--profile",
        p(&overlay),
    ]);
    assert_eq!(code, 0, "{out}");
    // Without the overlay the 50 s file is too short for statistics and says so.
    let (code, text, _) = run(&["check", "audio", p(&wav)]);
    assert_eq!(code, 0);
    assert!(
        text.contains("skipped") && text.contains("scope_too_short"),
        "{text}"
    );
    assert!(text.contains("E-01,E-02 not_implemented"), "{text}");
}
