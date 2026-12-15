//! `nifelheim production`: partial production of a book. Thin adapter over
//! `nifelheim_core::production` and `nifelheim_core::manuscript_update`. Output carries ids, codes,
//! percentages and hashes, not manuscript text (NFR-08), unless `--show-text` asks for it.

use std::{collections::BTreeSet, sync::atomic::Ordering};

use nifelheim_audio::TrimPolicy;
use nifelheim_audiobook::{ApproveScope, LockState, PartsFormat, Selector};
use nifelheim_core::{
    Actor,
    audiobook::{AwaitingModel, MontageOptions, RenderRequest, RetryPolicy, RunOptions},
    locks::LockScope,
    manuscript_update::UpdateOutcome,
    production::{ProductionFinding, ProductionRun},
};
use serde_json::{Value, json};

use crate::{
    audiobook_cmd::{Asr, asr_from, montage, plan_blocked, project_id},
    cli::{
        BookArgs, OnOff, ProdApproveArgs, ProdAuditArgs, ProdCheckArgs, ProdExportPartsArgs,
        ProdLockScopeArgs, ProdPassArgs, ProdPassesArgs, ProdPermissionArgs, ProdPreviewArgs,
        ProdRelockArgs, ProdRetryArgs, ProdRunArgs, ProdUnlockArgs, ProdUnlockLimitArgs,
        ProdUpdateArgs, ProductionCommand,
    },
    ctx::{Ctx, check_user_path},
    error::{CliError, EXIT_INVALID_INPUT},
    files,
    fmt::print_json,
    onml_cmd,
};

fn load(
    ctx: &Ctx,
    b: &BookArgs,
) -> Result<(nifelheim_domain::ProjectId, nifelheim_onml::Document), CliError> {
    check_user_path(&b.onml, "onml file")?;
    Ok((project_id(&b.project)?, onml_cmd::load(&b.onml, ctx.json)?))
}

fn findings_error(n: usize) -> CliError {
    CliError::new(EXIT_INVALID_INPUT, "findings", format!("{n} finding(s)"))
}

pub async fn run(ctx: &Ctx, command: ProductionCommand) -> Result<(), CliError> {
    match command {
        ProductionCommand::Status(b) => status(ctx, b).await,
        ProductionCommand::Passes(a) => passes(ctx, a).await,
        ProductionCommand::Run(a) => run_passes(ctx, a).await,
        ProductionCommand::Pause(a) => set_paused(ctx, a, true).await,
        ProductionCommand::Resume(a) => set_paused(ctx, a, false).await,
        ProductionCommand::Retry(a) => retry(ctx, a).await,
        ProductionCommand::Preview(a) => preview(ctx, a).await,
        ProductionCommand::Approve(a) => approve(ctx, a).await,
        ProductionCommand::ExportParts(a) => export_parts(ctx, a).await,
        ProductionCommand::Check(a) => check(ctx, a).await,
        ProductionCommand::NewId(b) => {
            let (project, doc) = load(ctx, &b)?;
            let session = ctx.open_idle().await?;
            let id = session.core.production_new_id(project, &doc).await;
            session.shutdown().await;
            let id = id?;
            if ctx.json {
                print_json(&json!({"ok": true, "id": id}));
            } else {
                println!("{id}");
            }
            Ok(())
        }
        ProductionCommand::Rebalance(b) => {
            let (project, doc) = load(ctx, &b)?;
            let session = ctx.open_idle().await?;
            let n = session
                .core
                .production_rebalance(project, &doc, MontageOptions::default())
                .await;
            session.shutdown().await;
            let n = n?;
            if ctx.json {
                print_json(&json!({"ok": true, "changed": n}));
            } else {
                println!("changed {n}");
            }
            Ok(())
        }
        ProductionCommand::UpdateManuscript(a) => update_manuscript(ctx, a).await,
        ProductionCommand::DownloadPermission(a) => permission(ctx, a).await,
        ProductionCommand::Locks(b) => locks(ctx, b).await,
        ProductionCommand::Unlock(a) => unlock(ctx, a).await,
        ProductionCommand::Relock(a) => relock(ctx, a).await,
        ProductionCommand::Audit(a) => audit(ctx, a).await,
        ProductionCommand::UnlockLimit(a) => unlock_limit(ctx, a).await,
    }
}

