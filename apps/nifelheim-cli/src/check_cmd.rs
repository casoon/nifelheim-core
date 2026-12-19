//! `nifelheim check`: the book checks of ADR 0028. Output carries rule ids, scopes and numbers,
//! never manuscript text or paths (NFR-08).

use nifelheim_audio::{LoudnessTarget, decode_wav};
use nifelheim_core::{
    Actor,
    audiobook::{CheckReport, CheckRequest},
};
use nifelheim_quality::{
    AudioCheck, CheckFinding, CheckProfile, Genre, Narration, Skipped, Span, check_onml,
};
use serde_json::json;

use crate::{
    audiobook_cmd::{Asr, asr_from, default_asr_model, montage, project_id, read_limited},
    cli::{
        BookArgs, CheckAudioArgs, CheckBookArgs, CheckCommand, CheckOnmlArgs, CheckProfileOpts,
        CheckReleaseArgs, GenreArg,
    },
    ctx::{Ctx, check_user_path},
    error::{CliError, EXIT_INVALID_INPUT},
    fmt::print_json,
    onml_cmd,
};

const MAX_WAV_BYTES: u64 = 2 << 30;
const MAX_PROFILE_BYTES: u64 = nifelheim_quality::MAX_PROFILE_BYTES as u64;

fn genre_of(g: GenreArg) -> Genre {
    match g {
        GenreArg::Reading => Genre::Reading,
        GenreArg::Drama => Genre::Drama,
    }
}

fn overlay(opts: &CheckProfileOpts) -> Result<Vec<String>, CliError> {
    let Some(path) = &opts.profile else {
        return Ok(Vec::new());
    };
    let bytes = read_limited(path, MAX_PROFILE_BYTES, "profile")?;
    String::from_utf8(bytes)
        .map(|t| vec![t])
        .map_err(|_| CliError::invalid("profile: not UTF-8"))
}

fn load_profile(opts: &CheckProfileOpts, default_genre: Genre) -> Result<CheckProfile, CliError> {
    let layers = overlay(opts)?;
    let refs: Vec<&str> = layers.iter().map(String::as_str).collect();
    CheckProfile::load(&refs, opts.genre.map_or(default_genre, genre_of)).map_err(|e| {
        CliError::new(
            EXIT_INVALID_INPUT,
            e.code().to_owned(),
            format!("profile: {e}"),
        )
    })
}

/// `check onml` and `check audio`: single files, no data directory, no core.
pub fn standalone(command: CheckCommand, json_out: bool) -> Result<(), CliError> {
    match command {
        CheckCommand::Onml(a) => onml(&a, json_out),
        CheckCommand::Audio(a) => audio(&a, json_out),
        _ => unreachable!("handled by the caller"),
    }
}

fn onml(a: &CheckOnmlArgs, json_out: bool) -> Result<(), CliError> {
    check_user_path(&a.file, "onml file")?;
    let doc = onml_cmd::load(&a.file, json_out)?;
    // Without a casting a document is read as one narrator's, unless the genre says drama.
    let profile = load_profile(&a.profile, Genre::Reading)?;
    let narration = match profile.genre {
        Genre::Reading => Narration::AllRoles,
        Genre::Drama => Narration::ProfileRoles,
    };
    let findings = check_onml(&doc, &profile, narration);
    print_findings(
        json_out,
        &profile,
        &findings,
        &[],
        json!({"onml": true}),
        &[],
    )
}

fn audio(a: &CheckAudioArgs, json_out: bool) -> Result<(), CliError> {
    check_user_path(&a.file, "audio file")?;
    let meta =
        std::fs::metadata(&a.file).map_err(|_| CliError::invalid("audio file: unreadable"))?;
    if !meta.is_file() || meta.len() > MAX_WAV_BYTES {
        return Err(CliError::invalid("audio file: not a usable file"));
    }
    let bytes = std::fs::read(&a.file).map_err(|_| CliError::invalid("audio file: unreadable"))?;
    let buffer =
        decode_wav(&bytes).map_err(|_| CliError::invalid("audio file: not a supported WAV"))?;
    drop(bytes);
    let profile = load_profile(&a.profile, Genre::Reading)?;
    let target = AudioCheck::profile_target(&profile);
    let mut check = AudioCheck::new(&profile, target, false);
    let span = Span {
        role: "file".into(),
        segment: "file".into(),
        start_frame: 0,
        end_frame: buffer.frames(),
        words: 0,
    };
    check
        .add_scope("file", &buffer, &[span])
        .map_err(|_| CliError::failure("audio_error", "the audio cannot be analysed"))?;
    let report = check.finish();
    let extra = json!({"scopes": report.scopes, "roles": report.roles, "book": report.book});
    print_findings(
        json_out,
        &profile,
        &report.findings,
        &report.skipped,
        extra,
        &[],
    )
}

