mod common;

use std::{
    io::Write,
    sync::{Arc, Mutex},
    time::Duration,
};

use common::*;
use nifelheim_core::{Core, CoreError, Event, NewTtsJob};
use nifelheim_domain::{ErrorClass, JobState, ProjectId};
use nifelheim_models::CommercialStatus;
use tracing_subscriber::fmt::MakeWriter;

const ATTACKS: &[&str] = &[
    "../escape",
    "a/../../escape",
    "/etc/passwd",
    "..",
    ".hidden/x",
    "a//b",
    "a\\b",
    "C:\\x",
    "a b",
    "a;rm -rf x",
    "$(whoami)",
    "`id`",
    "a|b",
    "a\nb",
    "",
];

fn listing(dir: &std::path::Path) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    v.sort();
    v
}

#[tokio::test]
async fn path_traversal_in_inputs_is_rejected() {
    let parent = tempfile::tempdir().unwrap();
    let data = parent.path().join("data");
    let f = open(&data, Duration::ZERO, |_| {}).await;
    let before = listing(parent.path());
    let projects_before = listing(&data.join("projects"));

    for attack in ATTACKS {
        // Project directory registration.
        let err = f.core.register_project_dir(attack).await.unwrap_err();
        assert_eq!(err.class(), ErrorClass::InvalidInput, "{attack:?}");
        // Job output directory.
        let mut job = new_job(f.project, 1);
        job.output_dir = Some((*attack).to_owned());
        let err = f.core.create_tts_job(job).await.unwrap_err();
        assert_eq!(err.class(), ErrorClass::InvalidInput, "{attack:?}");
        // Model id.
        let mut job = new_job(f.project, 1);
        job.model_id = (*attack).to_owned();
        assert!(f.core.create_tts_job(job).await.is_err(), "{attack:?}");
        assert!(f.core.install_model(attack).await.is_err());
    }
    // Bad texts and unknown projects.
    let mut job = new_job(f.project, 1);
    job.segments = vec!["ok\0nul".into()];
    assert!(f.core.create_tts_job(job).await.is_err());
    let mut job = new_job(f.project, 1);
    job.segments.clear();
    assert!(f.core.create_tts_job(job).await.is_err());
    assert!(matches!(
        f.core.create_tts_job(new_job(ProjectId::new(), 1)).await,
        Err(CoreError::NotFound(_))
    ));

    // A hostile project name is display text only; the directory name comes from a UUID.
    let record = f.core.create_project("../../evil; rm -rf /").await.unwrap();
    assert!(record.rel_path.as_str().starts_with("p-"));
    assert_eq!(listing(parent.path()), before);
    let after = listing(&data.join("projects"));
    assert_eq!(after.len(), projects_before.len() + 1);
    assert!(temp_files(parent.path()).is_empty());
}

#[tokio::test]
async fn second_core_on_same_data_dir_gets_locked_error() {
    let dir = tempfile::tempdir().unwrap();
    let f = open(dir.path(), Duration::ZERO, |_| {}).await;
    let probe = Probe::new(8_000);
    let manifest = install_mock_model(dir.path(), CommercialStatus::Allowed).await;
    let err = Core::open(
        config(dir.path(), manifest.clone(), &probe),
        WavEngine::new(dir.path(), Duration::ZERO, Failures::default()),
    )
    .await
    .err()
    .expect("second open must fail");
    assert!(matches!(err, CoreError::Locked), "{err:?}");
    assert_eq!(
        err.to_string(),
        "another nifelheim core process uses this data directory"
    );

    // The lock is released with the first core.
    drop(f);
    Core::open(
        config(dir.path(), manifest, &probe),
        WavEngine::new(dir.path(), Duration::ZERO, Failures::default()),
    )
    .await
    .expect("lock released");
}

#[derive(Clone, Default)]
struct Capture(Arc<Mutex<Vec<u8>>>);

impl Write for Capture {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> MakeWriter<'a> for Capture {
    type Writer = Capture;

    fn make_writer(&'a self) -> Capture {
        self.clone()
    }
}

#[tokio::test(flavor = "current_thread")]
async fn logs_and_events_contain_no_user_text() {
    const SECRET: &str = "TOPSECRET-Nutzersatz-4711";
    let capture = Capture::default();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(capture.clone())
        .with_ansi(false)
        .with_max_level(tracing::Level::TRACE)
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);

    let dir = tempfile::tempdir().unwrap();
    let f = open(dir.path(), Duration::from_millis(5), |c| c.max_retries = 1).await;
    let mut rx = f.core.subscribe();
    let secret_job = |n: usize| NewTtsJob {
        segments: (0..n).map(|i| format!("{SECRET} {i}")).collect(),
        ..new_job(f.project, 1)
    };
    // Successful run, failing run, rejected input and a cancelled run.
    let ok = f.core.create_tts_job(secret_job(3)).await.unwrap();
    f.core.start_job(ok.id).await.unwrap();
    assert_eq!(
        f.core.wait_job(ok.id).await.unwrap().state,
        JobState::Completed
    );

    f.failures
        .lock()
        .unwrap()
        .extend(std::iter::repeat_n(ErrorClass::WorkerFailure, 10));
    let bad = f.core.create_tts_job(secret_job(2)).await.unwrap();
    f.core.start_job(bad.id).await.unwrap();
    f.core.wait_job(bad.id).await.unwrap();
    f.failures.lock().unwrap().clear();

    let mut evil = secret_job(1);
    evil.output_dir = Some(format!("../{SECRET}"));
    let err = f.core.create_tts_job(evil.clone()).await.unwrap_err();
    assert!(!err.to_string().contains(SECRET));
    assert!(!format!("{err:?}").contains(SECRET));
    assert!(!format!("{evil:?}").contains(SECRET));

    let c = f.core.create_tts_job(secret_job(6)).await.unwrap();
    f.core.start_job(c.id).await.unwrap();
    f.core.cancel_job(c.id).await.unwrap();

    let logs = String::from_utf8(capture.0.lock().unwrap().clone()).unwrap();
    assert!(logs.contains(&ok.id.to_string()), "logs mention job ids");
    assert!(!logs.contains(SECRET), "log output leaked user text");
    assert!(!logs.contains("segment number"));

    let mut events = Vec::new();
    while let Ok(e) = rx.try_recv() {
        events.push(e);
    }
    assert!(
        events
            .iter()
            .any(|e| matches!(e, Event::JobProgress { .. }))
    );
    let json = serde_json::to_string(&events).unwrap();
    assert!(!json.contains(SECRET));
    // Parameters stay in the store, out of the job-state strings.
    assert!(logs.len() > 100);
}
