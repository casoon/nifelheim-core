//! The runner against the mock engine: what is measured, what is `null`, what fails. Every
//! figure here is test data and the report says so.

#[path = "../../nifelheim-api/tests/common/mod.rs"]
mod common;

use std::time::Duration;

use common::{Env, voice};
use nifelheim_bench::{BenchError, RunInfo, Suite, run};
use nifelheim_domain::ErrorClass;
use nifelheim_models::CommercialStatus;

fn info() -> RunInfo {
    RunInfo {
        engine: "mock".into(),
        synthetic: true,
    }
}

fn suite(models: &[&str]) -> Suite {
    Suite {
        schema_version: 1,
        name: "t".into(),
        text: "Erster Absatz.\n\nZweiter Absatz.".into(),
        voice: None,
        models: models.iter().map(|m| (*m).to_owned()).collect(),
        runs: 3,
        warmup: 1,
    }
}

#[tokio::test]
async fn two_models_get_the_identical_text_and_the_same_number_of_runs() {
    let mut env = Env::new().await;
    env.add_model("mock-tts-b", CommercialStatus::Allowed, true)
        .await;
    let core = env.core(Duration::from_millis(5)).await;
    let s = suite(&["mock-tts", "mock-tts-b"]);
    let report = run(&core, &s, &info()).await.unwrap();

    assert!(
        report.complete(),
        "{:?}",
        report.models.iter().map(|m| &m.error).collect::<Vec<_>>()
    );
    assert_eq!(report.models.len(), 2);
    assert_eq!(report.runs, 3);
    for m in &report.models {
        assert_eq!(m.status, "measured");
        assert_eq!(m.runs.len(), 3, "warm-up runs are not reported");
        assert!(m.load_ms.is_some());
        let audio = m.audio_ms.unwrap();
        // 60 ms per character of the mock, identical for both models.
        assert_eq!(
            audio,
            ("Erster Absatz.".len() + "Zweiter Absatz.".len()) as u64 * 60
        );
        for r in &m.runs {
            assert_eq!(r.audio_ms, audio);
            assert_eq!(r.rtf, Some(r.wall_ms as f64 / audio as f64));
        }
        let (rtf, wall) = (m.rtf.unwrap(), m.wall_ms.unwrap());
        assert!(rtf.min <= rtf.median && rtf.median <= rtf.max);
        assert!(wall.min <= wall.median && wall.median <= wall.max);
        let q = m.quality.as_ref().unwrap();
        assert_eq!(q.segments, 2);
        assert_eq!(q.duration_ms, audio);
        assert!(q.passed, "{q:?}");
    }
    // The engine saw exactly (warm-up + runs) x segments texts per model, in the same order.
    let calls = core.engine().calls.lock().unwrap().clone();
    assert_eq!(calls.len(), 2 * (1 + 3) * 2);
    let per_model = calls.len() / 2;
    assert_eq!(calls[..per_model], calls[per_model..]);
    assert!(
        calls
            .iter()
            .all(|c| c == "Erster Absatz." || c == "Zweiter Absatz.")
    );
}

#[tokio::test]
async fn the_report_is_marked_synthetic_and_reproducible_by_hash() {
    let env = Env::new().await;
    let core = env.core(Duration::ZERO).await;
    let s = suite(&["mock-tts"]);
    let a = run(&core, &s, &info()).await.unwrap();
    let b = run(&core, &s, &info()).await.unwrap();
    assert!(a.synthetic && a.engine == "mock");
    assert_eq!(a.suite_sha256, s.sha256());
    assert_eq!(a.suite_sha256, b.suite_sha256);
    assert!(a.environment.cpus > 0 && a.environment.ram_total_mb > 0);
    assert_eq!(a.environment.os, std::env::consts::OS);
    let json = a.to_json();
    assert_eq!(json["synthetic"], true);
    assert_eq!(json["schema_version"], 1);
    // The text of the suite is not part of the report.
    assert!(!json.to_string().contains("Erster Absatz"));
    // Same inputs, same audio length; only the clock differs.
    assert_eq!(a.models[0].audio_ms, b.models[0].audio_ms);
}

