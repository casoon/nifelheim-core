//! `nifelheim voices ...`: thin adapter over the core voice library.
//!
//! Names, transcripts and paths appear in the output of the command that was asked for them,
//! never in errors or logs (NFR-08).

use nifelheim_audio::ReferenceQuality;
use std::collections::BTreeMap;

use nifelheim_core::{
    NewTtsJob,
    voices::{
        ConsentInput, DESIGN_SLOTS, DesignPreset, TranscriptSource, Voice, VoiceBlock, VoiceKind,
        VoiceReference,
    },
};
use nifelheim_domain::{AssetId, JobState, VoiceId};
use serde_json::{Value, json};

use crate::{
    cli::{
        VoiceConsentArgs, VoiceDesignCommand, VoiceDesignCreateArgs, VoiceDesignGenerateArgs,
        VoiceImportArgs, VoiceKindArg, VoiceTranscriptArgs, VoicesCommand,
    },
    ctx::{Ctx, check_user_path},
    error::{CliError, EXIT_INVALID_INPUT},
    fmt::print_json,
    speak::{default_project, read_limited},
};

fn voice_id(s: &str) -> Result<VoiceId, CliError> {
    s.parse().map_err(|_| CliError::invalid("invalid voice id"))
}

fn kind_name(k: VoiceKind) -> &'static str {
    match k {
        VoiceKind::Clone => "clone",
        VoiceKind::Design => "design",
    }
}

fn warnings_json(q: &ReferenceQuality) -> Value {
    Value::Array(
        q.warnings
            .iter()
            .map(|w| json!({"code": w.code(), "message": w.message()}))
            .collect(),
    )
}

fn reference_json(r: &VoiceReference) -> Value {
    json!({
        "id": r.id.to_string(),
        "sha256": r.sha256,
        "duration_ms": r.quality.duration_ms,
        "sample_rate": r.quality.sample_rate,
        "channels": r.quality.channels,
        "silence_ratio": r.quality.silence_ratio,
        "clipping_ratio": r.quality.clipping_ratio,
        "peak_dbfs": r.quality.peak_dbfs,
        "noise_floor_dbfs": r.quality.noise_floor_dbfs,
        "warnings": warnings_json(&r.quality),
        "transcript": r.transcript,
        "transcript_source": r.transcript_source,
    })
}

fn voice_json(v: &Voice) -> Value {
    let block = v.production_block();
    json!({
        "id": v.id.to_string(),
        "name": v.name,
        "kind": kind_name(v.kind),
        "locked": block.is_some(),
        "locked_reason": block.map(VoiceBlock::code),
        "references": v.references.iter().map(reference_json).collect::<Vec<_>>(),
        "consent": v.consent.as_ref().map(|c| json!({
            "subject": c.subject, "origin": c.origin, "authorization": c.authorization,
        })),
        "representations": v.representations.iter().map(|r| r.model_id.clone()).collect::<Vec<_>>(),
        "design": v.design.as_ref().map(|d| json!({
            "preset": d.preset,
            "description": d.description,
            "style": d.style,
            "variants": d.variants.iter().map(|s| s.as_ref().map(|v| v.reference.to_string())).collect::<Vec<_>>(),
            "chosen": d.chosen.map(|c| c + 1),
        })),
    })
}