async fn status(ctx: &Ctx, b: BookArgs) -> Result<(), CliError> {
    let (project, doc) = load(ctx, &b)?;
    let session = ctx.open_idle().await?;
    let r: Result<_, CliError> = async {
        let m = MontageOptions::default();
        let st = session.core.production_status(project, &doc, m).await?;
        let awaiting = session.core.production_awaiting(project, &doc, m).await?;
        Ok((st, awaiting))
    }
    .await;
    session.shutdown().await;
    let (st, awaiting) = r?;
    if ctx.json {
        print_json(&json!({"ok": true, "status": st, "awaiting": awaiting}));
        return Ok(());
    }
    let w = &st.work;
    println!(
        "work rendered {:.1}% checked {:.1}% approved {:.1}%",
        w.rendered_pct, w.checked_pct, w.approved_pct
    );
    for (what, groups) in [
        ("chapter", &st.chapters),
        ("role", &st.roles),
        ("model", &st.models),
    ] {
        for g in groups {
            println!(
                "{what} {} rendered {:.1}% approved {:.1}%",
                g.id, g.progress.rendered_pct, g.progress.approved_pct
            );
        }
    }
    for p in &st.passes {
        println!(
            "pass {} {:?} rendered {:.1}%{}",
            p.id,
            p.state,
            p.progress.rendered_pct,
            p.awaiting_model
                .as_ref()
                .map_or(String::new(), |m| format!(" awaiting {m}"))
        );
    }
    for w in &awaiting {
        println!("{}", awaiting_line(&w.pass, &w.model));
    }
    println!(
        "export {}",
        if st.export_ready { "ready" } else { "closed" }
    );
    Ok(())
}

/// What a person needs to decide on a download: model, size, license, source, parts.
fn awaiting_line(pass: &str, a: &AwaitingModel) -> String {
    format!(
        "pass {pass} awaiting_model {} size {} license {} source {} parts {}",
        a.model,
        a.size_bytes
            .map_or_else(|| "unknown".to_owned(), |n| format!("{n} bytes")),
        a.license.as_deref().unwrap_or("unknown"),
        a.source,
        a.segments.len()
    )
}

async fn passes(ctx: &Ctx, a: ProdPassesArgs) -> Result<(), CliError> {
    let (project, doc) = load(ctx, &a.book)?;
    let session = ctx.open_idle().await?;
    let core = &session.core;
    let r: Result<_, CliError> = async {
        core.production_sync(project, &doc, MontageOptions::default())
            .await?;
        if let Some(id) = &a.add {
            let voices = a
                .voice
                .iter()
                .map(|v| v.parse().map_err(|_| CliError::invalid("invalid voice id")))
                .collect::<Result<Vec<_>, _>>()?;
            core.production_add_pass(
                project,
                id,
                Selector {
                    roles: a.role.clone(),
                    models: a.model.clone(),
                    voices,
                    chapters: a.chapter.clone(),
                    segments: a.segment.clone(),
                },
                a.by_voice,
            )
            .await?;
        }
        if let Some(id) = &a.remove {
            core.production_remove_pass(project, id).await?;
        }
        Ok(core.production_passes(project).await?)
    }
    .await;
    session.shutdown().await;
    let passes = r?;
    if ctx.json {
        print_json(&json!({"ok": true, "passes": passes}));
    } else {
        for p in &passes {
            println!(
                "{} runs={}{}{}",
                p.id,
                p.runs,
                if p.paused { " paused" } else { "" },
                p.awaiting_model
                    .as_ref()
                    .map_or(String::new(), |m| format!(" awaiting {m}"))
            );
        }
    }
    Ok(())
}

