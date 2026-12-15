use nifelheim_domain::{ErrorClass, JobId, JobState, ProjectId};
use sqlx::{Row, Sqlite, Transaction, sqlite::SqliteRow};

use crate::{Store, StoreError, now_ms, projects::parse_id};

const MAX_KIND_LEN: usize = 64;

/// Persistent job record. `version` increases with every change (optimistic locking).
#[derive(Debug, Clone, PartialEq)]
pub struct Job {
    pub id: JobId,
    pub project_id: Option<ProjectId>,
    /// Technical job kind such as `tts`; never user text.
    pub kind: String,
    pub state: JobState,
    pub version: u64,
    /// Number of resumes out of `Failed { retryable: true }`.
    pub retry_count: u32,
    /// Technical parameters. May reference user content; callers must not log it.
    pub params: serde_json::Value,
    /// Class of the last failure, if any.
    pub last_error_class: Option<ErrorClass>,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

/// Input for [`Store::create_job`].
#[derive(Debug, Clone)]
pub struct NewJob {
    pub project_id: Option<ProjectId>,
    pub kind: String,
    pub params: serde_json::Value,
}

/// What recovery does with jobs that were `Running` when the process died.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecoveryPolicy {
    /// Set to `Paused` so they can be resumed.
    Pause,
    /// Set to `Failed { retryable: true }` with class `WorkerFailure`.
    FailRetryable,
}

/// Result of [`Store::recover_after_crash`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct RecoveryReport {
    /// `Running` jobs that were reset according to the policy.
    pub reset_running: u32,
    /// `Cancelling` jobs that were finalized as `Cancelled`.
    pub finalized_cancelling: u32,
}

fn state_to_db(s: JobState) -> &'static str {
    match s {
        JobState::Queued => "queued",
        JobState::Running => "running",
        JobState::Paused => "paused",
        JobState::Cancelling => "cancelling",
        JobState::Cancelled => "cancelled",
        JobState::Failed { retryable: true } => "failed_retryable",
        JobState::Failed { retryable: false } => "failed_final",
        JobState::Completed => "completed",
    }
}

fn state_from_db(s: &str) -> Result<JobState, StoreError> {
    Ok(match s {
        "queued" => JobState::Queued,
        "running" => JobState::Running,
        "paused" => JobState::Paused,
        "cancelling" => JobState::Cancelling,
        "cancelled" => JobState::Cancelled,
        "failed_retryable" => JobState::Failed { retryable: true },
        "failed_final" => JobState::Failed { retryable: false },
        "completed" => JobState::Completed,
        _ => return Err(StoreError::Corrupt("job state")),
    })
}

fn class_to_db(c: ErrorClass) -> Result<String, StoreError> {
    match serde_json::to_value(c) {
        Ok(serde_json::Value::String(s)) => Ok(s),
        _ => Err(StoreError::Corrupt("error class")),
    }
}

fn class_from_db(s: &str) -> Result<ErrorClass, StoreError> {
    serde_json::from_value(serde_json::Value::String(s.to_owned()))
        .map_err(|_| StoreError::Corrupt("error class"))
}

fn from_row(r: &SqliteRow) -> Result<Job, StoreError> {
    Ok(Job {
        id: parse_id(r.get::<&str, _>("id"))?,
        project_id: r
            .get::<Option<&str>, _>("project_id")
            .map(parse_id)
            .transpose()?,
        kind: r.get("kind"),
        state: state_from_db(r.get("state"))?,
        version: u64::try_from(r.get::<i64, _>("version"))
            .map_err(|_| StoreError::Corrupt("version"))?,
        retry_count: u32::try_from(r.get::<i64, _>("retry_count"))
            .map_err(|_| StoreError::Corrupt("retry count"))?,
        params: serde_json::from_str(r.get("params"))
            .map_err(|_| StoreError::Corrupt("job params"))?,
        last_error_class: r
            .get::<Option<&str>, _>("last_error_class")
            .map(class_from_db)
            .transpose()?,
        created_at_ms: r.get("created_at"),
        updated_at_ms: r.get("updated_at"),
    })
}

async fn load(tx: &mut Transaction<'_, Sqlite>, id: JobId) -> Result<Job, StoreError> {
    let row = sqlx::query("SELECT * FROM jobs WHERE id = ?1")
        .bind(id.to_string())
        .fetch_optional(&mut **tx)
        .await?
        .ok_or(StoreError::NotFound("job"))?;
    from_row(&row)
}

impl Store {
    /// Creates a job in state `Queued`.
    pub async fn create_job(&self, new: NewJob) -> Result<Job, StoreError> {
        if new.kind.is_empty()
            || new.kind.len() > MAX_KIND_LEN
            || !new
                .kind
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
        {
            return Err(StoreError::InvalidValue("job kind"));
        }
        let params = serde_json::to_string(&new.params)
            .map_err(|_| StoreError::InvalidValue("job params"))?;
        let id = JobId::new();
        let now = now_ms();
        sqlx::query(
            "INSERT INTO jobs (id, project_id, kind, state, version, retry_count, params, created_at, updated_at) \
             VALUES (?1, ?2, ?3, 'queued', 1, 0, ?4, ?5, ?5)",
        )
        .bind(id.to_string())
        .bind(new.project_id.map(|p| p.to_string()))
        .bind(&new.kind)
        .bind(params)
        .bind(now)
        .execute(&self.pool)
        .await?;
        self.get_job(id).await
    }