fn print_voice_text(v: &Voice) {
    let block = v.production_block();
    println!(
        "{}  {}  {}  {}",
        v.id,
        kind_name(v.kind),
        if block.is_some() { "locked" } else { "usable" },
        v.name
    );
    if let Some(b) = block {
        println!("  locked: {b}");
    }
    if let Some(c) = &v.consent {
        println!("  rights confirmed");
        for (label, note) in [
            ("subject", &c.subject),
            ("origin", &c.origin),
            ("authorization", &c.authorization),
        ] {
            if !note.is_empty() {
                println!("    {label}: {note}");
            }
        }
    }
    for r in &v.references {
        println!(
            "  reference {}  {:.1}s  {} Hz  transcript: {}",
            r.id,
            r.quality.duration_ms as f64 / 1000.0,
            r.quality.sample_rate,
            if r.transcript.is_some() { "yes" } else { "no" }
        );
        for w in &r.quality.warnings {
            println!("    warning {}: {}", w.code(), w.message());
        }
    }
    for rep in &v.representations {
        println!("  representation for {}", rep.model_id);
    }
    if let Some(d) = &v.design {
        let slots: Vec<_> = d
            .variants
            .iter()
            .enumerate()
            .map(|(i, s)| {
                let mark = if d.chosen == Some(i) { "*" } else { "" };
                format!(
                    "{}{mark}={}",
                    i + 1,
                    if s.is_some() { "filled" } else { "free" }
                )
            })
            .collect();
        println!("  design variants: {}", slots.join(" "));
    }
}

/// The confirmation: `--confirm`, or any of the optional notes (older scripts pass the three).
fn consent_from(
    confirm: bool,
    subject: &Option<String>,
    origin: &Option<String>,
    authorization: &Option<String>,
) -> Option<ConsentInput> {
    (confirm || subject.is_some() || origin.is_some() || authorization.is_some()).then(|| {
        ConsentInput {
            subject: subject.clone().unwrap_or_default(),
            origin: origin.clone().unwrap_or_default(),
            authorization: authorization.clone().unwrap_or_default(),
        }
    })
}

pub async fn run(ctx: &Ctx, command: VoicesCommand) -> Result<(), CliError> {
    // Generating variants runs a job and needs the chosen engine; everything else is idle.
    let command = match command {
        VoicesCommand::Design(VoiceDesignCommand::Generate(args)) => {
            return design_generate(ctx, args).await;
        }
        other => other,
    };
    let session = ctx.open_idle().await?;
    let core = &session.core;
    match command {
        VoicesCommand::List => {
            let voices = core.list_voices().await?;
            if ctx.json {
                print_json(
                    &json!({"ok": true, "voices": voices.iter().map(voice_json).collect::<Vec<_>>()}),
                );
            } else if voices.is_empty() {
                println!("no voice profiles");
            } else {
                voices.iter().for_each(print_voice_text);
            }
        }
        VoicesCommand::Import(args) => import(ctx, core, args).await?,
        VoicesCommand::ImportProfile { profile } => {
            check_user_path(&profile, "voice profile")?;
            let (voice, _) = core.import_portable_voice(&profile, None).await?;
            show_profile(ctx, core, &voice).await?;
        }
        VoicesCommand::Show { id } => {
            let voice = core.get_voice(voice_id(&id)?).await?;
            show_profile(ctx, core, &voice).await?;
        }
        VoicesCommand::Transcript(args) => transcript(ctx, core, args).await?,
        VoicesCommand::Consent(args) => consent(ctx, core, args).await?,
        VoicesCommand::Sound { id, sound } => {
            let id = voice_id(&id)?;
            let current = core.get_voice(id).await?.sound;
            let shown = match sound.apply(current) {
                Some(next) => core.set_voice_sound(id, next).await?.sound,
                None => current,
            };
            if ctx.json {
                print_json(&json!({"ok": true, "voice_id": id.to_string(), "sound": shown}));
            } else {
                println!("{id} {}", crate::cli::sound_text(shown.as_ref()));
            }
        }
        VoicesCommand::Delete { id } => {
            core.delete_voice(voice_id(&id)?).await?;
            if ctx.json {
                print_json(&json!({"ok": true, "deleted": id}));
            } else {
                println!("deleted {id}");
            }
        }
        VoicesCommand::Design(command) => design(ctx, core, command).await?,
        VoicesCommand::Check { id } => {
            let check = core.check_voice(voice_id(&id)?).await?;
            let blocked = check.blocked;
            if ctx.json {
                print_json(&json!({
                    "ok": blocked.is_none(),
                    "voice_id": check.voice_id.to_string(),
                    "locked": blocked.is_some(),
                    "locked_reason": blocked.map(VoiceBlock::code),
                    "references": check.references.iter().map(|r| json!({
                        "id": r.id.to_string(),
                        "intact": r.intact,
                        "warnings": r.quality.as_ref().map_or(json!([]), warnings_json),
                    })).collect::<Vec<_>>(),
                }));
            } else {
                for r in &check.references {
                    println!(
                        "reference {}: {}",
                        r.id,
                        if r.intact {
                            "intact"
                        } else {
                            "missing or changed"
                        }
                    );
                    for w in r.quality.iter().flat_map(|q| &q.warnings) {
                        println!("  warning {}: {}", w.code(), w.message());
                    }
                }
                match blocked {
                    Some(b) => println!("locked for production: {b}"),
                    None => println!("usable for production"),
                }
            }
            if let Some(b) = blocked {
                session.shutdown().await;
                return Err(CliError::new(
                    EXIT_INVALID_INPUT,
                    format!("voice_blocked_{}", b.code()),
                    format!("voice is blocked for production: {b}"),
                ));
            }
        }
    }
    session.shutdown().await;
    Ok(())
}