async fn run_passes(ctx: &Ctx, a: ProdRunArgs) -> Result<(), CliError> {
    let (project, doc) = load(ctx, &a.book)?;
    let o = &a.opts;
    if o.max_attempts == 0 || o.max_attempts > 20 {
        return Err(CliError::invalid("--max-attempts must be 1 to 20"));
    }
    let asr: Option<Asr> = asr_from(o.asr_fake.as_deref(), o.asr_model.as_deref(), &o.asr_binary)?;
    if asr.is_some() && !o.quality_check {
        return Err(CliError::invalid(
            "the transcript comparison needs --quality-check",
        ));
    }
    let request = RenderRequest {
        run: RunOptions {
            quality_check: o.quality_check,
            retry: RetryPolicy {
                max_attempts: o.max_attempts,
            },
            allow_replace: o.allow_replace.iter().cloned().collect::<BTreeSet<_>>(),
            rerender: o.rerender.iter().cloned().collect::<BTreeSet<_>>(),
            retry_failed: o.retry_failed,
        },
        montage: montage(o.chapter_gap_ms),
        allow_download: a.allow_download,
        actor: Actor::human("cli"),
        ..RenderRequest::default()
    };
    let stop = request.stop.clone();
    let watcher = tokio::spawn(async move {
        if tokio::signal::ctrl_c().await.is_ok() {
            stop.store(true, Ordering::SeqCst);
        }
    });
    let session = ctx.open_with(o.engine, None).await?;
    let out = session
        .core
        .production_run(project, &doc, &request, asr.as_ref(), a.pass.as_deref())
        .await;
    session.shutdown().await;
    watcher.abort();
    let out = out?;
    print_run(ctx.json, &out);
    if !out.plan.ready() {
        return plan_blocked(&out.plan);
    }
    for p in &out.passes {
        let Some(r) = &p.report else { continue };
        if let Some((_, code)) = &r.failed {
            return Err(CliError::failure(
                code.clone(),
                format!("pass {} stopped: {code}", p.pass),
            ));
        }
        if r.interrupted {
            return Err(CliError::new(
                crate::error::EXIT_INTERRUPTED,
                "interrupted",
                "run interrupted; run again to continue",
            ));
        }
    }
    if out.awaiting() {
        return Err(CliError::new(
            EXIT_INVALID_INPUT,
            "awaiting_model",
            "a model is not installed; nothing was downloaded. Run again with --allow-download or grant `production download-permission on`",
        ));
    }
    if out
        .passes
        .iter()
        .any(|p| p.report.as_ref().is_some_and(|r| !r.review.is_empty()))
    {
        return Err(CliError::new(
            EXIT_INVALID_INPUT,
            "quality_findings",
            "segments need review",
        ));
    }
    Ok(())
}

fn print_run(json_out: bool, out: &ProductionRun) {
    if json_out {
        let passes: Vec<Value> = out
            .passes
            .iter()
            .map(|p| {
                json!({
                    "pass": p.pass,
                    "report": p.report,
                    "awaiting": p.awaiting,
                })
            })
            .collect();
        print_json(&json!({
            "ok": !out.awaiting() && out.plan.ready(),
            "plan": {"speech_id": out.plan.speech_id, "montage_id": out.plan.montage_id, "findings": out.plan.findings},
            "passes": passes,
        }));
        return;
    }
    for p in &out.passes {
        if let Some(r) = &p.report {
            println!(
                "pass {} rendered {} reused {} held {} review {}",
                p.pass,
                r.rendered.len(),
                r.reused.len(),
                r.held.len(),
                r.review.len()
            );
        }
        for a in &p.awaiting {
            println!("{}", awaiting_line(&p.pass, a));
        }
    }
}

