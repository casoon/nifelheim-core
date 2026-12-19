//! `nifelheim production` end to end with the mock engine: radio play of three
//! roles on two models in passes, a model that is missing and reloaded only with consent
//! (also under a network lock), approval, the 100 % gate, the exchange view, correction of
//! the manuscript, exit codes. Synthetic text, synthetic audio.

mod common;

use std::{
    io::{Read, Write},
    net::TcpListener,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

use nifelheim_audio::{AudioBuffer, Samples, encode_wav};
use nifelheim_domain::{Capability, ModelVariant, SafePath};
use nifelheim_models::{
    CommercialStatus, License, Manifest, ManifestFile, RuntimeRequirement, sha256_file,
};
use serde_json::Value;

const REV_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const REV_B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const WEIGHTS: &[u8] = b"mock model weights";

const PLAY: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<book xmlns="urn:opennarration:onml:1" version="1.0" lang="de-DE">
  <meta><title>Hoerspiel</title></meta>
  <roles><role id="narrator" name="Erzaehler"/><role id="anna" name="Anna"/><role id="ben" name="Ben"/></roles>
  <body>
    <chapter id="c1" title="Eins">
      <say id="s1" role="narrator">Es war einmal ein Haus am See.</say>
      <say id="s2" role="anna">Wer wohnt denn hier?</say>
      <say id="s3" role="ben">Niemand, sagte er leise.</say>
    </chapter>
    <chapter id="c2" title="Zwei">
      <say id="s4" role="narrator">Der Wind drehte sich.</say>
      <say id="s5" role="anna">Dann gehen wir hinein.</say>
      <say id="s6" role="ben">Die Tuer war offen.</say>
    </chapter>
  </body>
</book>"#;

/// A server that counts the connections it gets and answers with the weights.
struct Server {
    base: String,
    hits: Arc<AtomicUsize>,
}

fn serve() -> Server {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let hits = Arc::new(AtomicUsize::new(0));
    let h = hits.clone();
    std::thread::spawn(move || {
        for sock in listener.incoming() {
            let Ok(mut sock) = sock else { continue };
            h.fetch_add(1, Ordering::SeqCst);
            let mut buf = [0u8; 4096];
            let _ = sock.read(&mut buf);
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                WEIGHTS.len()
            );
            let _ = sock.write_all(head.as_bytes());
            let _ = sock.write_all(WEIGHTS);
        }
    });
    Server { base, hits }
}

struct Env {
    dir: tempfile::TempDir,
    data: PathBuf,
    manifests: PathBuf,
    server: Server,
}

