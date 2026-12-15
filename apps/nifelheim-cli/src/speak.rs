//! `nifelheim speak` and the shared job runner (also used by `nifelheim jobs resume`).

use std::{
    io::{IsTerminal, Read},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use nifelheim_audio::{AudioBuffer, ExportProfile, Samples, export_audio, read_wav};
use nifelheim_core::{Core, Event, NewTtsJob, TtsParams};
use nifelheim_domain::{ErrorClass, JobId, JobState, ProjectId};
use nifelheim_models::ResourceSnapshot;
use nifelheim_store::Job;
use serde_json::json;
use tokio::{sync::broadcast::error::RecvError, task::JoinHandle};

use crate::{
    cli::{EngineKind, SpeakArgs},
    ctx::{Ctx, Session, check_user_path},
    engine::AnyEngine,
    error::{CliError, EXIT_CANCELLED, EXIT_FAILURE, EXIT_INTERRUPTED, EXIT_RESOURCES},
    fmt::{GIB, gib, print_json, seconds, stderr_is_tty},
    gateway_client::Gateway,
};

/// Largest accepted text input.
const MAX_TEXT_BYTES: u64 = 2 << 20;
/// Name of the project that holds all CLI jobs.
const CLI_PROJECT: &str = "nifelheim-cli";
/// Reading interval of `--stats`; short enough to catch the RAM peak of a model load.
const STATS_INTERVAL: Duration = Duration::from_millis(500);

/// A validated output path: absolute, supported extension, existing directory as parent, no traversal.
pub struct OutPath(PathBuf, ExportProfile);

impl OutPath {
    pub fn parse(path: &Path) -> Result<Self, CliError> {
        check_user_path(path, "output")?;
        let profile = ExportProfile::from_path(path)
            .ok_or_else(|| CliError::invalid("output: expected .wav, .mp3 or .m4a"))?;
        let abs =
            std::path::absolute(path).map_err(|_| CliError::invalid("output: invalid path"))?;
        if abs.file_name().is_none() || abs.is_dir() {
            return Err(CliError::invalid("output: not a file path"));
        }
        if !abs.parent().is_some_and(Path::is_dir) {
            return Err(CliError::invalid("output: directory does not exist"));
        }
        Ok(Self(abs, profile))
    }
}

pub(crate) fn read_limited(mut source: impl Read) -> Result<String, CliError> {
    let mut buf = Vec::new();
    source
        .by_ref()
        .take(MAX_TEXT_BYTES + 1)
        .read_to_end(&mut buf)
        .map_err(|e| CliError::failure("io_error", format!("i/o error: {:?}", e.kind())))?;
    if buf.len() as u64 > MAX_TEXT_BYTES {
        return Err(CliError::invalid("text is too large"));
    }
    String::from_utf8(buf).map_err(|_| CliError::invalid("text is not valid UTF-8"))
}

/// Blank lines separate segments; line breaks inside a paragraph become spaces.
fn paragraphs(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut current: Vec<&str> = Vec::new();
    for line in text.lines().chain(std::iter::once("")) {
        if line.trim().is_empty() {
            if !current.is_empty() {
                out.push(current.join(" "));
                current.clear();
            }
        } else {
            current.push(line.trim());
        }
    }
    out
}

fn read_text(args: &SpeakArgs) -> Result<Vec<String>, CliError> {
    let stdin = || read_limited(std::io::stdin().lock());
    let raw = match (&args.text, &args.text_file) {
        (Some(t), _) if t != "-" => t.clone(),
        (_, Some(file)) if file.as_os_str() != "-" => {
            check_user_path(file, "text file")?;
            let f = std::fs::File::open(file).map_err(|e| {
                CliError::invalid(format!("text file: cannot open ({:?})", e.kind()))
            })?;
            read_limited(f)?
        }
        (None, None) if std::io::stdin().is_terminal() => {
            return Err(CliError::invalid(
                "no text: pass it as argument, with --text-file, or on stdin",
            ));
        }
        _ => stdin()?,
    };
    if raw.contains('\0') {
        return Err(CliError::invalid("text contains a NUL character"));
    }
    let segments = paragraphs(&raw);
    if segments.is_empty() {
        return Err(CliError::invalid("text is empty"));
    }
    Ok(segments)
}

pub async fn speak(ctx: &Ctx, args: SpeakArgs) -> Result<(), CliError> {
    let segments = read_text(&args)?;
    let out = OutPath::parse(&args.out)?;
    // A running `nifelheim serve` holds the data directory: its gateway speaks, with the same
    // checks of voice rights and terms as `generate_speech` (ADR 0014).
    if let Some(gateway) = Gateway::discover(&ctx.data_dir).await {
        return speak_via_gateway(ctx, &gateway, &args, &out, &segments).await;
    }
    // Fail on a typo before a worker is started.
    ctx.registry
        .get(&args.model)
        .map_err(|_| CliError::invalid("unknown model id (see `nifelheim models list`)"))?;
    let voice = args
        .voice
        .as_deref()
        .map(|v| v.parse().map_err(|_| CliError::invalid("invalid voice id")))
        .transpose()?;
    let started = Instant::now();
    let session = ctx
        .open_with(args.engine, args.stats.then_some(STATS_INTERVAL))
        .await?;
    let startup = started.elapsed();
    let result = async {
        let project = default_project(&session.core).await?;
        let job = session
            .core
            .create_tts_job(NewTtsJob {
                project_id: project,
                model_id: args.model.clone(),
                segments,
                voice,
                fixed_voice: args.fixed_voice.clone(),
                output_dir: None,
            })
            .await?;
        run_job(
            ctx,
            &session,
            args.engine,
            job.id,
            Some(out),
            args.stats,
            startup,
        )
        .await
    }
    .await;
    session.shutdown().await;
    result
}

/// `speak` against the running gateway (`POST /v1/audio/speech`): the same request as any other
/// client, so the same rights, terms and model checks apply. The WAV answers the request; other
/// formats and the engine flags belong to the local run.
async fn speak_via_gateway(
    ctx: &Ctx,
    gw: &Gateway,
    args: &SpeakArgs,
    out: &OutPath,
    segments: &[String],
) -> Result<(), CliError> {
    if out.1 != ExportProfile::Wav {
        return Err(CliError::invalid(
            "output: through the gateway only .wav can be written",
        ));
    }
    if args.stats {
        return Err(CliError::invalid(
            "--stats is not available through the gateway",
        ));
    }
    if let Some(v) = &args.voice {
        v.parse::<nifelheim_domain::VoiceId>()
            .map_err(|_| CliError::invalid("invalid voice id"))?;
    }
    let started = Instant::now();
    let body = json!({
        "model": args.model,
        "input": segments.join("\n\n"),
        "voice": args.voice,
        "fixed_voice": args.fixed_voice,
    });
    let (wav, job) = gw.post_for_bytes("/v1/audio/speech", &body).await?;
    let (sample_rate, channels, audio_ms) = wav_facts(&wav)
        .ok_or_else(|| CliError::failure("audio_error", "the gateway sent unreadable audio"))?;
    std::fs::write(&out.0, &wav).map_err(|_| CliError::invalid("output: cannot write the file"))?;
    let wall_ms = ms(started.elapsed());
    let job = job.unwrap_or_default();
    if ctx.json {
        print_json(&json!({
            "ok": true,
            "job_id": job,
            "state": "completed",
            "engine": "gateway",
            "wall_ms": wall_ms,
            "out": out.0,
            "segments": segments.len(),
            "audio_ms": audio_ms,
            "sample_rate": sample_rate,
            "channels": channels,
        }));
    } else {
        println!(
            "wrote {} ({} audio, {} segment{}; via gateway, job {job})",
            out.0.display(),
            seconds(audio_ms),
            segments.len(),
            if segments.len() == 1 { "" } else { "s" },
        );
    }
    Ok(())
}

/// Sample rate, channels and duration of a RIFF/WAVE file (any 16 bit PCM or float layout).
fn wav_facts(wav: &[u8]) -> Option<(u32, u16, u64)> {
    if wav.get(..4)? != b"RIFF" || wav.get(8..12)? != b"WAVE" {
        return None;
    }
    let (mut rate, mut channels, mut bits) = (0u32, 0u16, 0u16);
    let mut pos = 12;
    while let Some(head) = wav.get(pos..pos + 8) {
        let size = u32::from_le_bytes(head[4..8].try_into().ok()?) as usize;
        let body = pos + 8;
        match &head[..4] {
            b"fmt " => {
                let f = wav.get(body..body + 16)?;
                channels = u16::from_le_bytes(f[2..4].try_into().ok()?);
                rate = u32::from_le_bytes(f[4..8].try_into().ok()?);
                bits = u16::from_le_bytes(f[14..16].try_into().ok()?);
            }
            b"data" => {
                let size = size.min(wav.len().saturating_sub(body));
                let frame = usize::from(channels) * usize::from(bits / 8);
                if frame == 0 || rate == 0 {
                    return None;
                }
                let frames = (size / frame) as u64;
                return Some((rate, channels, frames * 1000 / u64::from(rate)));
            }
            _ => {}
        }
        pos = body + size + (size & 1);
    }
    None
}

pub(crate) async fn default_project(core: &Core<AnyEngine>) -> Result<ProjectId, CliError> {
    if let Some(p) = core
        .list_projects()
        .await?
        .into_iter()
        .find(|p| p.name == CLI_PROJECT)
    {
        return Ok(p.id);
    }
    Ok(core.create_project(CLI_PROJECT).await?.id)
}

/// What the event watcher saw of a run.
#[derive(Default)]
struct Watched {
    /// `detail` of the last state change (an error code or `memory_pressure`).
    last_detail: Option<String>,
    resources: Option<Peaks>,
}

#[derive(Default, Clone, Copy)]
struct Peaks {
    samples: u32,
    cpu_percent_max: f32,
    ram_total_bytes: u64,
    ram_available_min_bytes: u64,
    swap_used_max_bytes: u64,
    swap_total_bytes: u64,
    worker_ram_peak_bytes: Option<u64>,
}

impl Peaks {
    fn add(&mut self, s: &ResourceSnapshot, worker: Option<u64>) {
        self.cpu_percent_max = self.cpu_percent_max.max(s.cpu_percent_total);
        self.ram_total_bytes = s.ram_total_bytes;
        self.ram_available_min_bytes = if self.samples == 0 {
            s.ram_available_bytes
        } else {
            self.ram_available_min_bytes.min(s.ram_available_bytes)
        };
        self.swap_used_max_bytes = self.swap_used_max_bytes.max(s.swap_used_bytes);
        self.swap_total_bytes = s.swap_total_bytes;
        self.worker_ram_peak_bytes = match (self.worker_ram_peak_bytes, worker) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (a, b) => a.or(b),
        };
        self.samples += 1;
    }
}

