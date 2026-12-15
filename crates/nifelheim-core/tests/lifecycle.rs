mod common;

use std::time::Duration;

use common::*;
use nifelheim_audio::describe_wav;
use nifelheim_core::{CoreError, Event};
use nifelheim_domain::{AssetId, ErrorClass, JobState};
use nifelheim_models::Compatibility;

async fn assert_assets_verify(f: &Fixture, dir: &std::path::Path, job: nifelheim_domain::JobId) {
    let project = f.core.open_project(f.project).await.unwrap();
    for a in f.core.job_assets(job).await.unwrap() {
        let d = describe_wav(&project.root, AssetId::new(), &a.rel_path).unwrap();
        assert_eq!(d.sha256, a.sha256.as_str());
    }
    assert!(dir.join("projects").exists());
}

#[tokio::test]
async fn pause_resume_and_cancel() {
    let dir = tempfile::tempdir().unwrap();
    let f = open(dir.path(), Duration::from_millis(40), |_| {}).await;
    let mut rx = f.core.subscribe();

    let job = f.core.create_tts_job(new_job(f.project, 6)).await.unwrap();
    assert_eq!(job.state, JobState::Queued);
    f.core.start_job(job.id).await.unwrap();
    // Wait until two segments are confirmed (the third boundary event reports done = 2).
    wait_event(&mut rx, |e| {
        matches!(e, Event::JobProgress { segments_done, step_total: 0, .. } if *segments_done >= 2)
    })
    .await;
    let paused = f.core.pause_job(job.id).await.unwrap();
    assert_eq!(paused.state, JobState::Paused);
    let confirmed = f.core.job_assets(job.id).await.unwrap().len();
    assert!((2..6).contains(&confirmed), "confirmed = {confirmed}");

    // A second job cannot run next to a running one; a paused job needs no slot.
    f.core.resume_job(job.id).await.unwrap();
    let other = f.core.create_tts_job(new_job(f.project, 1)).await.unwrap();
    assert!(matches!(
        f.core.start_job(other.id).await,
        Err(CoreError::Busy)
    ));
    let done = f.core.wait_job(job.id).await.unwrap();
    assert_eq!(done.state, JobState::Completed);
    assert_eq!(f.core.job_assets(job.id).await.unwrap().len(), 6);
    assert_assets_verify(&f, dir.path(), job.id).await;

    // Illegal operations on a finished job.
    assert!(matches!(
        f.core.start_job(job.id).await,
        Err(CoreError::IllegalState(JobState::Completed))
    ));
    assert!(f.core.pause_job(job.id).await.is_err());

    // Cooperative cancel of a running job: confirmed assets stay, no more are added.
    let cancel_me = f.core.create_tts_job(new_job(f.project, 8)).await.unwrap();
    f.core.start_job(cancel_me.id).await.unwrap();
    wait_event(&mut rx, |e| {
        matches!(e, Event::JobProgress { job_id, segments_done, .. } if *job_id == cancel_me.id && *segments_done >= 1)
    })
    .await;
    let cancelled = f.core.cancel_job(cancel_me.id).await.unwrap();
    assert_eq!(cancelled.state, JobState::Cancelled);
    let kept = f.core.job_assets(cancel_me.id).await.unwrap().len();
    assert!((1..8).contains(&kept));
    assert_assets_verify(&f, dir.path(), cancel_me.id).await;

    // Queued and paused jobs are cancelled immediately.
    assert_eq!(
        f.core.cancel_job(other.id).await.unwrap().state,
        JobState::Cancelled
    );
    let to_pause = f.core.create_tts_job(new_job(f.project, 8)).await.unwrap();
    f.core.start_job(to_pause.id).await.unwrap();
    f.core.pause_job(to_pause.id).await.unwrap();
    assert_eq!(
        f.core.cancel_job(to_pause.id).await.unwrap().state,
        JobState::Cancelled
    );
}

#[tokio::test]
async fn progress_reports_eta_after_first_segment() {
    let dir = tempfile::tempdir().unwrap();
    let f = open(dir.path(), Duration::from_millis(30), |_| {}).await;
    let mut rx = f.core.subscribe();
    let job = f.core.create_tts_job(new_job(f.project, 4)).await.unwrap();
    f.core.start_job(job.id).await.unwrap();
    let e = wait_event(&mut rx, |e| {
        matches!(e, Event::JobProgress { eta_ms: Some(_), segments_done, .. } if *segments_done >= 1)
    })
    .await;
    assert!(matches!(
        e,
        Event::JobProgress {
            segments_total: 4,
            ..
        }
    ));
    f.core.wait_job(job.id).await.unwrap();
}

