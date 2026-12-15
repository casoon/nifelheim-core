//! `nifelheim cast`: casting, capability check and operating modes of a project. Thin adapter
//! over `nifelheim_core::casting`. Output carries ids, codes and counts, never manuscript text
//! (NFR-08).

use std::collections::BTreeSet;

use nifelheim_core::casting::{
    CastPlan, Casting, Entry, Mode, Proposal, SourceClass, Target, UnsupportedStyle, Voicing,
};
use nifelheim_domain::{ProjectId, VoiceId};
use nifelheim_onml::Document;
use serde_json::{Value, json};

use crate::{
    cli::{
        CastArgs, CastAutoArgs, CastCommand, CastModeArg, CastOptionsArgs, SourceClassArg,
        UnsupportedStyleArg,
    },
    ctx::{Ctx, check_user_path},
    error::{CliError, EXIT_INVALID_INPUT},
    fmt::print_json,
    onml_cmd,
};

fn target(s: &str) -> Result<Target, CliError> {
    s.parse()
        .map_err(|_| CliError::invalid("invalid target (use `single` or `role:<id>`)"))
}

fn voice_id(s: &str) -> Result<VoiceId, CliError> {
    s.parse().map_err(|_| CliError::invalid("invalid voice id"))
}

fn class(c: SourceClassArg) -> SourceClass {
    match c {
        SourceClassArg::Headings => SourceClass::Headings,
        SourceClassArg::Directories => SourceClass::Directories,
        SourceClassArg::SpeakerLabels => SourceClass::SpeakerLabels,
        SourceClassArg::Directions => SourceClass::Directions,
    }
}

fn entry_text(e: &Entry) -> String {
    let mut out = e.code.as_str().to_owned();
    for (k, v) in [
        ("role", e.role.as_deref()),
        ("element", e.element.as_deref()),
        ("detail", e.detail.as_deref()),
    ] {
        if let Some(v) = v {
            out.push_str(&format!(" {k}={v}"));
        }
    }
    if let Some(v) = e.voice {
        out.push_str(&format!(" voice={v}"));
    }
    if let Some(n) = e.count {
        out.push_str(&format!(" count={n}"));
    }
    out
}

fn mode_name(m: Mode) -> &'static str {
    m.as_str()
}

fn print_casting(c: &Casting) {
    println!("revision {}", c.revision);
    println!("mode {}", mode_name(c.mode));
    match &c.model {
        Some(m) => println!("model {}@{} ({:?})", m.id(), m.revision(), m.variant()),
        None => println!("model -"),
    }
    for (role, rm) in &c.role_models {
        if let Some(m) = &rm.model {
            println!("roleModel {role} {}@{}", m.id(), m.revision());
        }
        if let Some(p) = &rm.preset {
            println!("rolePreset {role} {p}");
        }
    }
    println!(
        "unsupportedStyle {}",
        match c.unsupported_style {
            UnsupportedStyle::Review => "review",
            UnsupportedStyle::Fallback => "fallback",
        }
    );
    let pin = |t: &Target| {
        c.pin_of(t)
            .map_or(String::new(), |p| format!(" pinned r{}", p.revision))
    };
    match c.single_voice {
        Some(v) => println!("single {v}{}", pin(&Target::Single)),
        None => println!("single -"),
    }
    for (role, v) in &c.voices {
        println!("role:{role} {v}{}", pin(&Target::Role(role.clone())));
    }
    for class in SourceClass::ALL {
        println!(
            "{} {}",
            class.as_str(),
            match c.audibility.get(class) {
                Voicing::Audible => "audible",
                Voicing::Muted => "muted",
            }
        );
    }
    for n in &c.notes {
        println!(
            "note {} target={} candidates={}",
            n.code.as_str(),
            n.target,
            n.candidates.len()
        );
    }
}

fn plan_json(plan: &CastPlan) -> Value {
    json!({
        "render_ready": plan.render_ready(),
        "findings": plan.findings,
        "review": plan.review,
        "locked_styles": plan.locked_styles,
    })
}

fn parse_suggestion(s: &str) -> Result<Proposal, CliError> {
    let (t, voices) = s
        .split_once('=')
        .ok_or_else(|| CliError::invalid("suggestion must be TARGET=VOICE[,VOICE...]"))?;
    Ok(Proposal {
        target: target(t)?,
        voices: voices
            .split(',')
            .filter(|v| !v.is_empty())
            .map(voice_id)
            .collect::<Result<_, _>>()?,
    })
}