/// Renders progress (and with `--stats` resource readings) to stderr and records the peaks.
/// Ends when the job reaches a state it stays in.
fn watch_events(
    core: &Core<AnyEngine>,
    job_id: JobId,
    json: bool,
    stats: bool,
) -> JoinHandle<Watched> {
    let mut events = core.subscribe();
    tokio::spawn(async move {
        let tty = stderr_is_tty();
        let mut watched = Watched::default();
        let mut peaks = Peaks::default();
        let (mut done, mut total, mut step, mut step_total, mut eta) = (0, 0, 0, 0, None);
        let mut res_line = String::new();
        loop {
            let event = match events.recv().await {
                Ok(e) => e,
                Err(RecvError::Lagged(_)) => continue,
                Err(RecvError::Closed) => break,
            };
            let mut redraw = false;
            let mut newline = false;
            match event {
                Event::JobProgress {
                    job_id: id,
                    segments_done,
                    segments_total,
                    step_completed,
                    step_total: st,
                    eta_ms,
                } if id == job_id => {
                    newline = segments_done != done || total == 0;
                    (done, total, step, step_total, eta) =
                        (segments_done, segments_total, step_completed, st, eta_ms);
                    redraw = true;
                }
                Event::Resources(r) => {
                    peaks.add(&r.snapshot, r.worker_ram_bytes);
                    res_line = format!(
                        "cpu {:.0}% | ram {}/{} GiB | swap {} GiB | worker {}",
                        r.snapshot.cpu_percent_total,
                        gib(r.snapshot.ram_total_bytes - r.snapshot.ram_available_bytes),
                        gib(r.snapshot.ram_total_bytes),
                        gib(r.snapshot.swap_used_bytes),
                        r.worker_ram_bytes
                            .map_or("-".into(), |b| format!("{} GiB", gib(b))),
                    );
                    redraw = stats;
                    newline = stats;
                }
                Event::JobStateChanged {
                    job_id: id,
                    state,
                    detail,
                } if id == job_id => {
                    if detail.is_some() {
                        watched.last_detail = detail;
                    }
                    if !matches!(
                        state,
                        JobState::Queued | JobState::Running | JobState::Cancelling
                    ) {
                        break;
                    }
                }
                _ => {}
            }
            if redraw && !json {
                let mut line = if total == 0 {
                    "starting".to_owned()
                } else {
                    format!("segment {done}/{total}")
                };
                if step_total > 0 {
                    line += &format!(" step {step}/{step_total}");
                }
                if let Some(ms) = eta {
                    line += &format!(" eta {}", seconds(ms));
                }
                if stats && !res_line.is_empty() {
                    line += &format!(" | {res_line}");
                }
                if tty {
                    eprint!("\r\x1b[2K{line}");
                } else if newline {
                    eprintln!("{line}");
                }
            }
        }
        if tty && !json {
            eprintln!();
        }
        watched.resources = (peaks.samples > 0).then_some(peaks);
        watched
    })
}

