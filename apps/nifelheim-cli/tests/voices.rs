//! `nifelheim voices` and `nifelheim pronunciation` end to end. Only synthetic audio and text.

mod common;

use std::{
    io::Write,
    path::Path,
    process::{Command, Stdio},
};

use nifelheim_audio::{AudioBuffer, Samples, encode_wav};
use serde_json::Value;

fn run_in(data: &Path, args: &[&str], stdin: Option<&str>) -> (i32, Value, String, String) {
    common::accept_terms(data);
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
    {
        let mut pipe = child.stdin.take().unwrap();
        if let Some(text) = stdin {
            pipe.write_all(text.as_bytes()).unwrap();
        }
    }
    let out = child.wait_with_output().unwrap();
    let stdout = String::from_utf8(out.stdout).unwrap();
    (
        out.status.code().unwrap(),
        serde_json::from_str(stdout.lines().next().unwrap_or("null")).unwrap_or(Value::Null),
        stdout,
        String::from_utf8(out.stderr).unwrap(),
    )
}

fn bursts(seconds: f32, amp: f32, noise: f32) -> AudioBuffer {
    let rate = 24_000u32;
    let mut state = 0x9E37_79B9_7F4A_7C15u64;
    let v = (0..(seconds * rate as f32) as usize)
        .map(|i| {
            let t = i as f32 / rate as f32;
            let tone = (2.0 * std::f32::consts::PI * 220.0 * t).sin() * amp;
            let on = i % (rate as usize * 4 / 5) < rate as usize * 2 / 5;
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            let n = (state >> 11) as f32 / (1u64 << 52) as f32 * 2.0 - 1.0;
            (if on { tone } else { 0.0 }) + n * noise
        })
        .collect();
    AudioBuffer {
        sample_rate: rate,
        channels: 1,
        samples: Samples::Float32(v),
    }
}

fn wav(dir: &Path, name: &str, b: &AudioBuffer) -> String {
    let p = dir.join(name);
    std::fs::write(&p, encode_wav(b).unwrap()).unwrap();
    p.to_str().unwrap().to_owned()
}

#[test]
fn voice_lifecycle_lock_warnings_transcript_delete() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    let clean = wav(dir.path(), "clean.wav", &bursts(6.0, 0.5, 0.0));
    let noisy = wav(dir.path(), "noisy.wav", &bursts(8.0, 0.5, 0.1));

    // Import without consent: kept, but locked for production.
    let (code, doc, _, err) = run_in(&data, &["voices", "import", &clean, "--name", "Anna"], None);
    assert_eq!(code, 0, "{err}");
    let id = doc["voice"]["id"].as_str().unwrap().to_owned();
    let reference = doc["reference_id"].as_str().unwrap().to_owned();
    assert_eq!(doc["voice"]["locked"], true);
    assert_eq!(doc["voice"]["locked_reason"], "no_consent");
    assert_eq!(doc["warnings"].as_array().unwrap().len(), 0);

    // `check` exits 3 while locked.
    let (code, doc, _, _) = run_in(&data, &["voices", "check", &id], None);
    assert_eq!(code, 3);
    assert_eq!(doc["locked_reason"], "no_consent");

    // A second, noisy reference warns with a readable code but is kept.
    let (code, doc, _, err) = run_in(&data, &["voices", "import", &noisy, "--voice", &id], None);
    assert_eq!(code, 0, "{err}");
    assert_eq!(doc["warnings"][0]["code"], "noisy");
    assert!(
        doc["warnings"][0]["message"]
            .as_str()
            .unwrap()
            .contains("noise")
    );

    // Transcript: needs --reference with two references; manual correction persists.
    let (code, _, _, _) = run_in(&data, &["voices", "transcript", &id, "Hallo"], None);
    assert_eq!(code, 3);
    let (code, doc, _, err) = run_in(
        &data,
        &[
            "voices",
            "transcript",
            &id,
            "--reference",
            &reference,
            "Hallo Welt",
        ],
        None,
    );
    assert_eq!(code, 0, "{err}");
    assert_eq!(doc["transcript"], "Hallo Welt");
    let tfile = dir.path().join("t.txt");
    std::fs::write(&tfile, "Aus Datei").unwrap();
    let (code, doc, _, _) = run_in(
        &data,
        &[
            "voices",
            "transcript",
            &id,
            "--reference",
            &reference,
            "--file",
            tfile.to_str().unwrap(),
        ],
        None,
    );
    assert_eq!(code, 0);
    assert_eq!(doc["transcript"], "Aus Datei");
    let (_, doc, _, _) = run_in(&data, &["voices", "show", &id], None);
    assert_eq!(
        doc["voice"]["references"][0]["transcript_source"],
        "imported"
    );

    // The plain confirmation (ADR 0024) unlocks; the notes are optional. Withdraw it, then
    // confirm again with all three notes.
    let (code, doc, _, err) = run_in(&data, &["voices", "consent", &id, "--confirm"], None);
    assert_eq!(code, 0, "{err}");
    assert_eq!(doc["voice"]["locked"], false);
    let (_, doc, _, _) = run_in(&data, &["voices", "consent", &id, "--revoke"], None);
    assert_eq!(doc["voice"]["locked"], true);
    let (code, doc, _, err) = run_in(
        &data,
        &[
            "voices",
            "consent",
            &id,
            "--subject",
            "Anna (synthetic)",
            "--origin",
            "generated",
            "--authorization",
            "own test material",
        ],
        None,
    );
    assert_eq!(code, 0, "{err}");
    assert_eq!(doc["voice"]["locked"], false);
    let (code, doc, _, _) = run_in(&data, &["voices", "check", &id], None);
    assert_eq!(code, 0);
    assert_eq!(doc["ok"], true);
    // Warnings of the noisy reference are reported by check without failing it.
    assert_eq!(doc["references"][1]["warnings"][0]["code"], "noisy");

    // Revoking locks again.
    let (_, doc, _, _) = run_in(&data, &["voices", "consent", &id, "--revoke"], None);
    assert_eq!(doc["voice"]["locked"], true);

    let (_, doc, _, _) = run_in(&data, &["voices", "list"], None);
    assert_eq!(doc["voices"].as_array().unwrap().len(), 1);

    // Delete removes the profile directory completely.
    let (code, _, _, err) = run_in(&data, &["voices", "delete", &id], None);
    assert_eq!(code, 0, "{err}");
    assert!(!data.join("voices").join(&id).exists());
    let (code, doc, _, _) = run_in(&data, &["voices", "show", &id], None);
    assert_eq!(code, 3);
    assert_eq!(doc, Value::Null); // errors go to stderr as JSON
    let (_, doc, _, _) = run_in(&data, &["voices", "list"], None);
    assert!(doc["voices"].as_array().unwrap().is_empty());
}

