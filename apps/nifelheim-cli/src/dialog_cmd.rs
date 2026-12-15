//! `nifelheim dialog`: the dialog script of a project, its Markdown form, render and mix. Thin
//! adapter over `nifelheim_core::dialog`. Output carries ids, codes, line numbers and counts,
//! never script text (NFR-08), except `dialog export` and `dialog onml`, whose purpose is to
//! write the text to a file or to stdout.

use nifelheim_audio::{MasterFormat, TrimPolicy};
use nifelheim_audiobook::dialog::MAX_DIALOG_BYTES;
use nifelheim_core::{
    CoreError,
    audiobook::MontageOptions,
    dialog::{DialogScript, Item, MixdownRequest, from_markdown},
};
use nifelheim_domain::ProjectId;
use serde_json::{Value, json};

use crate::{
    audiobook_cmd::{
        self, Source, plan_blocked, plan_json, print_plan, print_status, read_limited,
    },
    cli::{
        DialogCheckArgs, DialogCommand, DialogExportArgs, DialogImportArgs, DialogMixdownArgs,
        DialogOnmlArgs, DialogProject,
    },
    ctx::{Ctx, check_user_path},
    error::{CliError, EXIT_INVALID_INPUT},
    files,
    fmt::print_json,
};

fn project_id(p: &DialogProject) -> Result<ProjectId, CliError> {
    audiobook_cmd::project_id(&p.project)
}

fn read_markdown(path: &std::path::Path) -> Result<String, CliError> {
    let bytes = read_limited(path, MAX_DIALOG_BYTES, "dialog file")?;
    String::from_utf8(bytes).map_err(|_| CliError::invalid("dialog file: not valid UTF-8"))
}

pub async fn run(ctx: &Ctx, command: DialogCommand) -> Result<(), CliError> {
    match command {
        DialogCommand::Check(a) => check(ctx, a).await,
        DialogCommand::Import(a) => import(ctx, a).await,
        DialogCommand::Export(a) => export(ctx, a).await,
        DialogCommand::Show(p) => show(ctx, &p).await,
        DialogCommand::Onml(a) => onml(ctx, a).await,
        DialogCommand::Plan(p) => plan(ctx, &p).await,
        DialogCommand::Render(a) => {
            let project = project_id(&a.project)?;
            audiobook_cmd::render_with(ctx, &a.opts, Source::Dialog(project)).await
        }
        DialogCommand::Status(p) => {
            let project = project_id(&p)?;
            let session = ctx.open_idle().await?;
            let r = session
                .core
                .dialog_status(project, MontageOptions::default())
                .await;
            session.shutdown().await;
            print_status(ctx.json, &r?);
            Ok(())
        }
        DialogCommand::Mixdown(a) => mixdown(ctx, a).await,
    }
}

fn finding_json(source: &str, code: &str, at: Option<(&str, u64)>) -> Value {
    let mut v = json!({"source": source, "code": code});
    if let Some((k, n)) = at {
        v[k] = json!(n);
    }
    v
}

/// Counts of a script; no text.
fn summary(s: &DialogScript) -> Value {
    json!({
        "lines": s.lines().count(),
        "pauses": s.items.iter().filter(|i| matches!(i, Item::Pause { .. })).count(),
        "roles": s.roles(),
    })
}

async fn check(ctx: &Ctx, a: DialogCheckArgs) -> Result<(), CliError> {
    let mut findings: Vec<Value> = Vec::new();
    let mut summaries = serde_json::Map::new();
    if let Some(file) = &a.file {
        check_user_path(file, "dialog file")?;
        match from_markdown(&read_markdown(file)?) {
            Ok(script) => {
                findings.extend(script.validate().iter().map(|f| {
                    finding_json(
                        "file",
                        f.code.as_str(),
                        f.item.map(|i| ("item", i as u64 + 1)),
                    )
                }));
                summaries.insert("file".into(), summary(&script));
            }
            Err(e) => findings.push(finding_json(
                "file",
                e.code.as_str(),
                e.line.map(|l| ("line", u64::from(l))),
            )),
        }
    }
    if let Some(p) = &a.project {
        let project = audiobook_cmd::project_id(p)?;
        let session = ctx.open_idle().await?;
        let script = session.core.dialog(project).await;
        let plan = match &script {
            Ok(_) => Some(
                session
                    .core
                    .dialog_plan(project, MontageOptions::default())
                    .await,
            ),
            Err(_) => None,
        };
        session.shutdown().await;
        let script = script?;
        findings.extend(script.validate().iter().map(|f| {
            finding_json(
                "project",
                f.code.as_str(),
                f.item.map(|i| ("item", i as u64 + 1)),
            )
        }));
        summaries.insert("project".into(), summary(&script));
        if let Some(plan) = plan {
            findings.extend(
                plan?
                    .findings
                    .iter()
                    .map(|e| finding_json("casting", e.code.as_str(), None)),
            );
        }
    }
    if ctx.json {
        print_json(&json!({"ok": findings.is_empty(), "dialog": summaries, "findings": findings}));
    } else {
        for (k, v) in &summaries {
            println!("{k} lines {} pauses {}", v["lines"], v["pauses"]);
        }
        for f in &findings {
            let at = ["line", "item"]
                .iter()
                .find_map(|k| f.get(*k).map(|n| format!(" {k} {n}")))
                .unwrap_or_default();
            println!(
                "finding {} {}{at}",
                f["source"].as_str().unwrap_or(""),
                f["code"].as_str().unwrap_or("")
            );
        }
        if findings.is_empty() {
            println!("ok");
        }
    }
    if findings.is_empty() {
        Ok(())
    } else {
        Err(CliError::new(
            EXIT_INVALID_INPUT,
            "dialog_findings",
            format!("{} finding(s)", findings.len()),
        ))
    }
}

