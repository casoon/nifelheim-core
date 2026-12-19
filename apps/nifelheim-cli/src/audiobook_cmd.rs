//! `nifelheim audiobook`: plan, render with quality check, release and export of a book. Thin
//! adapter over `nifelheim_core::audiobook`. Output carries segment ids, codes, counts and
//! hashes, never manuscript text or paths (NFR-08).

use std::{
    collections::BTreeSet,
    io::Read,
    path::{Path, PathBuf},
    sync::atomic::Ordering,
};

use nifelheim_audio::{LoudnessTarget, MasterFormat};
use nifelheim_audiobook::{MAX_CASTING_BYTES, parse_casting};
use nifelheim_core::Actor;
use nifelheim_core::audiobook::{
    BookStatus, ExportReport, ExportRequest, ListeningRating, MontageOptions, RenderOutcome,
    RenderPlan, RenderRequest, RetryPolicy, RunOptions, Verdict,
};
use nifelheim_domain::{Capability, ProjectId};
use nifelheim_models::{Manifest, ModelCache, Registry};
use nifelheim_onml::Document;
use nifelheim_transcribe::{
    FakeTranscriber, TranscribeError, TranscribeRequest, Transcriber, Transcript, WhisperCpp,
};
use serde_json::{Value, json};

use crate::{
    cli::{
        AudiobookCommand, BookAnomaliesArgs, BookArgs, BookExportArgs, BookPeaksArgs, BookPlanArgs,
        BookRateArgs, BookRenderArgs, BookRoleSampleArgs, BookSegmentArgs, BookTimemapArgs,
        RenderOpts, VerdictArg,
    },
    ctx::{Ctx, check_user_path},
    error::{CliError, EXIT_INVALID_INPUT},
    fmt::print_json,
    onml_cmd,
};

/// The recognizer behind `--asr-model` / `--asr-fake`.
pub(crate) enum Asr {
    Whisper(WhisperCpp),
    Fake(FakeTranscriber),
}

impl Transcriber for Asr {
    async fn transcribe(&self, request: TranscribeRequest) -> Result<Transcript, TranscribeError> {
        match self {
            Self::Whisper(w) => w.transcribe(request).await,
            Self::Fake(f) => f.transcribe(request).await,
        }
    }
}

pub(crate) fn project_id(s: &str) -> Result<ProjectId, CliError> {
    s.parse()
        .map_err(|_| CliError::invalid("invalid project id"))
}

fn load_doc(ctx: &Ctx, path: &Path) -> Result<Document, CliError> {
    check_user_path(path, "onml file")?;
    onml_cmd::load(path, ctx.json)
}

pub(crate) fn montage(gap: Option<u32>) -> MontageOptions {
    let mut m = MontageOptions::default();
    if let Some(g) = gap {
        m.chapter_gap_ms = g;
    }
    m
}

pub(crate) fn read_limited(path: &Path, limit: u64, what: &str) -> Result<Vec<u8>, CliError> {
    check_user_path(path, what)?;
    let unreadable = || CliError::invalid(format!("{what}: cannot read the file"));
    let meta = std::fs::metadata(path).map_err(|_| unreadable())?;
    if !meta.is_file() || meta.len() > limit {
        return Err(CliError::invalid(format!(
            "{what}: not a regular file or too large"
        )));
    }
    let mut buf = Vec::new();
    std::fs::File::open(path)
        .and_then(|f| f.take(limit + 1).read_to_end(&mut buf))
        .map_err(|_| unreadable())?;
    Ok(buf)
}

/// The plan without manuscript text: ids, fingerprints and structure (NFR-08).
pub(crate) fn plan_json(plan: &RenderPlan) -> serde_json::Value {
    let segments: Vec<_> = plan
        .speech_nodes()
        .map(|n| {
            json!({
                "segment": n.segment,
                "chapter": n.chapter,
                "role": n.role,
                "voice": n.voice,
                "style": n.style,
                "speech": n.fingerprint.speech,
                "transition": n.fingerprint.transition,
            })
        })
        .collect();
    json!({
        "model": plan.model,
        "speech_id": plan.speech_id,
        "montage_id": plan.montage_id,
        "chapters": plan.chapters,
        "segments": segments,
        "findings": plan.findings,
        "review": plan.review,
    })
}