async fn set_paused(ctx: &Ctx, a: ProdPassArgs, paused: bool) -> Result<(), CliError> {
    let project = project_id(&a.project)?;
    let session = ctx.open_idle().await?;
    let r = session
        .core
        .production_set_paused(project, &a.pass, paused)
        .await;
    session.shutdown().await;
    r?;
    if ctx.json {
        print_json(&json!({"ok": true, "pass": a.pass, "paused": paused}));
    } else {
        println!("{} {}", a.pass, if paused { "paused" } else { "resumed" });
    }
    Ok(())
}

async fn retry(ctx: &Ctx, mut a: ProdRetryArgs) -> Result<(), CliError> {
    a.opts.retry_failed = true;
    run_passes(
        ctx,
        ProdRunArgs {
            book: a.book,
            opts: a.opts,
            pass: Some(a.pass),
            allow_download: a.allow_download,
        },
    )
    .await
}

async fn preview(ctx: &Ctx, a: ProdPreviewArgs) -> Result<(), CliError> {
    let (project, doc) = load(ctx, &a.book)?;
    check_user_path(&a.out, "output file")?;
    let session = ctx.open_idle().await?;
    let r = session
        .core
        .production_preview(
            project,
            &doc,
            &a.chapter,
            montage(a.chapter_gap_ms),
            TrimPolicy::default(),
        )
        .await;
    session.shutdown().await;
    let p = r?;
    let wav = nifelheim_audio::encode_wav(&p.audio)
        .map_err(|_| CliError::failure("audio_error", "the preview cannot be encoded"))?;
    files::write_atomic(&a.out, "output file", &wav)?;
    let rate = u64::from(p.audio.sample_rate);
    let ms = |frames: u64| frames * 1000 / rate;
    let gaps: Vec<Value> = p
        .gaps
        .iter()
        .map(|g| json!({"segment": g.segment, "start_ms": ms(g.start_frame), "duration_ms": ms(g.frames)}))
        .collect();
    if ctx.json {
        print_json(&json!({
            "ok": true,
            "chapter": a.chapter,
            "duration_ms": ms(p.audio.frames()),
            "gaps": gaps,
            "stale": p.stale,
        }));
    } else {
        println!(
            "chapter {} gaps {} stale {}",
            a.chapter,
            gaps.len(),
            p.stale.len()
        );
        for g in &p.gaps {
            println!(
                "gap {} at {} ms for {} ms",
                g.segment,
                ms(g.start_frame),
                ms(g.frames)
            );
        }
        for id in &p.stale {
            println!("stale {id}");
        }
    }
    Ok(())
}

async fn approve(ctx: &Ctx, a: ProdApproveArgs) -> Result<(), CliError> {
    let (project, doc) = load(ctx, &a.book)?;
    let scope = if a.all {
        ApproveScope::All
    } else if let Some(p) = &a.pass {
        ApproveScope::Pass(p.clone())
    } else if let Some(c) = &a.chapter {
        ApproveScope::Chapter(c.clone())
    } else if !a.segment.is_empty() {
        ApproveScope::Segments(a.segment.clone())
    } else {
        return Err(CliError::invalid(
            "name what to release: --segment, --chapter, --pass or --all",
        ));
    };
    let session = ctx.open_idle().await?;
    let out = session
        .core
        .production_approve(
            project,
            &doc,
            MontageOptions::default(),
            scope,
            &Actor::human(&a.by),
        )
        .await;
    session.shutdown().await;
    let out = out?;
    if ctx.json {
        print_json(&json!({
            "ok": out.refused.is_empty(),
            "approved": out.approved.iter().map(|(s, v)| json!({"segment": s, "version": v})).collect::<Vec<_>>(),
            "already": out.already,
            "refused": out.refused,
        }));
    } else {
        println!("approved {}", out.approved.len());
        println!("already {}", out.already.len());
        for r in &out.refused {
            println!("refused {} {}", r.segment, r.code);
        }
    }
    if out.refused.is_empty() {
        Ok(())
    } else {
        Err(findings_error(out.refused.len()))
    }
}

