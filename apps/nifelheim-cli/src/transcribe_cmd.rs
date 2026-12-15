//! `nifelheim transcribe`: recognize, correct, export subtitles, hand over to a timeline. Works on
//! single files and needs no data directory or core. Output carries counts, times and codes,
//! never transcript text (NFR-08).

use std::path::Path;

use nifelheim_project::sha256_hex;
use nifelheim_transcribe::{
    EditCode, EditError, FrameRate, LanguageChoice, MAX_TRANSCRIPT_BYTES, SourceKind, SpeakerTurn,
    SubtitleFormat, TimelineError, TimelineHandoff, TranscribeError, TranscriptDoc,
    assign_speakers, check_cues, export_subtitles, extract_audio, parse_srt, parse_vtt,
    transcribe_doc, wav_duration_ms,
};
use serde_json::{Value, json};

use crate::{
    audiobook_cmd::{asr_from, read_limited},
    cli::{
        DiarizeArgs, EditArgs, EditOp, ExtractArgs, HandoffArgs, SourceKindArg, SubtitleArgs,
        TranscribeCommand, TranscribeRunArgs,
    },
    ctx::check_user_path,
    error::{CliError, EXIT_INVALID_INPUT},
    files,
    fmt::print_json,
};

fn transcribe_err(e: &TranscribeError) -> CliError {
    let exit = if e.retryable() {
        crate::error::EXIT_FAILURE
    } else {
        EXIT_INVALID_INPUT
    };
    CliError::new(
        exit,
        e.code().to_owned(),
        format!("transcribe: {}", e.code()),
    )
}

fn edit_err(e: EditError) -> CliError {
    CliError::new(
        EXIT_INVALID_INPUT,
        e.0.as_str(),
        format!("edit refused: {}", e.0.as_str()),
    )
}

fn load(path: &Path) -> Result<TranscriptDoc, CliError> {
    let bytes = read_limited(path, MAX_TRANSCRIPT_BYTES, "transcript file")?;
    TranscriptDoc::parse(&bytes).map_err(|e| {
        CliError::new(
            EXIT_INVALID_INPUT,
            e.0.as_str(),
            format!("transcript file: {}", e.0.as_str()),
        )
    })
}

fn save(path: &Path, doc: &TranscriptDoc) -> Result<(), CliError> {
    files::write_atomic(path, "transcript file", &doc.to_json())
}

fn print_ok(json_out: bool, value: Value, text: impl FnOnce()) {
    if json_out {
        let mut v = json!({"ok": true});
        if let (Some(o), Value::Object(extra)) = (v.as_object_mut(), value) {
            o.extend(extra);
        }
        print_json(&v);
    } else {
        text();
    }
}

pub async fn run(cmd: TranscribeCommand, json_out: bool) -> Result<(), CliError> {
    match cmd {
        TranscribeCommand::Run(a) => recognize(a, json_out).await,
        TranscribeCommand::Extract(a) => extract(a, json_out),
        TranscribeCommand::Show { file } => show(&file, json_out),
        TranscribeCommand::Check { file } => check(&file, json_out),
        TranscribeCommand::Edit(a) => edit(a, json_out),
        TranscribeCommand::Srt(a) => subtitles(a, SubtitleFormat::Srt, json_out),
        TranscribeCommand::Vtt(a) => subtitles(a, SubtitleFormat::Vtt, json_out),
        TranscribeCommand::Handoff(a) => handoff(a, json_out),
        TranscribeCommand::Diarize(a) => diarize(a, json_out),
    }
}

async fn recognize(a: TranscribeRunArgs, json_out: bool) -> Result<(), CliError> {
    check_user_path(&a.audio, "audio file")?;
    check_user_path(&a.out, "transcript file")?;
    let language = LanguageChoice::parse(&a.language).map_err(|e| transcribe_err(&e))?;
    let asr = asr_from(a.asr_fake.as_deref(), a.asr_model.as_deref(), &a.asr_binary)?
        .ok_or_else(|| CliError::invalid("a recognizer is needed: pass --asr-model <ggml file>"))?;
    let duration_ms = match a.duration_ms {
        Some(d) => d,
        None => wav_duration_ms(&a.audio).map_err(|_| {
            CliError::invalid("pass --duration-ms for audio that is not a WAV file")
        })?,
    };
    let (doc, adjusted) = transcribe_doc(&asr, a.audio.clone(), duration_ms, &language)
        .await
        .map_err(|e| transcribe_err(&e))?;
    save(&a.out, &doc)?;
    print_ok(
        json_out,
        json!({
            "language": doc.language(),
            "detectedLanguage": doc.detected_language,
            "durationMs": doc.duration_ms,
            "segments": doc.segments.len(),
            "adjusted": adjusted,
        }),
        || {
            println!(
                "language {} segments {} duration {} ms adjusted {adjusted}",
                doc.language(),
                doc.segments.len(),
                doc.duration_ms
            );
        },
    );
    Ok(())
}