fn params_of(job: &Job) -> Result<TtsParams, CliError> {
    serde_json::from_value(job.params.clone())
        .map_err(|_| CliError::failure("job_params", "job parameters are unreadable"))
}

/// Starts or resumes `job_id` and runs it to its next resting state. Ctrl-C pauses it. On
/// completion the segments are joined into `out`.
pub async fn run_job(
    ctx: &Ctx,
    session: &Session,
    engine: EngineKind,
    job_id: JobId,
    out: Option<OutPath>,
    stats: bool,
    startup: Duration,
) -> Result<(), CliError> {
    let core = &session.core;
    let fail = |e: CliError| e.with_job(job_id);
    let before = core.job(job_id).await?;
    if !ctx.json {
        eprintln!("job {job_id}");
    }
    let watcher = watch_events(core, job_id, ctx.json, stats);
    let launch_started = Instant::now();
    let launched = match before.state {
        JobState::Queued => core.start_job(job_id).await,
        _ => core.resume_job(job_id).await,
    };
    if let Err(e) = launched {
        watcher.abort();
        let err = CliError::from(e);
        return Err(fail(if err.is_integrity() {
            err.with_hint("install the model with `nifelheim models install <id>` or `nifelheim models import-hf-cache`")
        } else {
            err
        }));
    }

    // Starting a job checks the model cache first; the run itself is load plus generation.
    let prepare = launch_started.elapsed();
    let started = Instant::now();
    let mut interrupted = false;
    let job = tokio::select! {
        job = core.wait_job(job_id) => job?,
        _ = tokio::signal::ctrl_c() => {
            interrupted = true;
            if !ctx.json {
                eprintln!("\npausing at the next safe point (Ctrl-C again to stop at once)...");
            }
            tokio::select! {
                paused = core.pause_job(job_id) => match paused {
                    Ok(job) => job,
                    // The job ended on its own just before the pause request.
                    Err(_) => core.wait_job(job_id).await?,
                },
                _ = tokio::signal::ctrl_c() => {
                    // Like a crash: the next open recovers `Running` into `Paused`.
                    return Err(fail(CliError::new(EXIT_INTERRUPTED, "interrupted", "interrupted")));
                }
            }
        }
    };
    let wall = started.elapsed();
    let watched = tokio::time::timeout(Duration::from_secs(2), watcher)
        .await
        .ok()
        .and_then(Result::ok)
        .unwrap_or_default();

    match job.state {
        JobState::Completed => {}
        JobState::Paused => {
            let resume = format!("resume with `nifelheim jobs resume {job_id}`");
            return Err(fail(if interrupted {
                CliError::new(EXIT_INTERRUPTED, "paused", format!("job paused; {resume}"))
            } else {
                let why = watched.last_detail.as_deref().unwrap_or("resources");
                CliError::new(EXIT_RESOURCES, why, format!("job paused ({why}); {resume}"))
            }));
        }
        JobState::Cancelled => {
            return Err(fail(CliError::new(
                EXIT_CANCELLED,
                "cancelled",
                "job cancelled",
            )));
        }
        state => {
            let code = watched.last_detail.as_deref().unwrap_or("worker_failure");
            let retry = if state == (JobState::Failed { retryable: true }) {
                format!("; retry with `nifelheim jobs resume {job_id}`")
            } else {
                String::new()
            };
            let exit = match job.last_error_class {
                Some(ErrorClass::InvalidInput | ErrorClass::UnsupportedCapability) => 3,
                Some(ErrorClass::ResourceExhausted) => EXIT_RESOURCES,
                _ => EXIT_FAILURE,
            };
            return Err(fail(CliError::new(
                exit,
                code,
                format!("job failed ({code}){retry}"),
            )));
        }
    }

    let audio = match out {
        Some(out) => Some(assemble(core, &job, &out).await.map_err(fail)?),
        None => None,
    };
    let worker_health = match (&session.worker, stats) {
        (Some(w), true) => nifelheim_engine::Engine::health(w.as_ref()).await.ok(),
        _ => None,
    };
    report(
        ctx,
        engine,
        &job,
        audio.as_ref(),
        Timing {
            wall,
            prepare,
            startup,
        },
        stats.then_some((watched.resources.unwrap_or_default(), worker_health)),
    )
}