#[tokio::test]
async fn resource_exhaustion_and_memory_pressure_pause_instead_of_fail() {
    let dir = tempfile::tempdir().unwrap();
    let f = open(dir.path(), Duration::ZERO, |_| {}).await;
    let mut rx = f.core.subscribe();

    // Engine reports ResourceExhausted: the job pauses and can be resumed (JOB-04).
    f.failures
        .lock()
        .unwrap()
        .push_back(ErrorClass::ResourceExhausted);
    let job = f.core.create_tts_job(new_job(f.project, 3)).await.unwrap();
    f.core.start_job(job.id).await.unwrap();
    let e = wait_event(&mut rx, state_is(job.id, JobState::Paused)).await;
    assert!(
        matches!(e, Event::JobStateChanged { detail: Some(d), .. } if d == "engine_resource_exhausted")
    );
    f.core.wait_job(job.id).await.unwrap();
    f.core.resume_job(job.id).await.unwrap();
    assert_eq!(
        f.core.wait_job(job.id).await.unwrap().state,
        JobState::Completed
    );

    // Not enough available RAM at start: paused, not failed.
    f.probe.set(50);
    let job = f.core.create_tts_job(new_job(f.project, 2)).await.unwrap();
    f.core.start_job(job.id).await.unwrap();
    let e = wait_event(&mut rx, state_is(job.id, JobState::Paused)).await;
    assert!(matches!(e, Event::JobStateChanged { detail: Some(d), .. } if d == "memory_pressure"));
    f.core.wait_job(job.id).await.unwrap();
    f.probe.set(8_000);
    f.core.resume_job(job.id).await.unwrap();
    assert_eq!(
        f.core.wait_job(job.id).await.unwrap().state,
        JobState::Completed
    );
}

#[tokio::test]
async fn retries_are_bounded() {
    let dir = tempfile::tempdir().unwrap();
    let f = open(dir.path(), Duration::ZERO, |c| c.max_retries = 2).await;
    let mut rx = f.core.subscribe();

    // Two transient failures are retried within the run.
    {
        let mut q = f.failures.lock().unwrap();
        q.push_back(ErrorClass::WorkerFailure);
        q.push_back(ErrorClass::WorkerFailure);
    }
    let job = f.core.create_tts_job(new_job(f.project, 2)).await.unwrap();
    f.core.start_job(job.id).await.unwrap();
    assert_eq!(
        f.core.wait_job(job.id).await.unwrap().state,
        JobState::Completed
    );
    let mut retries = 0;
    while let Ok(e) = rx.try_recv() {
        if matches!(e, Event::JobRetry { .. }) {
            retries += 1;
        }
    }
    assert_eq!(retries, 2);

    // Permanent failure: the run gives up, resumes are limited.
    f.failures
        .lock()
        .unwrap()
        .extend(std::iter::repeat_n(ErrorClass::WorkerFailure, 100));
    let job = f.core.create_tts_job(new_job(f.project, 2)).await.unwrap();
    f.core.start_job(job.id).await.unwrap();
    let failed = f.core.wait_job(job.id).await.unwrap();
    assert_eq!(failed.state, JobState::Failed { retryable: true });
    for _ in 0..2 {
        f.core.resume_job(job.id).await.unwrap();
        let j = f.core.wait_job(job.id).await.unwrap();
        assert_eq!(j.state, JobState::Failed { retryable: true });
    }
    assert!(matches!(
        f.core.resume_job(job.id).await,
        Err(CoreError::RetryLimit)
    ));

    // Non-retryable errors fail at once.
    f.failures.lock().unwrap().clear();
    f.failures
        .lock()
        .unwrap()
        .push_back(ErrorClass::InvalidInput);
    let job = f.core.create_tts_job(new_job(f.project, 1)).await.unwrap();
    f.core.start_job(job.id).await.unwrap();
    assert_eq!(
        f.core.wait_job(job.id).await.unwrap().state,
        JobState::Failed { retryable: false }
    );
}

#[tokio::test]
async fn tampered_model_blocks_start_and_corrupt_asset_fails_job() {
    let dir = tempfile::tempdir().unwrap();
    let f = open(dir.path(), Duration::ZERO, |_| {}).await;
    let job = f.core.create_tts_job(new_job(f.project, 2)).await.unwrap();

    let weights = dir
        .path()
        .join("models/mock--tts")
        .join("a".repeat(40))
        .join("weights.bin");
    let original = std::fs::read(&weights).unwrap();
    let mut tampered = original.clone();
    tampered[0] ^= 0xff;
    std::fs::write(&weights, &tampered).unwrap();
    let err = f.core.start_job(job.id).await.unwrap_err();
    assert!(matches!(
        err,
        CoreError::Model(nifelheim_models::ModelError::ChecksumMismatch { .. })
    ));
    assert_eq!(f.core.job(job.id).await.unwrap().state, JobState::Queued);
    assert!(f.core.verify_model(MODEL_ID).await.is_err());

    std::fs::write(&weights, &original).unwrap();
    f.core.start_job(job.id).await.unwrap();
    assert_eq!(
        f.core.wait_job(job.id).await.unwrap().state,
        JobState::Completed
    );

    // A confirmed asset whose file was altered later is never silently accepted again.
    let mut rx = f.core.subscribe();
    let two = f.core.create_tts_job(new_job(f.project, 6)).await.unwrap();
    f.core.start_job(two.id).await.unwrap();
    wait_event(&mut rx, |e| {
        matches!(e, Event::JobProgress { job_id, segments_done, .. } if *job_id == two.id && *segments_done >= 1)
    })
    .await;
    assert_eq!(
        f.core.pause_job(two.id).await.unwrap().state,
        JobState::Paused
    );
    let assets = f.core.job_assets(two.id).await.unwrap();
    let root = f.core.open_project(f.project).await.unwrap().root;
    let file = assets[0].rel_path.components().fold(root, |p, c| p.join(c));
    std::fs::write(file, b"RIFF broken").unwrap();
    f.core.resume_job(two.id).await.unwrap();
    assert_eq!(
        f.core.wait_job(two.id).await.unwrap().state,
        JobState::Failed { retryable: false }
    );
}

