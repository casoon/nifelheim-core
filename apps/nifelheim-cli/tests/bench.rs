//! `nifelheim bench` and `nifelheim quality check` end to end with the mock engine. Every
//! figure of a mock run is test data and the report says so. Real runs are the ignored test at
//! the end (see ADR 0016).

#[path = "../../../crates/nifelheim-api/tests/common/mod.rs"]
mod api_common;

use std::{
    path::PathBuf,
    process::{Command, Stdio},
};

use nifelheim_bench::Suite;
use serde_json::Value;

struct Env {
    inner: api_common::Env,
    manifests: PathBuf,
}

impl Env {
    async fn new() -> Self {
        let inner = api_common::Env::new().await;
        let manifests = inner.dir.path().join("manifests");
        std::fs::create_dir_all(&manifests).unwrap();
        std::fs::write(
            manifests.join("mock.json"),
            inner.manifest.to_json().unwrap(),
        )
        .unwrap();
        nifelheim_core::terms::accept(
            &inner.data,
            &nifelheim_core::Actor::human("test"),
            nifelheim_core::terms::TermsLang::De,
        )
        .unwrap();
        Self { inner, manifests }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.inner.dir.path().join(name)
    }

    fn run(&self, args: &[&str]) -> (i32, String, String) {
        let out = Command::new(env!("CARGO_BIN_EXE_nifelheim"))
            .arg("--data-dir")
            .arg(&self.inner.data)
            .args(args)
            .env("NIFELHEIM_MANIFEST_DIR", &self.manifests)
            .env_remove("NIFELHEIM_MOCK_DELAY_MS")
            .env_remove("NIFELHEIM_MOCK_AUDIO")
            .stdin(Stdio::null())
            .output()
            .unwrap();
        (
            out.status.code().unwrap(),
            String::from_utf8(out.stdout).unwrap(),
            String::from_utf8(out.stderr).unwrap(),
        )
    }

    fn suite(&self, models: &[&str]) -> PathBuf {
        let mut s = Suite::example();
        s.models = models.iter().map(|m| (*m).to_owned()).collect();
        s.runs = 2;
        s.warmup = 1;
        let p = self.path("suite.json");
        std::fs::write(&p, serde_json::to_vec_pretty(&s).unwrap()).unwrap();
        p
    }
}