struct Assembled {
    path: PathBuf,
    segments: usize,
    sample_rate: u32,
    channels: u16,
    audio_ms: u64,
}

/// Joins the confirmed segment WAVs in order and writes them atomically to `out`.
async fn assemble(core: &Core<AnyEngine>, job: &Job, out: &OutPath) -> Result<Assembled, CliError> {
    let params = params_of(job)?;
    let project = core
        .open_project(
            job.project_id
                .ok_or_else(|| CliError::failure("job_params", "job has no project"))?,
        )
        .await?;
    let mut assets = core.job_assets(job.id).await?;
    assets.sort_by(|a, b| a.rel_path.cmp(&b.rel_path));
    if assets.len() != params.segments.len() {
        return Err(CliError::failure(
            "assets_incomplete",
            "confirmed assets are incomplete",
        ));
    }
    let root = project.root;
    let paths: Vec<_> = assets.into_iter().map(|a| a.rel_path).collect();
    let (buffer, path) = {
        let out_path = out.0.clone();
        let joined = tokio::task::spawn_blocking(move || -> Result<AudioBuffer, CliError> {
            let mut joined: Option<AudioBuffer> = None;
            for rel in &paths {
                let part = read_wav(&root, rel).map_err(|_| {
                    CliError::failure("asset_unreadable", "a confirmed asset cannot be read")
                })?;
                match (&mut joined, part) {
                    (None, part) => joined = Some(part),
                    (Some(j), part)
                        if j.sample_rate == part.sample_rate && j.channels == part.channels =>
                    {
                        match (&mut j.samples, part.samples) {
                            (Samples::Pcm16(a), Samples::Pcm16(b)) => a.extend(b),
                            (Samples::Float32(a), Samples::Float32(b)) => a.extend(b),
                            _ => {
                                return Err(CliError::failure(
                                    "asset_mismatch",
                                    "segments differ in sample format",
                                ));
                            }
                        }
                    }
                    _ => {
                        return Err(CliError::failure(
                            "asset_mismatch",
                            "segments differ in format",
                        ));
                    }
                }
            }
            joined.ok_or_else(|| CliError::failure("assets_incomplete", "no segments"))
        })
        .await
        .map_err(|_| CliError::failure("internal", "task failed"))??;
        (joined, out_path)
    };
    let audio_ms = buffer.frames() * 1000 / u64::from(buffer.sample_rate);
    let sample_rate = out.1.sample_rate(buffer.sample_rate);
    let channels = buffer.channels;
    let profile = out.1;
    let destination = path.clone();
    tokio::task::spawn_blocking(move || export_audio(&buffer, profile, &destination))
        .await
        .map_err(|_| CliError::failure("internal", "export task failed"))?
        .map_err(|error| CliError::failure("audio_error", error.to_string()))?;
    Ok(Assembled {
        path,
        segments: params.segments.len(),
        sample_rate,
        channels,
        audio_ms,
    })
}