async fn show_profile(
    ctx: &Ctx,
    core: &nifelheim_core::Core<crate::engine::AnyEngine>,
    voice: &Voice,
) -> Result<(), CliError> {
    let info = core.portable_voice_info(voice.id).await?;
    if ctx.json {
        let mut v = voice_json(voice);
        if let Some(info) = info {
            v["portable"] = json!(info);
        }
        print_json(&json!({"ok":true,"voice":v}));
    } else {
        print_voice_text(voice);
        for r in &voice.references {
            if let Some(t) = &r.transcript {
                println!("  transcript {}: {t}", r.id);
            }
        }
        if let Some(info) = info {
            println!("  {} · {}", info.role, info.character);
            if let Some(sound) = info.sound {
                println!(
                    "  preview: {} LUFS ± {} LU, peak ≤ {} dBTP, floor ≤ {} dBFS",
                    sound.target_lufs,
                    sound.tolerance_lu,
                    sound.max_true_peak_dbtp,
                    sound.max_noise_floor_dbfs
                );
                for note in [Some(sound.recording), sound.direction, sound.role_direction]
                    .into_iter()
                    .flatten()
                {
                    println!("  {note}");
                }
            }
            for model in info.models {
                println!("  model: {model}  (nifelheim models install {model})");
            }
        }
    }
    Ok(())
}

async fn import(
    ctx: &Ctx,
    core: &nifelheim_core::Core<crate::engine::AnyEngine>,
    args: VoiceImportArgs,
) -> Result<(), CliError> {
    check_user_path(&args.wav, "reference file")?;
    let (voice, reference) = match (&args.voice, &args.name) {
        (Some(id), _) => core.add_voice_reference(voice_id(id)?, &args.wav).await?,
        (None, Some(name)) => {
            let kind = match args.kind {
                VoiceKindArg::Clone => VoiceKind::Clone,
                VoiceKindArg::Design => VoiceKind::Design,
            };
            core.import_voice(name, kind, &args.wav).await?
        }
        (None, None) => return Err(CliError::invalid("pass --name or --voice")),
    };
    let mut voice = voice;
    if let Some(text) = args.transcript {
        voice = core
            .set_voice_transcript(voice.id, reference, Some(text), TranscriptSource::Manual)
            .await?;
    }
    if let Some(input) = consent_from(
        args.confirm,
        &args.subject,
        &args.origin,
        &args.authorization,
    ) {
        voice = core.set_voice_consent(voice.id, input).await?;
    }
    let warnings = voice
        .reference(reference)
        .map(|r| warnings_json(&r.quality));
    if ctx.json {
        print_json(&json!({
            "ok": true,
            "voice": voice_json(&voice),
            "reference_id": reference.to_string(),
            "warnings": warnings,
        }));
    } else {
        println!("voice {}  reference {reference}", voice.id);
        if let Some(r) = voice.reference(reference) {
            for w in &r.quality.warnings {
                eprintln!("warning {}: {}", w.code(), w.message());
            }
        }
        match voice.production_block() {
            Some(b) => println!("locked for production: {b}"),
            None => println!("usable for production"),
        }
    }
    Ok(())
}

