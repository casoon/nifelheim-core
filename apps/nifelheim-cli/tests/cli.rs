//! End-to-end tests of the `nifelheim` binary with `--engine mock` and a tiny local model.
//! No test touches the real network: downloads go to a server on 127.0.0.1.

use std::{
    collections::{BTreeMap, HashMap},
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
    path::{Path, PathBuf},
    process::{Child, Command, Output, Stdio},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    thread,
};

use nifelheim_audio::decode_wav;
use nifelheim_domain::{Capability, ModelVariant, SafePath};
use nifelheim_models::{
    CommercialStatus, FixedVoice, FixedVoiceProvenance, License, Manifest, ManifestFile,
    RuntimeRequirement, sha256_file,
};
use serde_json::Value;
use tempfile::TempDir;

const MODEL_ID: &str = "mock-tts";
const WEIGHTS: &[u8] = b"mock model weights";
const REVISION: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

/// HTTP server on 127.0.0.1 that counts connections and serves fixed bodies.
struct Server {
    url: String,
    hits: Arc<AtomicUsize>,
}

impl Server {
    fn start(routes: HashMap<String, Vec<u8>>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let hits = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&hits);
        thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                counter.fetch_add(1, Ordering::SeqCst);
                let routes = routes.clone();
                thread::spawn(move || serve_one(stream, &routes));
            }
        });
        Self { url, hits }
    }

    fn hits(&self) -> usize {
        self.hits.load(Ordering::SeqCst)
    }
}