fn print_findings(
    json_out: bool,
    profile: &CheckProfile,
    findings: &[CheckFinding],
    skipped: &[Skipped],
    extra: serde_json::Value,
    summary: &[String],
) -> Result<(), CliError> {
    let blocking = findings.iter().filter(|f| f.blocks()).count();
    if json_out {
        let mut out = json!({
            "ok": blocking == 0,
            "passed": blocking == 0,
            "profile": {"name": profile.name, "version": profile.version, "genre": profile.genre},
            "findings": findings,
            "skipped": skipped,
            "blocking": blocking,
        });
        if let (Some(o), Some(e)) = (out.as_object_mut(), extra.as_object()) {
            o.extend(e.clone());
        }
        print_json(&out);
    } else {
        println!(
            "profile {} v{} ({})",
            profile.name, profile.version, profile.genre
        );
        summary.iter().for_each(|l| println!("{l}"));
        print_lines(findings, skipped);
        println!(
            "{}",
            if blocking == 0 {
                "passed".to_owned()
            } else {
                format!("blocked: {blocking} error finding(s)")
            }
        );
    }
    if blocking == 0 {
        Ok(())
    } else {
        Err(CliError::new(
            EXIT_INVALID_INPUT,
            "check_failed",
            format!("{blocking} error finding(s) are not released"),
        ))
    }
}

fn print_lines(findings: &[CheckFinding], skipped: &[Skipped]) {
    let mut sorted: Vec<&CheckFinding> = findings.iter().collect();
    sorted.sort_by_key(|f| std::cmp::Reverse(f.severity));
    for f in sorted {
        let num = |v: Option<f64>| v.map_or("-".to_owned(), |v| format!("{v}"));
        println!(
            "{} {} {}{} value {} limit {} ({:?})",
            f.severity.as_str(),
            f.rule,
            f.scope,
            if f.released { " released" } else { "" },
            num(f.value),
            num(f.limit),
            f.source,
        );
    }
    for s in skipped {
        println!(
            "skipped {}{} {}",
            s.rules.join(","),
            s.scope.as_ref().map_or(String::new(), |c| format!(" {c}")),
            s.reason
        );
    }
}

fn load_doc(
    ctx: &Ctx,
    book: &BookArgs,
) -> Result<(nifelheim_domain::ProjectId, nifelheim_onml::Document), CliError> {
    check_user_path(&book.onml, "onml file")?;
    Ok((
        project_id(&book.project)?,
        onml_cmd::load(&book.onml, ctx.json)?,
    ))
}

pub async fn run(ctx: &Ctx, command: CheckCommand) -> Result<(), CliError> {
    match command {
        CheckCommand::Book(a) => book(ctx, a).await,
        CheckCommand::Release(a) => release(ctx, a).await,
        CheckCommand::Releases(a) => {
            let project = project_id(&a.project)?;
            let session = ctx.open_idle().await?;
            let r = session.core.audiobook_check_releases(project).await;
            session.shutdown().await;
            let releases = r?;
            if ctx.json {
                print_json(&json!({"ok": true, "releases": releases}));
            } else {
                for r in &releases {
                    println!("release {} {} by {}", r.key, r.state, r.by);
                }
                println!("releases {}", releases.len());
            }
            Ok(())
        }
        CheckCommand::Onml(_) | CheckCommand::Audio(_) => unreachable!("handled in main"),
    }
}