#[tokio::test]
async fn model_catalog_install_verify_remove() {
    let dir = tempfile::tempdir().unwrap();
    let f = open(dir.path(), Duration::ZERO, |_| {}).await;
    let mut rx = f.core.subscribe();

    let entries = f.core.list_models().await;
    assert_eq!(entries.len(), 1);
    assert!(entries[0].installed);
    assert_eq!(entries[0].compatibility, Compatibility::Compatible);
    f.probe.set(50);
    let entries = f.core.list_models().await;
    assert!(matches!(
        entries[0].compatibility,
        Compatibility::Blocked(_)
    ));
    assert!(matches!(
        f.core.install_model(MODEL_ID).await,
        Err(CoreError::ModelBlocked(_))
    ));
    f.probe.set(8_000);

    // All files are already in the cache: install only verifies, no network access.
    f.core.install_model(MODEL_ID).await.unwrap();
    wait_event(&mut rx, |e| matches!(e, Event::ModelInstallStarted { .. })).await;
    wait_event(&mut rx, |e| matches!(e, Event::ModelInstallFinished { .. })).await;
    f.core.verify_model(MODEL_ID).await.unwrap();
    wait_event(&mut rx, |e| {
        matches!(e, Event::ModelVerified { ok: true, .. })
    })
    .await;

    f.core.remove_model(MODEL_ID).await.unwrap();
    wait_event(&mut rx, |e| matches!(e, Event::ModelRemoved { .. })).await;
    assert!(!f.core.list_models().await[0].installed);

    // Missing files need a download; the unreachable loopback address makes it fail fast.
    assert!(f.core.install_model(MODEL_ID).await.is_err());
    wait_event(&mut rx, |e| matches!(e, Event::ModelInstallFailed { .. })).await;
    assert!(matches!(
        f.core
            .start_job(
                f.core
                    .create_tts_job(new_job(f.project, 1))
                    .await
                    .unwrap()
                    .id
            )
            .await,
        Err(CoreError::Model(_))
    ));
}

#[tokio::test]
async fn commercial_mode_blocks_noncommercial_models() {
    let dir = tempfile::tempdir().unwrap();
    let manifest = install_mock_model(
        dir.path(),
        nifelheim_models::CommercialStatus::NonCommercial,
    )
    .await;
    let probe = Probe::new(8_000);
    let core = nifelheim_core::Core::open(
        config(dir.path(), manifest, &probe),
        WavEngine::new(dir.path(), Duration::ZERO, Failures::default()),
    )
    .await
    .unwrap();
    nifelheim_core::terms::accept(
        core.data_dir(),
        &nifelheim_core::Actor::human("test"),
        nifelheim_core::terms::TermsLang::De,
    )
    .unwrap();
    let project = core.create_project("p").await.unwrap().id;
    assert!(matches!(
        core.create_tts_job(new_job(project, 1)).await,
        Err(CoreError::ModelBlocked(_))
    ));
    assert!(matches!(
        core.install_model(MODEL_ID).await,
        Err(CoreError::ModelBlocked(_))
    ));
}

#[tokio::test]
async fn resource_stream_can_be_switched_off() {
    let dir = tempfile::tempdir().unwrap();
    let f = open(dir.path(), Duration::ZERO, |_| {}).await;
    let mut rx = f.core.subscribe();
    assert!(f.core.set_resource_interval(Some(Duration::ZERO)).is_err());
    f.core
        .set_resource_interval(Some(Duration::from_millis(20)))
        .unwrap();
    let e = wait_event(&mut rx, |e| matches!(e, Event::Resources(_))).await;
    let Event::Resources(r) = e else {
        unreachable!()
    };
    assert!(r.snapshot.ram_total_bytes > 0);
    assert!(r.worker_ram_bytes.is_none());

    f.core.set_resource_interval(None).unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    while rx.try_recv().is_ok() {}
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert!(
        rx.try_recv().is_err(),
        "stream must be silent when disabled"
    );
}