struct Timing {
    /// Model load and generation.
    wall: Duration,
    /// Integrity check of the cached files before the run.
    prepare: Duration,
    /// Worker spawn and handshake.
    startup: Duration,
}

fn ms(d: Duration) -> u64 {
    u64::try_from(d.as_millis()).unwrap_or(u64::MAX)
}

fn report(
    ctx: &Ctx,
    engine: EngineKind,
    job: &Job,
    audio: Option<&Assembled>,
    timing: Timing,
    stats: Option<(Peaks, Option<nifelheim_engine::HealthReport>)>,
) -> Result<(), CliError> {
    let wall_ms = ms(timing.wall);
    let rtf = audio
        .filter(|a| a.audio_ms > 0)
        .map(|a| wall_ms as f64 / a.audio_ms as f64);
    if ctx.json {
        let stats_json = stats.map(|(p, health)| {
            json!({
                "samples": p.samples,
                "cpu_percent_max": p.cpu_percent_max,
                "ram_total_bytes": p.ram_total_bytes,
                "ram_available_min_bytes": p.ram_available_min_bytes,
                "swap_used_max_bytes": p.swap_used_max_bytes,
                "swap_total_bytes": p.swap_total_bytes,
                "worker_ram_peak_sampled_bytes": p.worker_ram_peak_bytes,
                "worker_rss_peak_mb": health.as_ref().and_then(|h| h.rss_mb),
                "worker_phys_footprint_bytes": health.as_ref().and_then(|h| h.phys_footprint_bytes),
                "worker_mlx_active_bytes": health.as_ref().and_then(|h| h.mlx_active_bytes),
                "worker_mlx_peak_bytes": health.as_ref().and_then(|h| h.mlx_peak_bytes),
            })
        });
        let mut doc = json!({
            "ok": true,
            "job_id": job.id.to_string(),
            "state": "completed",
            "engine": engine.name(),
            "wall_ms": wall_ms,
            "prepare_ms": ms(timing.prepare),
            "startup_ms": ms(timing.startup),
            "stats": stats_json,
        });
        if let Some(a) = audio {
            doc["out"] = json!(a.path);
            doc["segments"] = json!(a.segments);
            doc["audio_ms"] = json!(a.audio_ms);
            doc["sample_rate"] = json!(a.sample_rate);
            doc["channels"] = json!(a.channels);
            doc["rtf"] = json!(rtf);
        }
        print_json(&doc);
        return Ok(());
    }
    match audio {
        Some(a) => println!(
            "wrote {} ({} audio, {} segment{}; run {} + {} model check + {} worker start, RTF {})",
            a.path.display(),
            seconds(a.audio_ms),
            a.segments,
            if a.segments == 1 { "" } else { "s" },
            seconds(wall_ms),
            seconds(ms(timing.prepare)),
            seconds(ms(timing.startup)),
            rtf.map_or("-".into(), |r| format!("{r:.2}")),
        ),
        None => println!("job {} completed in {}", job.id, seconds(wall_ms)),
    }
    if let Some((p, health)) = stats {
        println!(
            "peaks: cpu {:.0}% | ram in use {} of {} GiB (min available {} GiB) | swap {} GiB | worker ram sampled {} | worker rss peak {}",
            p.cpu_percent_max,
            gib(p.ram_total_bytes.saturating_sub(p.ram_available_min_bytes)),
            gib(p.ram_total_bytes),
            gib(p.ram_available_min_bytes),
            gib(p.swap_used_max_bytes),
            p.worker_ram_peak_bytes
                .map_or("-".into(), |b| format!("{:.2} GiB", b as f64 / GIB)),
            health
                .as_ref()
                .and_then(|h| h.rss_mb)
                .map_or("-".into(), |m| format!("{:.2} GiB", m as f64 / 1024.0)),
        );
        if let Some(h) = health {
            for (name, value) in [
                ("worker footprint", h.phys_footprint_bytes),
                ("MLX active", h.mlx_active_bytes),
                ("MLX peak", h.mlx_peak_bytes),
            ] {
                if let Some(bytes) = value {
                    println!("{name}: {} GiB", gib(bytes));
                }
            }
        }
    }
    Ok(())
}

pub fn parse_out(path: Option<&Path>) -> Result<Option<OutPath>, CliError> {
    path.map(OutPath::parse).transpose()
}