async fn export_parts(ctx: &Ctx, a: ProdExportPartsArgs) -> Result<(), CliError> {
    let (project, doc) = load(ctx, &a.book)?;
    check_user_path(&a.out, "output directory")?;
    let session = ctx.open_idle().await?;
    let r = session
        .core
        .production_export_parts(
            project,
            &doc,
            MontageOptions::default(),
            a.out.clone(),
            if a.wav {
                PartsFormat::Wav
            } else {
                PartsFormat::Native
            },
        )
        .await;
    session.shutdown().await;
    let file = r?;
    if ctx.json {
        print_json(&json!({"ok": true, "parts": file}));
    } else {
        println!(
            "parts {} ({} with audio)",
            file.parts.len(),
            file.parts.iter().filter(|p| p.file.is_some()).count()
        );
    }
    Ok(())
}

async fn check(ctx: &Ctx, a: ProdCheckArgs) -> Result<(), CliError> {
    let (project, doc) = load(ctx, &a.book)?;
    if let Some(p) = &a.parts {
        check_user_path(p, "parts directory")?;
    }
    let session = ctx.open_idle().await?;
    let r = session
        .core
        .production_check(project, &doc, MontageOptions::default(), a.parts.clone())
        .await;
    session.shutdown().await;
    let findings: Vec<ProductionFinding> = r?;
    if ctx.json {
        print_json(&json!({"ok": findings.is_empty(), "findings": findings}));
    } else {
        for f in &findings {
            println!(
                "finding {} {}{}{}",
                f.area,
                f.code,
                f.segment
                    .as_ref()
                    .map_or(String::new(), |s| format!(" segment={s}")),
                f.detail.as_ref().map_or(String::new(), |d| format!(" {d}"))
            );
        }
        if findings.is_empty() {
            println!("ok");
        }
    }
    if findings.is_empty() {
        Ok(())
    } else {
        Err(findings_error(findings.len()))
    }
}

fn preview_json(out: &UpdateOutcome, show_text: bool) -> Value {
    let mut v = serde_json::to_value(&out.preview).unwrap_or(Value::Null);
    let chars = |s: &str| s.chars().count();
    for (list, texts) in [
        ("changed", ["old_text", "new_text"].as_slice()),
        ("removed", &["old_text"]),
        ("added", &["text"]),
    ] {
        if let Some(items) = v.get_mut(list).and_then(Value::as_array_mut) {
            for item in items {
                let Some(obj) = item.as_object_mut() else {
                    continue;
                };
                for t in texts {
                    if let Some(Value::String(s)) = obj.get(*t).cloned() {
                        obj.insert(format!("{t}_chars"), json!(chars(&s)));
                        if !show_text {
                            obj.remove(*t);
                        }
                    }
                }
            }
        }
    }
    v
}

