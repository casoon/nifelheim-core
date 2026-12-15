use nifelheim_domain::{ErrorClass, JobId, JobState, SafePath};
use serde_json::json;
use sqlx::{Connection, SqliteConnection};

use crate::{
    LATEST_SCHEMA_VERSION, NewAsset, NewJob, NewProject, ProjectRecord, RecoveryPolicy, Sha256Hex,
    Store, StoreError, migrate::MIGRATIONS, store::connect_options,
};

fn sha(c: char) -> Sha256Hex {
    Sha256Hex::new(c.to_string().repeat(64)).unwrap()
}

async fn project(store: &Store) -> ProjectRecord {
    store
        .register_project(NewProject {
            name: "demo".into(),
            rel_path: SafePath::new("projects/demo").unwrap(),
            project_json_version: 1,
        })
        .await
        .unwrap()
}

fn new_job(p: &ProjectRecord) -> NewJob {
    NewJob {
        project_id: Some(p.id),
        kind: "tts".into(),
        params: json!({"segments": 3}),
    }
}

#[tokio::test]
async fn fresh_database_is_latest_without_backup() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).await.unwrap();
    assert_eq!(store.schema_version().await.unwrap(), LATEST_SCHEMA_VERSION);
    assert_eq!(store.migration_report().from_version, 0);
    assert!(store.migration_report().backup.is_none());
}

#[tokio::test]
async fn migrates_v1_to_v2_with_backup() {
    let dir = tempfile::tempdir().unwrap();
    // Build a genuine v1 database containing data.
    let store = Store::open_with(dir.path(), &MIGRATIONS[..1])
        .await
        .unwrap();
    assert_eq!(store.schema_version().await.unwrap(), 1);
    let p = project(&store).await;
    // Repositories target the latest schema, so seed the v1 row with raw SQL.
    let job_id = JobId::new();
    sqlx::query(
        "INSERT INTO jobs (id, project_id, kind, state, version, retry_count, params, created_at, updated_at) \
         VALUES (?1, ?2, 'tts', 'queued', 1, 0, '{}', 1, 1)",
    )
    .bind(job_id.to_string())
    .bind(p.id.to_string())
    .execute(&store.pool)
    .await
    .unwrap();
    store.close().await;

    let store = Store::open(dir.path()).await.unwrap();
    let report = store.migration_report().clone();
    assert_eq!((report.from_version, report.to_version), (1, 2));
    assert_eq!(store.schema_version().await.unwrap(), 2);
    // Data survived and the new column is usable.
    let migrated = store.get_job(job_id).await.unwrap();
    assert_eq!(migrated.state, JobState::Queued);
    assert_eq!(migrated.last_error_class, None);

    // The backup exists, is a v1 database and still holds the data without the v2 column.
    let backup = report.backup.expect("backup taken");
    assert!(backup.exists());
    let mut conn = SqliteConnection::connect_with(&connect_options(&backup))
        .await
        .unwrap();
    let v: i64 = sqlx::query_scalar("PRAGMA user_version")
        .fetch_one(&mut conn)
        .await
        .unwrap();
    assert_eq!(v, 1);
    let n: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM jobs")
        .fetch_one(&mut conn)
        .await
        .unwrap();
    assert_eq!(n, 1);
    assert!(
        sqlx::query("SELECT last_error_class FROM jobs")
            .fetch_all(&mut conn)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn failed_migration_keeps_backup_and_old_schema() {
    let dir = tempfile::tempdir().unwrap();
    Store::open_with(dir.path(), &MIGRATIONS[..1])
        .await
        .unwrap()
        .close()
        .await;
    let broken = [MIGRATIONS[0], "ALTER TABLE nope ADD COLUMN x TEXT;"];
    let err = Store::open_with(dir.path(), &broken).await.unwrap_err();
    assert!(matches!(err, StoreError::Database(_)));
    let backups = std::fs::read_dir(dir.path())
        .unwrap()
        .filter(|e| {
            e.as_ref()
                .unwrap()
                .file_name()
                .to_string_lossy()
                .contains(".bak-v1-to-v2")
        })
        .count();
    assert_eq!(backups, 1);
    let store = Store::open_with(dir.path(), &MIGRATIONS[..1])
        .await
        .unwrap();
    assert_eq!(store.schema_version().await.unwrap(), 1);
}

#[tokio::test]
async fn rejects_newer_schema() {
    let dir = tempfile::tempdir().unwrap();
    Store::open(dir.path()).await.unwrap().close().await;
    let err = Store::open_with(dir.path(), &MIGRATIONS[..1])
        .await
        .unwrap_err();
    assert!(matches!(
        err,
        StoreError::SchemaTooNew {
            found: 2,
            supported: 1
        }
    ));
}

#[tokio::test]
async fn second_open_is_locked_until_first_closes() {
    let dir = tempfile::tempdir().unwrap();
    let first = Store::open(dir.path()).await.unwrap();
    assert!(matches!(
        Store::open(dir.path()).await,
        Err(StoreError::Locked)
    ));
    first.close().await;
    Store::open(dir.path()).await.unwrap();
}

#[tokio::test]
async fn job_lifecycle_pause_resume_cancel_persists() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).await.unwrap();
    let p = project(&store).await;
    let job = store.create_job(new_job(&p)).await.unwrap();
    assert_eq!((job.state, job.version), (JobState::Queued, 1));

    let job = store.resume_job(job.id, 1).await.unwrap();
    let job = store.pause_job(job.id, job.version).await.unwrap();
    assert_eq!(job.state, JobState::Paused);
    store.close().await;

    // State survives a restart.
    let store = Store::open(dir.path()).await.unwrap();
    let job = store.get_job(job.id).await.unwrap();
    assert_eq!((job.state, job.version), (JobState::Paused, 3));
    let job = store.resume_job(job.id, job.version).await.unwrap();
    let job = store.request_cancel_job(job.id, job.version).await.unwrap();
    assert_eq!(job.state, JobState::Cancelling);
    let job = store
        .transition_job(job.id, job.version, JobState::Cancelled)
        .await
        .unwrap();
    assert!(job.state.is_terminal());
    assert!(job.updated_at_ms >= job.created_at_ms);
}