pub(crate) fn print_plan(plan: &RenderPlan) {
    println!(
        "model {}",
        if plan.model.is_empty() {
            "-"
        } else {
            &plan.model
        }
    );
    println!("speech_id {}", plan.speech_id);
    println!("montage_id {}", plan.montage_id);
    println!("chapters {}", plan.chapters.len());
    println!("segments {}", plan.speech_nodes().count());
    plan.findings
        .iter()
        .for_each(|e| println!("finding {}", e.code.as_str()));
    plan.review
        .iter()
        .for_each(|e| println!("review {}", e.code.as_str()));
}

pub(crate) fn plan_blocked(plan: &RenderPlan) -> Result<(), CliError> {
    if plan.ready() {
        Ok(())
    } else {
        Err(CliError::new(
            EXIT_INVALID_INPUT,
            "casting_findings",
            format!("{} casting finding(s)", plan.findings.len()),
        ))
    }
}

type Core = nifelheim_core::Core<crate::engine::AnyEngine>;

/// Reads the document before the core is opened: a bad argument must not take the data lock.
fn read_book(ctx: &Ctx, book: &BookArgs) -> Result<(ProjectId, Document), CliError> {
    Ok((project_id(&book.project)?, load_doc(ctx, &book.onml)?))
}

pub async fn run(ctx: &Ctx, command: AudiobookCommand) -> Result<(), CliError> {
    match command {
        AudiobookCommand::Plan(a) => plan(ctx, a).await,
        AudiobookCommand::Render(a) => render(ctx, a).await,
        AudiobookCommand::Status(b) => {
            let (project, doc) = read_book(ctx, &b)?;
            let session = ctx.open_idle().await?;
            let r = session
                .core
                .audiobook_status(project, &doc, MontageOptions::default())
                .await;
            session.shutdown().await;
            print_status(ctx.json, &r?);
            Ok(())
        }
        AudiobookCommand::Approve(a) => {
            segment_op(ctx, a, "approved", |c, p, s, v| {
                Box::pin(async move { c.audiobook_approve(p, &s, v, &Actor::human("cli")).await })
            })
            .await
        }
        AudiobookCommand::Reject(a) => {
            segment_op(ctx, a, "rejected", |c, p, s, v| {
                Box::pin(async move { c.audiobook_reject(p, &s, v, &Actor::human("cli")).await })
            })
            .await
        }
        AudiobookCommand::Select(a) => {
            let replace = a.replace_approved;
            segment_op(ctx, a.seg, "selected", move |c, p, s, v| {
                Box::pin(async move {
                    c.audiobook_select(p, &s, v, replace, &Actor::human("cli"))
                        .await
                })
            })
            .await
        }
        AudiobookCommand::Rate(a) => rate(ctx, a).await,
        AudiobookCommand::Export(a) => export(ctx, a).await,
        AudiobookCommand::Timemap(a) => timemap(ctx, a).await,
        AudiobookCommand::RoleSample(a) => role_sample(ctx, a).await,
        AudiobookCommand::Peaks(a) => peaks(ctx, a).await,
        AudiobookCommand::Anomalies(a) => anomalies(ctx, a).await,
    }
}

async fn plan(ctx: &Ctx, a: BookPlanArgs) -> Result<(), CliError> {
    let doc = load_doc(ctx, &a.onml)?;
    let bytes = read_limited(&a.casting, MAX_CASTING_BYTES, "casting file")?;
    let (casting, _) =
        parse_casting(&bytes).map_err(|_| CliError::invalid("invalid casting file"))?;
    let session = ctx.open_idle().await?;
    let plan = session
        .core
        .render_plan_for(&casting, &doc, None, montage(a.chapter_gap_ms))
        .await;
    session.shutdown().await;
    let plan = plan?;
    if ctx.json {
        print_json(&json!({"ok": plan.ready(), "plan": plan_json(&plan)}));
    } else {
        print_plan(&plan);
    }
    plan_blocked(&plan)
}