async fn update_manuscript(ctx: &Ctx, a: ProdUpdateArgs) -> Result<(), CliError> {
    let (project, doc) = load(ctx, &a.book)?;
    check_user_path(&a.manuscript, "manuscript file")?;
    if let Some(o) = &a.out {
        check_user_path(o, "output file")?;
        if std::fs::canonicalize(o).ok() == std::fs::canonicalize(&a.book.onml).ok() {
            return Err(CliError::invalid("--out must not be the input document"));
        }
    }
    let (format, bytes, _) = onml_cmd::read_manuscript(&a.manuscript)?;
    let session = ctx.open_idle().await?;
    let r = session
        .core
        .manuscript_update(
            project,
            &doc,
            format,
            bytes,
            a.apply.then(|| a.adopt.iter().cloned().collect()),
            &Actor::human("cli"),
        )
        .await;
    session.shutdown().await;
    let out = r?;
    if let (Some(new_doc), Some(path)) = (&out.document, &a.out) {
        files::write_atomic(path, "onml file", nifelheim_onml::write(new_doc).as_bytes())?;
    }
    let p = &out.preview;
    if ctx.json {
        print_json(&json!({
            "ok": out.refused.is_empty(),
            "applied": out.applied,
            "refused": out.refused,
            "findings": out.findings,
            "history": out.history,
            "preview": preview_json(&out, a.show_text),
        }));
    } else {
        println!("changed {}", p.changed.len());
        println!("removed {}", p.removed.len());
        println!("added {}", p.added.len());
        println!("renumbered {}", p.renumbered);
        if let Some(ms) = p.affected_audio_ms {
            println!("affected_audio_ms {ms}");
        }
        if let Some(ms) = p.estimated_revoice_ms {
            println!(
                "estimated_revoice_ms {ms} (pace of {} voiced characters)",
                p.estimate_basis_chars
            );
        }
        if p.coarse_diff {
            println!("coarse_diff (large rewrite: corrected blocks may show as removed and added)");
        }
        if let Some(b) = &p.bible {
            println!(
                "bible evidence_moved {} evidence_dropped {} figures_without_evidence {}",
                b.moved,
                b.dropped.len(),
                b.without_evidence.len()
            );
        }
        for c in &p.changed {
            println!(
                "changed {} chars {}->{}{}{}",
                c.element,
                c.old_text.chars().count(),
                c.new_text.chars().count(),
                if c.approved { " approved" } else { "" },
                if c.markup_dropped {
                    " markup_dropped"
                } else {
                    ""
                }
            );
        }
        for r in &p.removed {
            println!(
                "removed {}{}",
                r.element,
                if r.approved { " approved" } else { "" }
            );
        }
        for x in &p.added {
            println!(
                "added {} block {}{}",
                x.element,
                x.block,
                if x.new_chapter { " new_chapter" } else { "" }
            );
        }
        for id in &out.refused {
            println!("refused {id} (released: name it with --adopt)");
        }
        if out.applied {
            println!("applied; findings {}", out.findings);
        } else if !a.apply {
            println!("preview only; add --apply --out FILE to adopt");
        }
    }
    if out.refused.is_empty() {
        Ok(())
    } else {
        Err(CliError::new(
            EXIT_INVALID_INPUT,
            "approved_not_adopted",
            format!(
                "{} released part(s) change; adopt them explicitly with --adopt",
                out.refused.len()
            ),
        ))
    }
}

async fn permission(ctx: &Ctx, a: ProdPermissionArgs) -> Result<(), CliError> {
    let session = ctx.open_idle().await?;
    let core = &session.core;
    let source = core.model_source();
    let r = async {
        if let Some(s) = a.set {
            core.set_download_permission(&source, s == OnOff::On)
                .await?;
        }
        core.download_permitted(&source).await
    }
    .await;
    session.shutdown().await;
    let on = r?;
    if ctx.json {
        print_json(&json!({"ok": true, "source": source, "permitted": on}));
    } else {
        println!("{source} {}", if on { "on" } else { "off" });
    }
    Ok(())
}

fn lock_scope(a: &ProdLockScopeArgs) -> Result<LockScope, CliError> {
    if a.all {
        Ok(LockScope::All)
    } else if let Some(p) = &a.pass {
        Ok(LockScope::Pass(p.clone()))
    } else if let Some(c) = &a.chapter {
        Ok(LockScope::Chapter(c.clone()))
    } else if !a.segment.is_empty() {
        Ok(LockScope::Segments(a.segment.clone()))
    } else {
        Err(CliError::invalid(
            "name what to change: --segment, --chapter, --pass or --all",
        ))
    }
}

