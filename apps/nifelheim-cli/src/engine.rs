//! The engines the CLI can drive: the deterministic mock and the isolated MLX worker.

use std::{
    ffi::OsString,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use nifelheim_audio::{AudioBuffer, Samples, write_wav};
use nifelheim_core::MODELS_DIR;
use nifelheim_domain::{AssetId, ErrorClass, JobId, ModelRef, SafePath};
use nifelheim_engine::{
    CancellationToken, CapabilityMatrix, Engine, EngineError, GenerateOutput, GenerateRequest,
    HealthReport, MockConfig, MockEngine, ModelDirResolver, ProcessEngine, ProgressSender,
    WorkerConfig,
};
use nifelheim_models::{ModelCache, Registry};

use crate::gemini::GeminiEngine;

use crate::error::CliError;

/// Directory of the worker project; overrides every other location.
const WORKER_DIR_ENV: &str = "NIFELHEIM_WORKER_DIR";
/// Worker project of the checkout, for debug builds only: a release binary carries no build
/// path.
#[cfg(debug_assertions)]
const SOURCE_WORKER_DIR: Option<&str> = Some(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../workers/mlx-python"
));
#[cfg(not(debug_assertions))]
const SOURCE_WORKER_DIR: Option<&str> = None;

/// Variable that picks the audio of the mock engine (testing): `silence` or `clipped`;
/// anything else is the default, a gated 180 Hz tone that passes the signal checks.
const MOCK_AUDIO_ENV: &str = "NIFELHEIM_MOCK_AUDIO";

/// Mock engine that, like a real worker, writes a WAV (a gated tone) into the requested output
/// directory below the data directory.
pub struct WavMockEngine {
    inner: MockEngine,
    data_dir: PathBuf,
    audio: Option<String>,
}

fn mock_samples(frames: usize, rate: u32, kind: Option<&str>) -> Vec<i16> {
    match kind {
        Some("silence") => vec![0; frames],
        kind => {
            let (level, gate) = if kind == Some("clipped") {
                (1.0, 1.0)
            } else {
                (0.4, 0.85)
            };
            (0..frames)
                .map(|i| {
                    let t = i as f32 / rate as f32;
                    let on = if (t * 4.0).fract() < gate { 1.0 } else { 0.0 };
                    let wave = (2.0 * std::f32::consts::PI * 180.0 * t).sin();
                    // `clipped` drives the tone into full scale.
                    ((wave * on * level * if level >= 1.0 { 4.0 } else { 1.0 }).clamp(-1.0, 1.0)
                        * 32_767.0) as i16
                })
                .collect()
        }
    }
}

impl WavMockEngine {
    pub fn new(data_dir: &Path, registry: &Registry, delay: Duration) -> Self {
        let capabilities = registry
            .list()
            .iter()
            .fold(CapabilityMatrix::new(), |caps, m| {
                caps.with(&m.source_repo, m.variant, &m.capabilities)
            });
        Self {
            inner: MockEngine::new(MockConfig {
                capabilities,
                duration: delay,
                steps: 4,
                ..MockConfig::default()
            }),
            data_dir: data_dir.to_path_buf(),
            audio: std::env::var(MOCK_AUDIO_ENV).ok(),
        }
    }

    async fn generate(
        &self,
        request: GenerateRequest,
        cancel: CancellationToken,
        progress: ProgressSender,
    ) -> Result<GenerateOutput, EngineError> {
        let out = self.inner.generate(request, cancel, progress).await?;
        let frames = (u64::from(out.meta.sample_rate) * out.meta.duration_ms / 1000).max(1);
        let buffer = AudioBuffer {
            sample_rate: out.meta.sample_rate,
            channels: out.meta.channels,
            samples: Samples::Pcm16(mock_samples(
                usize::try_from(frames).unwrap_or(1),
                out.meta.sample_rate,
                self.audio.as_deref(),
            )),
        };
        write_wav(&self.data_dir, AssetId::new(), &out.audio_path, &buffer)
            .map_err(|_| EngineError::new(ErrorClass::WorkerFailure, "write_failed"))?;
        Ok(out)
    }
}