/// The speech recognizer preferred by the default lookup.
const WHISPER_DEFAULT: &str = "whisper-large-v3-turbo";

/// The installed, verified recognizer of the catalogue for `--quality-check` without
/// `--asr-model`: `whisper-large-v3-turbo` first, then the other `asr` models by id. A model
/// counts only when the cache check passes (receipt or full hash check), so a damaged or
/// unknown file is never used. `None` if there is none.
pub(crate) async fn default_asr_model(data_dir: &Path, registry: &Registry) -> Option<PathBuf> {
    let cache = ModelCache::new(data_dir.join(nifelheim_core::MODELS_DIR));
    let mut asr: Vec<&Manifest> = registry
        .list()
        .iter()
        .filter(|m| m.capabilities.contains(&Capability::Asr) && m.files.len() == 1)
        .collect();
    asr.sort_by_key(|m| (m.id != WHISPER_DEFAULT, m.id.clone()));
    for m in asr {
        if cache.check_for_start(m).await.is_ok() {
            return Some(cache.file_path(m, &m.files[0]));
        }
    }
    None
}

/// The recognizer of a render run and what to tell about it: `--asr-fake`, `--asr-model`, else the
/// installed default model if `--quality-check` is set.
async fn asr_of(ctx: &Ctx, a: &RenderOpts) -> Result<(Option<Asr>, Value), CliError> {
    let mut model = a.asr_model.clone();
    let mut defaulted = false;
    if a.quality_check && model.is_none() && a.asr_fake.is_none() {
        model = default_asr_model(&ctx.data_dir, &ctx.registry).await;
        defaulted = model.is_some();
    }
    let asr = asr_from(a.asr_fake.as_deref(), model.as_deref(), &a.asr_binary)?;
    let info = match (&asr, &model) {
        _ if !a.quality_check => json!({"transcript_check": false}),
        (None, _) => {
            json!({"transcript_check": false, "reason": "no whisper.cpp model installed; signal checks only"})
        }
        (Some(Asr::Fake(_)), _) => json!({"transcript_check": true, "model": "fake"}),
        (Some(_), m) => json!({
            "transcript_check": true,
            "model": m.as_ref().and_then(|p| p.file_name()).map(|n| n.to_string_lossy()),
            "model_default": defaulted,
        }),
    };
    Ok((asr, info))
}

/// The recognizer of `--asr-fake` (testing) or `--asr-model`; `None` if neither is given.
pub(crate) fn asr_from(
    fake: Option<&Path>,
    model: Option<&Path>,
    binary: &Path,
) -> Result<Option<Asr>, CliError> {
    if let Some(f) = fake {
        let bytes = read_limited(f, 1 << 20, "asr fake file")?;
        let map: std::collections::BTreeMap<String, String> = serde_json::from_slice(&bytes)
            .map_err(|_| CliError::invalid("asr fake file: invalid"))?;
        let mut fake = FakeTranscriber::new();
        for (k, v) in &map {
            fake = fake.with(k, v);
        }
        return Ok(Some(Asr::Fake(fake)));
    }
    let Some(model) = model else {
        return Ok(None);
    };
    check_user_path(model, "asr model")?;
    check_user_path(binary, "asr binary")?;
    WhisperCpp::new(binary, model)
        .map(|w| Some(Asr::Whisper(w)))
        .map_err(|e| {
            CliError::new(
                EXIT_INVALID_INPUT,
                e.code().to_owned(),
                format!("asr: {}", e.code()),
            )
        })
}

/// What a render run works on: a book (project and ONML file) or the dialog of a project.
pub(crate) enum Source {
    Book(ProjectId, Document),
    Dialog(ProjectId),
}