async fn release(ctx: &Ctx, a: CheckReleaseArgs) -> Result<(), CliError> {
    let (project, doc) = load_doc(ctx, &a.book)?;
    let session = ctx.open_idle().await?;
    let r = session
        .core
        .audiobook_check_release(
            project,
            &doc,
            montage(a.chapter_gap_ms),
            &a.key,
            &a.reason,
            &Actor::human("cli"),
        )
        .await;
    session.shutdown().await;
    let release = r?;
    if ctx.json {
        print_json(&json!({"ok": true, "release": release}));
    } else {
        println!("released {} for state {}", release.key, release.state);
    }
    Ok(())
}

async fn book(ctx: &Ctx, a: CheckBookArgs) -> Result<(), CliError> {
    let (project, doc) = load_doc(ctx, &a.book)?;
    let overlays = overlay(&a.profile)?;
    // The recognizer: asked for with `--asr`, `--asr-model` or the hidden fake; the reason it
    // cannot run is reported, never silently dropped.
    let wants_asr = a.asr || a.asr_model.is_some() || a.asr_fake.is_some();
    let mut model = a.asr_model.clone();
    if wants_asr && model.is_none() && a.asr_fake.is_none() {
        model = default_asr_model(&ctx.data_dir, &ctx.registry).await;
    }
    let recognizer: Option<Asr> = if wants_asr {
        asr_from(a.asr_fake.as_deref(), model.as_deref(), &a.asr_binary)?
    } else {
        None
    };
    let target = (a.lufs.is_some() || a.true_peak.is_some() || a.tolerance.is_some()).then(|| {
        let base = LoudnessTarget::default();
        LoudnessTarget {
            integrated_lufs: a.lufs.unwrap_or(base.integrated_lufs),
            true_peak_ceiling_dbtp: a.true_peak.unwrap_or(base.true_peak_ceiling_dbtp),
            tolerance_lu: a.tolerance.unwrap_or(base.tolerance_lu),
        }
    });
    let request = CheckRequest {
        montage: montage(a.chapter_gap_ms),
        genre: a.profile.genre.map(genre_of),
        overlays,
        target,
        asr_unavailable: (wants_asr && recognizer.is_none())
            .then(|| "no whisper.cpp model installed".to_owned()),
        ..CheckRequest::default()
    };
    let session = ctx.open_idle().await?;
    let r = match &recognizer {
        Some(asr) => {
            session
                .core
                .audiobook_check(project, &doc, &request, Some(asr))
                .await
        }
        None => {
            session
                .core
                .audiobook_check::<Asr>(project, &doc, &request, None)
                .await
        }
    };
    session.shutdown().await;
    let report = r?;
    print_report(ctx.json, &report)
}

fn print_report(json_out: bool, r: &CheckReport) -> Result<(), CliError> {
    if json_out {
        let mut v = serde_json::to_value(r).unwrap_or_default();
        if let Some(o) = v.as_object_mut() {
            o.insert("ok".into(), json!(r.passed));
        }
        print_json(&v);
    } else {
        println!(
            "profile {} v{} ({}; {})",
            r.profile.name,
            r.profile.version,
            r.profile.genre,
            r.profile.sources.join("+")
        );
        for s in &r.scopes {
            println!(
                "chapter {} {:.0} s{}",
                s.scope,
                s.seconds,
                if s.evaluated { "" } else { " (too short)" }
            );
        }
        for m in &r.roles {
            println!(
                "role {} {:.0} s{}{}",
                m.role,
                m.seconds,
                m.words_per_minute
                    .map_or(String::new(), |v| format!(", {v:.0} WPM")),
                m.melody_semitones
                    .map_or(String::new(), |v| format!(", melody {v:.1} st")),
            );
        }
        print_lines(&r.findings, &r.skipped);
        match r.transcript.status {
            "done" => println!(
                "transcript compared: {} segment(s), {} failed",
                r.transcript.checked, r.transcript.failed
            ),
            "skipped" => println!(
                "transcript SKIPPED: {}",
                r.transcript.reason.as_deref().unwrap_or("-")
            ),
            _ => println!("transcript not requested"),
        }
        println!(
            "{}",
            if r.passed {
                "passed".to_owned()
            } else {
                format!("blocked: {} error finding(s)", r.blocking)
            }
        );
    }
    if r.passed {
        Ok(())
    } else {
        Err(CliError::new(
            EXIT_INVALID_INPUT,
            "check_failed",
            format!("{} error finding(s) are not released", r.blocking),
        ))
    }
}