#[test]
fn import_with_consent_flags_is_usable_and_bad_input_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    let clean = wav(dir.path(), "clean.wav", &bursts(6.0, 0.5, 0.0));
    let (code, doc, _, err) = run_in(
        &data,
        &[
            "voices",
            "import",
            &clean,
            "--name",
            "Berta",
            "--transcript",
            "Text",
            "--subject",
            "Berta",
            "--origin",
            "synthetic",
            "--authorization",
            "own",
        ],
        None,
    );
    assert_eq!(code, 0, "{err}");
    assert_eq!(doc["voice"]["locked"], false);
    assert_eq!(doc["voice"]["references"][0]["transcript"], "Text");

    let bad = dir.path().join("bad.wav");
    std::fs::write(&bad, b"nope").unwrap();
    let (code, _, _, err) = run_in(
        &data,
        &["voices", "import", bad.to_str().unwrap(), "--name", "X"],
        None,
    );
    assert_ne!(code, 0);
    assert!(!err.contains("bad.wav"), "error must not echo paths: {err}");
    let (code, _, _, _) = run_in(
        &data,
        &["voices", "import", &clean, "--name", "X", "--voice", "y"],
        None,
    );
    assert_eq!(code, 2);
    let (code, _, _, _) = run_in(&data, &["voices", "show", "../etc"], None);
    assert_eq!(code, 3);
    let (code, _, _, _) = run_in(
        &data,
        &["voices", "import", "../x.wav", "--name", "X"],
        None,
    );
    assert_eq!(code, 3);
}

