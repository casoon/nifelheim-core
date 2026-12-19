use std::{
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

mod common;

use nifelheim_audio::{AudioBuffer, Samples, encode_wav};
use nifelheim_domain::{Capability, ModelVariant, SafePath};
use nifelheim_models::{
    CommercialStatus, License, Manifest, ManifestFile, RuntimeRequirement, sha256_file,
};
use serde_json::Value;

const REVISION: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const WEIGHTS: &[u8] = b"mock model weights";

struct Env {
    dir: tempfile::TempDir,
    data: PathBuf,
    manifests: PathBuf,
}

impl Env {
    async fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        let manifests = dir.path().join("manifests");
        std::fs::create_dir_all(&manifests).unwrap();
        let model_dir = data.join("models/mock--tts").join(REVISION);
        std::fs::create_dir_all(&model_dir).unwrap();
        std::fs::write(model_dir.join("weights.bin"), WEIGHTS).unwrap();
        let m = Manifest {
            schema_version: 1,
            id: "mock-tts".into(),
            variant: ModelVariant::Base,
            quantization: "8bit".into(),
            display_name: "Mock".into(),
            source_repo: "mock/tts".into(),
            revision: REVISION.into(),
            files: vec![ManifestFile {
                path: SafePath::new("weights.bin").unwrap(),
                size_bytes: Some(WEIGHTS.len() as u64),
                sha256: Some(sha256_file(&model_dir.join("weights.bin")).await.unwrap()),
            }],
            size_bytes: Some(WEIGHTS.len() as u64),
            license: License {
                spdx: "Apache-2.0".into(),
                notice: String::new(),
            },
            commercial_status: CommercialStatus::Allowed,
            languages: vec!["en".into()],
            capabilities: vec![Capability::Tts, Capability::VoiceCloning],
            peak_ram_mb: 100,
            runtime: RuntimeRequirement {
                name: "mock".into(),
                tested_version: "1".into(),
            },
            min_macos: None,
            fixed_voices: Vec::new(),
            components: Vec::new(),
            remote: None,
        };
        std::fs::write(manifests.join("mock.json"), m.to_json().unwrap()).unwrap();
        // The project is created through the core; the CLI has no command for it.
        drop(common::open_core(&data).await);
        Self {
            dir,
            data,
            manifests,
        }
    }

    fn cmd(&self, mock_audio: Option<&str>, args: &[&str]) -> (i32, Value, String) {
        let mut c = Command::new(env!("CARGO_BIN_EXE_nifelheim"));
        c.arg("--json")
            .arg("--data-dir")
            .arg(&self.data)
            .env("NIFELHEIM_MANIFEST_DIR", &self.manifests)
            .env_remove("NIFELHEIM_MOCK_DELAY_MS")
            .env_remove("NIFELHEIM_MOCK_AUDIO");
        if let Some(a) = mock_audio {
            c.env("NIFELHEIM_MOCK_AUDIO", a);
        }
        let out = c.args(args).stdin(Stdio::null()).output().unwrap();
        let stdout = String::from_utf8(out.stdout).unwrap();
        let stderr = String::from_utf8(out.stderr).unwrap();
        let first = stdout
            .lines()
            .next()
            .or_else(|| stderr.lines().next())
            .unwrap_or("null");
        let doc = serde_json::from_str(first).unwrap_or(Value::Null);
        (out.status.code().unwrap(), doc, stderr)
    }

    fn run(&self, args: &[&str]) -> (i32, Value, String) {
        self.cmd(None, args)
    }

    fn path(&self, name: &str) -> String {
        self.dir.path().join(name).to_str().unwrap().to_owned()
    }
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

fn voice(env: &Env, name: &str, consent: bool) -> String {
    let wav = tone(env.dir.path(), &format!("{name}.wav"));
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
    let (code, doc, err) = env.run(&args);
    assert_eq!(code, 0, "{err}");
    doc["voice"]["id"].as_str().unwrap().to_owned()
}

const DIALOG: &str = "---\ntitel: Probe\nsprache: de-DE\n---\n\n[anna | friendly]\nGuten Morgen, wie geht es dir?\n\n[Pause: 600ms]\n\n[ben | -3 dB]\nGut, danke. Und selbst?\n\n[anna]\nAuch gut.\n";

async fn dialog_project(env: &Env) -> (String, String, String) {
    let md = env.path("probe.md");
    std::fs::write(&md, DIALOG).unwrap();
    let core = common::open_core(&env.data).await;
    let project = core.create_project("Dialog").await.unwrap().id.to_string();
    drop(core);
    let (code, doc, err) = env.run(&["dialog", "import", "--project", &project, &md]);
    assert_eq!(code, 0, "{err} {doc}");
    assert_eq!(doc["import"]["lines"], 3);
    let onml = env.path("probe.onml");
    let (code, _, err) = env.run(&["dialog", "onml", "--project", &project, "--out", &onml]);
    assert_eq!(code, 0, "{err}");
    let anna = voice(env, "anna", true);
    let ben = voice(env, "ben", true);
    let cast = |args: &[&str]| {
        let mut full = vec!["cast", "--project", project.as_str()];
        full.extend_from_slice(args);
        let r = env.run(&full);
        assert_eq!(r.0, 0, "{}", r.2);
    };
    cast(&["options", "--model", "mock-tts"]);
    cast(&["mode", "ensemble"]);
    cast(&["--onml", &onml, "set", "role:narrator", &anna]);
    cast(&["--onml", &onml, "set", "role:anna", &anna]);
    cast(&["--onml", &onml, "set", "role:ben", &ben]);
    (project, md, ben)
}

#[tokio::test]
async fn dialog_check_import_export_roundtrip_and_findings() {
    let env = Env::new().await;
    let md = env.path("a.md");
    std::fs::write(&md, DIALOG).unwrap();
    let (code, doc, err) = env.run(&["dialog", "check", &md]);
    assert_eq!(code, 0, "{err} {doc}");
    assert_eq!(doc["dialog"]["file"]["lines"], 3);
    assert!(
        !doc.to_string().contains("Guten Morgen"),
        "no text in the output"
    );

    // An invalid file: findings with a code and a line, exit 3, no text.
    let bad = env.path("bad.md");
    std::fs::write(&bad, "[anna | friendly\nText\n").unwrap();
    let (code, doc, _) = env.run(&["dialog", "check", &bad]);
    assert_eq!(code, 3);
    assert_eq!(doc["ok"], false);
    assert!(doc["findings"][0]["code"].is_string());
    assert!(!doc.to_string().contains("Text"));

    let (project, _, _) = dialog_project(&env).await;
    let out = env.path("out.md");
    let (code, _, err) = env.run(&["dialog", "export", "--project", &project, "--out", &out]);
    assert_eq!(code, 0, "{err}");
    let exported = std::fs::read_to_string(&out).unwrap();
    // Lossless: importing the export again changes nothing and keeps every id.
    let (code, doc, err) = env.run(&["dialog", "import", "--project", &project, &out]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(doc["import"]["kept_ids"], 3, "{doc}");
    assert_eq!(doc["import"]["new_ids"], 0);
    let out2 = env.path("out2.md");
    env.run(&["dialog", "export", "--project", &project, "--out", &out2]);
    assert_eq!(std::fs::read_to_string(&out2).unwrap(), exported);

    // The project check also sees the casting: no findings here.
    let (code, doc, err) = env.run(&["dialog", "check", "--project", &project]);
    assert_eq!(code, 0, "{err} {doc}");

    // `show` has ids and counts, never text.
    let (code, doc, _) = env.run(&["dialog", "show", "--project", &project]);
    assert_eq!(code, 0);
    assert_eq!(doc["items"].as_array().unwrap().len(), 4);
    assert!(!doc.to_string().contains("Guten Morgen"));
}

#[tokio::test]
async fn dialog_render_changes_one_role_and_mixes_with_tracks() {
    let env = Env::new().await;
    let (project, md, _ben) = dialog_project(&env).await;
    let p = ["--project", project.as_str()];
    let with = |sub: &[&str]| {
        let mut v: Vec<&str> = vec!["dialog"];
        v.extend_from_slice(sub);
        v.extend(p);
        v.into_iter().map(str::to_owned).collect::<Vec<_>>()
    };
    let r = |sub: &[&str]| {
        let owned = with(sub);
        let refs: Vec<&str> = owned.iter().map(String::as_str).collect();
        env.run(&refs)
    };

    // Not rendered: the mix is blocked.
    let (code, doc, _) = r(&["mixdown"]);
    assert_eq!(code, 3);
    assert_eq!(doc["blockers"].as_array().unwrap().len(), 3);

    let (code, doc, err) = r(&["render", "--quality-check"]);
    assert_eq!(code, 0, "{err} {doc}");
    assert_eq!(doc["report"]["rendered"].as_array().unwrap().len(), 3);
    let (code, doc, _) = r(&["render"]);
    assert_eq!(code, 0);
    assert!(doc["report"]["rendered"].as_array().unwrap().is_empty());

    // A volume and a pause change render nothing; only the mix changes.
    let edited = std::fs::read_to_string(&md)
        .unwrap()
        .replace("[ben | -3 dB]", "[ben | -6 dB]")
        .replace("600ms", "900ms");
    let md2 = env.path("edited.md");
    std::fs::write(&md2, edited).unwrap();
    let (code, doc, err) = env.run(&["dialog", "import", "--project", &project, &md2]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(doc["import"]["new_ids"], 0, "{doc}");
    let (code, doc, _) = r(&["render"]);
    assert_eq!(code, 0);
    assert!(doc["report"]["rendered"].as_array().unwrap().is_empty());

    // Mix with one track per role: equal length, the roles in separate files.
    let (code, doc, err) = r(&["mixdown", "--tracks", "--name", "probe"]);
    assert_eq!(code, 0, "{err} {doc}");
    let files = doc["mix"]["files"].as_array().unwrap();
    let kinds: Vec<&str> = files.iter().map(|f| f["kind"].as_str().unwrap()).collect();
    assert!(kinds.contains(&"mix"), "{kinds:?}");
    assert_eq!(
        kinds.iter().filter(|k| **k == "track").count(),
        2,
        "{kinds:?}"
    );
    assert!(
        !doc.to_string()
            .contains(&env.data.to_string_lossy().to_string())
    );
    let rel = |k: &str| -> Vec<Vec<u8>> {
        files
            .iter()
            .filter(|f| f["kind"] == k)
            .map(|f| {
                let rel = f["path"].as_str().unwrap();
                let path = find_file(&env.data, rel);
                std::fs::read(path).unwrap()
            })
            .collect()
    };
    let mix = &rel("mix")[0];
    for track in rel("track") {
        let (a, b) = (
            nifelheim_audio::decode_wav(mix).unwrap(),
            nifelheim_audio::decode_wav(&track).unwrap(),
        );
        assert_eq!(a.frames(), b.frames(), "tracks as long as the mix");
    }
}

#[tokio::test]
async fn dialog_role_change_in_casting_renders_only_that_role() {
    let env = Env::new().await;
    let (project, _md, _ben) = dialog_project(&env).await;
    let (code, _, err) = env.run(&["dialog", "render", "--project", &project]);
    assert_eq!(code, 0, "{err}");
    let onml = env.path("probe.onml");
    let other = voice(&env, "ben2", true);
    let (code, _, err) = env.run(&[
        "cast",
        "--project",
        &project,
        "--onml",
        &onml,
        "set",
        "role:ben",
        &other,
    ]);
    assert_eq!(code, 0, "{err}");
    let (code, doc, err) = env.run(&["dialog", "render", "--project", &project]);
    assert_eq!(code, 0, "{err} {doc}");
    assert_eq!(
        doc["report"]["rendered"].as_array().unwrap().len(),
        1,
        "{doc}"
    );
    assert_eq!(doc["report"]["reused"].as_array().unwrap().len(), 2);
}

/// The file below the data directory whose path ends with `rel`.
fn find_file(dir: &Path, rel: &str) -> PathBuf {
    fn walk(dir: &Path, rel: &str, out: &mut Option<PathBuf>) {
        for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let p = e.path();
            if p.is_dir() {
                walk(&p, rel, out);
            } else if p.ends_with(rel) {
                *out = Some(p);
            }
        }
    }
    let mut found = None;
    walk(dir, rel, &mut found);
    found.expect("exported file")
}

fn srt_doc(env: &Env) -> (String, String) {
    // Synthetic recognizer: a file name -> text map answers instead of a model.
    let audio = tone(env.dir.path(), "aufnahme.wav");
    let fake = env.path("fake.json");
    std::fs::write(
        &fake,
        r#"{"aufnahme.wav": "Erster Satz. Zweiter Satz. Dritter Satz."}"#,
    )
    .unwrap();
    let out = env.path("t.json");
    let (code, doc, err) = env.run(&[
        "transcribe",
        "run",
        &audio,
        "--out",
        &out,
        "--asr-fake",
        &fake,
        "--language",
        "de",
    ]);
    assert_eq!(code, 0, "{err} {doc}");
    assert_eq!(doc["durationMs"], 6000);
    (audio, out)
}

#[tokio::test]
async fn transcribe_run_edit_srt_vtt_and_handoff() {
    let env = Env::new().await;
    let (_audio, t) = srt_doc(&env);
    let (code, doc, err) = env.run(&["transcribe", "show", &t]);
    assert_eq!(code, 0, "{err}");
    let n = doc["segments"].as_array().unwrap().len();
    assert!(n >= 1);
    assert_eq!(doc["language"], "de");
    assert!(!doc.to_string().contains("Erster"), "no text in the output");

    // A correction that breaks the rules is refused and the file stays as it was.
    let before = std::fs::read(&t).unwrap();
    let (code, doc, _) = env.run(&["transcribe", "edit", &t, "times", "1", "0", "99999"]);
    assert_eq!(code, 3);
    assert_eq!(doc["error"]["code"], "beyond_source");
    assert_eq!(std::fs::read(&t).unwrap(), before);
    let (code, doc, _) = env.run(&["transcribe", "edit", &t, "text", "0", "x"]);
    assert_eq!(code, 3);
    assert_eq!(doc["error"]["code"], "index_out_of_range");

    // A valid correction.
    let (code, doc, err) = env.run(&["transcribe", "edit", &t, "text", "1", "Korrigiert."]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(doc["revision"], 1);
    let (code, _, err) = env.run(&["transcribe", "edit", &t, "speaker", "1", "Anna"]);
    assert_eq!(code, 0, "{err}");

    let srt = env.path("t.srt");
    let vtt = env.path("t.vtt");
    let (code, doc, err) = env.run(&["transcribe", "srt", &t, "--out", &srt]);
    assert_eq!(code, 0, "{err} {doc}");
    assert_eq!(doc["cues"], n);
    let (code, _, err) = env.run(&["transcribe", "vtt", &t, "--out", &vtt]);
    assert_eq!(code, 0, "{err}");
    let srt_text = std::fs::read_to_string(&srt).unwrap();
    assert!(srt_text.starts_with("1\n00:00:"), "{srt_text}");
    assert!(srt_text.contains("Korrigiert."));
    assert!(std::fs::read_to_string(&vtt).unwrap().starts_with("WEBVTT"));

    let h = env.path("h.json");
    let (code, doc, err) = env.run(&[
        "transcribe",
        "handoff",
        &t,
        "--out",
        &h,
        "--fps",
        "30000/1001",
        "--source",
        &_audio,
        "--kind",
        "audio",
    ]);
    assert_eq!(code, 0, "{err} {doc}");
    let h: Value = serde_json::from_slice(&std::fs::read(&h).unwrap()).unwrap();
    assert!(
        h["cues"][0]["startFrame"].is_u64() || h["cues"][0]["start_frame"].is_u64(),
        "{h}"
    );
    assert!(
        !h.to_string()
            .contains(&env.dir.path().to_string_lossy().to_string()),
        "no paths"
    );

    let (code, doc, _) = env.run(&["transcribe", "check", &t]);
    assert_eq!(code, 0, "{doc}");
    // A hand-broken file is found: exit 3 with a finding.
    let broken = std::fs::read_to_string(&t).unwrap();
    let value: Value = serde_json::from_str(&broken).unwrap();
    let mut value = value;
    value["segments"][0]["endMs"] = Value::from(99_999_999u64);
    let bp = env.path("broken.json");
    std::fs::write(&bp, value.to_string()).unwrap();
    let (code, doc, _) = env.run(&["transcribe", "check", &bp]);
    assert_eq!(code, 3);
    assert_eq!(doc["ok"], false);
}

#[tokio::test]
async fn transcribe_extract_needs_ffmpeg_and_reports_missing_video() {
    let env = Env::new().await;
    let (code, doc, _) = env.run(&[
        "transcribe",
        "extract",
        &env.path("gibt-es-nicht.mp4"),
        "--out",
        &env.path("a.wav"),
    ]);
    assert_ne!(code, 0);
    assert!(doc["error"]["code"].is_string());
}

#[tokio::test]
async fn convert_redub_needs_the_notice_keeps_the_source_and_direct_is_unsupported() {
    let env = Env::new().await;
    let (_audio, t) = srt_doc(&env);
    let source = env.path("aufnahme.wav");
    let before = std::fs::read(&source).unwrap();
    let target = voice(&env, "ziel", true);
    let out = env.path("conv");

    let (code, doc, _) = env.run(&["convert", "methods"]);
    assert_eq!(code, 0);
    let methods = doc["methods"].as_array().unwrap();
    assert!(
        methods
            .iter()
            .any(|m| m["method"] == "redub" && m["available"] == true),
        "{doc}"
    );
    assert!(
        methods
            .iter()
            .any(|m| m["method"] == "direct" && m["available"] == false),
        "{doc}"
    );

    let base = [
        "convert",
        "run",
        &source,
        "--transcript",
        &t,
        "--voice",
        &target,
        "--model",
        "mock-tts",
        "--out",
        &out,
    ];
    // Without the confirmed notice nothing starts.
    let (code, doc, _) = env.run(&base);
    assert_eq!(code, 3);
    assert_eq!(doc["notice"]["code"], "timing_may_differ");
    assert!(!Path::new(&out).exists());

    let mut args = base.to_vec();
    args.push("--accept-timing-notice");
    let (code, doc, err) = env.run(&args);
    assert_eq!(code, 0, "{err} {doc}");
    assert_eq!(doc["conversion"]["source"]["unchanged"], true);
    assert!(doc["conversion"]["timing"]["segments"].as_array().is_some());
    assert!(Path::new(&out).join("output.wav").is_file());
    assert!(!doc.to_string().contains("Erster"), "no text in the report");
    assert_eq!(
        std::fs::read(&source).unwrap(),
        before,
        "the original stays byte-identical"
    );

    // Direct conversion is refused with a stable code before anything is read.
    let mut direct = base.to_vec();
    direct.extend(["--method", "direct"]);
    let (code, doc, _) = env.run(&direct);
    assert_eq!(code, 3);
    assert_eq!(doc["error"]["code"], "vc_unsupported");

    // A/B pair: synchronous windows, B matched to A.
    let ab = env.path("ab");
    let output = format!("{out}/output.wav");
    let (code, doc, err) = env.run(&[
        "convert", "ab", &source, &output, "--at", "500", "--window", "1000", "--out", &ab,
    ]);
    assert_eq!(code, 0, "{err} {doc}");
    assert!(Path::new(&ab).join("a.wav").is_file() && Path::new(&ab).join("b.wav").is_file());
}
