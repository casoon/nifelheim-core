//! Process-wide settings and how the core is opened.

use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use nifelheim_core::{Core, CoreConfig};
use nifelheim_engine::ProcessEngine;
use nifelheim_models::{Manifest, Registry};

use crate::{
    cli::{Cli, EngineKind},
    engine::{AnyEngine, WavMockEngine, spawn_worker},
    error::CliError,
};

/// Replaces the built-in catalog with all `*.json` manifests of a directory (tests, advanced).
const MANIFEST_DIR_ENV: &str = "NIFELHEIM_MANIFEST_DIR";

/// An open core plus a handle on its worker for health readings and a clean shutdown.
pub struct Session {
    pub core: Core<AnyEngine>,
    pub worker: Option<Arc<ProcessEngine>>,
}

impl Session {
    /// Stops the worker (closes its stdin, then kills it after a grace period).
    pub async fn shutdown(self) {
        if let Some(worker) = &self.worker {
            let _ = worker.shutdown().await;
        }
    }
}

pub struct Ctx {
    pub data_dir: PathBuf,
    pub json: bool,
    pub registry: Registry,
    pub model_base_url: Option<String>,
    pub mock_delay: Duration,
}

/// Rejects control characters and `..` components in a user-supplied path (SEC-03). The error
/// never echoes the path.
pub fn check_user_path(path: &Path, what: &str) -> Result<(), CliError> {
    let text = path.to_string_lossy();
    if text.is_empty() || text.chars().any(char::is_control) {
        return Err(CliError::invalid(format!("{what}: invalid path")));
    }
    if path
        .components()
        .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return Err(CliError::invalid(format!(
            "{what}: path traversal is not allowed"
        )));
    }
    Ok(())
}

fn default_data_dir() -> Result<PathBuf, CliError> {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|h| h.is_absolute())
        .ok_or_else(|| CliError::invalid("HOME is not set; pass --data-dir"))?;
    Ok(if cfg!(target_os = "macos") {
        home.join("Library/Application Support/nifelheim")
    } else {
        home.join(".local/share/nifelheim")
    })
}

fn load_registry() -> Result<Registry, CliError> {
    let Some(dir) = std::env::var_os(MANIFEST_DIR_ENV).map(PathBuf::from) else {
        return Ok(Registry::builtin());
    };
    check_user_path(&dir, "manifest directory")?;
    let io =
        |e: std::io::Error| CliError::failure("io_error", format!("i/o error: {:?}", e.kind()));
    let mut files: Vec<PathBuf> = std::fs::read_dir(&dir)
        .map_err(io)?
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "json"))
        .collect();
    files.sort();
    let manifests = files
        .iter()
        .map(|f| {
            Manifest::from_json(&std::fs::read_to_string(f).map_err(io)?).map_err(CliError::from)
        })
        .collect::<Result<Vec<_>, _>>()?;
    Ok(Registry::from_manifests(manifests)?)
}

impl Ctx {
    pub fn new(cli: &Cli) -> Result<Self, CliError> {
        let data_dir = match &cli.data_dir {
            Some(d) => {
                check_user_path(d, "data directory")?;
                d.clone()
            }
            None => default_data_dir()?,
        };
        let data_dir = std::path::absolute(data_dir)
            .map_err(|_| CliError::invalid("data directory: invalid path"))?;
        Ok(Self {
            data_dir,
            json: cli.json,
            registry: load_registry()?,
            model_base_url: cli.model_base_url.clone(),
            mock_delay: Duration::from_millis(cli.mock_delay_ms),
        })
    }

    pub fn mock_engine(&self) -> AnyEngine {
        AnyEngine::Mock(Box::new(WavMockEngine::new(
            &self.data_dir,
            &self.registry,
            self.mock_delay,
        )))
    }

    /// Opens the core without any job running: no worker is started.
    pub async fn open_idle(&self) -> Result<Session, CliError> {
        self.open(self.mock_engine(), None).await
    }

    /// Starts the chosen engine and opens the core on it. `sample` is the interval of the
    /// resource event stream (`--stats`).
    pub async fn open_with(
        &self,
        kind: EngineKind,
        sample: Option<Duration>,
    ) -> Result<Session, CliError> {
        let engine = match kind {
            EngineKind::Mock => self.mock_engine(),
            EngineKind::Worker => AnyEngine::with_worker(
                spawn_worker(&self.data_dir, &self.registry).await?,
                &self.data_dir,
                &self.registry,
            ),
        };
        self.open(engine, sample).await
    }

    async fn open(&self, engine: AnyEngine, sample: Option<Duration>) -> Result<Session, CliError> {
        let worker = engine.worker().cloned();
        let mut config = CoreConfig::new(&self.data_dir);
        config.registry = self.registry.clone();
        if let Some(url) = &self.model_base_url {
            config.model_base_url.clone_from(url);
        }
        config.resource_interval = sample;
        let pid = worker.as_ref().and_then(|w| w.pid());
        config.worker_pid = pid.map(|pid| Arc::new(move || Some(pid)) as _);
        let core = match Core::open(config, engine).await {
            Ok(core) => core,
            Err(e) => {
                if let Some(w) = &worker {
                    let _ = w.shutdown().await;
                }
                return Err(e.into());
            }
        };
        Ok(Session { core, worker })
    }
}