fn blocked(plan: &CastPlan) -> Result<(), CliError> {
    if plan.findings.is_empty() {
        Ok(())
    } else {
        Err(CliError::new(
            EXIT_INVALID_INPUT,
            "casting_findings",
            format!("{} casting finding(s)", plan.findings.len()),
        ))
    }
}

pub async fn run(ctx: &Ctx, args: CastArgs) -> Result<(), CliError> {
    let project: ProjectId = args
        .project
        .parse()
        .map_err(|_| CliError::invalid("invalid project id"))?;
    let load_doc = || -> Result<Document, CliError> {
        let path = args
            .onml
            .as_deref()
            .ok_or_else(|| CliError::invalid("this command needs --onml <FILE>"))?;
        check_user_path(path, "onml file")?;
        onml_cmd::load(path, ctx.json)
    };
    // Parse and read before the core is opened: a bad argument must not take the data lock.
    let doc = match &args.command {
        CastCommand::Show
        | CastCommand::Mode { .. }
        | CastCommand::Options(_)
        | CastCommand::Pin { .. }
        | CastCommand::Sound { .. }
        | CastCommand::Set { clear: true, .. } => None,
        _ => Some(load_doc()?),
    };
    let session = ctx.open_idle().await?;
    let core = &session.core;
    let result = run_command(ctx, core, project, args.command, doc.as_ref()).await;
    session.shutdown().await;
    result
}

async fn run_command(
    ctx: &Ctx,
    core: &nifelheim_core::Core<crate::engine::AnyEngine>,
    project: ProjectId,
    command: CastCommand,
    doc: Option<&Document>,
) -> Result<(), CliError> {
    let need = || doc.ok_or_else(|| CliError::invalid("this command needs --onml <FILE>"));
    match command {
        CastCommand::Show => {
            let c = core.casting(project).await?;
            if ctx.json {
                print_json(&json!({"ok": true, "casting": c}));
            } else {
                print_casting(&c);
            }
        }
        CastCommand::Set {
            target: t,
            voice,
            clear,
        } => {
            let t = target(&t)?;
            let c = if clear {
                core.unassign_casting_voice(project, t.clone()).await?
            } else {
                let voice = voice_id(voice.as_deref().unwrap_or_default())?;
                core.assign_casting_voice(project, need()?, t.clone(), voice)
                    .await?
            };
            if ctx.json {
                print_json(&json!({"ok": true, "target": t.to_string(), "revision": c.revision}));
            } else {
                println!("{} revision {}", t, c.revision);
            }
        }
        CastCommand::Mode { mode } => {
            let mode = match mode {
                CastModeArg::SingleNarrator => Mode::SingleNarrator,
                CastModeArg::Ensemble => Mode::Ensemble,
            };
            let c = core.set_casting_mode(project, mode).await?;
            if ctx.json {
                print_json(&json!({"ok": true, "mode": mode_name(c.mode), "revision": c.revision}));
            } else {
                println!("mode {}", mode_name(c.mode));
            }
        }
        CastCommand::Options(o) => options(ctx, core, project, o).await?,
        CastCommand::Check => {
            let plan = core.check_casting(project, need()?).await?;
            if ctx.json {
                print_json(&json!({"ok": plan.render_ready(), "check": plan_json(&plan)}));
            } else {
                plan.findings
                    .iter()
                    .for_each(|e| println!("finding {}", entry_text(e)));
                plan.review
                    .iter()
                    .for_each(|e| println!("review {}", entry_text(e)));
                if plan.render_ready() {
                    println!("ready");
                }
            }
            blocked(&plan)?;
        }
        CastCommand::Plan => {
            let plan = core.check_casting(project, need()?).await?;
            if ctx.json {
                print_json(&json!({
                    "ok": plan.render_ready(),
                    "segments": plan.segments,
                    "check": plan_json(&plan),
                }));
            } else {
                for s in &plan.segments {
                    println!(
                        "{} role={} voice={} style={} speech={} transition={}",
                        s.id,
                        s.role,
                        s.voice.map_or_else(|| "-".into(), |v| v.to_string()),
                        s.style.style,
                        &s.fingerprint.speech[..12],
                        &s.fingerprint.transition[..12],
                    );
                }
            }
        }
        CastCommand::Auto(a) => auto(ctx, core, project, a, need()?).await?,
        CastCommand::Sound { target: t, sound } => {
            let t = target(&t)?;
            let current = core.casting(project).await?.sound_for(&t).copied();
            let shown = match sound.apply(current) {
                Some(next) => core
                    .set_casting_role_sound(project, t.clone(), next)
                    .await?
                    .sound_for(&t)
                    .copied(),
                None => current,
            };
            if ctx.json {
                print_json(&json!({"ok": true, "target": t.to_string(), "sound": shown}));
            } else {
                println!("{t} {}", crate::cli::sound_text(shown.as_ref()));
            }
        }
        CastCommand::Pin { target: t, release } => {
            let t = target(&t)?;
            let c = core.pin_casting(project, t.clone(), !release).await?;
            if ctx.json {
                print_json(
                    &json!({"ok": true, "target": t.to_string(), "pinned": !release, "revision": c.revision}),
                );
            } else {
                println!("{} {}", t, if release { "released" } else { "pinned" });
            }
        }
        CastCommand::Review => {
            let plan = core.check_casting(project, need()?).await?;
            if ctx.json {
                print_json(&json!({"ok": true, "review": plan_json(&plan)}));
            } else {
                plan.findings
                    .iter()
                    .for_each(|e| println!("finding {}", entry_text(e)));
                plan.review
                    .iter()
                    .for_each(|e| println!("review {}", entry_text(e)));
                if plan.findings.is_empty() && plan.review.is_empty() {
                    println!("nothing to review");
                }
            }
        }
    }
    Ok(())
}

