use std::{path::PathBuf, sync::Arc, time::Duration};

use nifelheim_models::{LicenseMode, MemoryProbe, Registry, SysinfoMemoryProbe};

use crate::resources::WorkerPidFn;

/// Configuration of a [`Core`](crate::Core).
pub struct CoreConfig {
    /// Root of all application data: database, lock, model cache, projects.
    pub data_dir: PathBuf,
    /// Model catalog; defaults to the built-in manifests.
    pub registry: Registry,
    /// Strict (`Commercial`) is the default.
    pub license_mode: LicenseMode,
    /// Base URL for model downloads (`<base>/<repo>/resolve/<revision>/<file>`).
    pub model_base_url: String,
    /// Source of the currently available memory.
    pub memory_probe: Arc<dyn MemoryProbe + Send + Sync>,
    /// Retries per segment and resumes out of `Failed { retryable }` (JOB-05).
    pub max_retries: u32,
    /// Pause between in-run retries.
    pub retry_backoff: Duration,
    /// A job pauses at the next safe point when less memory (MiB) is available (JOB-04).
    pub pause_below_available_mb: u64,
    /// Interval of the resource event stream; `None` disables it.
    pub resource_interval: Option<Duration>,
    /// Resolves the worker process ID for the worker RAM reading.
    pub worker_pid: Option<WorkerPidFn>,
    /// Capacity of the event broadcast channel.
    pub event_capacity: usize,
}

impl CoreConfig {
    pub fn new(data_dir: impl Into<PathBuf>) -> Self {
        Self {
            data_dir: data_dir.into(),
            registry: Registry::builtin(),
            license_mode: LicenseMode::Commercial,
            model_base_url: "https://huggingface.co".to_owned(),
            memory_probe: Arc::new(SysinfoMemoryProbe),
            max_retries: 3,
            retry_backoff: Duration::from_millis(500),
            pause_below_available_mb: 256,
            resource_interval: Some(Duration::from_secs(2)),
            worker_pid: None,
            event_capacity: 1024,
        }
    }
}