async fn render(ctx: &Ctx, a: BookRenderArgs) -> Result<(), CliError> {
    let (project, doc) = read_book(ctx, &a.book)?;
    render_with(ctx, &a.opts, Source::Book(project, doc)).await
}

/// The shared render run of `audiobook render` and `dialog render`.
pub(crate) async fn render_with(ctx: &Ctx, a: &RenderOpts, source: Source) -> Result<(), CliError> {
    if a.max_attempts == 0 || a.max_attempts > 20 {
        return Err(CliError::invalid("--max-attempts must be 1 to 20"));
    }
    let (asr, asr_info) = asr_of(ctx, a).await?;
    if asr.is_some() && !a.quality_check {
        return Err(CliError::invalid(
            "the transcript comparison needs --quality-check",
        ));
    }
    let request = RenderRequest {
        run: RunOptions {
            quality_check: a.quality_check,
            retry: RetryPolicy {
                max_attempts: a.max_attempts,
            },
            allow_replace: a.allow_replace.iter().cloned().collect::<BTreeSet<_>>(),
            rerender: a.rerender.iter().cloned().collect::<BTreeSet<_>>(),
            retry_failed: a.retry_failed,
        },
        montage: montage(a.chapter_gap_ms),
        actor: nifelheim_core::Actor::human("cli"),
        ..RenderRequest::default()
    };
    let stop = request.stop.clone();
    // Ctrl-C ends the run at the next segment boundary; finished segments stay.
    let watcher = tokio::spawn(async move {
        if tokio::signal::ctrl_c().await.is_ok() {
            stop.store(true, Ordering::SeqCst);
        }
    });
    let session = ctx.open_with(a.engine, None).await?;
    let core = &session.core;
    let out = match (&source, &asr) {
        (Source::Book(p, d), Some(asr)) => core.audiobook_render(*p, d, &request, Some(asr)).await,
        (Source::Book(p, d), None) => core.audiobook_render::<Asr>(*p, d, &request, None).await,
        (Source::Dialog(p), Some(asr)) => core.dialog_render(*p, &request, Some(asr)).await,
        (Source::Dialog(p), None) => core.dialog_render::<Asr>(*p, &request, None).await,
    };
    session.shutdown().await;
    watcher.abort();
    let out = out?;
    print_render(ctx.json, &out, &asr_info);
    let Some(report) = &out.report else {
        return plan_blocked(&out.plan);
    };
    if let Some((_, code)) = &report.failed {
        return Err(CliError::failure(
            code.clone(),
            format!("render stopped: {code}"),
        ));
    }
    if report.interrupted {
        return Err(CliError::new(
            crate::error::EXIT_INTERRUPTED,
            "interrupted",
            "render interrupted; run again to continue",
        ));
    }
    if !report.review.is_empty() {
        return Err(CliError::new(
            EXIT_INVALID_INPUT,
            "quality_findings",
            format!("{} segment(s) need review", report.review.len()),
        ));
    }
    Ok(())
}

pub(crate) fn print_render(json_out: bool, out: &RenderOutcome, asr: &Value) {
    if json_out {
        print_json(&json!({
            "ok": out.report.as_ref().is_some_and(|r| r.review.is_empty() && r.failed.is_none() && !r.interrupted),
            "plan": {"speech_id": out.plan.speech_id, "montage_id": out.plan.montage_id, "findings": out.plan.findings},
            "report": out.report,
            "asr": asr,
        }));
        return;
    }
    match &out.report {
        None => print_plan(&out.plan),
        Some(r) => {
            if let Some(reason) = asr.get("reason").and_then(Value::as_str) {
                println!("transcript check skipped: {reason}");
            } else if let Some(m) = asr.get("model").and_then(Value::as_str) {
                println!("transcript check: {m}");
            }
            println!("rendered {}", r.rendered.len());
            println!("reused {}", r.reused.len());
            r.held.iter().for_each(|s| println!("held {s}"));
            r.review.iter().for_each(|s| println!("review {s}"));
            if let Some((s, c)) = &r.failed {
                println!("failed {s} {c}");
            }
        }
    }
}

