//! `nifelheim video` end to end: synthetic videos from ffmpeg (not checked in), the mock engine
//! as the speaker. Nothing here is a real model.

use std::{
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

use serde_json::{Value, json};

const MODEL: &str = "voxcpm2-8bit";

fn have(tool: &str) -> bool {
    Command::new(tool)
        .arg("-version")
        .output()
        .is_ok_and(|o| o.status.success())
}

struct Env {
    dir: tempfile::TempDir,
}

impl Env {
    fn new() -> Self {
        Self {
            dir: tempfile::tempdir().unwrap(),
        }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    fn s(&self, name: &str) -> String {
        self.path(name).to_str().unwrap().to_owned()
    }

    fn run(&self, args: &[&str]) -> (i32, Value, String) {
        let out = Command::new(env!("CARGO_BIN_EXE_nifelheim"))
            .arg("--json")
            .arg("--data-dir")
            .arg(self.path("data"))
            .env_remove("NIFELHEIM_MANIFEST_DIR")
            .env_remove("NIFELHEIM_MOCK_DELAY_MS")
            .env_remove("NIFELHEIM_MOCK_AUDIO")
            .args(args)
            .stdin(Stdio::null())
            .output()
            .unwrap();
        let stdout = String::from_utf8(out.stdout).unwrap();
        let stderr = String::from_utf8(out.stderr).unwrap();
        let first = stdout
            .lines()
            .next()
            .or_else(|| stderr.lines().next())
            .unwrap_or("null");
        (
            out.status.code().unwrap(),
            serde_json::from_str(first).unwrap_or(Value::Null),
            stderr,
        )
    }

    fn video(&self, name: &str, seconds: u32, audio: bool) -> String {
        let p = self.path(name);
        let mut c = Command::new("ffmpeg");
        c.args(["-nostdin", "-loglevel", "error", "-y", "-f", "lavfi", "-i"])
            .arg(format!("testsrc=duration={seconds}:size=160x120:rate=25"));
        if audio {
            c.args(["-f", "lavfi", "-i"])
                .arg(format!("sine=frequency=440:duration={seconds}"));
        }
        c.args(["-c:v", "libx264", "-pix_fmt", "yuv420p"]);
        if audio {
            c.args(["-c:a", "aac", "-shortest"]);
        }
        assert!(c.arg(&p).status().unwrap().success());
        p.to_str().unwrap().to_owned()
    }
}

/// Mock speech lasts 60 ms per character: s1 20 characters (1200 ms), s2 40 characters plus a
/// 1000 ms pause (3400 ms) in a 2500 ms window, s3 17 characters.
const SCRIPT: &str = "\
[00:00.000 - 00:03.000 | Erzähler | s1] Hallo und willkommen.

[00:03.000 - 00:05.500 | Erzähler | s2] Zweiter Satz mit einer Pause. [Pause: 1000ms] Und weiter.

[00:06.000 - 00:09.000 | Erzähler | s3] Das war es schon.
";

/// A design profile in the data directory of `env` (terms accepted); locked without `confirm`.
fn design_profile(env: &Env, name: &str, confirm: bool) -> String {
    let data = env.path("data");
    if !data.join("terms.jsonl").exists() {
        nifelheim_core::terms::accept(
            &data,
            &nifelheim_core::Actor::human("test"),
            nifelheim_core::terms::TermsLang::De,
        )
        .unwrap();
    }
    let mut args = vec![
        "voices",
        "design",
        "create",
        "--name",
        name,
        "--description",
        "ruhige, sachliche Stimme",
    ];
    if confirm {
        args.push("--confirm");
    }
    let (code, doc, err) = env.run(&args);
    assert_eq!(code, 0, "{err} {doc}");
    doc["voice"]["id"].as_str().unwrap().to_owned()
}

fn project(env: &Env, audio: bool) -> (String, String) {
    let video = env.video("v.mp4", 10, audio);
    let script = env.s("script.md");
    std::fs::write(&script, SCRIPT).unwrap();
    let dir = env.s("proj");
    let (code, doc, err) = env.run(&[
        "video",
        "import",
        &dir,
        "--video",
        &video,
        "--script",
        &script,
        "--speaker",
        "Erzähler",
    ]);
    assert_eq!(code, 0, "{err} {doc}");
    assert_eq!(doc["segments"], 3);
    (dir, video)
}

#[test]
fn probe_reads_a_video_and_refuses_a_text_file() {
    if !(have("ffmpeg") && have("ffprobe")) {
        return;
    }
    let env = Env::new();
    let video = env.video("v.mp4", 2, true);
    let (code, doc, err) = env.run(&["video", "probe", &video]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(doc["media"]["container"], "mp4");
    assert_eq!(doc["media"]["video"]["frameRate"]["num"], 25);
    assert_eq!(doc["media"]["audio"].as_array().unwrap().len(), 1);
    let junk = env.s("junk.mp4");
    std::fs::write(&junk, "text").unwrap();
    let (code, doc, _) = env.run(&["video", "probe", &junk]);
    assert_eq!(code, 3);
    assert_eq!(doc["error"]["code"], "media_unreadable");
}

#[test]
fn from_script_to_conflict_to_retiming_to_export() {
    if !(have("ffmpeg") && have("ffprobe")) {
        return;
    }
    let env = Env::new();
    let (dir, video) = project(&env, true);

    // The overlength is a conflict: exit 3, estimated (no speech yet).
    let (code, doc, _) = env.run(&["video", "conflicts", &dir]);
    assert_eq!(code, 3);
    assert_eq!(doc["conflicts"][0]["segment"], "s2");
    assert_eq!(doc["conflicts"][0]["basis"], "estimated");
    assert!(
        !doc.to_string().contains("willkommen"),
        "no script text in the output"
    );

    // Automatic mode renders the speech, prepares subtitles, collects the overlength.
    let (code, doc, err) = env.run(&[
        "video", "auto", &dir, "--track", "de", "--model", MODEL, "--engine", "mock",
    ]);
    assert_eq!(code, 3, "{err} {doc}");
    assert_eq!(
        doc["report"]["render"]["rendered"]
            .as_array()
            .unwrap()
            .len(),
        3
    );
    assert_eq!(doc["report"]["reviewItems"], 1);
    assert!(Path::new(&dir).join("subtitles/de.srt").is_file());
    let (_, doc, _) = env.run(&["video", "conflicts", &dir]);
    assert_eq!(doc["conflicts"][0]["basis"], "measured");

    // Plan and export refuse while the conflict stands, and write nothing.
    let (code, doc, _) = env.run(&["video", "plan", &dir, "--track", "de"]);
    assert_eq!(code, 3);
    assert!(
        doc["plan"]["blockers"]
            .as_array()
            .unwrap()
            .iter()
            .any(|b| b["code"] == "overlong")
    );
    let mp4 = env.s("out.mp4");
    let (code, doc, _) = env.run(&[
        "video", "export", &dir, "--track", "de", "--video", &video, "--mp4", &mp4,
    ]);
    assert_eq!(code, 3);
    assert_eq!(doc["ok"], false);
    assert!(!Path::new(&mp4).exists());

    // Edit mode: jump to the conflict, see the proposal, apply it, restart-proof.
    let (code, doc, err) = env.run(&["video", "open", &dir, "de/s2/overlong"]);
    assert_eq!(code, 0, "{err}");
    assert!(doc["target"]["proposal"]["pauseCutMs"].as_u64().unwrap() > 0);
    let (code, doc, err) = env.run(&[
        "video",
        "retime",
        &dir,
        "--track",
        "de",
        "--segment",
        "s2",
        "--apply",
    ]);
    assert_eq!(code, 0, "{err} {doc}");
    let (code, doc, _) = env.run(&["video", "show", &dir]);
    assert_eq!(code, 0);
    assert_eq!(doc["mode"], "edit");
    assert_eq!(doc["selection"]["segment"], "s2");
    assert_eq!(doc["review"].as_array().unwrap().len(), 0);
    let (code, _, _) = env.run(&["video", "conflicts", &dir]);
    assert_eq!(code, 0);

    // Export: MP4, WAV and subtitles; the CLI checks the MP4 itself.
    let (wav, srt, vtt) = (env.s("out.wav"), env.s("out.srt"), env.s("out.vtt"));
    let (code, doc, err) = env.run(&[
        "video", "export", &dir, "--track", "de", "--video", &video, "--mp4", &mp4, "--wav", &wav,
        "--srt", &srt, "--vtt", &vtt,
    ]);
    assert_eq!(code, 0, "{err} {doc}");
    let v = &doc["export"]["verify"];
    assert_eq!(v["problems"].as_array().unwrap().len(), 0, "{v}");
    assert_eq!(
        (v["audioStreams"].as_u64(), v["subtitleStreams"].as_u64()),
        (Some(1), Some(1))
    );
    // Independent check with ffprobe: duration and streams of the file on disk.
    let probe = Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-show_format",
            "-show_streams",
            "-of",
            "json",
            &mp4,
        ])
        .output()
        .unwrap();
    let p: Value = serde_json::from_slice(&probe.stdout).unwrap();
    let dur: f64 = p["format"]["duration"].as_str().unwrap().parse().unwrap();
    assert!((9.8..=10.2).contains(&dur), "{dur}");
    let kinds: Vec<&str> = p["streams"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["codec_type"].as_str().unwrap())
        .collect();
    assert_eq!(kinds.iter().filter(|k| **k == "video").count(), 1);
    assert_eq!(kinds.iter().filter(|k| **k == "audio").count(), 1);
    assert_eq!(kinds.iter().filter(|k| **k == "subtitle").count(), 1);
    assert!(Path::new(&wav).is_file() && Path::new(&srt).is_file() && Path::new(&vtt).is_file());
    // Another video than the imported one is refused.
    let other = env.video("other.mp4", 10, false);
    let (code, doc, _) = env.run(&[
        "video",
        "export",
        &dir,
        "--track",
        "de",
        "--video",
        &other,
        "--mp4",
        &env.s("o2.mp4"),
    ]);
    assert_eq!(code, 3);
    assert_eq!(doc["error"]["code"], "media_changed");
}

#[test]
fn manual_retiming_edits_languages_and_proposals_through_the_cli() {
    if !(have("ffmpeg") && have("ffprobe")) {
        return;
    }
    let env = Env::new();
    let (dir, _) = project(&env, false);
    // Hand-set values outside the limits are refused.
    let (code, doc, _) = env.run(&[
        "video",
        "retime",
        &dir,
        "--track",
        "de",
        "--segment",
        "s2",
        "--tempo",
        "1400",
        "--pause-cut",
        "0",
    ]);
    assert_eq!(code, 3);
    assert_eq!(doc["error"]["code"], "retime_limit");
    let (code, doc, _) = env.run(&["video", "retime", &dir, "--track", "de", "--segment", "s2"]);
    assert_eq!(code, 0);
    assert!(doc["proposal"]["pauseCutMs"].as_u64().unwrap() > 0);
    let (code, _, _) = env.run(&[
        "video",
        "retime",
        &dir,
        "--track",
        "de",
        "--segment",
        "s2",
        "--apply",
    ]);
    assert!(code == 0 || code == 3);
    let (code, _, _) = env.run(&[
        "video",
        "retime",
        &dir,
        "--track",
        "de",
        "--segment",
        "s2",
        "--undo",
    ]);
    assert_eq!(code, 0);
    let (code, doc, _) = env.run(&[
        "video",
        "retime",
        &dir,
        "--track",
        "de",
        "--segment",
        "s2",
        "--undo",
    ]);
    assert_eq!((code, &doc["error"]["code"]), (3, &json!("no_retime")));

    // A second language with the same scenes.
    let texts = env.s("en.json");
    std::fs::write(&texts, r#"{"s1":"Hello","s2":"Second","s3":"Done"}"#).unwrap();
    let (code, doc, err) = env.run(&[
        "video",
        "track",
        &dir,
        "--language",
        "en",
        "--from",
        "de",
        "--texts",
        &texts,
    ]);
    assert_eq!(code, 0, "{err} {doc}");
    let (_, doc, _) = env.run(&["video", "show", &dir]);
    assert_eq!(doc["tracks"].as_array().unwrap().len(), 2);
    assert_eq!(doc["tracks"][1]["segments"][1]["sceneId"], "s2");
    design_profile(&env, "narrator-en", true);
    let (code, _, _) = env.run(&[
        "video",
        "edit",
        &dir,
        "profile",
        "--track",
        "en",
        "Erzähler",
        "--voice",
        "narrator-en",
    ]);
    assert_eq!(code, 0);
    let (code, doc, _) = env.run(&[
        "video",
        "edit",
        &dir,
        "text",
        "--track",
        "en",
        "s1",
        "Hello there",
    ]);
    assert_eq!(code, 0, "{doc}");
    let (code, doc, _) = env.run(&["video", "edit", &dir, "text", "--track", "en", "s1", "  "]);
    assert_eq!((code, &doc["error"]["code"]), (3, &json!("text_empty")));
    let (code, _, _) = env.run(&["video", "edit", &dir, "mix", "--speaker-gain", "-2"]);
    assert_eq!(code, 0);
    let (code, doc, _) = env.run(&["video", "edit", &dir, "mix", "--speaker-gain", "40"]);
    assert_eq!(
        (code, &doc["error"]["code"]),
        (3, &json!("project_invalid"))
    );

    // A script change at a place fixed by hand becomes a proposal, not an overwrite.
    let newer = env.s("new.md");
    std::fs::write(
        &newer,
        SCRIPT.replace("Hallo und willkommen.", "Hallo zusammen."),
    )
    .unwrap();
    let (code, doc, err) = env.run(&[
        "video",
        "auto",
        &dir,
        "--track",
        "de",
        "--script",
        &newer,
        "--speaker",
        "Erzähler",
        "--model",
        MODEL,
        "--engine",
        "mock",
    ]);
    assert_eq!(code, 3, "{err}");
    assert_eq!(doc["report"]["script"]["updated"], json!(["s1"]));
    let (_, _, _) = env.run(&[
        "video",
        "edit",
        &dir,
        "text",
        "--track",
        "de",
        "s3",
        "Von Hand.",
    ]);
    std::fs::write(
        &newer,
        SCRIPT.replace("Das war es schon.", "Aus dem Skript."),
    )
    .unwrap();
    let (code, doc, _) = env.run(&[
        "video",
        "auto",
        &dir,
        "--track",
        "de",
        "--script",
        &newer,
        "--speaker",
        "Erzähler",
        "--model",
        MODEL,
        "--engine",
        "mock",
    ]);
    assert_eq!(code, 3);
    assert_eq!(doc["report"]["script"]["proposed"], json!(["s3"]));
    let (code, _, _) = env.run(&["video", "edit", &dir, "adopt", "--track", "de", "s3"]);
    assert_eq!(code, 0);
}

#[test]
fn rate_loudness_and_a_multi_language_mp4_through_the_cli() {
    if !(have("ffmpeg") && have("ffprobe")) {
        return;
    }
    let env = Env::new();
    let (dir, video) = project(&env, false);
    let (code, _, _) = env.run(&[
        "video",
        "edit",
        &dir,
        "profile",
        "--track",
        "de",
        "Erzähler",
        "--model",
        MODEL,
    ]);
    assert_eq!(code, 0);
    // Nothing rendered, nothing to measure.
    let (code, doc, _) = env.run(&["video", "rate", &dir, "--track", "de"]);
    assert_eq!((code, &doc["error"]["code"]), (3, &json!("speech_missing")));
    let (_, _, err) = env.run(&[
        "video", "auto", &dir, "--track", "de", "--model", MODEL, "--engine", "mock",
    ]);
    assert!(!err.contains("panicked"), "{err}");
    let (code, doc, err) = env.run(&["video", "rate", &dir, "--track", "de"]);
    assert_eq!(code, 0, "{err} {doc}");
    let r = &doc["rates"][0];
    assert_eq!(r["model"], MODEL);
    assert!(r["charsPerSecond"].as_f64().unwrap() > 0.0);
    assert_eq!(r["takes"], 3);
    assert_eq!(doc["adopted"].as_array().unwrap().len(), 0);
    assert!(
        !std::fs::read_to_string(Path::new(&dir).join("video.json"))
            .unwrap()
            .contains("speechRates"),
        "a measurement alone changes nothing"
    );
    let (code, doc, _) = env.run(&["video", "rate", &dir, "--track", "de", "--adopt"]);
    assert_eq!(code, 0);
    assert_eq!(doc["adopted"], json!([MODEL]));
    let saved: Value =
        serde_json::from_str(&std::fs::read_to_string(Path::new(&dir).join("video.json")).unwrap())
            .unwrap();
    assert_eq!(
        saved["settings"]["speechRates"][MODEL]["source"],
        "rendered takes"
    );

    // Loudness setting: bounds are checked, `--off` removes it.
    let (code, doc, _) = env.run(&["video", "edit", &dir, "loudness", "--target", "5"]);
    assert_eq!(
        (code, &doc["error"]["code"]),
        (3, &json!("project_invalid"))
    );
    let (code, _, err) = env.run(&["video", "edit", &dir, "loudness", "--target", "-24"]);
    assert_eq!(code, 0, "{err}");

    // A second language, voiced, and one MP4 with both.
    let texts = env.s("en.json");
    std::fs::write(&texts, r#"{"s1":"Hello","s2":"Second","s3":"Done"}"#).unwrap();
    let (code, _, err) = env.run(&[
        "video",
        "track",
        &dir,
        "--language",
        "en",
        "--from",
        "de",
        "--texts",
        &texts,
    ]);
    assert_eq!(code, 0, "{err}");
    let (_, _, _) = env.run(&[
        "video", "auto", &dir, "--track", "en", "--model", MODEL, "--engine", "mock",
    ]);
    let (code, _, err) = env.run(&[
        "video",
        "retime",
        &dir,
        "--track",
        "de",
        "--segment",
        "s2",
        "--apply",
    ]);
    assert_eq!(code, 0, "{err}");
    let mp4 = env.s("multi.mp4");
    let (code, doc, _) = env.run(&[
        "video",
        "export",
        &dir,
        "--track",
        "de",
        "--also-track",
        "en",
        "--video",
        &video,
        "--mp4",
        &mp4,
        "--wav",
        &env.s("x.wav"),
    ]);
    assert_eq!(code, 3, "one MP4 only: {doc}");
    let (code, doc, err) = env.run(&[
        "video",
        "export",
        &dir,
        "--track",
        "de",
        "--also-track",
        "en",
        "--video",
        &video,
        "--mp4",
        &mp4,
    ]);
    assert_eq!(code, 0, "{err} {doc}");
    let v = &doc["export"]["verify"];
    assert_eq!(v["problems"].as_array().unwrap().len(), 0, "{v}");
    assert_eq!(v["audioStreams"], 2);
    assert_eq!(v["audioLanguages"], json!(["deu", "eng"]));
    assert_eq!(
        doc["export"]["speakerLoudness"].as_array().unwrap().len(),
        2
    );
    let probe = Command::new("ffprobe")
        .args(["-v", "error", "-show_streams", "-of", "json", &mp4])
        .output()
        .unwrap();
    let p: Value = serde_json::from_slice(&probe.stdout).unwrap();
    let audio: Vec<&Value> = p["streams"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|s| s["codec_type"] == "audio")
        .collect();
    assert_eq!(audio.len(), 2);
    assert_eq!(audio[0]["tags"]["language"], "deu");
    assert_eq!(audio[1]["tags"]["language"], "eng");
    assert_eq!(audio[1]["tags"]["handler_name"], "en");
    // `--also-track` needs --mp4.
    let (code, _, _) = env.run(&[
        "video",
        "export",
        &dir,
        "--track",
        "de",
        "--also-track",
        "en",
        "--srt",
        &env.s("a.srt"),
    ]);
    assert_ne!(code, 0);
    let (code, _, _) = env.run(&["video", "edit", &dir, "loudness", "--off"]);
    assert_eq!(code, 0);
}

#[test]
fn import_through_transcription_with_a_fake_recognizer() {
    if !(have("ffmpeg") && have("ffprobe")) {
        return;
    }
    let env = Env::new();
    let video = env.video("v.mp4", 3, true);
    let fake = env.s("fake.json");
    std::fs::write(
        &fake,
        r#"{"original.wav": "Gesprochener Text aus dem Ton."}"#,
    )
    .unwrap();
    let dir = env.s("proj");
    let (code, doc, err) = env.run(&[
        "video",
        "import",
        &dir,
        "--video",
        &video,
        "--transcribe",
        "--language",
        "de",
        "--asr-fake",
        &fake,
    ]);
    assert_eq!(code, 0, "{err} {doc}");
    assert_eq!(doc["segments"], 1);
    // A silent video cannot be transcribed.
    let silent = env.video("silent.mp4", 3, false);
    let (code, doc, _) = env.run(&[
        "video",
        "import",
        &env.s("p2"),
        "--video",
        &silent,
        "--transcribe",
        "--asr-fake",
        &fake,
    ]);
    assert_eq!(
        (code, &doc["error"]["code"]),
        (3, &json!("no_audio_stream"))
    );
    // An existing project is not replaced without --force.
    let (code, _, _) = env.run(&[
        "video",
        "import",
        &dir,
        "--video",
        &video,
        "--transcribe",
        "--asr-fake",
        &fake,
    ]);
    assert_eq!(code, 3);
}

fn request(env: &Env, body: &Value) -> String {
    let p = env.s("req.json");
    std::fs::write(&p, body.to_string()).unwrap();
    p
}

#[test]
fn speak_gives_a_wav_and_the_actual_marks_for_node_scripts() {
    if !have("ffmpeg") {
        return;
    }
    let env = Env::new();
    // Mock speech: 60 ms per character.
    let req = request(
        &env,
        &json!({
            "version": 1, "language": "de", "durationMs": 9000,
            "segments": [
                {"id": "a", "text": "Hallo Welt, schön dich zu sehen.", "startMs": 0, "targetEndMs": 3000},
                {"id": "b", "text": "Zweiter Satz. [Pause: 800ms] Und der Schluss.", "startMs": 3000, "targetEndMs": 5000},
                {"id": "c", "text": "Der folgt dem vorigen ohne Startzeit."}
            ]
        }),
    );
    let (wav, result) = (env.s("o.wav"), env.s("result.json"));
    let (code, doc, err) = env.run(&[
        "video", "speak", "--in", &req, "--out", &wav, "--result", &result, "--model", MODEL,
        "--engine", "mock",
    ]);
    assert_eq!(code, 0, "{err} {doc}");
    let r = &doc["result"];
    assert_eq!(r["voiceApplied"], false);
    assert_eq!(r["durationMs"], 9000);
    assert_eq!(r["conflicts"], 0);
    let segs = r["segments"].as_array().unwrap();
    assert_eq!(segs[0]["startMs"], 0);
    assert_eq!(segs[0]["endMs"], 32 * 60);
    assert_eq!(segs[1]["status"], "retimed", "{r}");
    assert!(segs[1]["endMs"].as_u64().unwrap() <= 5_000);
    assert_eq!(
        segs[2]["startMs"].as_u64().unwrap(),
        segs[1]["endMs"].as_u64().unwrap() + 250
    );
    // The file result is the same JSON as in the output, and the WAV has the stated length.
    let file: Value = serde_json::from_slice(&std::fs::read(&result).unwrap()).unwrap();
    assert_eq!(&file, r);
    let bytes = std::fs::read(&wav).unwrap();
    let w = nifelheim_audio::decode_wav(&bytes).unwrap();
    assert_eq!(w.frames() * 1000 / u64::from(w.sample_rate), 9000);
    assert!(
        !doc.to_string().contains("Hallo Welt"),
        "no text in the output"
    );
}

#[test]
fn speak_checks_the_profile_before_writing_and_reports_its_use() {
    let env = Env::new();
    let wav = env.s("speech.wav");
    let result = env.s("speech.json");
    let run = |voice: &str| {
        let req = request(
            &env,
            &json!({
                "version": 1, "language": "de", "voice": voice,
                "segments": [{"id": "a", "text": "Test."}]
            }),
        );
        env.run(&[
            "video", "speak", "--in", &req, "--out", &wav, "--result", &result, "--model", MODEL,
            "--engine", "mock",
        ])
    };
    let locked = design_profile(&env, "Gesperrt", false);
    let (code, doc, _) = run(&locked);
    assert_ne!(code, 0);
    assert_eq!(doc["error"]["code"], "voice_blocked_no_consent");
    assert!(!std::path::Path::new(&wav).exists());
    assert!(!std::path::Path::new(&result).exists());
    let voice = design_profile(&env, "Testprofil", true);
    let (code, doc, err) = run(&voice);
    assert_eq!(code, 0, "{err} {doc}");
    assert_eq!(doc["result"]["voiceApplied"], true);
    let file: Value = serde_json::from_slice(&std::fs::read(result).unwrap()).unwrap();
    assert_eq!(doc["result"], file);
}

#[test]
fn speak_exits_3_on_a_conflict_but_still_writes_the_wav() {
    let env = Env::new();
    let req = request(
        &env,
        &json!({"version": 1, "language": "de", "autoRetime": false, "segments": [
            {"id": "a", "text": "Dieser Text ist viel zu lang für das Ziel.", "startMs": 0, "targetEndMs": 500}]}),
    );
    let wav = env.s("o.wav");
    let (code, doc, _) = env.run(&[
        "video", "speak", "--in", &req, "--out", &wav, "--model", MODEL, "--engine", "mock",
    ]);
    assert_eq!(code, 3);
    assert_eq!(doc["result"]["conflicts"], 1);
    assert_eq!(doc["result"]["segments"][0]["status"], "overlong");
    assert!(Path::new(&wav).is_file());
    // A bad request is refused before any engine starts.
    let bad = request(&env, &json!({"version": 9, "segments": []}));
    let (code, doc, _) = env.run(&[
        "video", "speak", "--in", &bad, "--out", &wav, "--model", MODEL, "--engine", "mock",
    ]);
    assert_eq!(
        (code, &doc["error"]["code"]),
        (3, &json!("request_invalid"))
    );
}

#[test]
fn the_schemas_are_printed_and_parse() {
    let env = Env::new();
    for which in ["request", "result"] {
        let out = Command::new(env!("CARGO_BIN_EXE_nifelheim"))
            .args(["video", "speak", "--schema", which])
            .output()
            .unwrap();
        assert!(out.status.success());
        let v: Value = serde_json::from_slice(&out.stdout).unwrap();
        if which == "result" {
            assert_eq!(v["properties"]["voiceApplied"]["type"], "boolean");
        }
        assert!(
            v["$id"]
                .as_str()
                .unwrap()
                .starts_with("urn:nifelheim:video-speak:")
        );
    }
    let _ = env;
}

const TEXT: &str = "# Titel\n\nHallo und willkommen zu diesem Video, z. B. mit Dr. Müller. Hier ist `npm install` zu sehen.\n\nZweiter Absatz folgt.\n";

fn ffprobe(path: &str) -> Value {
    let out = Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-show_format",
            "-show_streams",
            "-of",
            "json",
            path,
        ])
        .output()
        .unwrap();
    serde_json::from_slice(&out.stdout).unwrap()
}

fn ffmpeg_ready() -> bool {
    have("ffmpeg") && have("ffprobe")
}

#[test]
fn text_import_distributes_the_times_and_says_it_is_a_heuristic() {
    if !ffmpeg_ready() {
        return;
    }
    let env = Env::new();
    let video = env.video("v.mp4", 20, false);
    let text = env.s("t.md");
    std::fs::write(&text, TEXT).unwrap();
    let dir = env.s("proj");
    let (code, doc, err) = env.run(&[
        "video",
        "import",
        &dir,
        "--video",
        &video,
        "--text",
        &text,
        "--language",
        "de",
        "--lead-in",
        "2000",
        "--tail",
        "500",
    ]);
    assert_eq!(code, 0, "{err} {doc}");
    assert_eq!(doc["segments"], 3);
    assert_eq!(doc["timing"]["heuristic"], true);
    assert_eq!(doc["timing"]["leadInMs"], 2000);
    assert!(
        doc["timing"]["hint"]
            .as_str()
            .unwrap()
            .contains("edit timing")
    );
    assert_eq!(doc["warnings"][0]["code"], "code_skipped");
    assert_eq!(doc["warnings"][0]["count"], 1);
    let (_, show, _) = env.run(&["video", "show", &dir]);
    let segs = show["tracks"][0]["segments"].as_array().unwrap();
    assert_eq!(segs[0]["startMs"], 2000);
    assert_eq!(segs[2]["targetEndMs"], 19_500);
    for w in segs.windows(2) {
        assert_eq!(w[0]["targetEndMs"], w[1]["startMs"]);
    }
    // Speaking the code is the other choice, and then there is no warning.
    let (code, doc, _) = env.run(&[
        "video", "import", &dir, "--video", &video, "--text", &text, "--code", "speak", "--force",
    ]);
    assert_eq!(code, 0);
    assert!(doc["warnings"].as_array().unwrap().is_empty());
    // Without --force an existing project stays.
    let (code, _, _) = env.run(&["video", "import", &dir, "--video", &video, "--text", &text]);
    assert_eq!(code, 3);
    // The notice: speech fills well under 60 % of the video; information only (exit 0).
    let (code, doc, _) = env.run(&["video", "conflicts", &dir]);
    assert_eq!(code, 0);
    assert_eq!(doc["notices"][0]["code"], "underfilled");
    assert_eq!(doc["notices"][0]["scope"], "video");
    assert_eq!(doc["notices"][0]["basis"], "estimated");
    let (code, doc, _) = env.run(&[
        "video",
        "plan",
        &dir,
        "--track",
        "de",
        "--underfill-threshold",
        "1",
    ]);
    assert_eq!(
        code, 3,
        "speech is missing, so it blocks, but not for the notice"
    );
    assert!(doc["plan"]["notices"].as_array().unwrap().is_empty());
}

#[test]
fn a_script_error_names_line_and_reason_and_points_to_text() {
    if !ffmpeg_ready() {
        return;
    }
    let env = Env::new();
    let video = env.video("v.mp4", 5, false);
    let script = env.s("beschreibung.md");
    std::fs::write(&script, "# Titel\n\nNur Text ohne Marke.\n").unwrap();
    let (code, _, err) = env.run(&[
        "video",
        "import",
        &env.s("p"),
        "--video",
        &video,
        "--script",
        &script,
    ]);
    assert_eq!(code, 3);
    assert!(
        err.contains("script_invalid") || err.contains("video: script_invalid"),
        "{err}"
    );
    assert!(
        err.contains("line 3") && err.contains("no_time_mark") && err.contains("--text"),
        "{err}"
    );
    assert!(err.contains("beschreibung.md"), "{err}");
}

#[test]
fn dub_runs_import_render_and_export_and_the_mp4_passes_ffprobe() {
    if !ffmpeg_ready() {
        return;
    }
    let env = Env::new();
    let video = env.video("v.mp4", 20, false);
    let text = env.s("t.md");
    std::fs::write(&text, TEXT).unwrap();
    // The folder of the output does not exist; the project is made next to it.
    let out = env.s("lieferung/neu/out.mp4");
    let srt = env.s("lieferung/untertitel/out.srt");
    let args = [
        "video",
        "dub",
        "--video",
        &video,
        "--text",
        &text,
        "--language",
        "de",
        "--model",
        MODEL,
        "--engine",
        "mock",
        "--out",
        &out,
        "--srt",
        &srt,
    ];
    let (code, doc, err) = env.run(&args);
    assert_eq!(code, 0, "{err} {doc}");
    assert_eq!(doc["imported"], true);
    assert_eq!(doc["rendered"], 3);
    assert_eq!(doc["warnings"][0]["code"], "code_skipped");
    assert_eq!(doc["notices"][0]["code"], "underfilled");
    assert_eq!(
        doc["export"]["verify"]["problems"]
            .as_array()
            .unwrap()
            .len(),
        0
    );
    let p = ffprobe(&out);
    let streams = p["streams"].as_array().unwrap();
    let count = |k: &str| streams.iter().filter(|s| s["codec_type"] == k).count();
    assert_eq!(
        (count("video"), count("audio")),
        (1, 1),
        "one speaker track, no original"
    );
    assert_eq!(
        streams.iter().find(|s| s["codec_type"] == "video").unwrap()["codec_name"],
        "h264"
    );
    let dur: f64 = p["format"]["duration"].as_str().unwrap().parse().unwrap();
    assert!((19.8..=20.2).contains(&dur), "{dur}");
    assert!(Path::new(&srt).is_file());
    // A second run reuses the project; --force imports again.
    let (code, doc, _) = env.run(&args);
    assert_eq!(code, 0);
    assert_eq!(
        (
            doc["imported"].clone(),
            doc["rendered"].clone(),
            doc["fresh"].clone()
        ),
        (false.into(), 0.into(), 3.into())
    );
    let mut forced = args.to_vec();
    forced.push("--force");
    let (code, doc, _) = env.run(&forced);
    assert_eq!((code, doc["imported"].clone()), (0, true.into()));
    // Export needs no --video: the project knows it; the hash still decides.
    let again = env.s("again/out.mp4");
    let proj = env.s("lieferung/neu/out.dub");
    let (code, doc, err) = env.run(&["video", "export", &proj, "--track", "de", "--mp4", &again]);
    assert_eq!(code, 0, "{err} {doc}");
    assert!(Path::new(&again).is_file());
    let other = env.video("other.mp4", 19, false);
    let (code, doc, _) = env.run(&[
        "video",
        "export",
        &proj,
        "--track",
        "de",
        "--video",
        &other,
        "--mp4",
        &env.s("o3.mp4"),
    ]);
    assert_eq!(code, 3);
    assert_eq!(doc["error"]["code"], "media_changed");
}

#[test]
fn dub_audio_only_gives_one_file_as_long_as_the_video() {
    if !ffmpeg_ready() {
        return;
    }
    let env = Env::new();
    let video = env.video("v.mp4", 20, true);
    let text = env.s("t.md");
    std::fs::write(&text, TEXT).unwrap();
    for (name, rate, expect_rate) in [
        ("a/ton.wav", None, 48_000u64),
        ("b/ton.wav", Some("44100"), 44_100),
    ] {
        let out = env.s(name);
        let mut args = vec![
            "video",
            "dub",
            "--video",
            &video,
            "--text",
            &text,
            "--language",
            "de",
            "--model",
            MODEL,
            "--engine",
            "mock",
            "--audio-only",
            "--out",
            &out,
        ];
        if let Some(r) = rate {
            args.extend(["--sample-rate", r]);
        }
        let (code, doc, err) = env.run(&args);
        assert_eq!(code, 0, "{err} {doc}");
        let p = ffprobe(&out);
        let s = &p["streams"][0];
        assert_eq!(s["codec_name"], "pcm_s16le");
        assert_eq!(s["channels"], 1);
        assert_eq!(
            s["sample_rate"].as_str().unwrap().parse::<u64>().unwrap(),
            expect_rate
        );
        let audio: f64 = p["format"]["duration"].as_str().unwrap().parse().unwrap();
        let vid: f64 = ffprobe(&video)["format"]["duration"]
            .as_str()
            .unwrap()
            .parse()
            .unwrap();
        assert!(
            (audio - vid).abs() <= 1.0 / expect_rate as f64 + 1e-6,
            "{audio} vs {vid}"
        );
        // Companions next to it, and the timing for foreign tools.
        let stem = Path::new(&out).with_extension("");
        for ext in ["srt", "vtt", "timing.json"] {
            assert!(stem.with_extension(ext).is_file(), "{ext}");
        }
        let t: Value = serde_json::from_str(
            &std::fs::read_to_string(Path::new(&out).with_extension("timing.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(t["audioStartsAtMs"], 0);
        assert_eq!(t["frames"].as_u64().unwrap(), 20 * expect_rate);
        assert_eq!(t["segments"].as_array().unwrap().len(), 3);
        assert!(
            t["segments"][0]["text"]
                .as_str()
                .unwrap()
                .starts_with("Hallo")
        );
    }
    // The merge without our mux, as the documentation shows it.
    let merged = env.s("merged.mp4");
    let ok = Command::new("ffmpeg")
        .args([
            "-nostdin",
            "-loglevel",
            "error",
            "-y",
            "-i",
            &video,
            "-i",
            &env.s("a/ton.wav"),
            "-map",
            "0:v",
            "-map",
            "1:a",
            "-c:v",
            "copy",
            "-c:a",
            "aac",
            "-shortest",
            &merged,
        ])
        .status()
        .unwrap()
        .success();
    assert!(ok);
    let dur: f64 = ffprobe(&merged)["format"]["duration"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    assert!((19.8..=20.2).contains(&dur), "{dur}");
    // --audio-only never muxes.
    let (code, _, err) = env.run(&[
        "video",
        "export",
        &env.s("a/ton.dub"),
        "--track",
        "de",
        "--audio-only",
        "--mp4",
        &env.s("x.mp4"),
    ]);
    assert_eq!(code, 3, "{err}");
}

#[test]
fn dub_reports_conflicts_and_exports_nothing() {
    if !ffmpeg_ready() {
        return;
    }
    let env = Env::new();
    let video = env.video("v.mp4", 4, false);
    let text = env.s("t.md");
    std::fs::write(&text, "Das ist ein ziemlich langer Satz, der in drei Sekunden nicht zu sprechen ist, auch nicht mit Mühe.").unwrap();
    let out = env.s("o/out.mp4");
    let (code, doc, err) = env.run(&[
        "video",
        "dub",
        "--video",
        &video,
        "--text",
        &text,
        "--language",
        "de",
        "--model",
        MODEL,
        "--engine",
        "mock",
        "--out",
        &out,
    ]);
    assert_eq!(code, 3, "{err}");
    assert_eq!(doc["ok"], false);
    assert_eq!(doc["conflicts"][0]["kind"], "overlong");
    assert!(!Path::new(&out).exists());
}

/// `video dub --tempo`: the same tempo on every segment resolves a small overlength, is recorded
/// in the project, and a tempo outside the limits is refused before any speech.
#[test]
fn dub_tempo_speeds_up_every_segment_inside_the_limits() {
    if !ffmpeg_ready() {
        return;
    }
    let env = Env::new();
    let video = env.video("v.mp4", 6, false);
    let text = env.s("t.md");
    std::fs::write(
        &text,
        "Das ist ein Satz, der etwas zu lang ist für das kleine Fenster hier oben.",
    )
    .unwrap();
    let dub = |out: &str, tempo: Option<&str>| {
        let mut args = vec![
            "video",
            "dub",
            "--video",
            &video,
            "--text",
            &text,
            "--language",
            "de",
            "--model",
            MODEL,
            "--engine",
            "mock",
            "--out",
            out,
        ];
        if let Some(t) = tempo {
            args.extend(["--tempo", t]);
        }
        env.run(&args)
    };
    let slow = env.s("slow.mp4");
    let (code, doc, err) = dub(&slow, None);
    assert_eq!(code, 3, "{err}");
    assert_eq!(doc["conflicts"][0]["kind"], "overlong");

    let fast = env.s("fast.mp4");
    let (code, doc, err) = dub(&fast, Some("1150"));
    assert_eq!(code, 0, "{err}");
    assert_eq!(doc["ok"], true);
    assert_eq!(doc["timing"]["method"], "measured_takes");
    assert!(Path::new(&fast).is_file());
    let (code, show, err) = env.run(&["video", "show", &env.s("fast.dub")]);
    assert_eq!(code, 0, "{err}");
    let segments = show["tracks"][0]["segments"].as_array().unwrap();
    assert!(!segments.is_empty());
    assert!(
        segments.iter().all(|s| s["tempoPermille"] == 1150),
        "{show}"
    );

    let wild = env.s("wild.mp4");
    let (code, _, err) = dub(&wild, Some("1300"));
    assert_eq!(code, 3);
    assert!(err.contains("--tempo"), "{err}");
    assert!(!Path::new(&env.s("wild.dub")).exists());
}

#[test]
fn export_makes_the_folder_and_an_io_error_names_the_path() {
    if !ffmpeg_ready() {
        return;
    }
    let env = Env::new();
    let (dir, _video) = project(&env, false);
    let (code, _, err) = env.run(&[
        "video", "auto", &dir, "--track", "de", "--model", MODEL, "--engine", "mock",
    ]);
    assert_eq!(code, 3, "{err}");
    let (code, _, _) = env.run(&[
        "video",
        "retime",
        &dir,
        "--track",
        "de",
        "--segment",
        "s2",
        "--apply",
    ]);
    assert_eq!(code, 0);
    let wav = env.s("neu/ordner/ton.wav");
    let (code, _, err) = env.run(&["video", "export", &dir, "--track", "de", "--wav", &wav]);
    assert_eq!(code, 0, "{err}");
    assert!(Path::new(&wav).is_file());
    // A file where a folder is needed: the error says where.
    let blocker = env.s("blocker");
    std::fs::write(&blocker, "x").unwrap();
    let (code, doc, err) = env.run(&[
        "video",
        "export",
        &dir,
        "--track",
        "de",
        "--wav",
        &format!("{blocker}/sub/ton.wav"),
    ]);
    assert_eq!(code, 1, "{doc}");
    assert!(err.contains("io_error") && err.contains(&blocker), "{err}");
    let (code, _, err) = env.run(&["video", "show", &env.s("gibtsnicht")]);
    assert_eq!(code, 3);
    assert!(
        err.contains("project_missing") && err.contains("gibtsnicht"),
        "{err}"
    );
}

const VOICE_TEXT: &str = "Erster Satz. Zweiter Satz.\n";

/// `video dub` with a voice profile: the profile is cleared (terms, rights, model fit) before any
/// speech and then spoken; a name and an id both work.
#[test]
fn dub_uses_a_cleared_voice_profile_and_refuses_the_others_before_any_speech() {
    if !ffmpeg_ready() {
        return;
    }
    let env = Env::new();
    let video = env.video("v.mp4", 12, false);
    let text = env.s("t.md");
    std::fs::write(&text, VOICE_TEXT).unwrap();
    let out = env.s("out.mp4");
    let dub = |voice: &str, model: &str, extra: &[&str]| {
        let mut args = vec![
            "video",
            "dub",
            "--video",
            &video,
            "--text",
            &text,
            "--language",
            "de",
            "--model",
            model,
            "--engine",
            "mock",
            "--out",
            &out,
            "--voice",
            voice,
            "--force",
        ];
        args.extend_from_slice(extra);
        env.run(&args)
    };

    let id = design_profile(&env, "Erklaerer", true);
    let locked = design_profile(&env, "Gesperrt", false);

    let (code, doc, err) = dub("Erklaerer", MODEL, &[]);
    assert_eq!(code, 0, "by name: {err} {doc}");
    assert_eq!(doc["rendered"], 2);
    let (code, doc, err) = dub(&id, MODEL, &[]);
    assert_eq!(code, 0, "by id: {err} {doc}");

    let (code, doc, _) = dub("Gesperrt", MODEL, &[]);
    assert_ne!(code, 0);
    assert_eq!(doc["error"]["code"], "voice_blocked_no_consent", "{doc}");
    let (code, doc, _) = dub("Unbekannt", MODEL, &[]);
    assert_ne!(code, 0);
    assert_eq!(doc["error"]["code"], "not_found", "{doc}");
    // A design profile needs a model with voice design.
    let (code, doc, _) = dub("Erklaerer", "qwen3-tts-1.7b-customvoice-bf16", &[]);
    assert_ne!(code, 0);
    assert_eq!(doc["error"]["code"], "unsupported_capability", "{doc}");
    drop(locked);
}

#[test]
fn a_fixed_voice_is_checked_against_the_model() {
    if !ffmpeg_ready() {
        return;
    }
    let env = Env::new();
    let video = env.video("v.mp4", 12, false);
    let text = env.s("t.md");
    std::fs::write(&text, VOICE_TEXT).unwrap();
    let out = env.s("out.mp4");
    let dub = |model: &str, fixed: &str| {
        env.run(&[
            "video",
            "dub",
            "--video",
            &video,
            "--text",
            &text,
            "--language",
            "de",
            "--model",
            model,
            "--engine",
            "mock",
            "--out",
            &out,
            "--fixed-voice",
            fixed,
            "--force",
        ])
    };
    let (code, _, _) = dub(MODEL, "serena");
    assert_eq!(code, 3, "voxcpm2 has no built-in speakers");
    let (code, _, _) = dub("qwen3-tts-1.7b-customvoice-bf16", "nobody");
    assert_eq!(code, 3, "unknown speaker");
    let (code, doc, err) = dub("qwen3-tts-1.7b-customvoice-bf16", "serena");
    assert_eq!(code, 0, "{err} {doc}");
}