#[tokio::test]
async fn illegal_transition_and_version_conflict() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).await.unwrap();
    let job = store
        .create_job(new_job(&project(&store).await))
        .await
        .unwrap();
    assert!(matches!(
        store.transition_job(job.id, 1, JobState::Completed).await,
        Err(StoreError::Domain(_))
    ));
    store.resume_job(job.id, 1).await.unwrap();
    assert!(matches!(
        store.pause_job(job.id, 1).await,
        Err(StoreError::VersionConflict)
    ));
    assert!(matches!(
        store.get_job(JobId::new()).await,
        Err(StoreError::NotFound(_))
    ));
}

#[tokio::test]
async fn retry_counter_and_error_class() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).await.unwrap();
    let job = store
        .create_job(new_job(&project(&store).await))
        .await
        .unwrap();
    let job = store.resume_job(job.id, job.version).await.unwrap();
    let job = store
        .fail_job(job.id, job.version, ErrorClass::WorkerFailure)
        .await
        .unwrap();
    assert_eq!(job.state, JobState::Failed { retryable: true });
    assert_eq!(job.last_error_class, Some(ErrorClass::WorkerFailure));
    let job = store.resume_job(job.id, job.version).await.unwrap();
    assert_eq!((job.state, job.retry_count), (JobState::Running, 1));
    let job = store
        .fail_job(job.id, job.version, ErrorClass::InvalidInput)
        .await
        .unwrap();
    assert_eq!(job.state, JobState::Failed { retryable: false });
    assert!(store.resume_job(job.id, job.version).await.is_err());
}