#[tokio::test]
async fn what_the_engine_does_not_report_is_null_not_zero() {
    let env = Env::new().await;
    let core = env.core(Duration::ZERO).await;
    let report = run(&core, &suite(&["mock-tts"]), &info()).await.unwrap();
    let json = report.to_json();
    let mem = &json["models"][0]["memory"];
    for field in [
        "worker_rss_peak_mb",
        "worker_phys_footprint_bytes",
        "worker_mlx_peak_bytes",
        "worker_ram_peak_sampled_bytes",
    ] {
        assert!(mem[field].is_null(), "{field}: {mem}");
    }
    // The sampler restored the setting of the core: no periodic events after the run.
    assert!(mem["samples"].is_u64());
}

#[tokio::test]
async fn unusable_models_fail_individually_and_the_rest_is_still_measured() {
    let mut env = Env::new().await;
    env.add_model("mock-nc", CommercialStatus::NonCommercial, true)
        .await;
    env.add_model("mock-missing", CommercialStatus::Allowed, false)
        .await;
    let core = env.core(Duration::ZERO).await;
    let report = run(
        &core,
        &suite(&["mock-nc", "mock-missing", "unknown", "mock-tts"]),
        &info(),
    )
    .await
    .unwrap();
    assert!(!report.complete());
    let by = |id: &str| report.models.iter().find(|m| m.model_id == id).unwrap();
    for (id, code) in [("mock-missing", "not_installed"), ("unknown", "not_found")] {
        let m = by(id);
        assert_eq!(m.status, "failed");
        assert_eq!(m.error.as_ref().unwrap().code, code, "{id}");
        assert!(m.runs.is_empty() && m.rtf.is_none() && m.load_ms.is_none());
    }
    // A model that may not be used commercially is refused by the core's own policy.
    assert_eq!(by("mock-nc").status, "failed", "{:?}", by("mock-nc"));
    assert_eq!(by("mock-tts").status, "measured");
    // Only the usable model ever got a job: 4 runs (1 warm-up + 3).
    assert_eq!(core.jobs(None).await.unwrap().len(), 4);
}

#[tokio::test]
async fn a_failing_engine_is_a_failed_model_with_the_class() {
    let env = Env::new().await;
    let core = env.core(Duration::ZERO).await;
    *core.engine().fail_next.lock().unwrap() = Some((ErrorClass::WorkerFailure, 99));
    let report = run(&core, &suite(&["mock-tts"]), &info()).await.unwrap();
    let m = &report.models[0];
    assert_eq!(m.status, "failed");
    let e = m.error.as_ref().unwrap();
    assert_eq!(
        (e.class, e.code.as_str()),
        (ErrorClass::WorkerFailure, "job_failed")
    );
    assert!(m.rtf.is_none(), "no figures for a failed model");
}

#[tokio::test]
async fn a_locked_voice_stops_the_whole_suite_before_anything_runs() {
    let env = Env::new().await;
    let core = env.core(Duration::ZERO).await;
    let locked = voice(&core, env.dir.path(), "locked", false).await;
    let mut s = suite(&["mock-tts"]);
    s.voice = Some(locked.to_string());
    let err = run(&core, &s, &info()).await.unwrap_err();
    assert!(matches!(err, BenchError::Core(_)), "{err}");
    assert_eq!(err.class(), ErrorClass::InvalidInput);
    assert!(core.jobs(None).await.unwrap().is_empty());
    assert!(core.engine().calls.lock().unwrap().is_empty());

    // A released voice runs, and every segment of every run carries it.
    let ready = voice(&core, env.dir.path(), "ready", true).await;
    s.voice = Some(ready.to_string());
    let report = run(&core, &s, &info()).await.unwrap();
    assert!(report.complete());
    assert_eq!(report.voice.as_deref(), Some(ready.to_string().as_str()));

    s.voice = Some("not-an-id".into());
    assert!(matches!(
        run(&core, &s, &info()).await,
        Err(BenchError::InvalidSuite(_))
    ));
}
