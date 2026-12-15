//! Application services of nifelheim: projects, models, jobs, events and resources.
//!
//! UI-free: GUI, CLI, REST and MCP are thin adapters over [`Core`]. All services share one
//! store (exclusive write lock, S. 34), one model cache, one engine and one event bus.
//! Logging carries only IDs, states and technical figures, never text or audio (NFR-08).

pub mod audiobook;
pub mod casting;
mod config;
pub mod convert;
pub mod dialog;
mod error;
mod event;
mod fsutil;
mod jobs;
pub mod locks;
pub mod manuscript;
pub mod manuscript_update;
mod models;
pub mod production;
mod project;
pub mod pronunciation;
mod resources;
pub mod settings;
pub mod terms;
pub mod typst_eval;
pub mod voices;

use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{Arc, Mutex},
};

use nifelheim_domain::JobId;
use nifelheim_engine::Engine;
use nifelheim_models::{ModelCache, Registry};
use nifelheim_store::{RecoveryPolicy, RecoveryReport, Store};
use tokio::{sync::broadcast, task::JoinHandle};

pub use config::CoreConfig;
pub use error::{CoreError, FixedVoiceError};
pub use event::Event;
pub use jobs::{NewTtsJob, TtsParams};
pub use locks::Actor;
pub use models::{ImportMode, ImportReport, ModelEntry};
pub use project::{PROJECT_FILE, PROJECT_SCHEMA_VERSION, Project, ProjectFile, ProjectMigration};
pub use resources::{ResourceReport, WorkerPidFn};

use event::EventBus;
use jobs::ActiveJob;

/// Directory of the model cache below the data directory.
pub const MODELS_DIR: &str = "models";
/// Directory projects live in below the data directory.
const PROJECTS_DIR: &str = "projects";
/// Directory engines write unconfirmed output to (relative to the data directory).
pub(crate) const STAGING_DIR: &str = "staging";

pub(crate) struct Inner<E: Engine + 'static> {
    pub(crate) config: CoreConfig,
    pub(crate) store: Store,
    pub(crate) cache: ModelCache,
    pub(crate) registry: Registry,
    pub(crate) engine: E,
    pub(crate) bus: EventBus,
    pub(crate) active: Mutex<HashMap<JobId, ActiveJob>>,
    /// Serializes read-modify-write of voice profiles.
    pub(crate) voices_lock: tokio::sync::Mutex<()>,
    /// Serializes read-modify-write of `casting.json` files.
    pub(crate) casting_lock: tokio::sync::Mutex<()>,
    /// Serializes read-modify-write of `dialog.json` files.
    pub(crate) dialog_lock: tokio::sync::Mutex<()>,
    /// Serializes read-modify-write of dictionary files.
    pub(crate) pronunciation_lock: tokio::sync::Mutex<()>,
    /// Serializes read-modify-write of `settings.json`.
    pub(crate) settings_lock: tokio::sync::Mutex<()>,
    resources: Mutex<Option<JoinHandle<()>>>,
    recovery: RecoveryReport,
}

impl<E: Engine + 'static> Inner<E> {
    pub(crate) fn data_dir(&self) -> &std::path::Path {
        &self.config.data_dir
    }

    pub(crate) fn projects_root(&self) -> PathBuf {
        self.config.data_dir.join(PROJECTS_DIR)
    }

    pub(crate) fn has_active_job(&self) -> bool {
        !self.active.lock().expect("lock").is_empty()
    }

    /// All files present with the expected size (cheap; hashes are checked on start).
    pub(crate) async fn is_installed(&self, m: &nifelheim_models::Manifest) -> bool {
        for f in &m.files {
            match tokio::fs::metadata(self.cache.file_path(m, f)).await {
                Ok(meta) if f.size_bytes.is_none_or(|s| s == meta.len()) => {}
                _ => return false,
            }
        }
        true
    }
}

impl<E: Engine + 'static> Drop for Inner<E> {
    fn drop(&mut self) {
        if let Some(h) = self.resources.lock().expect("lock").take() {
            h.abort();
        }
    }
}