async fn locks(ctx: &Ctx, b: BookArgs) -> Result<(), CliError> {
    let (project, doc) = load(ctx, &b)?;
    let session = ctx.open_idle().await?;
    let r = session
        .core
        .production_locks(project, &doc, MontageOptions::default())
        .await;
    session.shutdown().await;
    let r = r?;
    if ctx.json {
        print_json(&json!({"ok": true, "locks": r}));
        return Ok(());
    }
    println!(
        "work {} locked {} unlocked {} open {} approved_affected {}",
        r.work.as_str(),
        r.locked,
        r.unlocked,
        r.open,
        r.approved_affected
    );
    for c in &r.chapters {
        println!(
            "chapter {} {} locked {} unlocked {} open {}",
            c.chapter,
            c.state.as_str(),
            c.locked,
            c.unlocked,
            c.open
        );
    }
    for p in r.parts.iter().filter(|p| p.state != LockState::Open) {
        println!("part {} {}", p.segment, p.state.as_str());
    }
    Ok(())
}

async fn unlock(ctx: &Ctx, a: ProdUnlockArgs) -> Result<(), CliError> {
    let (project, doc) = load(ctx, &a.book)?;
    let scope = lock_scope(&a.scope)?;
    let session = ctx.open_idle().await?;
    let r = session
        .core
        .production_unlock(
            project,
            &doc,
            MontageOptions::default(),
            scope,
            &Actor::human(&a.by),
            a.reason.as_deref().unwrap_or(""),
        )
        .await;
    session.shutdown().await;
    let r = r?;
    if ctx.json {
        print_json(
            &json!({"ok": true, "unlocked": r.unlocked, "already": r.already,
            "open": r.open, "unknown": r.unknown, "snapshot": r.snapshot}),
        );
    } else {
        println!("unlocked {}", r.unlocked.len());
        println!("already {}", r.already.len());
        println!("open {}", r.open.len());
        if let Some(s) = &r.snapshot {
            println!("snapshot {s}");
        }
    }
    Ok(())
}

async fn relock(ctx: &Ctx, a: ProdRelockArgs) -> Result<(), CliError> {
    let (project, doc) = load(ctx, &a.book)?;
    let scope = lock_scope(&a.scope)?;
    let session = ctx.open_idle().await?;
    let r = session
        .core
        .production_relock(
            project,
            &doc,
            MontageOptions::default(),
            scope,
            &Actor::human(&a.by),
        )
        .await;
    session.shutdown().await;
    let r = r?;
    if ctx.json {
        print_json(&json!({"ok": r.changed.is_empty(), "relocked": r.relocked,
            "already": r.already, "changed": r.changed, "unknown": r.unknown}));
    } else {
        println!("relocked {}", r.relocked.len());
        println!("already {}", r.already.len());
        for c in &r.changed {
            println!("changed {c}");
        }
    }
    if r.changed.is_empty() {
        Ok(())
    } else {
        Err(findings_error(r.changed.len()))
    }
}

async fn audit(ctx: &Ctx, a: ProdAuditArgs) -> Result<(), CliError> {
    let project = project_id(&a.project)?;
    let session = ctx.open_idle().await?;
    let r = session.core.production_audit(project).await;
    session.shutdown().await;
    let r = r?;
    if ctx.json {
        print_json(&json!({"ok": true, "entries": r}));
        return Ok(());
    }
    for e in &r {
        println!(
            "{} {} {:?} {} {}{}",
            e.at_ms,
            e.actor,
            e.action,
            e.scope,
            e.count,
            e.reason
                .as_ref()
                .map_or(String::new(), |r| format!(" reason {r:?}"))
        );
    }
    Ok(())
}

async fn unlock_limit(ctx: &Ctx, a: ProdUnlockLimitArgs) -> Result<(), CliError> {
    let session = ctx.open_idle().await?;
    let core = &session.core;
    let r = async {
        if let Some(n) = a.set {
            core.set_unlock_limit(n, &Actor::human("cli")).await?;
        }
        core.unlock_limit().await
    }
    .await;
    session.shutdown().await;
    let n = r?;
    if ctx.json {
        print_json(&json!({"ok": true, "per_hour": n}));
    } else {
        println!("{n} per client and hour");
    }
    Ok(())
}