#[tokio::test]
async fn pronunciation_global_project_and_apply() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    let project = {
        let core = common::open_core(&data).await;
        core.create_project("Buch").await.unwrap().id.to_string()
    };

    let (code, doc, _, err) = run_in(&data, &["pronunciation", "add", "API", "A P I"], None);
    assert_eq!(code, 0, "{err}");
    assert_eq!(doc["id"], "r0001");
    let (code, _, _, err) = run_in(
        &data,
        &[
            "pronunciation",
            "add",
            "SQL",
            "Sequel",
            "--project",
            &project,
            "--priority",
            "-1",
        ],
        None,
    );
    assert_eq!(code, 0, "{err}");
    let (code, _, _, _) = run_in(&data, &["pronunciation", "add", "", "x"], None);
    assert_eq!(code, 3);

    let (_, doc, _, _) = run_in(
        &data,
        &["pronunciation", "list", "--project", &project],
        None,
    );
    let rules = doc["rules"].as_array().unwrap();
    assert_eq!(rules.len(), 2);
    assert_eq!(rules[0]["scope"], "project");
    assert_eq!(rules[1]["scope"], "global");
    let (_, doc, _, _) = run_in(&data, &["pronunciation", "list"], None);
    assert_eq!(doc["rules"].as_array().unwrap().len(), 1);

    // Apply reads stdin, never writes a file; the project adds its rule.
    let text = "Die API und SQL.\n";
    let (code, doc, _, err) = run_in(
        &data,
        &["pronunciation", "apply", "--project", &project],
        Some(text),
    );
    assert_eq!(code, 0, "{err}");
    assert_eq!(doc["text"], "Die A P I und Sequel.\n");
    assert_eq!(doc["replacements"].as_array().unwrap().len(), 2);
    let (_, doc, _, _) = run_in(&data, &["pronunciation", "apply"], Some(text));
    assert_eq!(doc["text"], "Die A P I und SQL.\n");

    // Plain output prints the spoken text only.
    let out = Command::new(env!("CARGO_BIN_EXE_nifelheim"))
        .args([
            "--data-dir",
            data.to_str().unwrap(),
            "pronunciation",
            "apply",
            "Die API.",
        ])
        .output()
        .unwrap();
    assert_eq!(String::from_utf8(out.stdout).unwrap(), "Die A P I.\n");

    // Source file given with --text-file stays byte-identical.
    let src = dir.path().join("quelle.txt");
    std::fs::write(&src, "API\n").unwrap();
    let (code, doc, _, _) = run_in(
        &data,
        &[
            "pronunciation",
            "apply",
            "--text-file",
            src.to_str().unwrap(),
        ],
        None,
    );
    assert_eq!(code, 0);
    assert_eq!(doc["text"], "A P I\n");
    assert_eq!(std::fs::read(&src).unwrap(), b"API\n");

    let (code, _, _, _) = run_in(&data, &["pronunciation", "remove", "r0001"], None);
    assert_eq!(code, 0);
    let (code, _, _, _) = run_in(&data, &["pronunciation", "remove", "r0001"], None);
    assert_eq!(code, 3);
    let (code, _, _, _) = run_in(&data, &["pronunciation", "list", "--project", "nope"], None);
    assert_eq!(code, 3);
}

#[test]
fn portable_profile_checks_digest_and_never_adopts_rights() {
    use nifelheim_audio::{MasterFormat, apply_gain, decode_flac_limited, encode_flac};
    let d = tempfile::tempdir().unwrap();
    let data = d.path().join("data");
    std::fs::create_dir(&data).unwrap();
    let audio = apply_gain(&bursts(4.0, 0.3, 0.0), 0.0, MasterFormat::Pcm16);
    let bytes = encode_flac(&audio).unwrap();
    assert!(decode_flac_limited(&bytes, 100).is_err());
    let file = d.path().join("profile.json");
    let reference = d.path().join("reference.flac");
    std::fs::write(&reference, &bytes).unwrap();
    let mut profile = serde_json::json!({
        "schema":"nifelheim-voice-profile/v1","name":"Probe","role":"test","voice":{"character":"ruhig"},
        "variants":{"quality":{"model":"voxcpm2-bf16"},"compact":{"model":"qwen3-tts-1.7b-base-8bit"}},
        "reference":{"file":"../reference.flac","sha256":nifelheim_project::sha256_hex(&bytes),"transcript":"Probe"},
        "sound":{"target_lufs":-18.9,"tolerance_lu":0.21,"max_true_peak_dbtp":-1.0,"max_noise_floor_dbfs":-40.0,"recording":"Trocken","role_direction":"Von oben"},
        "rights":{"authorization":"ignored"},"consent":true
    });
    let args = ["voices", "import-profile", file.to_str().unwrap()];
    std::fs::write(&file, profile.to_string()).unwrap();
    assert_ne!(run_in(&data, &args, None).0, 0);
    profile["reference"]["file"] = "reference.flac".into();
    std::fs::write(&file, profile.to_string()).unwrap();
    let (rc, result, _, err) = run_in(&data, &args, None);
    assert_eq!(rc, 0, "{err} {result}");
    let v = &result["voice"];
    assert_eq!(v["locked"], true);
    assert!(v["consent"].is_null());
    assert_eq!(v["portable"]["character"], "ruhig");
    assert_eq!(v["portable"]["sound"], profile["sound"]);
    assert_eq!(v["references"][0]["transcript"], "Probe");
    std::fs::write(&reference, b"changed").unwrap();
    assert_ne!(run_in(&data, &args, None).0, 0);
    let (_, shown, _, _) = run_in(&data, &["voices", "show", v["id"].as_str().unwrap()], None);
    assert_eq!(shown, result);
}