fn extract(a: ExtractArgs, json_out: bool) -> Result<(), CliError> {
    check_user_path(&a.video, "video file")?;
    check_user_path(&a.out, "audio file")?;
    let got = extract_audio(&a.video, &a.out).map_err(|e| transcribe_err(&e))?;
    print_ok(json_out, json!({"durationMs": got.duration_ms}), || {
        println!("extracted {} ms", got.duration_ms);
    });
    Ok(())
}

fn show(file: &Path, json_out: bool) -> Result<(), CliError> {
    let doc = load(file)?;
    let segments: Vec<Value> = doc
        .segments
        .iter()
        .enumerate()
        .map(|(i, s)| {
            json!({"index": i + 1, "startMs": s.start_ms, "endMs": s.end_ms,
                   "speaker": s.speaker, "chars": s.text.chars().count()})
        })
        .collect();
    print_ok(
        json_out,
        json!({
            "language": doc.language(), "detectedLanguage": doc.detected_language,
            "languageOverride": doc.language_override, "durationMs": doc.duration_ms,
            "revision": doc.revision, "speakers": doc.speakers(), "segments": segments,
        }),
        || {
            println!(
                "language {} (detected {})",
                doc.language(),
                doc.detected_language
            );
            println!("revision {} duration {} ms", doc.revision, doc.duration_ms);
            for s in &segments {
                println!(
                    "{} {}-{} ms speaker={} chars={}",
                    s["index"],
                    s["startMs"],
                    s["endMs"],
                    s["speaker"].as_str().unwrap_or("-"),
                    s["chars"]
                );
            }
        },
    );
    Ok(())
}

fn check(file: &Path, json_out: bool) -> Result<(), CliError> {
    check_user_path(file, "transcript file")?;
    // A broken file is read raw, so that every finding is listed, not only the first.
    let bytes = read_limited(file, MAX_TRANSCRIPT_BYTES, "transcript file")?;
    let value: Value = serde_json::from_slice(&bytes)
        .map_err(|_| CliError::invalid("transcript file: not valid JSON"))?;
    let doc: TranscriptDoc = serde_json::from_value(value)
        .map_err(|_| CliError::invalid("transcript file: not a transcript"))?;
    let findings = doc.validate();
    if json_out {
        print_json(&json!({"ok": findings.is_empty(), "findings": findings}));
    } else if findings.is_empty() {
        println!("ok");
    } else {
        for f in &findings {
            match f.segment {
                Some(i) => println!("finding {} segment {}", f.code.as_str(), i + 1),
                None => println!("finding {}", f.code.as_str()),
            }
        }
    }
    if findings.is_empty() {
        Ok(())
    } else {
        Err(CliError::new(
            EXIT_INVALID_INPUT,
            "transcript_findings",
            format!("{} finding(s)", findings.len()),
        ))
    }
}

fn index(n: usize) -> Result<usize, CliError> {
    n.checked_sub(1)
        .ok_or_else(|| edit_err(EditError(EditCode::IndexOutOfRange)))
}

fn edit(a: EditArgs, json_out: bool) -> Result<(), CliError> {
    let mut doc = load(&a.file)?;
    match &a.op {
        EditOp::Text { index: i, text } => doc.set_text(index(*i)?, text),
        EditOp::Times {
            index: i,
            start_ms,
            end_ms,
        } => doc.set_times(index(*i)?, *start_ms, *end_ms),
        EditOp::Split {
            index: i,
            at_ms,
            text_a,
            text_b,
        } => doc.split(index(*i)?, *at_ms, text_a, text_b),
        EditOp::Merge { index: i } => doc.merge(index(*i)?),
        EditOp::Delete { index: i } => doc.delete(index(*i)?),
        EditOp::Insert {
            start_ms,
            end_ms,
            text,
        } => doc.insert(*start_ms, *end_ms, text).map(|_| ()),
        EditOp::Speaker { index: i, name } => doc.set_speaker(index(*i)?, name.as_deref()),
        EditOp::RenameSpeaker { from, to } => doc.rename_speaker(from, to).map(|_| ()),
        EditOp::Language { code } => doc.set_language_override(code.as_deref()),
    }
    .map_err(edit_err)?;
    save(&a.file, &doc)?;
    print_ok(
        json_out,
        json!({"revision": doc.revision, "segments": doc.segments.len()}),
        || println!("revision {} segments {}", doc.revision, doc.segments.len()),
    );
    Ok(())
}

