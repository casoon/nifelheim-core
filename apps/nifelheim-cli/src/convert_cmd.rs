//! `nifelheim convert`: the re-voicing workflow (transcription + new voice), the A/B pair and the
//! list of methods. Thin adapter over `nifelheim_core::convert`. Direct conversion is refused with
//! `vc_unsupported`. Output carries ids, hashes, counts and timings, never transcript text
//! (NFR-08).

use std::sync::atomic::Ordering;

use nifelheim_core::convert::{
    ConversionReport, Method, REDUB_NOTICE, RedubRequest, conversion_methods, write_ab,
};
use nifelheim_domain::VoiceId;
use nifelheim_transcribe::{MAX_TRANSCRIPT_BYTES, TranscriptDoc};
use serde_json::json;

use crate::{
    audiobook_cmd::read_limited,
    cli::{ConvertAbArgs, ConvertCommand, ConvertRunArgs, MethodArg},
    ctx::{Ctx, check_user_path},
    error::{CliError, EXIT_INVALID_INPUT},
    fmt::print_json,
};

pub async fn run(ctx: &Ctx, command: ConvertCommand) -> Result<(), CliError> {
    match command {
        ConvertCommand::Methods => {
            methods(ctx.json);
            Ok(())
        }
        ConvertCommand::Run(a) => convert(ctx, a).await,
        ConvertCommand::Ab(a) => ab(ctx.json, &a),
    }
}

fn methods(json_out: bool) {
    let all = conversion_methods();
    if json_out {
        print_json(&json!({"ok": true, "methods": all}));
        return;
    }
    for m in &all {
        println!(
            "{} {}{}",
            m.method.as_str(),
            if m.available {
                "available"
            } else {
                "unavailable"
            },
            m.reason.map(|r| format!(" ({r})")).unwrap_or_default()
        );
        if let Some(n) = &m.notice {
            println!("  notice {}: {}", n.code, n.text);
        }
    }
}

async fn convert(ctx: &Ctx, a: ConvertRunArgs) -> Result<(), CliError> {
    check_user_path(&a.source, "source file")?;
    let voice: VoiceId = a
        .voice
        .parse()
        .map_err(|_| CliError::invalid("invalid voice id"))?;
    let model = ctx.registry.get(&a.model)?.model_ref()?;
    if a.method == MethodArg::Direct {
        // No model has passed the gate: refused before anything is read or started.
        let session = ctx.open_idle().await?;
        let r = session.core.convert_direct(&model);
        session.shutdown().await;
        return match r {
            Ok(()) => Err(CliError::failure(
                "vc_unsupported",
                "direct conversion is not implemented",
            )),
            Err(e) => Err(CliError::from(e).with_hint(
                "use --method redub (transcription + re-voicing); direct conversion is not available yet (ADR 0011)",
            )),
        };
    }
    let out_dir = a
        .out
        .clone()
        .ok_or_else(|| CliError::invalid("--out is required"))?;
    check_user_path(&out_dir, "output directory")?;
    let transcript_path = a
        .transcript
        .as_ref()
        .ok_or_else(|| CliError::invalid("--transcript is required for redub"))?;
    check_user_path(transcript_path, "transcript file")?;
    if !a.accept_timing_notice {
        // The notice comes before anything is read or started (`VC-03`).
        if ctx.json {
            print_json(
                &json!({"ok": false, "notice": {"code": "timing_may_differ", "text": REDUB_NOTICE}}),
            );
        } else {
            println!("notice {REDUB_NOTICE}");
        }
        return Err(CliError::new(
            EXIT_INVALID_INPUT,
            "notice_required",
            "repeat with --accept-timing-notice to confirm the notice and start",
        ));
    }
    let bytes = read_limited(transcript_path, MAX_TRANSCRIPT_BYTES, "transcript file")?;
    let transcript = TranscriptDoc::parse(&bytes).map_err(|e| {
        CliError::new(
            EXIT_INVALID_INPUT,
            e.0.as_str(),
            format!("transcript file: {}", e.0.as_str()),
        )
    })?;
    let request = RedubRequest {
        source: a.source.clone(),
        transcript,
        voice,
        model,
        out_dir,
        accept_notice: true,
        trim: nifelheim_audio::TrimPolicy::default(),
        stop: Default::default(),
    };
    let stop = request.stop.clone();
    let watcher = tokio::spawn(async move {
        if tokio::signal::ctrl_c().await.is_ok() {
            stop.store(true, Ordering::SeqCst);
        }
    });
    let session = ctx.open_with(a.engine, None).await?;
    let r = session.core.convert_redub(request).await;
    session.shutdown().await;
    watcher.abort();
    print_report(ctx.json, &r?);
    Ok(())
}

fn print_report(json_out: bool, r: &ConversionReport) {
    if json_out {
        print_json(&json!({"ok": true, "conversion": r}));
        return;
    }
    println!("method {} (replacement workflow)", Method::Redub.as_str());
    println!("notice {} acknowledged", r.notice.code);
    println!(
        "source {} ms sha256 {} unchanged {}",
        r.source.duration_ms, r.source.sha256, r.source.unchanged
    );
    println!(
        "output {} ms sha256 {}",
        r.output.duration_ms, r.output.sha256
    );
    let t = &r.timing;
    println!(
        "timing: total {:+} ms, max start shift {} ms, max duration change {} ms, {} shifted of {}",
        t.total_delta_ms,
        t.max_abs_start_shift_ms,
        t.max_abs_duration_delta_ms,
        t.shifted_segments,
        t.segments.len()
    );
    for s in &t.segments {
        println!(
            "segment {} start {:+} ms duration {:+} ms",
            s.index + 1,
            s.start_shift_ms,
            s.duration_delta_ms
        );
    }
}

fn ab(json_out: bool, a: &ConvertAbArgs) -> Result<(), CliError> {
    for (p, what) in [
        (&a.source, "source file"),
        (&a.output, "output file"),
        (&a.out, "output directory"),
    ] {
        check_user_path(p, what)?;
    }
    let r = write_ab(&a.source, &a.output, a.at, a.window, &a.out)?;
    if json_out {
        print_json(&json!({"ok": true, "ab": r}));
    } else {
        let level =
            |v: Option<f64>| v.map_or_else(|| "silent".to_owned(), |x| format!("{x:.1} dBFS"));
        println!(
            "at {} ms window {} ms: A {}, B {}, gain B {:+.1} dB",
            r.at_ms,
            r.window_ms,
            level(r.levels.a_rms_dbfs),
            level(r.levels.b_rms_dbfs),
            r.levels.gain_b_db
        );
    }
    Ok(())
}