fn manifest(id: &str, repo: &str, rev: &str, sha: String) -> Manifest {
    Manifest {
        schema_version: 1,
        id: id.into(),
        variant: ModelVariant::Base,
        quantization: "8bit".into(),
        display_name: id.into(),
        source_repo: repo.into(),
        revision: rev.into(),
        files: vec![ManifestFile {
            path: SafePath::new("weights.bin").unwrap(),
            size_bytes: Some(WEIGHTS.len() as u64),
            sha256: Some(sha),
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
    }
}

impl Env {
    async fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        let manifests = dir.path().join("manifests");
        std::fs::create_dir_all(&manifests).unwrap();
        let model_dir = data.join("models/mock--tts").join(REV_A);
        std::fs::create_dir_all(&model_dir).unwrap();
        std::fs::write(model_dir.join("weights.bin"), WEIGHTS).unwrap();
        let sha = sha256_file(&model_dir.join("weights.bin")).await.unwrap();
        for m in [
            manifest("mock-tts", "mock/tts", REV_A, sha.clone()),
            // Model B is cataloged but not installed.
            manifest("mock-tts-b", "mock/tts-b", REV_B, sha),
        ] {
            std::fs::write(
                manifests.join(format!("{}.json", m.id)),
                m.to_json().unwrap(),
            )
            .unwrap();
        }
        drop(common::open_core(&data).await);
        Self {
            dir,
            data,
            manifests,
            server: serve(),
        }
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_nifelheim"));
        c.arg("--json")
            .arg("--data-dir")
            .arg(&self.data)
            .arg("--model-base-url")
            .arg(&self.server.base)
            .env("NIFELHEIM_MANIFEST_DIR", &self.manifests)
            .env_remove("NIFELHEIM_MOCK_DELAY_MS")
            .env_remove("NIFELHEIM_MOCK_AUDIO")
            .args(args)
            .stdin(Stdio::null());
        c
    }

    fn finish(out: std::process::Output) -> (i32, Value, String) {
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

    fn run(&self, args: &[&str]) -> (i32, Value, String) {
        Self::finish(self.command(args).output().unwrap())
    }

    /// Runs with the network locked (macOS sandbox); `None` where the lock is not available.
    fn run_offline(&self, args: &[&str]) -> Option<(i32, Value, String)> {
        let c = self.command(args);
        let program = Path::new(c.get_program());
        let mut full: Vec<std::ffi::OsString> =
            c.get_args().map(std::ffi::OsString::from).collect();
        let envs: Vec<_> = c
            .get_envs()
            .map(|(k, v)| (k.to_owned(), v.map(ToOwned::to_owned)))
            .collect();
        let mut locked = nifelheim_acceptance::offline::command(program, full.drain(..)).ok()?;
        for (k, v) in envs {
            match v {
                Some(v) => locked.env(k, v),
                None => locked.env_remove(k),
            };
        }
        let out = locked.stdin(Stdio::null()).output().ok()?;
        Some(Self::finish(out))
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

fn voice(env: &Env, name: &str) -> String {
    let wav = tone(env.dir.path(), &format!("{name}.wav"));
    let (code, doc, err) = env.run(&[
        "voices",
        "import",
        &wav,
        "--name",
        name,
        "--subject",
        "Synthetic test voice",
        "--origin",
        "generated sine tones",
        "--authorization",
        "own test material",
    ]);
    assert_eq!(code, 0, "{err}");
    doc["voice"]["id"].as_str().unwrap().to_owned()
}

/// A project with a three-role casting: model A for the play, model B for Anna.
async fn play(env: &Env) -> (String, String) {
    let onml = env.path("hoerspiel.onml");
    std::fs::write(&onml, PLAY).unwrap();
    let core = common::open_core(&env.data).await;
    let project = core
        .create_project("Hoerspiel")
        .await
        .unwrap()
        .id
        .to_string();
    drop(core);
    let cast = |args: &[&str]| {
        let mut full = vec!["cast", "--project", project.as_str()];
        full.extend_from_slice(args);
        let r = env.run(&full);
        assert_eq!(r.0, 0, "{}", r.2);
        r.1
    };
    cast(&[
        "options",
        "--model",
        "mock-tts",
        "--role-model",
        "anna=mock-tts-b",
    ]);
    cast(&["mode", "ensemble"]);
    for role in ["narrator", "anna", "ben"] {
        let v = voice(env, role);
        cast(&["--onml", &onml, "set", &format!("role:{role}"), &v]);
    }
    (project, onml)
}

fn prod(env: &Env, project: &str, onml: &str, sub: &[&str]) -> (i32, Value, String) {
    let mut v = vec!["production"];
    v.extend_from_slice(sub);
    v.extend(["--project", project, "--onml", onml]);
    env.run(&v)
}

#[tokio::test]
async fn model_per_role_passes_and_a_missing_model_that_waits_for_consent() {
    let env = Env::new().await;
    let (project, onml) = play(&env).await;

    // Casting v2 shows the role model; the casting check is clean.
    let (code, doc, err) = env.run(&["cast", "--project", &project, "show"]);
    assert_eq!(code, 0, "{err}");
    assert!(
        doc["casting"]["version"] == 2 || doc.to_string().contains("roleModels"),
        "{doc}"
    );
    let (code, _, err) = env.run(&["cast", "--project", &project, "--onml", &onml, "check"]);
    assert_eq!(code, 0, "{err}");

    // Status before any work: 0 %, two passes after the first sync.
    let (code, doc, err) = prod(&env, &project, &onml, &["status"]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(doc["status"]["work"]["rendered_pct"], 0.0);
    let (code, doc, _) = prod(&env, &project, &onml, &["passes"]);
    assert_eq!(code, 0);
    let ids: Vec<&str> = doc["passes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, ["model-1", "model-2"]);

    // Model B is missing and nothing may be downloaded: the pass waits (exit 3), the rest is
    // voiced, and the server never hears from us.
    let (code, doc, err) = prod(&env, &project, &onml, &["run", "--quality-check"]);
    assert_eq!(code, 3, "{err} {doc}");
    assert_eq!(
        doc["passes"][1]["awaiting"][0]["model"],
        format!("mock/tts-b@{REV_B}")
    );
    // The report carries what a person needs to consent: size, license, source.
    let waiting = &doc["passes"][1]["awaiting"][0];
    assert_eq!(waiting["size_bytes"], WEIGHTS.len());
    assert_eq!(waiting["license"], "Apache-2.0");
    assert_eq!(waiting["model_id"], "mock-tts-b");
    assert!(waiting["source"].as_str().unwrap().starts_with("http://"));
    assert_eq!(env.server.hits.load(Ordering::SeqCst), 0);
    let (_, st, _) = prod(&env, &project, &onml, &["status"]);
    assert_eq!(st["status"]["passes"][1]["state"], "awaiting_model");
    // Status names the waiting pass with model, size, license and parts, without a run.
    assert_eq!(st["awaiting"][0]["pass"], "model-2");
    assert_eq!(st["awaiting"][0]["size_bytes"], WEIGHTS.len());
    assert_eq!(st["awaiting"][0]["license"], "Apache-2.0");
    assert_eq!(st["awaiting"][0]["segments"].as_array().unwrap().len(), 2);
    assert_eq!(st["status"]["passes"][0]["state"], "done");
    assert!(
        !st.to_string().contains("Haus am See"),
        "no manuscript text"
    );

    // The same under a network lock: still exit 3, still no download attempt. With consent the
    // attempt is made and fails (nothing to reach), which proves the lock is what holds it back.
    if let Some((code, doc, err)) = env.run_offline(&[
        "production",
        "run",
        "--quality-check",
        "--project",
        &project,
        "--onml",
        &onml,
    ]) {
        assert_eq!(code, 3, "{err} {doc}");
        assert_eq!(
            doc["passes"][1]["awaiting"][0]["segments"]
                .as_array()
                .unwrap()
                .len(),
            2
        );
        let (code, _, _) = env
            .run_offline(&[
                "production",
                "run",
                "--quality-check",
                "--allow-download",
                "--project",
                &project,
                "--onml",
                &onml,
            ])
            .unwrap();
        assert_ne!(
            code, 0,
            "an allowed download cannot succeed without a network"
        );
    }
    assert_eq!(env.server.hits.load(Ordering::SeqCst), 0);

    // Permanent permission: off by default, then on; the pass continues by itself afterwards.
    let (code, doc, _) = env.run(&["production", "download-permission"]);
    assert_eq!((code, doc["permitted"].clone()), (0, Value::Bool(false)));
    let (_, doc, _) = env.run(&["production", "download-permission", "on"]);
    assert_eq!(doc["permitted"], true);
    let (code, doc, err) = prod(&env, &project, &onml, &["run", "--quality-check"]);
    assert_eq!(code, 0, "{err} {doc}");
    assert!(env.server.hits.load(Ordering::SeqCst) > 0);
    let (_, st, _) = prod(&env, &project, &onml, &["status"]);
    assert_eq!(st["status"]["work"]["checked_pct"], 100.0);
    assert_eq!(st["status"]["work"]["approved_pct"], 0.0);
    env.run(&["production", "download-permission", "off"]);

    // Export is closed until everything is released; the override is logged.
    let (code, doc, _) = env.run(&[
        "audiobook",
        "export",
        "--no-mp3",
        "--no-m4b",
        "--project",
        &project,
        "--onml",
        &onml,
    ]);
    assert_eq!(code, 3);
    assert_eq!(doc["blockers"].as_array().unwrap().len(), 6);
    assert!(
        doc["blockers"]
            .as_array()
            .unwrap()
            .iter()
            .all(|b| b["code"] == "not_approved")
    );

    // Release by pass, then the rest; a part that cannot be released is refused (exit 3).
    let (code, doc, err) = prod(
        &env,
        &project,
        &onml,
        &["approve", "--pass", "model-1", "--by", "pruefer"],
    );
    assert_eq!(code, 0, "{err} {doc}");
    assert_eq!(doc["approved"].as_array().unwrap().len(), 4);
    let (_, st, _) = prod(&env, &project, &onml, &["status"]);
    assert_eq!(st["status"]["export_ready"], false);
    let (code, _, _) = prod(&env, &project, &onml, &["approve", "--segment", "nope"]);
    assert_eq!(code, 3);
    let (code, _, err) = prod(&env, &project, &onml, &["approve", "--all"]);
    assert_eq!(code, 0, "{err}");
    let (_, st, _) = prod(&env, &project, &onml, &["status"]);
    assert_eq!(st["status"]["export_ready"], true);
    assert_eq!(st["status"]["work"]["approved_pct"], 100.0);
    let (code, _, err) = env.run(&[
        "audiobook",
        "export",
        "--no-mp3",
        "--no-m4b",
        "--project",
        &project,
        "--onml",
        &onml,
    ]);
    assert_eq!(code, 0, "{err}");

    // The exchange view is complete, sorted and checkable; a changed file is a finding (exit 3).
    let view = env.path("teile");
    let (code, doc, err) = prod(&env, &project, &onml, &["export-parts", "--out", &view]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(doc["parts"]["parts"].as_array().unwrap().len(), 6);
    let (code, _, err) = prod(&env, &project, &onml, &["check", "--parts", &view]);
    assert_eq!(code, 0, "{err}");
    let mut files: Vec<_> = std::fs::read_dir(&view)
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n != "parts.json")
        .collect();
    files.sort();
    std::fs::write(Path::new(&view).join(&files[0]), b"x").unwrap();
    let (code, doc, _) = prod(&env, &project, &onml, &["check", "--parts", &view]);
    assert_eq!(code, 3);
    assert!(
        doc["findings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|f| f["code"] == "file_hash_mismatch")
    );
}

#[tokio::test]
async fn a_part_inserted_with_a_new_id_voices_only_itself_and_the_manuscript_is_corrected() {
    let env = Env::new().await;
    let (project, onml) = play(&env).await;
    // Install model B through consent so every part can be voiced.
    let (code, _, err) = prod(
        &env,
        &project,
        &onml,
        &["run", "--quality-check", "--allow-download"],
    );
    assert_eq!(code, 0, "{err}");
    let (code, _, err) = prod(&env, &project, &onml, &["approve", "--all"]);
    assert_eq!(code, 0, "{err}");

    // new-id, insert between s2 and s3: only this part is voiced.
    let (_, doc, _) = prod(&env, &project, &onml, &["new-id"]);
    let id = doc["id"].as_str().unwrap().to_owned();
    let inserted = PLAY.replace(
        "<say id=\"s3\"",
        &format!(
            "<say id=\"{id}\" role=\"ben\">Ploetzlich knarrte es.</say>\n      <say id=\"s3\""
        ),
    );
    let onml2 = env.path("hoerspiel2.onml");
    std::fs::write(&onml2, inserted).unwrap();
    let (code, doc, err) = prod(&env, &project, &onml2, &["run", "--quality-check"]);
    assert_eq!(code, 0, "{err} {doc}");
    let rendered: usize = doc["passes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["report"]["rendered"].as_array().map_or(0, Vec::len))
        .sum();
    assert_eq!(rendered, 1);
    let (_, st, _) = prod(&env, &project, &onml2, &["status"]);
    let order: Vec<&str> = st["status"]["parts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["segment"].as_str().unwrap())
        .collect();
    assert_eq!(order, ["s1", "s2", id.as_str(), "s3", "s4", "s5", "s6"]);
    let (code, _, err) = prod(&env, &project, &onml2, &["check"]);
    assert_eq!(code, 0, "{err}");
}

#[tokio::test]
async fn update_manuscript_previews_by_default_and_never_overwrites_the_input() {
    let env = Env::new().await;
    let onml = env.path("buch.onml");
    let old_md = env.path("buch.md");
    let new_md = env.path("buch-neu.md");
    std::fs::write(
        &old_md,
        "# Eins\n\nDas Haus stand am See.\n\nEs war kalt und still.\n\nNiemand kam.",
    )
    .unwrap();
    std::fs::write(&new_md, "# Eins\n\nDas Haus stand am grossen See.\n\nEs war kalt und still.\n\nNiemand kam.\n\nDann regnete es.").unwrap();
    let core = common::open_core(&env.data).await;
    let project = core.create_project("Buch").await.unwrap().id;
    let m = core
        .import_manuscript(
            project,
            nifelheim_core::manuscript::ImportFormat::Markdown,
            std::fs::read(&old_md).unwrap(),
        )
        .await
        .unwrap();
    let draft = nifelheim_core::manuscript::draft_document(
        &m,
        &nifelheim_core::manuscript::DraftOptions::default(),
    );
    core.save_source_map(project, draft.map).await.unwrap();
    drop(core);
    std::fs::write(&onml, nifelheim_onml::write(&draft.document)).unwrap();
    let project = project.to_string();
    let run = |extra: &[&str]| {
        let mut v = vec!["update-manuscript", "--manuscript", new_md.as_str()];
        v.extend_from_slice(extra);
        prod(&env, &project, &onml, &v)
    };

    // Preview: counts and ids, no text, nothing changes.
    let (code, doc, err) = run(&[]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(doc["applied"], false);
    assert_eq!(doc["preview"]["changed"].as_array().unwrap().len(), 1);
    assert_eq!(doc["preview"]["added"].as_array().unwrap().len(), 1);
    assert!(
        !doc.to_string().contains("grossen"),
        "ids and lengths only: {doc}"
    );
    let (_, shown, _) = run(&["--show-text"]);
    assert!(shown.to_string().contains("grossen"));
    let before = std::fs::read_to_string(&onml).unwrap();

    // Applying needs an output file that is not the input.
    let (code, _, _) = run(&["--apply", "--out", &onml]);
    assert_eq!(code, 3);
    assert_eq!(std::fs::read_to_string(&onml).unwrap(), before);

    let out = env.path("buch-neu.onml");
    let (code, doc, err) = run(&["--apply", "--out", &out]);
    assert_eq!(code, 0, "{err} {doc}");
    assert_eq!(doc["applied"], true);
    assert_eq!(doc["findings"], 0);
    let new_doc = std::fs::read_to_string(&out).unwrap();
    assert!(
        new_doc.contains("Das Haus stand am grossen See.") && new_doc.contains("Dann regnete es.")
    );
    assert_eq!(
        std::fs::read_to_string(&onml).unwrap(),
        before,
        "the input is never written"
    );
    // The new document is checked against the new extraction; a second update is no change.
    let (code, doc, err) = prod(
        &env,
        &project,
        &out,
        &["update-manuscript", "--manuscript", &new_md],
    );
    assert_eq!(code, 0, "{err}");
    assert!(doc["preview"]["changed"].as_array().unwrap().is_empty());
}

#[tokio::test]
async fn lock_commands_show_lift_and_set_the_lock_and_keep_a_protocol() {
    let env = Env::new().await;
    let (project, onml) = play(&env).await;
    let (code, _, err) = prod(
        &env,
        &project,
        &onml,
        &["run", "--quality-check", "--allow-download"],
    );
    assert_eq!(code, 0, "{err}");
    let (code, _, err) = prod(&env, &project, &onml, &["approve", "--all"]);
    assert_eq!(code, 0, "{err}");

    let (code, doc, err) = prod(&env, &project, &onml, &["locks"]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(doc["locks"]["work"], "locked", "{doc}");
    assert_eq!(doc["locks"]["locked"], 6);
    assert!(
        !doc.to_string().contains("Haus am See"),
        "no manuscript text"
    );

    // A scope is required.
    let (code, _, _) = prod(&env, &project, &onml, &["unlock", "--reason", "x"]);
    assert_ne!(code, 0);
    // A person lifts the lock of one chapter, with a snapshot; the part list shows it.
    let (code, doc, err) = prod(
        &env,
        &project,
        &onml,
        &[
            "unlock",
            "--chapter",
            "c2",
            "--reason",
            "new take",
            "--by",
            "pruefer",
        ],
    );
    assert_eq!(code, 0, "{err}");
    assert_eq!(doc["unlocked"].as_array().unwrap().len(), 3, "{doc}");
    assert!(doc["snapshot"].is_string());
    let (_, doc, _) = prod(&env, &project, &onml, &["locks"]);
    assert_eq!(doc["locks"]["work"], "partial", "{doc}");
    let (code, doc, err) = prod(&env, &project, &onml, &["relock", "--chapter", "c2"]);
    assert_eq!(code, 0, "{err} {doc}");
    assert_eq!(doc["relocked"].as_array().unwrap().len(), 3);

    // The protocol names the actor, the scope, the count and the reason, and no text.
    let (code, doc, err) = env.run(&["production", "audit", "--project", &project]);
    assert_eq!(code, 0, "{err}");
    let entries = doc["entries"].as_array().unwrap();
    assert_eq!(entries.len(), 2, "{doc}");
    assert_eq!(entries[0]["actor"], "human:pruefer");
    assert_eq!(entries[0]["action"], "unlock");
    assert_eq!(entries[0]["scope"], "chapter:c2");
    assert_eq!(entries[0]["reason"], "new take");
    assert_eq!(entries[1]["action"], "relock");
    assert!(!doc.to_string().contains("Haus am See"));

    // The rate limit of agents: shown, and changed by a person.
    let (_, doc, _) = env.run(&["production", "unlock-limit"]);
    assert_eq!(doc["per_hour"], 20);
    let (code, doc, err) = env.run(&["production", "unlock-limit", "5"]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(doc["per_hour"], 5);
}

#[tokio::test]
async fn passes_pause_resume_and_retry_and_a_chapter_preview_marks_the_gaps() {
    let env = Env::new().await;
    let (project, onml) = play(&env).await;

    // Only the first pass is voiced; Anna's parts (model B) are missing.
    let (code, _, err) = prod(
        &env,
        &project,
        &onml,
        &["run", "--quality-check", "--pass", "model-1"],
    );
    assert_eq!(code, 0, "{err}");

    // Preview of chapter c1: one gap (Anna), a WAV, ids and times only, no text.
    let wav = env.path("c1.wav");
    let (code, doc, err) = prod(
        &env,
        &project,
        &onml,
        &["preview", "--chapter", "c1", "--out", &wav],
    );
    assert_eq!(code, 0, "{err} {doc}");
    let gaps = doc["gaps"].as_array().unwrap();
    assert_eq!(gaps.len(), 1, "{doc}");
    assert_eq!(gaps[0]["segment"], "s2");
    assert!(doc["duration_ms"].as_u64().unwrap() > 0);
    assert!(std::fs::metadata(&wav).unwrap().len() > 44);
    assert!(!doc.to_string().contains("Haus am See"));
    let (code, _, _) = prod(
        &env,
        &project,
        &onml,
        &["preview", "--chapter", "nope", "--out", &wav],
    );
    assert_ne!(code, 0);

    // Pause: shown in the list and the status, skipped by a run of every pass, refused by name.
    let (code, doc, err) = env.run(&["production", "pause", "model-2", "--project", &project]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(doc["paused"], true);
    let (_, doc, _) = prod(&env, &project, &onml, &["passes"]);
    assert_eq!(doc["passes"][1]["paused"], true);
    let (_, st, _) = prod(&env, &project, &onml, &["status"]);
    assert_eq!(st["status"]["passes"][1]["state"], "paused");
    let (code, doc, err) = prod(&env, &project, &onml, &["run", "--quality-check"]);
    assert_eq!(code, 0, "{err} {doc}");
    assert_eq!(doc["passes"].as_array().unwrap().len(), 1);
    let (code, _, _) = prod(&env, &project, &onml, &["run", "--pass", "model-2"]);
    assert_ne!(code, 0);
    let (code, _, _) = prod(&env, &project, &onml, &["retry", "model-2"]);
    assert_ne!(code, 0);
    let (code, _, _) = env.run(&["production", "pause", "nope", "--project", &project]);
    assert_ne!(code, 0);

    // Resume, then retry: the model is missing, so the pass waits (exit 3, nothing downloaded);
    // with consent the retry voices it.
    let (code, doc, err) = env.run(&["production", "resume", "model-2", "--project", &project]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(doc["paused"], false);
    let (code, doc, _) = prod(
        &env,
        &project,
        &onml,
        &["retry", "model-2", "--quality-check"],
    );
    assert_eq!(code, 3, "{doc}");
    assert_eq!(doc["passes"][0]["awaiting"][0]["license"], "Apache-2.0");
    assert_eq!(env.server.hits.load(Ordering::SeqCst), 0);
    let (code, _, err) = prod(
        &env,
        &project,
        &onml,
        &["retry", "model-2", "--quality-check", "--allow-download"],
    );
    assert_eq!(code, 0, "{err}");
    let (_, st, _) = prod(&env, &project, &onml, &["status"]);
    assert_eq!(st["status"]["passes"][1]["state"], "done");
    assert_eq!(st["status"]["work"]["checked_pct"], 100.0);

    // Complete now: the preview has no gap.
    let (_, doc, _) = prod(
        &env,
        &project,
        &onml,
        &["preview", "--chapter", "c1", "--out", &wav],
    );
    assert!(doc["gaps"].as_array().unwrap().is_empty());
}