fn pick_reference(voice: &Voice, given: &Option<String>) -> Result<AssetId, CliError> {
    match given {
        Some(r) => r
            .parse()
            .map_err(|_| CliError::invalid("invalid reference id")),
        None if voice.references.len() == 1 => Ok(voice.references[0].id),
        None => Err(CliError::invalid(
            "pass --reference (the profile has several)",
        )),
    }
}

async fn transcript(
    ctx: &Ctx,
    core: &nifelheim_core::Core<crate::engine::AnyEngine>,
    args: VoiceTranscriptArgs,
) -> Result<(), CliError> {
    let voice = core.get_voice(voice_id(&args.id)?).await?;
    let reference = pick_reference(&voice, &args.reference)?;
    let (text, source) = match (&args.text, &args.file, args.clear) {
        (Some(t), _, _) => (Some(Some(t.clone())), TranscriptSource::Manual),
        (None, Some(f), _) => {
            check_user_path(f, "transcript file")?;
            let file = std::fs::File::open(f).map_err(|e| {
                CliError::invalid(format!("transcript file: cannot open ({:?})", e.kind()))
            })?;
            (Some(Some(read_limited(file)?)), TranscriptSource::Imported)
        }
        (None, None, true) => (Some(None), TranscriptSource::Manual),
        (None, None, false) => (None, TranscriptSource::Manual),
    };
    let voice = match text {
        Some(t) => {
            core.set_voice_transcript(voice.id, reference, t, source)
                .await?
        }
        None => voice,
    };
    let current = voice
        .reference(reference)
        .and_then(|r| r.transcript.clone());
    if ctx.json {
        print_json(
            &json!({"ok": true, "voice_id": voice.id.to_string(), "reference_id": reference.to_string(), "transcript": current}),
        );
    } else if let Some(t) = current {
        println!("{t}");
    } else {
        println!("no transcript");
    }
    Ok(())
}

async fn consent(
    ctx: &Ctx,
    core: &nifelheim_core::Core<crate::engine::AnyEngine>,
    args: VoiceConsentArgs,
) -> Result<(), CliError> {
    let id = voice_id(&args.id)?;
    let voice = if args.revoke {
        core.revoke_voice_consent(id).await?
    } else if let Some(input) = consent_from(
        args.confirm,
        &args.subject,
        &args.origin,
        &args.authorization,
    ) {
        core.set_voice_consent(id, input).await?
    } else {
        core.get_voice(id).await?
    };
    if ctx.json {
        print_json(&json!({"ok": true, "voice": voice_json(&voice)}));
    } else {
        print_voice_text(&voice);
    }
    Ok(())
}

fn print_design(ctx: &Ctx, voice: &Voice) {
    if ctx.json {
        print_json(&json!({"ok": true, "voice": voice_json(voice)}));
    } else {
        print_voice_text(voice);
    }
}

/// Slot as given on the command line (1-based) to the core's 0-based index.
fn slot_index(slot: usize) -> Result<usize, CliError> {
    match slot.checked_sub(1) {
        Some(i) if i < DESIGN_SLOTS => Ok(i),
        _ => Err(CliError::invalid(format!(
            "slot: expected 1 to {DESIGN_SLOTS}"
        ))),
    }
}