/// Either engine behind one type, so the core can be opened for both. Next to the worker
/// runs the engine for remote models (Gemini); requests for its models go there, everything
/// else to the worker.
pub enum AnyEngine {
    Mock(Box<WavMockEngine>),
    Worker(Arc<ProcessEngine>, Option<Arc<GeminiEngine>>),
}

impl AnyEngine {
    /// The worker engine with the remote engine of the catalogue next to it.
    pub fn with_worker(worker: Arc<ProcessEngine>, data_dir: &Path, registry: &Registry) -> Self {
        Self::Worker(worker, GeminiEngine::new(data_dir, registry).map(Arc::new))
    }

    pub fn worker(&self) -> Option<&Arc<ProcessEngine>> {
        match self {
            Self::Worker(w, _) => Some(w),
            Self::Mock(_) => None,
        }
    }

    fn remote_for(&self, model: &ModelRef) -> Option<&Arc<GeminiEngine>> {
        match self {
            Self::Worker(_, Some(g)) if g.serves(model) => Some(g),
            _ => None,
        }
    }
}

impl Engine for AnyEngine {
    fn capabilities(&self) -> CapabilityMatrix {
        match self {
            Self::Mock(e) => e.inner.capabilities(),
            Self::Worker(e, None) => e.capabilities(),
            Self::Worker(e, Some(g)) => g.extend(e.capabilities()),
        }
    }

    async fn load(&self, model: &ModelRef) -> Result<(), EngineError> {
        if let Some(g) = self.remote_for(model) {
            return g.load(model).await;
        }
        match self {
            Self::Mock(e) => e.inner.load(model).await,
            Self::Worker(e, _) => e.load(model).await,
        }
    }

    async fn unload(&self, model: &ModelRef) -> Result<(), EngineError> {
        if let Some(g) = self.remote_for(model) {
            return g.unload(model).await;
        }
        match self {
            Self::Mock(e) => e.inner.unload(model).await,
            Self::Worker(e, _) => e.unload(model).await,
        }
    }

    async fn generate(
        &self,
        request: GenerateRequest,
        cancel: CancellationToken,
        progress: ProgressSender,
    ) -> Result<GenerateOutput, EngineError> {
        if let Some(g) = self.remote_for(&request.model) {
            return g.generate(request, cancel, progress).await;
        }
        match self {
            Self::Mock(e) => e.generate(request, cancel, progress).await,
            Self::Worker(e, _) => e.generate(request, cancel, progress).await,
        }
    }

    async fn cancel(&self, job: JobId) -> Result<(), EngineError> {
        match self {
            Self::Mock(e) => e.inner.cancel(job).await,
            Self::Worker(e, _) => e.cancel(job).await,
        }
    }

    async fn health(&self) -> Result<HealthReport, EngineError> {
        match self {
            Self::Mock(e) => e.inner.health().await,
            Self::Worker(e, _) => e.health().await,
        }
    }
}

/// Where a worker project was found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkerSource {
    /// `NIFELHEIM_WORKER_DIR`.
    Env,
    /// `<exe dir>/../share/nifelheim/worker`: next to an installed binary.
    Install,
    /// `<data dir>/worker`.
    DataDir,
    /// The checkout a debug build was built from.
    Source,
}

impl WorkerSource {
    pub fn name(self) -> &'static str {
        match self {
            Self::Env => "environment",
            Self::Install => "install",
            Self::DataDir => "data_dir",
            Self::Source => "source",
        }
    }
}