async fn options(
    ctx: &Ctx,
    core: &nifelheim_core::Core<crate::engine::AnyEngine>,
    project: ProjectId,
    o: CastOptionsArgs,
) -> Result<(), CliError> {
    if let Some(id) = &o.model {
        let model = ctx.registry.get(id)?.model_ref()?;
        core.set_casting_model(project, Some(model)).await?;
    } else if o.no_model {
        core.set_casting_model(project, None).await?;
    }
    let pair = |s: &str| -> Result<(String, String), CliError> {
        s.split_once('=')
            .map(|(a, b)| (a.to_owned(), b.to_owned()))
            .ok_or_else(|| CliError::invalid("expected ROLE=VALUE"))
    };
    for spec in &o.role_model {
        let (role, id) = pair(spec)?;
        let model = ctx.registry.get(&id)?.model_ref()?;
        core.set_casting_role_model(project, &role, Some(model))
            .await?;
    }
    for role in &o.no_role_model {
        core.set_casting_role_model(project, role, None).await?;
    }
    for spec in &o.role_preset {
        let (role, name) = pair(spec)?;
        core.set_casting_role_preset(project, &role, Some(name))
            .await?;
    }
    for role in &o.no_role_preset {
        core.set_casting_role_preset(project, role, None).await?;
    }
    if let Some(p) = o.unsupported_style {
        core.set_casting_unsupported_style(
            project,
            match p {
                UnsupportedStyleArg::Review => UnsupportedStyle::Review,
                UnsupportedStyleArg::Fallback => UnsupportedStyle::Fallback,
            },
        )
        .await?;
    }
    for (classes, value) in [(&o.audible, Voicing::Audible), (&o.muted, Voicing::Muted)] {
        for c in classes {
            core.set_casting_voicing(project, class(*c), value).await?;
        }
    }
    let c = core.casting(project).await?;
    if ctx.json {
        print_json(&json!({"ok": true, "casting": c}));
    } else {
        print_casting(&c);
    }
    Ok(())
}

async fn auto(
    ctx: &Ctx,
    core: &nifelheim_core::Core<crate::engine::AnyEngine>,
    project: ProjectId,
    a: CastAutoArgs,
    doc: &Document,
) -> Result<(), CliError> {
    let proposals = if a.suggest.is_empty() {
        core.suggest_casting(project, doc).await?
    } else {
        a.suggest
            .iter()
            .map(|s| parse_suggestion(s))
            .collect::<Result<Vec<_>, _>>()?
    };
    let adopt: BTreeSet<Target> = a
        .adopt
        .iter()
        .map(|t| target(t))
        .collect::<Result<_, _>>()?;
    let (casting, out) = core.auto_cast(project, doc, proposals, adopt).await?;
    if ctx.json {
        print_json(&json!({"ok": true, "revision": casting.revision, "outcome": out}));
    } else {
        for (what, list) in [
            ("applied", &out.applied),
            ("adopted", &out.adopted),
            ("kept", &out.kept),
        ] {
            list.iter().for_each(|t| println!("{what} {t}"));
        }
        for n in &out.notes {
            println!(
                "note {} target={} candidates={}",
                n.code.as_str(),
                n.target,
                n.candidates.len()
            );
        }
    }
    Ok(())
}