pub(crate) fn print_status(json_out: bool, st: &BookStatus) {
    if json_out {
        print_json(&json!({
            "ok": st.blockers.is_empty(),
            "speech_id": st.plan.speech_id,
            "montage_id": st.plan.montage_id,
            "segments": st.segments,
            "blockers": st.blockers,
            "overrides": st.overrides,
        }));
        return;
    }
    for s in &st.segments {
        println!(
            "{} {} {} v{} {} findings={}",
            s.segment,
            s.chapter,
            s.disposition,
            s.selected.map_or_else(|| "-".to_owned(), |v| v.to_string()),
            s.state
                .map_or_else(|| "-".to_owned(), |s| format!("{s:?}").to_lowercase()),
            s.findings.join(",")
        );
    }
    for b in &st.blockers {
        println!("blocker {} {}", b.segment, b.code.as_str());
    }
    if st.blockers.is_empty() {
        println!("export ready");
    }
}

type SegFuture<'a> = std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<(), nifelheim_core::CoreError>> + 'a>,
>;

async fn segment_op(
    ctx: &Ctx,
    a: BookSegmentArgs,
    what: &str,
    op: impl for<'a> FnOnce(&'a Core, ProjectId, String, u32) -> SegFuture<'a>,
) -> Result<(), CliError> {
    let (project, _) = read_book(ctx, &a.book)?;
    let session = ctx.open_idle().await?;
    let r = op(&session.core, project, a.segment.clone(), a.version).await;
    session.shutdown().await;
    r?;
    if ctx.json {
        print_json(
            &json!({"ok": true, "segment": a.segment, "version": a.version, "result": what}),
        );
    } else {
        println!("{} v{} {what}", a.segment, a.version);
    }
    Ok(())
}

async fn rate(ctx: &Ctx, a: BookRateArgs) -> Result<(), CliError> {
    let (project, _) = read_book(ctx, &a.seg.book)?;
    let rating = ListeningRating {
        pronunciation: a.pronunciation,
        naturalness: a.naturalness,
        voice_consistency: a.consistency,
        verdict: match a.verdict {
            VerdictArg::Approve => Verdict::Approve,
            VerdictArg::Rerender => Verdict::Rerender,
            VerdictArg::Reject => Verdict::Reject,
        },
        note: a.note.clone(),
    };
    rating
        .validate()
        .map_err(|_| CliError::invalid("invalid rating"))?;
    let session = ctx.open_idle().await?;
    let r = session
        .core
        .audiobook_rate(
            project,
            &a.seg.segment,
            a.seg.version,
            rating,
            &Actor::human("cli"),
        )
        .await;
    session.shutdown().await;
    r?;
    if ctx.json {
        print_json(&json!({"ok": true, "segment": a.seg.segment, "version": a.seg.version}));
    } else {
        println!("{} v{} rated", a.seg.segment, a.seg.version);
    }
    Ok(())
}