    pub async fn get_job(&self, id: JobId) -> Result<Job, StoreError> {
        let mut tx = self.pool.begin().await?;
        load(&mut tx, id).await
    }

    /// Jobs in creation order, optionally restricted to one project.
    pub async fn list_jobs(&self, project: Option<ProjectId>) -> Result<Vec<Job>, StoreError> {
        sqlx::query(
            "SELECT * FROM jobs WHERE (?1 IS NULL OR project_id = ?1) ORDER BY created_at, id",
        )
        .bind(project.map(|p| p.to_string()))
        .fetch_all(&self.pool)
        .await?
        .iter()
        .map(from_row)
        .collect()
    }

    /// Moves a job to `to` if the domain allows it and `expected_version` is current.
    /// Resuming from `Failed { retryable: true }` increments the retry counter.
    pub async fn transition_job(
        &self,
        id: JobId,
        expected_version: u64,
        to: JobState,
    ) -> Result<Job, StoreError> {
        self.apply_transition(id, expected_version, to, None).await
    }

    /// Marks a job failed; retryability follows the error class.
    pub async fn fail_job(
        &self,
        id: JobId,
        expected_version: u64,
        class: ErrorClass,
    ) -> Result<Job, StoreError> {
        let to = JobState::Failed {
            retryable: class.retryable(),
        };
        self.apply_transition(id, expected_version, to, Some(class))
            .await
    }

    /// `Running -> Paused`, persisted.
    pub async fn pause_job(&self, id: JobId, expected_version: u64) -> Result<Job, StoreError> {
        self.transition_job(id, expected_version, JobState::Paused)
            .await
    }

    /// `Paused | Queued | Failed{retryable} -> Running`, persisted.
    pub async fn resume_job(&self, id: JobId, expected_version: u64) -> Result<Job, StoreError> {
        self.transition_job(id, expected_version, JobState::Running)
            .await
    }

    /// Requests cancellation: `Running -> Cancelling` (cooperative, finished by the
    /// worker at a safe point), `Queued | Paused -> Cancelled` immediately.
    pub async fn request_cancel_job(
        &self,
        id: JobId,
        expected_version: u64,
    ) -> Result<Job, StoreError> {
        let current = self.get_job(id).await?;
        let to = match current.state {
            JobState::Running => JobState::Cancelling,
            _ => JobState::Cancelled,
        };
        self.transition_job(id, expected_version, to).await
    }

    async fn apply_transition(
        &self,
        id: JobId,
        expected_version: u64,
        to: JobState,
        error_class: Option<ErrorClass>,
    ) -> Result<Job, StoreError> {
        let mut tx = self.pool.begin().await?;
        let job = load(&mut tx, id).await?;
        if job.version != expected_version {
            return Err(StoreError::VersionConflict);
        }
        job.state.transition(to)?;
        let retry_inc = i64::from(matches!(job.state, JobState::Failed { retryable: true }));
        let class = error_class.map(class_to_db).transpose()?;
        let n = sqlx::query(
            "UPDATE jobs SET state = ?3, version = version + 1, retry_count = retry_count + ?4, \
             last_error_class = COALESCE(?5, last_error_class), updated_at = ?6 \
             WHERE id = ?1 AND version = ?2",
        )
        .bind(id.to_string())
        .bind(i64::try_from(expected_version).map_err(|_| StoreError::VersionConflict)?)
        .bind(state_to_db(to))
        .bind(retry_inc)
        .bind(class)
        .bind(now_ms())
        .execute(&mut *tx)
        .await?
        .rows_affected();
        if n != 1 {
            return Err(StoreError::VersionConflict);
        }
        let updated = load(&mut tx, id).await?;
        tx.commit().await?;
        Ok(updated)
    }

    /// Startup recovery after a crash or kill: `Running` jobs are reset per `policy`,
    /// `Cancelling` jobs are finalized as `Cancelled`. Registered assets are confirmed
    /// files and are never touched. Runs in one transaction.
    pub async fn recover_after_crash(
        &self,
        policy: RecoveryPolicy,
    ) -> Result<RecoveryReport, StoreError> {
        let (target, class) = match policy {
            RecoveryPolicy::Pause => (JobState::Paused, None),
            RecoveryPolicy::FailRetryable => (
                JobState::Failed { retryable: true },
                Some(class_to_db(ErrorClass::WorkerFailure)?),
            ),
        };
        JobState::Running.transition(target)?;
        JobState::Cancelling.transition(JobState::Cancelled)?;
        let mut tx = self.pool.begin().await?;
        let now = now_ms();
        let reset = sqlx::query(
            "UPDATE jobs SET state = ?1, version = version + 1, \
             last_error_class = COALESCE(?2, last_error_class), updated_at = ?3 \
             WHERE state = 'running'",
        )
        .bind(state_to_db(target))
        .bind(class)
        .bind(now)
        .execute(&mut *tx)
        .await?
        .rows_affected();
        let finalized = sqlx::query(
            "UPDATE jobs SET state = 'cancelled', version = version + 1, updated_at = ?1 \
             WHERE state = 'cancelling'",
        )
        .bind(now)
        .execute(&mut *tx)
        .await?
        .rows_affected();
        tx.commit().await?;
        Ok(RecoveryReport {
            reset_running: u32::try_from(reset).unwrap_or(u32::MAX),
            finalized_cancelling: u32::try_from(finalized).unwrap_or(u32::MAX),
        })
    }
}