#[test]
fn the_example_suite_is_a_valid_suite() {
    let out = Command::new(env!("CARGO_BIN_EXE_nifelheim"))
        .args(["bench", "--example-suite"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
    let suite = Suite::parse(&out.stdout).unwrap();
    assert_eq!(suite.schema_version, 1);
    assert!(
        suite.runs >= 3 && suite.warmup >= 1,
        "a real run needs a warm-up and 3 runs"
    );
}

#[tokio::test]
async fn a_mock_run_reports_synthetic_figures_and_writes_the_report() {
    let env = Env::new().await;
    let suite = env.suite(&["mock-tts"]);
    let report_file = env.path("bericht.json");
    let (code, out, err) = env.run(&[
        "--json",
        "bench",
        "--suite",
        suite.to_str().unwrap(),
        "--engine",
        "mock",
        "--out",
        report_file.to_str().unwrap(),
    ]);
    assert_eq!(code, 0, "{err}");
    let doc: Value = serde_json::from_str(out.lines().next().unwrap()).unwrap();
    assert_eq!(doc["synthetic"], true);
    assert_eq!(doc["engine"], "mock");
    assert_eq!(
        doc["suite_sha256"],
        Suite::parse(&std::fs::read(&suite).unwrap())
            .unwrap()
            .sha256()
    );
    let m = &doc["models"][0];
    assert_eq!(m["status"], "measured");
    assert_eq!(m["runs"].as_array().unwrap().len(), 2);
    assert!(m["rtf"]["median"].is_f64() && m["load_ms"].is_u64());
    assert!(
        m["memory"]["worker_mlx_peak_bytes"].is_null(),
        "not reported means null"
    );
    let written: Value = serde_json::from_slice(&std::fs::read(&report_file).unwrap()).unwrap();
    assert_eq!(written["suite_sha256"], doc["suite_sha256"]);

    // Text output says it, too.
    let (code, out, _) = env.run(&[
        "bench",
        "--suite",
        suite.to_str().unwrap(),
        "--engine",
        "mock",
    ]);
    assert_eq!(code, 0);
    assert!(out.contains("SYNTHETIC"), "{out}");
    assert!(out.contains("mock-tts"));
}

#[tokio::test]
async fn an_unmeasurable_model_is_exit_3_with_the_report_and_bad_suites_are_refused() {
    let env = Env::new().await;
    let suite = env.suite(&["mock-tts", "no-such-model"]);
    let (code, out, _) = env.run(&[
        "--json",
        "bench",
        "--suite",
        suite.to_str().unwrap(),
        "--engine",
        "mock",
    ]);
    assert_eq!(code, 3);
    let doc: Value = serde_json::from_str(out.lines().next().unwrap()).unwrap();
    assert_eq!(doc["models"][0]["status"], "measured");
    assert_eq!(doc["models"][1]["status"], "failed");
    assert_eq!(doc["models"][1]["error"]["code"], "not_found");

    let bad = env.path("bad.json");
    for content in [
        "{}",
        "not json",
        r#"{"schema_version":1,"name":"x","text":"t","models":[],"runs":1}"#,
    ] {
        std::fs::write(&bad, content).unwrap();
        let (code, ..) = env.run(&[
            "bench",
            "--suite",
            bad.to_str().unwrap(),
            "--engine",
            "mock",
        ]);
        assert_eq!(code, 3, "{content}");
    }
    let (code, ..) = env.run(&["bench", "--suite", "../etc/passwd", "--engine", "mock"]);
    assert_eq!(code, 3);
}

#[tokio::test]
async fn quality_check_passes_a_tone_and_blocks_digital_silence_with_exit_3() {
    let env = Env::new().await;
    let tone = env.path("tone.wav");
    std::fs::write(&tone, api_common::tone_wav_bytes(2)).unwrap();
    let (code, out, err) = env.run(&["--json", "quality", "check", tone.to_str().unwrap()]);
    assert_eq!(code, 0, "{err}");
    let doc: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(doc["passed"], true);
    assert_eq!(doc["metrics"]["duration_ms"], 2000);

    let silence = env.path("silence.wav");
    let buffer = nifelheim_audio::AudioBuffer {
        sample_rate: 24_000,
        channels: 1,
        samples: nifelheim_audio::Samples::Pcm16(vec![0; 48_000]),
    };
    std::fs::write(&silence, nifelheim_audio::encode_wav(&buffer).unwrap()).unwrap();
    let (code, out, _) = env.run(&["--json", "quality", "check", silence.to_str().unwrap()]);
    assert_eq!(code, 3);
    let doc: Value = serde_json::from_str(out.lines().next().unwrap()).unwrap();
    assert_eq!(doc["passed"], false);
    assert!(!doc["findings"].as_array().unwrap().is_empty());

    let junk = env.path("junk.wav");
    std::fs::write(&junk, b"not audio").unwrap();
    assert_eq!(env.run(&["quality", "check", junk.to_str().unwrap()]).0, 3);
    assert_eq!(
        env.run(&["quality", "check", "/nonexistent/geheim.wav"]).0,
        3
    );
}

/// Real models on the real worker. Not run by default: needs installed models and a quiet
/// machine (ADR 0016). `NIFELHEIM_BENCH_DATA_DIR` is the data directory with the models,
/// `NIFELHEIM_BENCH_MODELS` a comma separated list of catalog ids. The report is written to
/// `NIFELHEIM_BENCH_OUT` (default `bench-report.json` in the current directory).
#[test]
#[ignore = "real models and worker"]
fn bench_real_models() {
    let data = std::env::var("NIFELHEIM_BENCH_DATA_DIR").expect("NIFELHEIM_BENCH_DATA_DIR");
    let models = std::env::var("NIFELHEIM_BENCH_MODELS").expect("NIFELHEIM_BENCH_MODELS");
    let out = std::env::var("NIFELHEIM_BENCH_OUT").unwrap_or_else(|_| "bench-report.json".into());
    let mut suite = Suite::example();
    suite.models = models.split(',').map(|m| m.trim().to_owned()).collect();
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("suite.json");
    std::fs::write(&file, serde_json::to_vec_pretty(&suite).unwrap()).unwrap();
    let status = Command::new(env!("CARGO_BIN_EXE_nifelheim"))
        .args(["--data-dir", &data, "--json", "bench", "--suite"])
        .arg(&file)
        .args(["--engine", "worker", "--out", &out])
        .status()
        .unwrap();
    assert!(
        status.success(),
        "the bench run failed; see {out} for what was measured"
    );
    let report: Value = serde_json::from_slice(&std::fs::read(&out).unwrap()).unwrap();
    assert_eq!(report["synthetic"], false);
}