async fn export(ctx: &Ctx, a: BookExportArgs) -> Result<(), CliError> {
    let (project, doc) = read_book(ctx, &a.book)?;
    if let Some(c) = &a.cover {
        check_user_path(c, "cover")?;
    }
    if let Some(d) = &a.out_dir {
        check_user_path(d, "output folder")?;
    }
    let request = ExportRequest {
        name: a.name.clone(),
        mp3: !a.no_mp3,
        m4b: !a.no_m4b,
        flac: a.flac,
        m4a: a.m4a,
        target: LoudnessTarget {
            integrated_lufs: a.lufs,
            true_peak_ceiling_dbtp: a.true_peak,
            tolerance_lu: a.tolerance,
        },
        format: if a.float_master {
            MasterFormat::Float32
        } else {
            MasterFormat::Pcm16
        },
        montage: montage(a.chapter_gap_ms),
        author: a.author.clone(),
        cover: a.cover.clone(),
        title: a.title.clone(),
        series: a.series.clone(),
        series_index: a.series_index,
        narrator: a.narrator.clone(),
        language: a.language.clone(),
        ai_disclosure: !a.no_ai_disclosure,
        sample_rate: a.sample_rate,
        actor: Actor::human("cli"),
        out_dir: a.out_dir.clone(),
        replace_existing: a.replace_existing,
        override_reason: a.override_reason.clone(),
        check_overlays: match &a.check_profile {
            Some(p) => vec![
                String::from_utf8(read_limited(
                    p,
                    nifelheim_quality::MAX_PROFILE_BYTES as u64,
                    "check profile",
                )?)
                .map_err(|_| CliError::invalid("check profile: not UTF-8"))?,
            ],
            None => Vec::new(),
        },
        ..ExportRequest::default()
    };
    let session = ctx.open_idle().await?;
    let r = session.core.audiobook_export(project, &doc, request).await;
    session.shutdown().await;
    match r {
        Ok(rep) => {
            print_export(ctx.json, &rep);
            Ok(())
        }
        Err(nifelheim_core::CoreError::ExportBlocked(blockers)) => {
            if ctx.json {
                print_json(&json!({"ok": false, "blockers": blockers}));
            } else {
                for b in &blockers {
                    println!("blocker {} {}", b.segment, b.code.as_str());
                }
            }
            Err(CliError::new(
                EXIT_INVALID_INPUT,
                "export_blocked",
                format!(
                    "{} segment(s) block the export; fix them or pass --override-reason",
                    blockers.len()
                ),
            ))
        }
        Err(nifelheim_core::CoreError::CheckBlocked(keys)) => {
            if ctx.json {
                print_json(&json!({"ok": false, "check_blockers": keys}));
            } else {
                keys.iter().for_each(|k| println!("check blocker {k}"));
            }
            Err(CliError::new(
                EXIT_INVALID_INPUT,
                "check_blocked",
                format!(
                    "{} check finding(s) block the export; release them with `check release` or pass --override-reason",
                    keys.len()
                ),
            ))
        }
        Err(e) => Err(e.into()),
    }
}

async fn timemap(ctx: &Ctx, a: BookTimemapArgs) -> Result<(), CliError> {
    let project = project_id(&a.project)?;
    let session = ctx.open_idle().await?;
    let r = session
        .core
        .audiobook_timemap_verify(project, &a.name)
        .await;
    session.shutdown().await;
    let check = r?;
    let ok = check.findings.is_empty();
    if ctx.json {
        print_json(&json!({"ok": ok, "timemap": check}));
    } else {
        println!(
            "timemap {} frames ({} ms), {} chapters, {} items",
            check.frames, check.duration_ms, check.chapters, check.items
        );
        for f in &check.findings {
            match f.at {
                Some(i) => println!("finding {} at {i}", f.code),
                None => println!("finding {}", f.code),
            }
        }
        if ok {
            println!("timemap consistent with the master");
        }
    }
    if ok {
        Ok(())
    } else {
        Err(CliError::new(
            EXIT_INVALID_INPUT,
            "timemap_inconsistent",
            format!("{} finding(s) in the time map", check.findings.len()),
        ))
    }
}

async fn role_sample(ctx: &Ctx, a: BookRoleSampleArgs) -> Result<(), CliError> {
    let (project, doc) = read_book(ctx, &a.book)?;
    check_user_path(&a.out, "output file")?;
    let session = ctx.open_with(a.engine, None).await?;
    let r = session
        .core
        .audiobook_role_sample(project, &doc, &a.role, a.text.as_deref())
        .await;
    session.shutdown().await;
    let audio = r?;
    let wav = nifelheim_audio::encode_wav(&audio)
        .map_err(|_| CliError::failure("audio_error", "the sample cannot be encoded"))?;
    crate::files::write_atomic(&a.out, "output file", &wav)?;
    let ms = audio.frames() * 1000 / u64::from(audio.sample_rate);
    if ctx.json {
        print_json(&json!({"ok": true, "role": a.role, "duration_ms": ms}));
    } else {
        println!("role {} sample {ms} ms written", a.role);
    }
    Ok(())
}