#[tokio::test]
async fn crash_recovery_resets_running_and_keeps_assets() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).await.unwrap();
    let p = project(&store).await;
    let running = store.create_job(new_job(&p)).await.unwrap();
    let running = store.resume_job(running.id, 1).await.unwrap();
    let cancelling = store.create_job(new_job(&p)).await.unwrap();
    let cancelling = store.resume_job(cancelling.id, 1).await.unwrap();
    let cancelling = store
        .request_cancel_job(cancelling.id, cancelling.version)
        .await
        .unwrap();
    let queued = store.create_job(new_job(&p)).await.unwrap();
    let asset = store
        .register_asset(NewAsset {
            project_id: p.id,
            job_id: Some(running.id),
            rel_path: SafePath::new("audio/seg-1.wav").unwrap(),
            sha256: sha('a'),
            size_bytes: 4096,
        })
        .await
        .unwrap();
    store.close().await; // simulated crash: no clean job shutdown

    let store = Store::open(dir.path()).await.unwrap();
    let report = store
        .recover_after_crash(RecoveryPolicy::Pause)
        .await
        .unwrap();
    assert_eq!((report.reset_running, report.finalized_cancelling), (1, 1));
    assert_eq!(
        store.get_job(running.id).await.unwrap().state,
        JobState::Paused
    );
    assert_eq!(
        store.get_job(cancelling.id).await.unwrap().state,
        JobState::Cancelled
    );
    assert_eq!(
        store.get_job(queued.id).await.unwrap().state,
        JobState::Queued
    );
    assert_eq!(store.get_asset(asset.id).await.unwrap(), asset);
    assert_eq!(
        store.list_assets_for_job(running.id).await.unwrap(),
        vec![asset]
    );

    // Second run is a no-op; the FailRetryable policy yields a resumable failure.
    let r = store
        .recover_after_crash(RecoveryPolicy::Pause)
        .await
        .unwrap();
    assert_eq!(r.reset_running, 0);
    let again = store.get_job(running.id).await.unwrap();
    let again = store.resume_job(again.id, again.version).await.unwrap();
    store
        .recover_after_crash(RecoveryPolicy::FailRetryable)
        .await
        .unwrap();
    let again = store.get_job(again.id).await.unwrap();
    assert_eq!(again.state, JobState::Failed { retryable: true });
    assert_eq!(again.last_error_class, Some(ErrorClass::WorkerFailure));
}

#[tokio::test]
async fn assets_validate_and_enforce_unique_path() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).await.unwrap();
    let p = project(&store).await;
    assert!(Sha256Hex::new("XYZ").is_err());
    assert!(Sha256Hex::new("A".repeat(64)).is_err());
    let new = NewAsset {
        project_id: p.id,
        job_id: None,
        rel_path: SafePath::new("a.wav").unwrap(),
        sha256: sha('b'),
        size_bytes: 10,
    };
    let a = store.register_asset(new.clone()).await.unwrap();
    assert_eq!((a.size_bytes, a.sha256), (10, sha('b')));
    assert!(store.register_asset(new).await.is_err());
    assert_eq!(store.list_assets_for_project(p.id).await.unwrap().len(), 1);
}

#[tokio::test]
async fn project_index_roundtrip_and_removal() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).await.unwrap();
    let p = project(&store).await;
    assert_eq!(store.list_projects().await.unwrap(), vec![p.clone()]);
    store.set_project_json_version(p.id, 2).await.unwrap();
    assert_eq!(
        store.get_project(p.id).await.unwrap().project_json_version,
        2
    );
    assert!(
        store
            .register_project(NewProject {
                name: " ".into(),
                rel_path: SafePath::new("x").unwrap(),
                project_json_version: 1,
            })
            .await
            .is_err()
    );
    let job = store.create_job(new_job(&p)).await.unwrap();
    store.remove_project(p.id).await.unwrap();
    assert!(matches!(
        store.get_job(job.id).await,
        Err(StoreError::NotFound(_))
    ));
    assert!(store.list_projects().await.unwrap().is_empty());
}

#[tokio::test]
async fn rejects_bad_job_kind_and_error_text_is_static() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).await.unwrap();
    let err = store
        .create_job(NewJob {
            project_id: None,
            kind: "Secret text; DROP".into(),
            params: json!(null),
        })
        .await
        .unwrap_err();
    assert!(!err.to_string().contains("Secret"));
}