/// First worker project of the search order: `NIFELHEIM_WORKER_DIR`, relative to the
/// executable, the data directory, the source checkout (debug builds). An explicitly set
/// variable is not skipped when wrong: its path is the only one reported. The error lists
/// every searched location.
fn resolve_worker_dir(
    env: Option<PathBuf>,
    exe: Option<&Path>,
    data_dir: &Path,
    source: Option<&Path>,
) -> Result<(PathBuf, WorkerSource), Vec<(WorkerSource, PathBuf)>> {
    let is_worker = |d: &Path| d.join("pyproject.toml").is_file();
    if let Some(dir) = env {
        return if is_worker(&dir) {
            Ok((dir, WorkerSource::Env))
        } else {
            Err(vec![(WorkerSource::Env, dir)])
        };
    }
    let mut candidates = Vec::new();
    if let Some(bin) = exe.and_then(Path::parent) {
        candidates.push((WorkerSource::Install, bin.join("../share/nifelheim/worker")));
    }
    candidates.push((WorkerSource::DataDir, data_dir.join("worker")));
    if let Some(dir) = source {
        candidates.push((WorkerSource::Source, dir.to_path_buf()));
    }
    match candidates.iter().find(|(_, d)| is_worker(d)) {
        Some((src, dir)) => Ok((dir.clone(), *src)),
        None => Err(candidates),
    }
}

/// The worker project for this process: see [`resolve_worker_dir`].
pub fn worker_dir(data_dir: &Path) -> Result<(PathBuf, WorkerSource), CliError> {
    let env = std::env::var_os(WORKER_DIR_ENV).map(PathBuf::from);
    let exe = std::env::current_exe()
        .ok()
        .map(|p| p.canonicalize().unwrap_or(p));
    let source = SOURCE_WORKER_DIR.map(Path::new);
    // A release binary without a worker next to it writes the embedded one to the data
    // directory. Debug builds use the checkout, so they never shadow it with a copy.
    let installed = exe.as_deref().and_then(Path::parent).is_some_and(|bin| {
        bin.join("../share/nifelheim/worker/pyproject.toml")
            .is_file()
    });
    if env.is_none() && source.is_none() && !installed {
        crate::embedded_worker::ensure(&data_dir.join("worker")).map_err(|e| {
            CliError::failure(
                "io_error",
                format!("writing the embedded worker failed: {:?}", e.kind()),
            )
        })?;
    }
    resolve_worker_dir(env, exe.as_deref(), data_dir, source)
        .map(|(dir, source)| (dir.canonicalize().unwrap_or(dir), source))
        .map_err(|searched| {
            let list = searched
                .iter()
                .map(|(s, d)| format!("{} ({})", d.display(), s.name()))
                .collect::<Vec<_>>()
                .join(", ");
            CliError::failure(
                "worker_not_found",
                format!(
                    "worker project (pyproject.toml) not found; searched: {list}; set \
                     {WORKER_DIR_ENV} to the worker directory (workers/mlx-python)"
                ),
            )
        })
}

/// `nifelheim worker path`: the resolved worker directory and how it was found.
pub fn print_worker_path(ctx: &crate::ctx::Ctx) -> Result<(), CliError> {
    let (dir, source) = worker_dir(&ctx.data_dir)?;
    if ctx.json {
        crate::fmt::print_json(
            &serde_json::json!({"ok": true, "path": dir, "source": source.name()}),
        );
    } else {
        println!("{}", dir.display());
        eprintln!("found via: {}", source.name());
    }
    Ok(())
}

/// Where the worker finds a model: `models/<repo>/<revision>` below its working directory,
/// which is the data directory.
fn model_dir_resolver(data_dir: &Path, registry: &Registry) -> ModelDirResolver {
    let cache = ModelCache::new(data_dir.join(MODELS_DIR));
    let registry = registry.clone();
    let data_dir = data_dir.to_path_buf();
    Arc::new(move |model: &ModelRef| {
        let manifest = registry.list().iter().find(|m| {
            m.source_repo == model.id()
                && m.variant == model.variant()
                && m.revision == model.revision()
        })?;
        let abs = cache.model_dir(manifest);
        let rel = abs.strip_prefix(&data_dir).ok()?;
        let parts: Vec<&str> = rel.iter().map(|c| c.to_str()).collect::<Option<_>>()?;
        SafePath::new(parts.join("/")).ok()
    })
}