fn print_export(json_out: bool, rep: &ExportReport) {
    if json_out {
        print_json(&json!({"ok": true, "export": rep}));
        return;
    }
    let l = &rep.loudness;
    println!(
        "loudness {:.1} LUFS (target {:.1}), true peak {:.1} dBTP, gain {:+.1} dB, {}",
        l.after.integrated_lufs.unwrap_or(f64::NAN),
        l.target.integrated_lufs,
        l.after.true_peak_dbtp.unwrap_or(f64::NAN),
        l.gain_db,
        if l.within_target {
            "within target"
        } else {
            "OUTSIDE target"
        },
    );
    for f in &rep.files {
        println!(
            "{} {} {} bytes sha256 {}",
            f.kind, f.path, f.bytes, f.sha256
        );
    }
    if rep.ai_disclosure {
        println!("ai disclosure on");
    }
    if let Some(r) = &rep.override_reason {
        println!(
            "override {} blocker(s), logged ({} chars)",
            rep.overridden.len(),
            r.chars().count()
        );
    }
}

/// `audiobook peaks`: read only; output carries ids, lengths and envelope values (NFR-08).
async fn peaks(ctx: &Ctx, a: BookPeaksArgs) -> Result<(), CliError> {
    let (project, doc) = read_book(ctx, &a.book)?;
    let session = ctx.open_idle().await?;
    let r = match &a.segment {
        Some(id) => session
            .core
            .audiobook_segment_peaks(project, &doc, id, a.version)
            .await
            .map(|p| (Some(p), Vec::new())),
        None => session
            .core
            .audiobook_peaks_overview(project, &doc)
            .await
            .map(|o| (None, o)),
    };
    session.shutdown().await;
    let (one, all) = r?;
    if ctx.json {
        match one {
            Some(p) => print_json(&json!({"ok": true, "segment": a.segment, "peaks": p})),
            None => print_json(&json!({"ok": true, "segments": all})),
        }
        return Ok(());
    }
    if let Some(p) = one {
        println!(
            "{} windowMs={} sampleRate={} durationMs={}",
            a.segment.as_deref().unwrap_or("-"),
            p.window_ms,
            p.sample_rate,
            p.duration_ms
        );
        println!(
            "{}",
            p.values
                .iter()
                .map(u8::to_string)
                .collect::<Vec<_>>()
                .join(" ")
        );
    }
    for e in &all {
        println!(
            "{} versions={} selected={} windows={}",
            e.segment,
            e.versions.len(),
            e.selected.map_or_else(|| "-".to_owned(), |v| v.to_string()),
            e.peaks.as_ref().map_or(0, |p| p.values.len())
        );
    }
    Ok(())
}