/// Cloneable handle to the application services. All clones share the same state.
pub struct Core<E: Engine + 'static> {
    pub(crate) inner: Arc<Inner<E>>,
}

/// Alias for adapters that hold the core as a handle.
pub type CoreHandle<E> = Core<E>;

impl<E: Engine + 'static> Clone for Core<E> {
    fn clone(&self) -> Self {
        Self {
            inner: Arc::clone(&self.inner),
        }
    }
}

impl<E: Engine + 'static> Core<E> {
    /// Opens the core on `config.data_dir`.
    ///
    /// Takes the exclusive store lock (a second process gets [`CoreError::Locked`]), migrates
    /// the database with backup, recovers from a crash (`Running` jobs become `Paused`,
    /// `Cancelling` jobs `Cancelled`), removes unconfirmed staging output and orphaned
    /// temp files, and starts the resource stream if configured.
    pub async fn open(config: CoreConfig, engine: E) -> Result<Self, CoreError> {
        let data_dir = config.data_dir.clone();
        tokio::fs::create_dir_all(&data_dir).await?;
        let store = Store::open(&data_dir).await?;
        let recovery = store.recover_after_crash(RecoveryPolicy::Pause).await?;

        match tokio::fs::remove_dir_all(data_dir.join(STAGING_DIR)).await {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
        let projects = data_dir.join(PROJECTS_DIR);
        tokio::fs::create_dir_all(&projects).await?;
        tokio::task::spawn_blocking(move || fsutil::cleanup_temp_tree(&projects, 5))
            .await
            .map_err(|_| CoreError::InvalidInput("task"))?;

        let voices = data_dir.join(voices::VOICES_DIR);
        tokio::task::spawn_blocking(move || fsutil::cleanup_temp_tree(&voices, 4))
            .await
            .map_err(|_| CoreError::InvalidInput("task"))?;

        let interval = config.resource_interval;
        let inner = Arc::new(Inner {
            cache: ModelCache::new(data_dir.join(MODELS_DIR)),
            registry: config.registry.clone(),
            bus: EventBus::new(config.event_capacity),
            config,
            store,
            engine,
            active: Mutex::default(),
            voices_lock: tokio::sync::Mutex::new(()),
            casting_lock: tokio::sync::Mutex::new(()),
            dialog_lock: tokio::sync::Mutex::new(()),
            pronunciation_lock: tokio::sync::Mutex::new(()),
            settings_lock: tokio::sync::Mutex::new(()),
            resources: Mutex::default(),
            recovery,
        });
        let core = Self { inner };
        core.set_resource_interval(interval)?;
        tracing::info!(
            reset_running = recovery.reset_running,
            finalized_cancelling = recovery.finalized_cancelling,
            "core opened"
        );
        Ok(core)
    }

    /// The data directory this core owns (database, model cache, projects).
    pub fn data_dir(&self) -> &std::path::Path {
        self.inner.data_dir()
    }

    /// The engine the jobs run on. Adapters that run work outside a job (video dubbing,
    /// benchmarks) use it directly; the model must be checked first (`list_models`).
    pub fn engine(&self) -> &E {
        &self.inner.engine
    }

    /// Subscribes to the event bus. Slow subscribers may miss events (`RecvError::Lagged`).
    pub fn subscribe(&self) -> broadcast::Receiver<Event> {
        self.inner.bus.subscribe()
    }

    /// What crash recovery did when the core was opened.
    pub fn recovery_report(&self) -> RecoveryReport {
        self.inner.recovery
    }

    /// Starts, changes or (with `None`) stops the periodic [`Event::Resources`] stream.
    pub fn set_resource_interval(
        &self,
        interval: Option<std::time::Duration>,
    ) -> Result<(), CoreError> {
        if interval.is_some_and(|i| i.is_zero()) {
            return Err(CoreError::InvalidInput("resource interval"));
        }
        let mut slot = self.inner.resources.lock().expect("lock");
        if let Some(old) = slot.take() {
            old.abort();
        }
        *slot = interval.map(|i| {
            resources::spawn_sampler(
                self.inner.bus.clone(),
                i,
                self.inner.config.worker_pid.clone(),
            )
        });
        Ok(())
    }
}
