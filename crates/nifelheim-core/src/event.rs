use nifelheim_domain::{JobId, JobState};
use serde::{Deserialize, Serialize};
use tokio::sync::broadcast;

use crate::resources::ResourceReport;

/// Event published on the core bus. Carries only IDs, states and technical figures (NFR-08).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Event {
    JobCreated {
        job_id: JobId,
    },
    /// `detail` is a short code such as `user`, `memory_pressure` or an error code.
    JobStateChanged {
        job_id: JobId,
        state: JobState,
        detail: Option<String>,
    },
    JobRetry {
        job_id: JobId,
        attempt: u32,
        max_retries: u32,
    },
    /// `step_*` is the engine-reported progress inside the current segment (0/0 at boundaries).
    JobProgress {
        job_id: JobId,
        segments_done: u32,
        segments_total: u32,
        step_completed: u32,
        step_total: u32,
        /// Estimated remaining time; `None` until the first segment of this run finished (JOB-05).
        eta_ms: Option<u64>,
    },
    ModelInstallStarted {
        model_id: String,
    },
    ModelInstallProgress {
        model_id: String,
        file: String,
        downloaded_bytes: u64,
        total_bytes: Option<u64>,
    },
    ModelInstallFinished {
        model_id: String,
    },
    ModelInstallFailed {
        model_id: String,
        code: String,
    },
    ModelVerified {
        model_id: String,
        ok: bool,
    },
    ModelRemoved {
        model_id: String,
    },
    /// Progress of a production run: speech parts finished of those planned.
    ProductionProgress {
        project_id: nifelheim_domain::ProjectId,
        pass: Option<String>,
        segments_done: u32,
        segments_total: u32,
    },
    /// A model the production needs is not installed and no download was permitted.
    ProductionAwaitingModel {
        project_id: nifelheim_domain::ProjectId,
        model: String,
    },
    /// The lock of approved parts was lifted or set again (ADR 0021). `scope` is
    /// `segment:<id>`, `chapter:<id>`, `pass:<id>`, `all` or `segments:<n>`; `by` is
    /// `human:<name>` or `agent:<client>`.
    ApprovalLockChanged {
        project_id: nifelheim_domain::ProjectId,
        scope: String,
        state: crate::locks::LockChange,
        by: String,
        count: usize,
    },
    /// An agent tried to change locked parts and was refused (or the parts were left out of a
    /// run).
    ApprovedChangeBlocked {
        project_id: nifelheim_domain::ProjectId,
        count: usize,
        by: String,
    },
    Resources(ResourceReport),
}

/// Cloneable publisher; events without subscribers are dropped.
#[derive(Debug, Clone)]
pub(crate) struct EventBus {
    tx: broadcast::Sender<Event>,
}

impl EventBus {
    pub(crate) fn new(capacity: usize) -> Self {
        Self {
            tx: broadcast::channel(capacity.max(1)).0,
        }
    }

    pub(crate) fn emit(&self, event: Event) {
        let _ = self.tx.send(event);
    }

    pub(crate) fn subscribe(&self) -> broadcast::Receiver<Event> {
        self.tx.subscribe()
    }
}