async fn import(ctx: &Ctx, a: DialogImportArgs) -> Result<(), CliError> {
    let project = project_id(&a.project)?;
    check_user_path(&a.file, "dialog file")?;
    let markdown = read_markdown(&a.file)?;
    let session = ctx.open_idle().await?;
    let r = session
        .core
        .import_dialog_markdown(project, &markdown)
        .await;
    session.shutdown().await;
    let r = match r {
        Ok(r) => r,
        Err(CoreError::Dialog(e)) => {
            let at = e.line.map(|l| format!(" (line {l})")).unwrap_or_default();
            return Err(CliError::new(
                EXIT_INVALID_INPUT,
                e.code.as_str(),
                format!("dialog is invalid: {}{at}", e.code.as_str()),
            ));
        }
        Err(e) => return Err(e.into()),
    };
    if ctx.json {
        print_json(&json!({"ok": true, "import": r}));
    } else {
        println!(
            "lines {} pauses {} roles {} kept {} new {} removed {}",
            r.lines, r.pauses, r.roles, r.kept_ids, r.new_ids, r.removed
        );
    }
    Ok(())
}

async fn export(ctx: &Ctx, a: DialogExportArgs) -> Result<(), CliError> {
    let project = project_id(&a.project)?;
    let session = ctx.open_idle().await?;
    let md = session.core.dialog_markdown(project).await;
    session.shutdown().await;
    let md = md?;
    match &a.out {
        Some(out) => {
            files::write_atomic(out, "dialog file", md.as_bytes())?;
            if ctx.json {
                print_json(&json!({"ok": true, "bytes": md.len()}));
            } else {
                println!("written {} bytes", md.len());
            }
        }
        None if ctx.json => print_json(&json!({"ok": true, "markdown": md})),
        None => print!("{md}"),
    }
    Ok(())
}

async fn show(ctx: &Ctx, p: &DialogProject) -> Result<(), CliError> {
    let project = project_id(p)?;
    let session = ctx.open_idle().await?;
    let s = session.core.dialog(project).await;
    session.shutdown().await;
    let s = s?;
    let items: Vec<Value> = s
        .items
        .iter()
        .map(|i| match i {
            Item::Pause { ms } => json!({"kind": "pause", "ms": ms}),
            Item::Line(l) => json!({
                "kind": "line", "id": l.id, "role": l.role, "style": l.style,
                "gainDb": l.gain_db, "chars": l.text.chars().count(),
            }),
        })
        .collect();
    if ctx.json {
        print_json(&json!({"ok": true, "lang": s.lang, "roles": s.roles(), "items": items}));
    } else {
        println!("roles {}", s.roles().join(","));
        for i in &s.items {
            match i {
                Item::Pause { ms } => println!("pause {ms}ms"),
                Item::Line(l) => println!(
                    "{} {} style={} gain={} chars={}",
                    l.id,
                    l.role,
                    l.style.as_deref().unwrap_or("-"),
                    l.gain_db.map_or_else(|| "-".to_owned(), |g| g.to_string()),
                    l.text.chars().count()
                ),
            }
        }
    }
    Ok(())
}

async fn onml(ctx: &Ctx, a: DialogOnmlArgs) -> Result<(), CliError> {
    let project = project_id(&a.project)?;
    let session = ctx.open_idle().await?;
    let s = session.core.dialog(project).await;
    session.shutdown().await;
    let xml = nifelheim_onml::write(&s?.to_document());
    match &a.out {
        Some(out) => {
            files::write_atomic(out, "onml file", xml.as_bytes())?;
            if ctx.json {
                print_json(&json!({"ok": true, "bytes": xml.len()}));
            } else {
                println!("written {} bytes", xml.len());
            }
        }
        None => print!("{xml}"),
    }
    Ok(())
}

async fn plan(ctx: &Ctx, p: &DialogProject) -> Result<(), CliError> {
    let project = project_id(p)?;
    let session = ctx.open_idle().await?;
    let plan = session
        .core
        .dialog_plan(project, MontageOptions::default())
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

async fn mixdown(ctx: &Ctx, a: DialogMixdownArgs) -> Result<(), CliError> {
    let project = project_id(&a.project)?;
    let request = MixdownRequest {
        name: a.name.clone(),
        tracks: a.tracks,
        format: if a.float {
            MasterFormat::Float32
        } else {
            MasterFormat::Pcm16
        },
        trim: TrimPolicy::default(),
        montage: audiobook_cmd::montage(a.chapter_gap_ms),
        override_reason: a.override_reason.clone(),
    };
    let session = ctx.open_idle().await?;
    let r = session.core.dialog_mixdown(project, request).await;
    session.shutdown().await;
    match r {
        Ok(rep) => {
            if ctx.json {
                print_json(&json!({"ok": true, "mix": rep}));
            } else {
                println!(
                    "mix {} ms, {} line(s), mix id {}",
                    rep.duration_ms,
                    rep.placements.len(),
                    rep.mix_id
                );
                if rep.clipped_samples > 0 {
                    println!("clipped {} sample(s)", rep.clipped_samples);
                }
                for f in &rep.files {
                    println!(
                        "{} {} {} bytes sha256 {}",
                        f.kind, f.path, f.bytes, f.sha256
                    );
                }
                if let Some(r) = &rep.override_reason {
                    println!(
                        "override {} blocker(s), logged ({} chars)",
                        rep.overridden.len(),
                        r.chars().count()
                    );
                }
            }
            Ok(())
        }
        Err(CoreError::ExportBlocked(blockers)) => {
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
                    "{} line(s) block the mix; render them or pass --override-reason",
                    blockers.len()
                ),
            ))
        }
        Err(e) => Err(e.into()),
    }
}