async fn design(
    ctx: &Ctx,
    core: &nifelheim_core::Core<crate::engine::AnyEngine>,
    command: VoiceDesignCommand,
) -> Result<(), CliError> {
    let voice = match command {
        VoiceDesignCommand::Create(args) => design_create(core, args).await?,
        VoiceDesignCommand::Choose { id, slot } => {
            core.choose_design_variant(voice_id(&id)?, slot_index(slot)?)
                .await?
        }
        VoiceDesignCommand::Save { id, name } => {
            core.save_design_variant_as_profile(voice_id(&id)?, &name)
                .await?
        }
        // Handled in `run` before the idle session is opened.
        VoiceDesignCommand::Generate(_) => return Ok(()),
    };
    print_design(ctx, &voice);
    Ok(())
}

async fn design_create(
    core: &nifelheim_core::Core<crate::engine::AnyEngine>,
    args: VoiceDesignCreateArgs,
) -> Result<Voice, CliError> {
    let preset = DesignPreset::parse(&args.preset).ok_or_else(|| CliError::invalid("preset"))?;
    let style = args
        .style
        .iter()
        .map(|entry| {
            entry
                .split_once('=')
                .map(|(k, v)| (k.trim().to_owned(), v.trim().to_owned()))
                .ok_or_else(|| CliError::invalid("style: expected KEY=VALUE"))
        })
        .collect::<Result<BTreeMap<_, _>, _>>()?;
    let mut voice = core
        .create_design_voice(&args.name, preset, &args.description, style)
        .await?;
    if let Some(input) = consent_from(
        args.confirm,
        &args.subject,
        &args.origin,
        &args.authorization,
    ) {
        voice = core.set_voice_consent(voice.id, input).await?;
    }
    Ok(voice)
}

/// Runs one TTS job with the design prompt (the core's rights and capability gates apply) and
/// stores each result in a free variant slot.
async fn design_generate(ctx: &Ctx, args: VoiceDesignGenerateArgs) -> Result<(), CliError> {
    ctx.registry
        .get(&args.model)
        .map_err(|_| CliError::invalid("unknown model id (see `nifelheim models list`)"))?;
    let id = voice_id(&args.id)?;
    let session = ctx.open_with(args.engine, None).await?;
    let result = generate_variants(ctx, &session.core, id, &args).await;
    session.shutdown().await;
    result
}

async fn generate_variants(
    ctx: &Ctx,
    core: &nifelheim_core::Core<crate::engine::AnyEngine>,
    id: VoiceId,
    args: &VoiceDesignGenerateArgs,
) -> Result<(), CliError> {
    let voice = core.get_voice(id).await?;
    let spec = voice
        .design
        .as_ref()
        .ok_or_else(|| CliError::invalid("not a design profile"))?;
    let free: Vec<usize> = spec
        .variants
        .iter()
        .enumerate()
        .filter_map(|(slot, v)| v.is_none().then_some(slot))
        .collect();
    if !free.is_empty() {
        let project = default_project(core).await?;
        let job = core
            .create_tts_job(NewTtsJob {
                project_id: project,
                model_id: args.model.clone(),
                segments: vec![args.text.clone(); free.len()],
                voice: Some(id),
                fixed_voice: None,
                output_dir: None,
            })
            .await?;
        core.start_job(job.id).await?;
        let job = core.wait_job(job.id).await?;
        if job.state != JobState::Completed {
            return Err(
                CliError::failure("design_job_stopped", "the design job did not complete")
                    .with_job(job.id),
            );
        }
        let root = core.open_project(project).await?.root;
        let mut assets = core.job_assets(job.id).await?;
        assets.sort_by(|a, b| a.rel_path.cmp(&b.rel_path));
        if assets.len() != free.len() {
            return Err(CliError::failure(
                "assets_incomplete",
                "confirmed assets are incomplete",
            ));
        }
        for (slot, asset) in free.into_iter().zip(assets) {
            core.fill_design_variant(id, slot, &root.join(asset.rel_path.as_str()))
                .await?;
        }
    }
    print_design(ctx, &core.get_voice(id).await?);
    Ok(())
}