/// `audiobook anomalies`: read only; ids, positions and measured values, no text (NFR-08).
async fn anomalies(ctx: &Ctx, a: BookAnomaliesArgs) -> Result<(), CliError> {
    let (project, doc) = read_book(ctx, &a.book)?;
    let mut p = nifelheim_core::audiobook::AnomalyParams::default();
    if let Some(v) = a.level_jump_db {
        p.level_jump_db = v;
    }
    if let Some(v) = a.dropout_ms {
        p.dropout_ms = v;
    }
    if let Some(v) = a.dropout_long_ms {
        p.dropout_long_ms = v;
    }
    if let Some(v) = a.edge_silence_ms {
        p.edge_silence_ms = v;
    }
    if let Some(v) = a.silence_peak {
        p.silence_peak = v;
    }
    if let Some(v) = a.flat_cv {
        p.flat_cv = v;
    }
    if let Some(v) = a.pause_cv {
        p.pause_cv = v;
    }
    let session = ctx.open_idle().await?;
    let r = session
        .core
        .audiobook_anomalies(project, &doc, p.clone())
        .await;
    session.shutdown().await;
    let found = r?;
    if ctx.json {
        print_json(&json!({"ok": true, "params": p, "anomalies": found}));
        return Ok(());
    }
    for x in &found {
        println!(
            "{:?} {} {} {} {}..{} value={} threshold={} {}{}",
            x.severity,
            x.code,
            x.chapter,
            x.segment.as_deref().unwrap_or("-"),
            x.start_ms.map_or_else(|| "-".to_owned(), |v| v.to_string()),
            x.end_ms.map_or_else(|| "-".to_owned(), |v| v.to_string()),
            x.value,
            x.threshold,
            x.unit,
            if x.heuristic { " heuristic" } else { "" }
        );
    }
    println!("anomalies {}", found.len());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A catalogue with one recognizer and one speech model, each a single file `payload`.
    async fn catalogue(payload: &[u8]) -> Registry {
        let t = tempfile::tempdir().unwrap();
        let f = t.path().join("f");
        std::fs::write(&f, payload).unwrap();
        let sha = nifelheim_models::sha256_file(&f).await.unwrap();
        let manifest = |id: &str, repo: &str, cap: &str| {
            Manifest::from_json(&format!(
                r#"{{"schema_version":1,"id":"{id}","variant":"base","quantization":"f16",
                "display_name":"{id}","source_repo":"{repo}",
                "revision":"{rev}","files":[{{"path":"m.bin","size_bytes":{len},"sha256":"{sha}"}}],
                "size_bytes":null,"license":{{"spdx":"MIT","notice":"test"}},
                "commercial_status":"allowed","languages":["de"],"capabilities":["{cap}"],
                "peak_ram_mb":100,"runtime":{{"name":"test","tested_version":"1"}},"min_macos":null}}"#,
                rev = "a".repeat(40),
                len = payload.len(),
            ))
            .unwrap()
        };
        Registry::from_manifests(vec![
            manifest("tts-model", "test/tts", "tts"),
            manifest("whisper-other", "test/whisper-other", "asr"),
            manifest(WHISPER_DEFAULT, "test/whisper", "asr"),
        ])
        .unwrap()
    }

    fn install(data_dir: &Path, registry: &Registry, id: &str, payload: &[u8]) -> PathBuf {
        let cache = ModelCache::new(data_dir.join(nifelheim_core::MODELS_DIR));
        let m = registry.get(id).unwrap();
        let path = cache.file_path(m, &m.files[0]);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, payload).unwrap();
        path
    }

    #[tokio::test]
    async fn default_asr_model_is_none_without_an_installed_recognizer() {
        let t = tempfile::tempdir().unwrap();
        let r = catalogue(b"weights").await;
        assert_eq!(default_asr_model(t.path(), &r).await, None);
        // A speech model is never taken as a recognizer.
        install(t.path(), &r, "tts-model", b"weights");
        assert_eq!(default_asr_model(t.path(), &r).await, None);
    }

    #[tokio::test]
    async fn default_asr_model_prefers_large_v3_turbo() {
        let t = tempfile::tempdir().unwrap();
        let r = catalogue(b"weights").await;
        install(t.path(), &r, "whisper-other", b"weights");
        let other = default_asr_model(t.path(), &r).await;
        assert!(
            other
                .unwrap()
                .starts_with(t.path().join("models/test--whisper-other"))
        );
        let turbo = install(t.path(), &r, WHISPER_DEFAULT, b"weights");
        assert_eq!(default_asr_model(t.path(), &r).await, Some(turbo));
    }

    #[tokio::test]
    async fn a_damaged_recognizer_file_is_never_used() {
        let t = tempfile::tempdir().unwrap();
        let r = catalogue(b"weights").await;
        install(t.path(), &r, WHISPER_DEFAULT, b"tampered");
        assert_eq!(default_asr_model(t.path(), &r).await, None);
    }
}