fn subtitles(a: SubtitleArgs, format: SubtitleFormat, json_out: bool) -> Result<(), CliError> {
    let doc = load(&a.file)?;
    let text = export_subtitles(&doc, format).map_err(|e| {
        CliError::new(
            EXIT_INVALID_INPUT,
            "invalid_transcript",
            format!("subtitles: {e}"),
        )
    })?;
    // Read the file back with the independent parser before writing it (ASR-03).
    let cues = match format {
        SubtitleFormat::Srt => parse_srt(&text),
        SubtitleFormat::Vtt => parse_vtt(&text),
    }
    .map_err(|_| CliError::failure("subtitle_invalid", "subtitles: written file does not parse"))?;
    if cues.len() != doc.segments.len() || !check_cues(&cues, doc.duration_ms).is_empty() {
        return Err(CliError::failure(
            "subtitle_invalid",
            "subtitles: written file failed the read-back check",
        ));
    }
    files::write_atomic(&a.out, "subtitle file", text.as_bytes())?;
    print_ok(
        json_out,
        json!({"format": format.extension(), "cues": cues.len(), "sha256": sha256_hex(text.as_bytes())}),
        || println!("{} cues written", cues.len()),
    );
    Ok(())
}

fn fps(s: &str) -> Result<FrameRate, CliError> {
    let bad = || CliError::invalid("--fps: use 25 or 30000/1001");
    let (n, d) = s.split_once('/').unwrap_or((s, "1"));
    FrameRate::new(n.parse().map_err(|_| bad())?, d.parse().map_err(|_| bad())?).map_err(|_| bad())
}

fn handoff(a: HandoffArgs, json_out: bool) -> Result<(), CliError> {
    check_user_path(&a.out, "hand-over file")?;
    let doc = load(&a.file)?;
    let sha = match &a.source {
        Some(p) => {
            check_user_path(p, "source file")?;
            let bytes =
                std::fs::read(p).map_err(|_| CliError::invalid("source file: cannot read"))?;
            Some(sha256_hex(&bytes))
        }
        None => None,
    };
    let kind = match a.kind {
        SourceKindArg::Audio => SourceKind::Audio,
        SourceKindArg::Video => SourceKind::Video,
    };
    let to_err = |e: TimelineError| {
        CliError::new(
            EXIT_INVALID_INPUT,
            "timeline_invalid",
            format!("hand-over: {e}"),
        )
    };
    let mut h = TimelineHandoff::from_doc(&doc, kind, sha).map_err(to_err)?;
    if let Some(f) = &a.fps {
        h = h.with_frames(fps(f)?).map_err(to_err)?;
    }
    files::write_atomic(&a.out, "hand-over file", &h.to_json())?;
    print_ok(
        json_out,
        json!({"cues": h.cues.len(), "frames": h.frame_rate.is_some()}),
        || {
            println!("{} cues written", h.cues.len());
        },
    );
    Ok(())
}

fn diarize(a: DiarizeArgs, json_out: bool) -> Result<(), CliError> {
    let mut doc = load(&a.file)?;
    let bytes = read_limited(&a.turns, 8 << 20, "turns file")?;
    let turns: Vec<SpeakerTurn> =
        serde_json::from_slice(&bytes).map_err(|_| CliError::invalid("turns file: invalid"))?;
    let assigned = assign_speakers(&mut doc, &turns);
    if let Some(f) = doc.validate().first() {
        return Err(edit_err(EditError(f.code)));
    }
    save(&a.file, &doc)?;
    print_ok(
        json_out,
        json!({"assigned": assigned, "speakers": doc.speakers()}),
        || println!("assigned {assigned} of {} segments", doc.segments.len()),
    );
    Ok(())
}
