//! AT-04 / NFR-05: simulated process death in the middle of a job. A "process" is a tokio
//! runtime that is dropped abruptly: its tasks vanish at their current await point without any
//! cleanup code running, like a killed process. The store lock is released with it.

mod common;

use std::{collections::BTreeMap, path::Path, time::Duration};

use common::*;
use nifelheim_audio::{decode_wav, describe_wav};
use nifelheim_core::Core;
use nifelheim_domain::{AssetId, JobId, JobState, ProjectId};
use tokio::runtime::{Builder, Runtime};

const SEGMENTS: usize = 60;

fn runtime() -> Runtime {
    Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap()
}

async fn open_core(dir: &Path) -> Core<WavEngine> {
    let manifest = install_mock_model(dir, nifelheim_models::CommercialStatus::Allowed).await;
    let cfg = config(dir, manifest, &Probe::new(8_000));
    let core = Core::open(
        cfg,
        WavEngine::new(dir, Duration::from_millis(8), Failures::default()),
    )
    .await
    .unwrap();
    nifelheim_core::terms::accept(
        core.data_dir(),
        &nifelheim_core::Actor::human("test"),
        nifelheim_core::terms::TermsLang::De,
    )
    .unwrap();
    core
}

/// Confirmed assets of the job as `rel_path -> sha256`, read from the store.
async fn confirmed(core: &Core<WavEngine>, job: JobId) -> BTreeMap<String, String> {
    core.job_assets(job)
        .await
        .unwrap()
        .into_iter()
        .map(|a| (a.rel_path.as_str().to_owned(), a.sha256.as_str().to_owned()))
        .collect()
}

#[test]
fn ten_crashes_keep_confirmed_assets_and_leave_no_false_wav() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().to_path_buf();
    let mut known: BTreeMap<String, String> = BTreeMap::new();
    let mut ids: Option<(ProjectId, JobId)> = None;

    for i in 0..10usize {
        let rt = runtime();
        let (core, project, job) = rt.block_on(async {
            let core = open_core(&data).await;
            let (project, job) = match ids {
                None => {
                    let project = core.create_project("crash").await.unwrap().id;
                    let job = core
                        .create_tts_job(new_job(project, SEGMENTS))
                        .await
                        .unwrap()
                        .id;
                    core.start_job(job).await.unwrap();
                    (project, job)
                }
                Some((project, job)) => {
                    // Crash recovery: the job that was running is paused, never "completed".
                    assert_eq!(core.recovery_report().reset_running, 1, "run {i}");
                    assert_eq!(core.job(job).await.unwrap().state, JobState::Paused);
                    assert_eq!(core.recovery_report().finalized_cancelling, 0);
                    // Confirmed assets of earlier runs are untouched.
                    let now = confirmed(&core, job).await;
                    for (path, sha) in &known {
                        assert_eq!(now.get(path), Some(sha), "asset {path} changed (run {i})");
                    }
                    core.resume_job(job).await.unwrap();
                    (project, job)
                }
            };
            (core, project, job)
        });
        ids = Some((project, job));

        // Let the job confirm a few more segments, then "kill the process" at a varying point.
        let (observed, project_root) = rt.block_on(async {
            let target = known.len() + 1 + i % 3;
            tokio::time::timeout(Duration::from_secs(20), async {
                while core.job_assets(job).await.unwrap().len() < target {
                    tokio::time::sleep(Duration::from_millis(2)).await;
                }
            })
            .await
            .expect("job makes progress");
            tokio::time::sleep(Duration::from_millis((i as u64 * 3) % 11)).await;
            let root = core.open_project(project).await.unwrap().root;
            (confirmed(&core, job).await, root)
        });
        assert!(observed.len() >= known.len());
        for (path, sha) in &known {
            assert_eq!(observed.get(path), Some(sha));
        }
        known = observed;

        // Crash: release the handle, then drop the runtime with the job task still in flight.
        rt.block_on(async move { drop(core) });
        rt.shutdown_timeout(Duration::from_secs(10));

        // Debris of a death mid-write: an orphaned temp file and half-written staging output.
        if i == 3 || i == 7 {
            let job_dir = project_root.join("assets").join(job.to_string());
            std::fs::create_dir_all(&job_dir).unwrap();
            std::fs::write(
                job_dir.join(format!(".seg-0099.wav.{}.nifelheim-tmp", AssetId::new())),
                b"RIFF half",
            )
            .unwrap();
            let staging = data.join("staging").join(job.to_string());
            std::fs::create_dir_all(&staging).unwrap();
            std::fs::write(staging.join("partial.wav"), b"RIFF half").unwrap();
        }
    }

    // Final "process": recover, finish, and check every invariant.
    let (project, job) = ids.unwrap();
    let rt = runtime();
    rt.block_on(async {
        let core = open_core(&data).await;
        assert!(temp_files(&data).is_empty(), "orphan temp files remain");
        assert!(
            !data.join("staging").exists(),
            "staging output survived recovery"
        );
        assert_eq!(core.job(job).await.unwrap().state, JobState::Paused);
        let now = confirmed(&core, job).await;
        for (path, sha) in &known {
            assert_eq!(now.get(path), Some(sha), "asset {path} changed");
        }
        core.resume_job(job).await.unwrap();
        assert_eq!(core.wait_job(job).await.unwrap().state, JobState::Completed);

        let assets = core.job_assets(job).await.unwrap();
        assert_eq!(assets.len(), SEGMENTS);
        let root = core.open_project(project).await.unwrap().root;
        for a in &assets {
            let d = describe_wav(&root, AssetId::new(), &a.rel_path).unwrap();
            assert_eq!(d.sha256, a.sha256.as_str(), "stored hash matches file");
        }
        for (path, sha) in &known {
            let a = assets.iter().find(|a| a.rel_path.as_str() == path).unwrap();
            assert_eq!(a.sha256.as_str(), sha, "bestätigter Hash bleibt");
        }
        // Every WAV on disk is complete and every one belongs to a confirmed asset.
        let files = wav_files(&root);
        for f in &files {
            decode_wav(&std::fs::read(f).unwrap()).expect("complete wav");
        }
        assert_eq!(
            files.len(),
            SEGMENTS,
            "no stray or false-finished wav files"
        );
        assert!(temp_files(&data).is_empty());
    });
    rt.shutdown_timeout(Duration::from_secs(10));
}
