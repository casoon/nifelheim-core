//! Runs a suite through the core and builds the report.

use std::{
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use nifelheim_audio::read_wav;
use nifelheim_core::{Core, CoreError, Event, NewTtsJob};
use nifelheim_domain::{Capability, ErrorClass, JobState, ModelRef, ProjectId, VoiceId};
use nifelheim_engine::Engine;
use nifelheim_models::Compatibility;
use nifelheim_quality::{Severity, SignalLimits, check_signal};
use serde::{Deserialize, Serialize};
use sysinfo::System;

use crate::{BenchError, Stats, Suite};

pub const REPORT_SCHEMA_VERSION: u32 = 1;
const PROJECT_NAME: &str = "nifelheim-bench";
const SAMPLE_INTERVAL: Duration = Duration::from_millis(100);

/// What the caller knows about the engine behind the core.
#[derive(Debug, Clone)]
pub struct RunInfo {
    /// `mock` or `worker`.
    pub engine: String,
    /// True for a fake engine: every time in the report is test data.
    pub synthetic: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Environment {
    pub os: String,
    pub arch: String,
    pub cpus: usize,
    pub ram_total_mb: u64,
    pub nifelheim_version: String,
}

impl Environment {
    pub fn detect() -> Self {
        let mut sys = System::new();
        sys.refresh_memory();
        sys.refresh_cpu_list(sysinfo::CpuRefreshKind::nothing());
        Self {
            os: std::env::consts::OS.into(),
            arch: std::env::consts::ARCH.into(),
            cpus: std::thread::available_parallelism().map_or(0, usize::from),
            ram_total_mb: sys.total_memory() / (1 << 20),
            nifelheim_version: env!("CARGO_PKG_VERSION").into(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ErrorInfo {
    pub class: ErrorClass,
    pub code: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RunReport {
    pub job_id: String,
    /// Model check, load and generation, as in `nifelheim speak`.
    pub wall_ms: u64,
    pub audio_ms: u64,
    /// `wall_ms / audio_ms`; `null` without audio.
    pub rtf: Option<f64>,
}

/// Peaks over all runs of the model. Every value the engine or the system did not report is
/// `null`, never zero.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Memory {
    pub samples: u64,
    pub ram_total_bytes: Option<u64>,
    pub ram_available_min_bytes: Option<u64>,
    pub swap_used_max_bytes: Option<u64>,
    /// Highest sampled resident memory of the worker process.
    pub worker_ram_peak_sampled_bytes: Option<u64>,
    pub worker_rss_peak_mb: Option<u64>,
    pub worker_phys_footprint_bytes: Option<u64>,
    pub worker_mlx_peak_bytes: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QualityFinding {
    pub code: String,
    pub severity: String,
    pub segments: usize,
}

/// Signal checks on the generated audio. A listening judgment replaces none of it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Quality {
    pub segments: usize,
    pub passed: bool,
    pub duration_ms: u64,
    pub peak_dbfs_max: Option<f64>,
    pub rms_dbfs_min: Option<f64>,
    pub clipped_runs: u32,
    pub findings: Vec<QualityFinding>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ModelReport {
    pub model_id: String,
    /// `measured` or `failed`.
    pub status: String,
    pub error: Option<ErrorInfo>,
    /// Cold `Engine::load` before the first run (the file cache of the OS is not flushed).
    pub load_ms: Option<u64>,
    pub audio_ms: Option<u64>,
    pub runs: Vec<RunReport>,
    pub rtf: Option<Stats>,
    pub wall_ms: Option<Stats>,
    pub memory: Option<Memory>,
    pub quality: Option<Quality>,
}

impl ModelReport {
    fn failed(model_id: &str, class: ErrorClass, code: impl Into<String>) -> Self {
        Self {
            model_id: model_id.to_owned(),
            status: "failed".into(),
            error: Some(ErrorInfo {
                class,
                code: code.into(),
            }),
            load_ms: None,
            audio_ms: None,
            runs: Vec::new(),
            rtf: None,
            wall_ms: None,
            memory: None,
            quality: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Report {
    pub schema_version: u32,
    pub suite_name: String,
    pub suite_sha256: String,
    pub engine: String,
    /// True for a fake engine: the figures are test data, not measurements of a model.
    pub synthetic: bool,
    pub environment: Environment,
    pub text_chars: usize,
    pub segments: usize,
    pub voice: Option<String>,
    pub runs: u32,
    pub warmup: u32,
    pub models: Vec<ModelReport>,
}

impl Report {
    /// True if every model was measured.
    pub fn complete(&self) -> bool {
        self.models.iter().all(|m| m.status == "measured")
    }

    pub fn to_json(&self) -> serde_json::Value {
        serde_json::to_value(self).unwrap_or_default()
    }
}

#[derive(Default)]
struct Peaks {
    samples: u64,
    ram_total: Option<u64>,
    ram_available_min: Option<u64>,
    swap_used_max: Option<u64>,
    worker_ram_max: Option<u64>,
}

fn merge_max(slot: &mut Option<u64>, value: Option<u64>) {
    if let Some(v) = value {
        *slot = Some(slot.map_or(v, |s| s.max(v)));
    }
}

/// Runs `suite` against the models of `core`. Models that cannot run are reported as `failed`
/// with class and code and do not stop the others; an unusable suite or voice stops the run.
pub async fn run<E: Engine + 'static>(
    core: &Core<E>,
    suite: &Suite,
    info: &RunInfo,
) -> Result<Report, BenchError> {
    suite.validate()?;
    let voice: Option<VoiceId> = suite
        .voice
        .as_deref()
        .map(|v| v.parse().map_err(|_| BenchError::InvalidSuite("voice id")))
        .transpose()?;
    if let Some(id) = voice {
        // The same rights check as production: a locked profile is never benchmarked.
        core.voice_for_production(id).await?;
    }
    let project = project(core).await?;
    let segments = suite.segments();
    let catalog = core.list_models().await;

    let peaks = Arc::new(Mutex::new(Peaks::default()));
    let mut events = core.subscribe();
    let sink = Arc::clone(&peaks);
    let collector = tokio::spawn(async move {
        while let Ok(event) = events.recv().await {
            if let Event::Resources(r) = event {
                let mut p = sink.lock().expect("lock");
                p.samples += 1;
                p.ram_total = Some(r.snapshot.ram_total_bytes);
                let avail = r.snapshot.ram_available_bytes;
                p.ram_available_min = Some(p.ram_available_min.map_or(avail, |m| m.min(avail)));
                merge_max(&mut p.swap_used_max, Some(r.snapshot.swap_used_bytes));
                merge_max(&mut p.worker_ram_max, r.worker_ram_bytes);
            }
        }
    });
    core.set_resource_interval(Some(SAMPLE_INTERVAL))?;

    let mut models = Vec::new();
    for id in &suite.models {
        *peaks.lock().expect("lock") = Peaks::default();
        let report = match catalog.iter().find(|m| m.manifest.id == *id) {
            None => ModelReport::failed(id, ErrorClass::InvalidInput, "not_found"),
            Some(entry) => {
                if !entry.manifest.capabilities.contains(&Capability::Tts) {
                    ModelReport::failed(
                        id,
                        ErrorClass::UnsupportedCapability,
                        "unsupported_capability",
                    )
                } else if let Compatibility::Blocked(_) = entry.compatibility {
                    ModelReport::failed(id, ErrorClass::InvalidInput, "model_blocked")
                } else if !entry.installed {
                    ModelReport::failed(id, ErrorClass::InvalidInput, "not_installed")
                } else {
                    match entry.manifest.model_ref() {
                        Ok(model) => {
                            measure(core, suite, &segments, project, voice, id, &model, &peaks)
                                .await
                        }
                        Err(_) => ModelReport::failed(id, ErrorClass::InvalidInput, "model_ref"),
                    }
                }
            }
        };
        models.push(report);
    }

    let _ = core.set_resource_interval(None);
    collector.abort();
    Ok(Report {
        schema_version: REPORT_SCHEMA_VERSION,
        suite_name: suite.name.clone(),
        suite_sha256: suite.sha256(),
        engine: info.engine.clone(),
        synthetic: info.synthetic,
        environment: Environment::detect(),
        text_chars: suite.text.chars().count(),
        segments: segments.len(),
        voice: suite.voice.clone(),
        runs: suite.runs,
        warmup: suite.warmup,
        models,
    })
}

async fn project<E: Engine + 'static>(core: &Core<E>) -> Result<ProjectId, CoreError> {
    if let Some(p) = core
        .list_projects()
        .await?
        .into_iter()
        .find(|p| p.name == PROJECT_NAME)
    {
        return Ok(p.id);
    }
    Ok(core.create_project(PROJECT_NAME).await?.id)
}

fn ms(d: Duration) -> u64 {
    u64::try_from(d.as_millis()).unwrap_or(u64::MAX)
}

fn from_core(id: &str, e: &CoreError) -> ModelReport {
    ModelReport::failed(id, e.class(), e.code())
}

struct Once {
    report: RunReport,
    job: nifelheim_domain::JobId,
}

#[allow(clippy::too_many_arguments)]
async fn measure<E: Engine + 'static>(
    core: &Core<E>,
    suite: &Suite,
    segments: &[String],
    project: ProjectId,
    voice: Option<VoiceId>,
    id: &str,
    model: &ModelRef,
    peaks: &Arc<Mutex<Peaks>>,
) -> ModelReport {
    // Cold load, measured on its own and released again.
    let started = Instant::now();
    let loaded = core.engine().load(model).await;
    let load_ms = ms(started.elapsed());
    if let Err(e) = loaded {
        return ModelReport::failed(id, e.class(), e.code());
    }
    let _ = core.engine().unload(model).await;

    for _ in 0..suite.warmup {
        if let Err(failed) = once(core, project, id, segments, voice).await {
            return *failed;
        }
    }
    let mut runs = Vec::new();
    let mut last = None;
    for _ in 0..suite.runs {
        match once(core, project, id, segments, voice).await {
            Ok(done) => {
                runs.push(done.report.clone());
                last = Some(done);
            }
            Err(failed) => return *failed,
        }
    }
    let health = core.engine().health().await.ok();
    let memory = {
        let p = peaks.lock().expect("lock");
        Memory {
            samples: p.samples,
            ram_total_bytes: p.ram_total,
            ram_available_min_bytes: p.ram_available_min,
            swap_used_max_bytes: p.swap_used_max,
            worker_ram_peak_sampled_bytes: p.worker_ram_max,
            worker_rss_peak_mb: health.as_ref().and_then(|h| h.rss_mb),
            worker_phys_footprint_bytes: health.as_ref().and_then(|h| h.phys_footprint_bytes),
            worker_mlx_peak_bytes: health.as_ref().and_then(|h| h.mlx_peak_bytes),
        }
    };
    let quality = match &last {
        Some(done) => quality(core, done.job, project).await.ok(),
        None => None,
    };
    let rtfs: Vec<f64> = runs.iter().filter_map(|r| r.rtf).collect();
    let walls: Vec<f64> = runs.iter().map(|r| r.wall_ms as f64).collect();
    ModelReport {
        model_id: id.to_owned(),
        status: "measured".into(),
        error: None,
        load_ms: Some(load_ms),
        audio_ms: runs.first().map(|r| r.audio_ms),
        rtf: Stats::of(&rtfs),
        wall_ms: Stats::of(&walls),
        runs,
        memory: Some(memory),
        quality,
    }
}

/// One job over the reference text, timed like `nifelheim speak`.
async fn once<E: Engine + 'static>(
    core: &Core<E>,
    project: ProjectId,
    id: &str,
    segments: &[String],
    voice: Option<VoiceId>,
) -> Result<Once, Box<ModelReport>> {
    let job = core
        .create_tts_job(NewTtsJob {
            project_id: project,
            model_id: id.to_owned(),
            segments: segments.to_vec(),
            voice,
            fixed_voice: None,
            output_dir: None,
        })
        .await
        .map_err(|e| Box::new(from_core(id, &e)))?;
    let started = Instant::now();
    core.start_job(job.id)
        .await
        .map_err(|e| Box::new(from_core(id, &e)))?;
    let done = core
        .wait_job(job.id)
        .await
        .map_err(|e| Box::new(from_core(id, &e)))?;
    let wall = started.elapsed();
    if done.state != JobState::Completed {
        let class = done.last_error_class.unwrap_or(ErrorClass::WorkerFailure);
        return Err(Box::new(ModelReport::failed(id, class, "job_failed")));
    }
    let audio_ms = audio_ms(core, done.id, project)
        .await
        .map_err(|e| Box::new(from_core(id, &e)))?;
    let wall_ms = ms(wall);
    Ok(Once {
        report: RunReport {
            job_id: done.id.to_string(),
            wall_ms,
            audio_ms,
            rtf: (audio_ms > 0).then(|| wall_ms as f64 / audio_ms as f64),
        },
        job: done.id,
    })
}

async fn wavs<E: Engine + 'static>(
    core: &Core<E>,
    job: nifelheim_domain::JobId,
    project: ProjectId,
) -> Result<Vec<nifelheim_audio::AudioBuffer>, CoreError> {
    let root = core.open_project(project).await?.root;
    let mut assets = core.job_assets(job).await?;
    assets.sort_by(|a, b| a.rel_path.cmp(&b.rel_path));
    tokio::task::spawn_blocking(move || {
        assets
            .iter()
            .map(|a| read_wav(&root, &a.rel_path).map_err(|_| CoreError::InvalidInput("audio")))
            .collect()
    })
    .await
    .map_err(|_| CoreError::InvalidInput("task"))?
}

async fn audio_ms<E: Engine + 'static>(
    core: &Core<E>,
    job: nifelheim_domain::JobId,
    project: ProjectId,
) -> Result<u64, CoreError> {
    Ok(wavs(core, job, project)
        .await?
        .iter()
        .map(|b| b.frames() * 1000 / u64::from(b.sample_rate.max(1)))
        .sum())
}

async fn quality<E: Engine + 'static>(
    core: &Core<E>,
    job: nifelheim_domain::JobId,
    project: ProjectId,
) -> Result<Quality, CoreError> {
    let buffers = wavs(core, job, project).await?;
    let limits = SignalLimits::default();
    let mut counts: std::collections::BTreeMap<(String, String), usize> = Default::default();
    let (mut peak, mut rms): (Option<f64>, Option<f64>) = (None, None);
    let (mut clipped, mut duration, mut failed) = (0u32, 0u64, false);
    for b in &buffers {
        let (m, findings) = check_signal(b, None, &limits);
        duration += m.duration_ms;
        clipped += m.clipped_runs;
        peak = m
            .peak_dbfs
            .map(|p| peak.map_or(p, |q: f64| q.max(p)))
            .or(peak);
        rms = m.rms_dbfs.map(|r| rms.map_or(r, |q: f64| q.min(r))).or(rms);
        for f in findings {
            failed |= f.severity == Severity::Error;
            let key = (
                serde_json::to_value(f.code)
                    .ok()
                    .and_then(|v| v.as_str().map(str::to_owned))
                    .unwrap_or_default(),
                format!("{:?}", f.severity).to_lowercase(),
            );
            *counts.entry(key).or_default() += 1;
        }
    }
    Ok(Quality {
        segments: buffers.len(),
        passed: !failed,
        duration_ms: duration,
        peak_dbfs_max: peak,
        rms_dbfs_min: rms,
        clipped_runs: clipped,
        findings: counts
            .into_iter()
            .map(|((code, severity), segments)| QualityFinding {
                code,
                severity,
                segments,
            })
            .collect(),
    })
}