/// Starts `uv run --project <worker dir> python -m nifelheim_worker` with the data directory as
/// working directory (staging output lands in `<data dir>/staging/<job>/`). Offline: uv never
/// resolves or downloads anything here.
pub async fn spawn_worker(
    data_dir: &Path,
    registry: &Registry,
) -> Result<Arc<ProcessEngine>, CliError> {
    let (dir, _) = worker_dir(data_dir)?;
    tokio::fs::create_dir_all(data_dir)
        .await
        .map_err(|e| CliError::failure("io_error", format!("i/o error: {:?}", e.kind())))?;
    let mut config = WorkerConfig::new("uv");
    config.args = ["run", "--offline", "--frozen", "--project"]
        .map(OsString::from)
        .into_iter()
        .chain([dir.into_os_string()])
        .chain(["python", "-m", "nifelheim_worker"].map(OsString::from))
        .collect();
    config.cwd = Some(data_dir.to_path_buf());
    config.handshake_timeout = Duration::from_secs(60);
    config.model_dir = Some(model_dir_resolver(data_dir, registry));
    let engine = ProcessEngine::spawn(config).await.map_err(|e| {
        CliError::failure(
            e.code().to_owned(),
            format!("worker start failed: {}", e.code()),
        )
    })?;
    Ok(Arc::new(engine))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn worker_at(dir: &Path) -> PathBuf {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(dir.join("pyproject.toml"), "").unwrap();
        dir.to_path_buf()
    }

    #[test]
    fn search_order_is_env_install_data_dir_source() {
        let root = tempfile::tempdir().unwrap();
        let r = root.path();
        std::fs::create_dir_all(r.join("prefix/bin")).unwrap();
        let exe = r.join("prefix/bin/nifelheim");
        let data = r.join("data");
        let source = r.join("src-worker");
        let resolve =
            |env: Option<PathBuf>| resolve_worker_dir(env, Some(&exe), &data, Some(&source));

        let env = worker_at(&r.join("env"));
        let install = worker_at(&r.join("prefix/share/nifelheim/worker"));
        let in_data = worker_at(&data.join("worker"));
        let in_source = worker_at(&source);

        assert_eq!(resolve(Some(env.clone())).unwrap().1, WorkerSource::Env);
        let (dir, src) = resolve(None).unwrap();
        assert_eq!(src, WorkerSource::Install);
        assert_eq!(dir.canonicalize().unwrap(), install.canonicalize().unwrap());

        std::fs::remove_file(install.join("pyproject.toml")).unwrap();
        assert_eq!(
            resolve(None).unwrap(),
            (in_data.clone(), WorkerSource::DataDir)
        );

        std::fs::remove_file(in_data.join("pyproject.toml")).unwrap();
        assert_eq!(resolve(None).unwrap(), (in_source, WorkerSource::Source));
    }

    #[test]
    fn a_wrong_env_is_not_skipped_and_the_error_lists_the_locations() {
        let root = tempfile::tempdir().unwrap();
        let r = root.path();
        let source = worker_at(&r.join("source"));
        let wrong = r.join("nothing");
        let err = resolve_worker_dir(Some(wrong.clone()), None, r, Some(&source)).unwrap_err();
        assert_eq!(err, vec![(WorkerSource::Env, wrong)]);

        let exe = r.join("bin/nifelheim");
        std::fs::remove_file(source.join("pyproject.toml")).unwrap();
        let err = resolve_worker_dir(None, Some(&exe), r, Some(&source)).unwrap_err();
        let sources: Vec<_> = err.iter().map(|(s, _)| *s).collect();
        assert_eq!(
            sources,
            [
                WorkerSource::Install,
                WorkerSource::DataDir,
                WorkerSource::Source
            ]
        );
    }
}