fn serve_one(mut stream: std::net::TcpStream, routes: &HashMap<String, Vec<u8>>) {
    let mut request = Vec::new();
    let mut byte = [0u8; 1];
    while !request.ends_with(b"\r\n\r\n") {
        if stream.read(&mut byte).unwrap_or(0) == 0 {
            return;
        }
        request.push(byte[0]);
    }
    let text = String::from_utf8_lossy(&request);
    let path = text.split_whitespace().nth(1).unwrap_or("/");
    let (status, body) = match routes.get(path) {
        Some(body) => ("200 OK", body.as_slice()),
        None => ("404 Not Found", &b""[..]),
    };
    let head = format!(
        "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let _ = stream.write_all(head.as_bytes());
    let _ = stream.write_all(body);
}

fn sha256_of(path: &Path) -> String {
    tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap()
        .block_on(sha256_file(path))
        .unwrap()
}

fn manifest(weights_sha: String) -> Manifest {
    Manifest {
        schema_version: 1,
        id: MODEL_ID.into(),
        variant: ModelVariant::Base,
        quantization: "8bit".into(),
        display_name: "Mock".into(),
        source_repo: "mock/tts".into(),
        revision: REVISION.into(),
        files: vec![ManifestFile {
            path: SafePath::new("weights.bin").unwrap(),
            size_bytes: Some(WEIGHTS.len() as u64),
            sha256: Some(weights_sha),
        }],
        size_bytes: Some(WEIGHTS.len() as u64),
        license: License {
            spdx: "Apache-2.0".into(),
            notice: String::new(),
        },
        commercial_status: CommercialStatus::Allowed,
        languages: vec!["en".into()],
        capabilities: vec![Capability::Tts],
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

/// A data directory, a catalog with the mock model and a work directory for outputs.
struct Env {
    data: TempDir,
    manifests: TempDir,
    work: TempDir,
    trap: Server,
}

impl Env {
    /// With `installed`, the weights are in the model cache.
    fn new(installed: bool) -> Self {
        let env = Self {
            data: tempfile::tempdir().unwrap(),
            manifests: tempfile::tempdir().unwrap(),
            work: tempfile::tempdir().unwrap(),
            trap: Server::start(HashMap::new()),
        };
        nifelheim_core::terms::accept(
            env.data.path(),
            &nifelheim_core::Actor::human("test"),
            nifelheim_core::terms::TermsLang::De,
        )
        .unwrap();
        let scratch = env.work.path().join("weights.src");
        std::fs::write(&scratch, WEIGHTS).unwrap();
        let m = manifest(sha256_of(&scratch));
        std::fs::write(env.manifests.path().join("mock.json"), m.to_json().unwrap()).unwrap();
        if installed {
            let dir = env.model_dir();
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("weights.bin"), WEIGHTS).unwrap();
        }
        env
    }

    fn model_dir(&self) -> PathBuf {
        self.data.path().join("models/mock--tts").join(REVISION)
    }

    fn cmd(&self) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_nifelheim"));
        c.env("NIFELHEIM_DATA_DIR", self.data.path())
            .env("NIFELHEIM_MANIFEST_DIR", self.manifests.path())
            .env("NIFELHEIM_MODEL_BASE_URL", &self.trap.url)
            .env_remove("NIFELHEIM_MOCK_DELAY_MS");
        c
    }

    fn run(&self, args: &[&str]) -> Output {
        self.cmd().args(args).output().unwrap()
    }

    fn out(&self, name: &str) -> PathBuf {
        self.work.path().join(name)
    }
}

fn code(o: &Output) -> i32 {
    o.status.code().unwrap_or(-1)
}

fn json_of(bytes: &[u8]) -> Value {
    serde_json::from_slice(bytes)
        .unwrap_or_else(|_| panic!("not json: {}", String::from_utf8_lossy(bytes)))
}

fn stdout_json(o: &Output) -> Value {
    assert_eq!(code(o), 0, "{}", String::from_utf8_lossy(&o.stderr));
    json_of(&o.stdout)
}

fn error_code(o: &Output) -> String {
    json_of(&o.stderr)["error"]["code"]
        .as_str()
        .unwrap()
        .to_owned()
}

fn paragraphs(n: usize) -> String {
    (1..=n)
        .map(|i| format!("Absatz Nummer {i}."))
        .collect::<Vec<_>>()
        .join("\n\n")
}

#[test]
fn speak_writes_a_valid_wav_with_the_real_duration() {
    let env = Env::new(true);
    let out = env.out("a.wav");
    let o = env.run(&[
        "--json",
        "speak",
        "Hallo Welt.",
        "--model",
        MODEL_ID,
        "--out",
        out.to_str().unwrap(),
        "--engine",
        "mock",
    ]);
    let doc = stdout_json(&o);
    assert_eq!(doc["ok"], true);
    assert_eq!(doc["state"], "completed");
    assert_eq!(doc["segments"], 1);
    let wav = decode_wav(&std::fs::read(&out).unwrap()).unwrap();
    assert_eq!((wav.sample_rate, wav.channels), (24_000, 1));
    // The mock produces 60 ms per character; the reported duration is that of the file.
    assert_eq!(doc["audio_ms"], wav.frames() * 1000 / 24_000);
    assert_eq!(doc["audio_ms"], 11 * 60);
    assert_eq!(doc["sample_rate"], 24_000);
    // NFR-08: nothing the user typed is echoed.
    let all = [&o.stdout[..], &o.stderr[..]].concat();
    assert!(!String::from_utf8_lossy(&all).contains("Hallo"));
}

#[cfg(target_os = "macos")]
#[test]
#[ignore = "requires local FFmpeg and macOS AudioToolbox"]
fn export_profiles_decode_in_apple_audio_toolbox() {
    let env = Env::new(true);
    for extension in ["wav", "mp3", "m4a"] {
        let out = env.out(&format!("speech export.{extension}"));
        let doc = stdout_json(&env.run(&[
            "--json",
            "speak",
            "Hallo Welt.",
            "--model",
            MODEL_ID,
            "--engine",
            "mock",
            "--out",
            out.to_str().unwrap(),
        ]));
        assert_eq!(doc["ok"], true);
        let decoded = env.out(&format!("decoded-{extension}.wav"));
        let status = std::process::Command::new("afconvert")
            .args(["-f", "WAVE", "-d", "LEI16"])
            .arg(&out)
            .arg(&decoded)
            .status()
            .unwrap();
        assert!(status.success(), "{extension}");
        let wav = decode_wav(&std::fs::read(decoded).unwrap()).unwrap();
        let expected_rate = if extension == "wav" { 24_000 } else { 48_000 };
        assert_eq!((wav.sample_rate, wav.channels), (expected_rate, 1));
        assert_eq!(doc["sample_rate"], expected_rate);
        let duration_ms = wav.frames() * 1000 / u64::from(wav.sample_rate);
        // AudioToolbox retains MP3 encoder delay and up to one padded frame.
        assert!(
            duration_ms.abs_diff(doc["audio_ms"].as_u64().unwrap())
                <= if extension == "mp3" { 72 } else { 43 },
            "{extension}: {duration_ms} ms"
        );
        if extension == "mp3" {
            // A gapless decoder must recover the exact source duration.
            let pcm = std::process::Command::new("ffmpeg")
                .args(["-loglevel", "error", "-i"])
                .arg(out)
                .args(["-f", "s16le", "pipe:1"])
                .output()
                .unwrap();
            assert!(pcm.status.success());
            assert_eq!(pcm.stdout.len(), 48_000 * 660 / 1000 * 2);
        }
    }
}

#[test]
fn text_from_stdin_and_file_is_split_into_segments() {
    let env = Env::new(true);
    let file = env.out("text.txt");
    std::fs::write(&file, "Erster Absatz\nmit Umbruch.\n\nZweiter Absatz.\n").unwrap();
    let out = env.out("f.wav");
    let o = env.run(&[
        "--json",
        "speak",
        "--text-file",
        file.to_str().unwrap(),
        "--model",
        MODEL_ID,
        "--out",
        out.to_str().unwrap(),
        "--engine",
        "mock",
    ]);
    let doc = stdout_json(&o);
    assert_eq!(doc["segments"], 2);
    let chars = "Erster Absatz mit Umbruch.".chars().count() + "Zweiter Absatz.".chars().count();
    assert_eq!(doc["audio_ms"], chars as u64 * 60);

    let mut child = env
        .cmd()
        .args([
            "--json", "speak", "--model", MODEL_ID, "--engine", "mock", "--out",
        ])
        .arg(env.out("s.wav"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(b"Aus stdin.")
        .unwrap();
    let o = child.wait_with_output().unwrap();
    assert_eq!(stdout_json(&o)["audio_ms"], 10 * 60);
}

/// Starts a slow `speak` of 30 paragraphs and returns once `segment <n>/30` was reported.
fn start_slow_speak(
    env: &Env,
    out: &Path,
    wait_for: usize,
) -> (Child, String, thread::JoinHandle<()>) {
    let text = env.out("long.txt");
    std::fs::write(&text, paragraphs(30)).unwrap();
    let mut child = env
        .cmd()
        .env("NIFELHEIM_MOCK_DELAY_MS", "120")
        .args(["speak", "--text-file"])
        .arg(&text)
        .args(["--model", MODEL_ID, "--engine", "mock", "--out"])
        .arg(out)
        .stderr(Stdio::piped())
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    let mut lines = BufReader::new(child.stderr.take().unwrap()).lines();
    let mut job = String::new();
    let marker = format!("segment {wait_for}/30");
    for line in lines.by_ref() {
        let line = line.unwrap();
        if let Some(id) = line.strip_prefix("job ") {
            job = id.to_owned();
        }
        if line.starts_with(&marker) {
            break;
        }
    }
    assert!(!job.is_empty());
    // Keep draining so the child never blocks on a full pipe.
    let drain = thread::spawn(move || lines.for_each(drop));
    (child, job, drain)
}

fn confirmed(env: &Env, job: &str) -> BTreeMap<String, String> {
    let doc = stdout_json(&env.run(&["--json", "jobs", "status", job]));
    doc["assets"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| {
            (
                a["path"].as_str().unwrap().to_owned(),
                a["sha256"].as_str().unwrap().to_owned(),
            )
        })
        .collect()
}

fn state_of(env: &Env, job: &str) -> String {
    let doc = stdout_json(&env.run(&["--json", "jobs", "status", job]));
    doc["state"].as_str().unwrap().to_owned()
}

fn finish_and_check(env: &Env, job: &str, before: &BTreeMap<String, String>) {
    let out = env.out("resumed.wav");
    let o = env.run(&[
        "--json",
        "jobs",
        "resume",
        job,
        "--engine",
        "mock",
        "--out",
        out.to_str().unwrap(),
    ]);
    let doc = stdout_json(&o);
    assert_eq!(doc["state"], "completed");
    assert_eq!(doc["segments"], 30);
    let after = confirmed(env, job);
    assert_eq!(after.len(), 30);
    // Everything confirmed before the interruption is untouched.
    for (path, sha) in before {
        assert_eq!(after.get(path), Some(sha), "{path}");
    }
    let wav = decode_wav(&std::fs::read(&out).unwrap()).unwrap();
    assert_eq!(
        wav.frames() * 1000 / 24_000,
        doc["audio_ms"].as_u64().unwrap()
    );
    let chars: usize = (1..=30)
        .map(|i| format!("Absatz Nummer {i}.").chars().count())
        .sum();
    assert_eq!(doc["audio_ms"], chars as u64 * 60);
}

#[test]
fn ctrl_c_pauses_and_resume_after_restart_completes() {
    let env = Env::new(true);
    let (child, job, drain) = start_slow_speak(&env, &env.out("never.wav"), 3);
    let pid = child.id();
    let st = Command::new("kill")
        .args(["-INT", &pid.to_string()])
        .status()
        .unwrap();
    assert!(st.success());
    let o = child.wait_with_output().unwrap();
    drain.join().unwrap();
    assert_eq!(o.status.code(), Some(130));
    assert!(!env.out("never.wav").exists());

    assert_eq!(state_of(&env, &job), "paused");
    let before = confirmed(&env, &job);
    assert!((3..30).contains(&before.len()), "{}", before.len());
    finish_and_check(&env, &job, &before);
}

#[test]
fn killed_process_is_recovered_and_resumes_without_a_false_wav() {
    let env = Env::new(true);
    let (mut child, job, drain) = start_slow_speak(&env, &env.out("never.wav"), 4);
    child.kill().unwrap();
    child.wait().unwrap();
    drain.join().unwrap();
    assert!(!env.out("never.wav").exists());

    // The next open turns the orphaned `running` job into `paused`.
    assert_eq!(state_of(&env, &job), "paused");
    let before = confirmed(&env, &job);
    assert!((4..30).contains(&before.len()), "{}", before.len());
    finish_and_check(&env, &job, &before);
}

#[test]
fn cancel_keeps_confirmed_assets_and_blocks_resume() {
    let env = Env::new(true);
    let (child, job, drain) = start_slow_speak(&env, &env.out("never.wav"), 2);
    Command::new("kill")
        .args(["-INT", &child.id().to_string()])
        .status()
        .unwrap();
    child.wait_with_output().unwrap();
    drain.join().unwrap();
    let before = confirmed(&env, &job);
    let o = env.run(&["--json", "jobs", "cancel", &job]);
    assert_eq!(stdout_json(&o)["state"], "cancelled");
    assert_eq!(confirmed(&env, &job), before);
    let o = env.run(&["--json", "jobs", "resume", &job, "--engine", "mock"]);
    assert_eq!(code(&o), 3);
}

#[test]
fn second_process_gets_the_locked_exit_code() {
    let env = Env::new(true);
    let (mut child, job, drain) = start_slow_speak(&env, &env.out("never.wav"), 1);
    let o = env.run(&["--json", "jobs", "list"]);
    assert_eq!(code(&o), 5);
    assert_eq!(error_code(&o), "locked");
    // A job of another process cannot be paused from here either.
    assert_eq!(code(&env.run(&["jobs", "pause", &job])), 5);
    child.kill().unwrap();
    child.wait().unwrap();
    drain.join().unwrap();
}

#[test]
fn wrong_checksum_blocks_verify_and_speak() {
    let env = Env::new(true);
    let weights = env.model_dir().join("weights.bin");
    let mut bad = WEIGHTS.to_vec();
    bad[0] ^= 0xff;
    std::fs::write(&weights, bad).unwrap();

    let o = env.run(&["--json", "models", "verify", MODEL_ID]);
    assert_eq!(code(&o), 6);
    assert_eq!(error_code(&o), "checksum_mismatch");
    let out = env.out("blocked.wav");
    let o = env.run(&[
        "--json",
        "speak",
        "Hallo.",
        "--model",
        MODEL_ID,
        "--out",
        out.to_str().unwrap(),
        "--engine",
        "mock",
    ]);
    assert_eq!(code(&o), 6);
    assert_eq!(error_code(&o), "checksum_mismatch");
    assert!(!out.exists());

    std::fs::remove_file(&weights).unwrap();
    let o = env.run(&["--json", "models", "verify", MODEL_ID]);
    assert_eq!((code(&o), error_code(&o).as_str()), (6, "missing_file"));
}

#[test]
fn install_downloads_and_rejects_a_wrong_checksum() {
    let route = format!("/mock/tts/resolve/{REVISION}/weights.bin");

    let env = Env::new(false);
    let good = Server::start(HashMap::from([(route.clone(), WEIGHTS.to_vec())]));
    let o = env
        .cmd()
        .env("NIFELHEIM_MODEL_BASE_URL", &good.url)
        .args(["--json", "models", "install", MODEL_ID])
        .output()
        .unwrap();
    assert_eq!(stdout_json(&o)["installed"], true);
    assert_eq!(code(&env.run(&["models", "verify", MODEL_ID])), 0);

    let env = Env::new(false);
    let mut wrong = WEIGHTS.to_vec();
    wrong[3] ^= 0xff;
    let evil = Server::start(HashMap::from([(route, wrong)]));
    let o = env
        .cmd()
        .env("NIFELHEIM_MODEL_BASE_URL", &evil.url)
        .args(["--json", "models", "install", MODEL_ID])
        .output()
        .unwrap();
    assert_eq!(code(&o), 6);
    assert_eq!(error_code(&o), "checksum_mismatch");
    assert!(evil.hits() > 0);
    assert!(!env.model_dir().join("weights.bin").exists());
}

#[test]
fn path_traversal_and_bad_input_are_rejected() {
    let env = Env::new(true);
    let out = env.out("ok.wav");
    let o = out.to_str().unwrap();
    let work = env.work.path().to_str().unwrap();
    let cases: Vec<(Vec<String>, i32)> = vec![
        (
            vec![
                "speak",
                "x",
                "--model",
                MODEL_ID,
                "--engine",
                "mock",
                "--out",
                &format!("{work}/../x.wav"),
            ],
            3,
        ),
        (
            vec![
                "speak",
                "x",
                "--model",
                MODEL_ID,
                "--engine",
                "mock",
                "--out",
                &format!("{work}/missing/x.wav"),
            ],
            3,
        ),
        (
            vec![
                "speak",
                "x",
                "--model",
                MODEL_ID,
                "--engine",
                "mock",
                "--out",
                &format!("{work}/x.txt"),
            ],
            3,
        ),
        (
            vec![
                "speak",
                "x",
                "--model",
                "../../etc/passwd",
                "--engine",
                "mock",
                "--out",
                o,
            ],
            3,
        ),
        (
            vec![
                "speak", "x", "--model", "nope", "--engine", "mock", "--out", o,
            ],
            3,
        ),
        (
            vec![
                "speak",
                "--text-file",
                "../x.txt",
                "--model",
                MODEL_ID,
                "--engine",
                "mock",
                "--out",
                o,
            ],
            3,
        ),
        (
            vec![
                "speak", "   ", "--model", MODEL_ID, "--engine", "mock", "--out", o,
            ],
            3,
        ),
        (vec!["--data-dir", "../data", "models", "list"], 3),
        (vec!["models", "install", "../../x"], 3),
        (vec!["models", "import-hf-cache", "--hf-cache", "../hub"], 3),
        (vec!["jobs", "status", "../../x"], 3),
        (vec!["speak"], 2),
        (vec!["unknown-command"], 2),
    ]
    .into_iter()
    .map(|(a, c)| (a.into_iter().map(String::from).collect(), c))
    .collect();
    for (args, expected) in cases {
        let o = env.run(&args.iter().map(String::as_str).collect::<Vec<_>>());
        assert_eq!(code(&o), expected, "{args:?}");
    }
    assert!(!out.exists());

    // A manifest with a traversing file path never makes it into the catalog.
    let evil = std::fs::read_to_string(env.manifests.path().join("mock.json"))
        .unwrap()
        .replace("weights.bin", "../evil.bin");
    std::fs::write(env.manifests.path().join("mock.json"), evil).unwrap();
    let o = env.run(&["models", "list"]);
    assert_eq!(code(&o), 3);
}

#[test]
fn offline_use_makes_no_network_requests() {
    let env = Env::new(true);
    let hub = env.out("hub");
    std::fs::create_dir_all(&hub).unwrap();
    let out = env.out("o.wav");
    let o = out.to_str().unwrap();
    for args in [
        vec!["models", "list"],
        vec!["models", "verify", MODEL_ID],
        vec![
            "models",
            "import-hf-cache",
            "--hf-cache",
            hub.to_str().unwrap(),
        ],
        vec![
            "speak", "Offline.", "--model", MODEL_ID, "--engine", "mock", "--out", o,
        ],
        vec!["jobs", "list"],
        vec!["resources", "--count", "1", "--interval-ms", "50"],
    ] {
        let r = env.run(&args);
        assert_eq!(
            code(&r),
            0,
            "{args:?}: {}",
            String::from_utf8_lossy(&r.stderr)
        );
    }
    assert_eq!(env.trap.hits(), 0);

    // Control: an install does reach the (trapped) server, so the counter works.
    let env2 = Env::new(false);
    let o = env2.run(&["models", "install", MODEL_ID]);
    assert_ne!(code(&o), 0);
    assert!(env2.trap.hits() > 0);
}

#[test]
fn import_hf_cache_takes_over_verified_files_without_network() {
    let env = Env::new(false);
    let hub = env.out("hub");
    let snap = hub.join("models--mock--tts/snapshots").join(REVISION);
    std::fs::create_dir_all(&snap).unwrap();
    std::fs::create_dir_all(hub.join("models--mock--tts/blobs")).unwrap();
    let blob = hub.join("models--mock--tts/blobs/abc");
    std::fs::write(&blob, WEIGHTS).unwrap();
    std::os::unix::fs::symlink("../../blobs/abc", snap.join("weights.bin")).unwrap();

    let o = env.run(&[
        "--json",
        "models",
        "import-hf-cache",
        "--hf-cache",
        hub.to_str().unwrap(),
    ]);
    let doc = stdout_json(&o);
    assert_eq!(doc["results"][0]["status"], "imported");
    assert_eq!(doc["results"][0]["files_linked"], 1);
    assert_eq!(code(&env.run(&["models", "verify", MODEL_ID])), 0);
    let listed = stdout_json(&env.run(&["--json", "models", "list"]));
    assert_eq!(listed[0]["installed"], true);
    assert_eq!(env.trap.hits(), 0);

    // An unknown or absent model: skipped when importing "all", an error when named.
    let empty = env.out("empty-hub");
    std::fs::create_dir_all(&empty).unwrap();
    let o = env.run(&[
        "--json",
        "models",
        "import-hf-cache",
        "--hf-cache",
        empty.to_str().unwrap(),
    ]);
    assert_eq!(stdout_json(&o)["results"][0]["status"], "not_found");
    let o = env.run(&[
        "models",
        "import-hf-cache",
        MODEL_ID,
        "--hf-cache",
        empty.to_str().unwrap(),
    ]);
    assert_eq!(code(&o), 3);

    // A tampered blob is refused and not taken over.
    let env = Env::new(false);
    let mut bad = WEIGHTS.to_vec();
    bad[0] ^= 1;
    std::fs::write(&blob, bad).unwrap();
    let o = env.run(&[
        "--json",
        "models",
        "import-hf-cache",
        "--hf-cache",
        hub.to_str().unwrap(),
    ]);
    assert_eq!(
        (code(&o), error_code(&o).as_str()),
        (6, "checksum_mismatch")
    );
    assert!(!env.model_dir().join("weights.bin").exists());
}

#[test]
fn resources_streams_json_lines() {
    let env = Env::new(true);
    let o = env.run(&["--json", "resources", "--count", "2", "--interval-ms", "50"]);
    assert_eq!(code(&o), 0);
    let lines: Vec<Value> = o
        .stdout
        .split(|b| *b == b'\n')
        .filter(|l| !l.is_empty())
        .map(json_of)
        .collect();
    assert_eq!(lines.len(), 2);
    for l in lines {
        assert!(l["ram_total_bytes"].as_u64().unwrap() > 0);
        assert!(l["cpu_percent"].is_number());
        assert!(l.get("worker_ram_bytes").is_some());
    }
}

#[test]
fn models_list_json_reports_install_state() {
    let env = Env::new(true);
    let doc = stdout_json(&env.run(&["--json", "models", "list"]));
    assert_eq!(doc[0]["id"], MODEL_ID);
    assert_eq!(doc[0]["installed"], true);
    assert_eq!(doc[0]["compatibility"]["status"], "compatible");
    let env = Env::new(false);
    let doc = stdout_json(&env.run(&["--json", "models", "list"]));
    assert_eq!(doc[0]["installed"], false);
    let o = env.run(&["--json", "models", "remove", MODEL_ID]);
    assert_eq!(code(&o), 0);
}

#[test]
fn speak_with_an_uninstalled_model_fails_without_downloading() {
    let env = Env::new(false);
    let o = env.run(&[
        "--json",
        "speak",
        "Hallo.",
        "--model",
        MODEL_ID,
        "--engine",
        "mock",
        "--out",
        env.out("n.wav").to_str().unwrap(),
    ]);
    assert_eq!(code(&o), 6);
    assert_eq!(error_code(&o), "missing_file");
    assert_eq!(env.trap.hits(), 0);
}

/// Adds `mock-cv`, a CustomVoice model with the speakers serena (default) and ryan, to the
/// catalog of `env`; its weights are installed.
fn add_custom_voice_model(env: &Env) {
    let revision = "b".repeat(40);
    let dir = env.data.path().join("models/mock--tts").join(&revision);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("weights.bin"), WEIGHTS).unwrap();
    let mut m = manifest(sha256_of(&dir.join("weights.bin")));
    m.id = "mock-cv".into();
    m.variant = ModelVariant::CustomVoice;
    m.revision = revision;
    m.capabilities = vec![Capability::Tts, Capability::FixedVoice];
    let voice = |id: &str, default| FixedVoice {
        id: id.into(),
        display_name: id.to_uppercase(),
        languages: vec!["en".into()],
        gender: None,
        default,
        provenance: FixedVoiceProvenance::VendorSynthetic,
    };
    m.fixed_voices = vec![voice("serena", true), voice("ryan", false)];
    std::fs::write(
        env.manifests.path().join("mock-cv.json"),
        m.to_json().unwrap(),
    )
    .unwrap();
}

#[test]
fn models_voices_lists_the_built_in_speakers() {
    let env = Env::new(true);
    add_custom_voice_model(&env);
    let doc = stdout_json(&env.run(&["--json", "models", "voices", "mock-cv"]));
    assert_eq!(doc["model"], "mock-cv");
    assert_eq!(doc["fixed_voices"][0]["id"], "serena");
    assert_eq!(doc["fixed_voices"][0]["default"], true);
    assert_eq!(doc["fixed_voices"][1]["provenance"], "vendor_synthetic");
    let o = env.run(&["models", "voices", "mock-cv"]);
    let text = String::from_utf8_lossy(&o.stdout).into_owned();
    assert!(text.contains("serena") && text.contains("ryan"), "{text}");
    // A model without speakers says so; the catalog JSON carries the list too.
    let o = env.run(&["models", "voices", MODEL_ID]);
    assert!(String::from_utf8_lossy(&o.stdout).contains("no built-in speakers"));
    let list = stdout_json(&env.run(&["--json", "models", "list"]));
    let cv = list
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["id"] == "mock-cv")
        .unwrap();
    assert_eq!(cv["fixed_voices"][1]["id"], "ryan");
    // An unknown model is an input error, not a crash.
    assert_eq!(code(&env.run(&["models", "voices", "nope"])), 3);
}

#[test]
fn speak_with_a_fixed_voice_checks_before_the_worker() {
    let env = Env::new(true);
    add_custom_voice_model(&env);
    let speak = |model: &str, extra: &[&str], name: &str| {
        let out = env.out(name);
        let mut args = vec![
            "--json", "speak", "Hallo.", "--model", model, "--engine", "mock",
        ];
        args.extend(extra);
        args.extend(["--out", out.to_str().unwrap()]);
        env.run(&args)
    };
    // The chosen speaker and the manifest default both run.
    assert_eq!(
        code(&speak("mock-cv", &["--fixed-voice", "ryan"], "r.wav")),
        0
    );
    assert_eq!(code(&speak("mock-cv", &[], "d.wav")), 0);
    // Unknown speaker, model without speakers: input errors with their codes.
    let o = speak("mock-cv", &["--fixed-voice", "nobody"], "u.wav");
    assert_eq!(code(&o), 3);
    assert_eq!(error_code(&o), "fixed_voice_unknown");
    let o = speak(MODEL_ID, &["--fixed-voice", "serena"], "m.wav");
    assert_eq!(code(&o), 3);
    assert_eq!(error_code(&o), "unsupported_capability");
    // --voice and --fixed-voice exclude each other (argument error of the parser).
    let o = speak(
        "mock-cv",
        &["--fixed-voice", "ryan", "--voice", "x"],
        "c.wav",
    );
    assert_eq!(code(&o), 2);
}
