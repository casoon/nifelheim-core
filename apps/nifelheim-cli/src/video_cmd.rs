//! `nifelheim video`: probe, import, plan, conflicts, retime, edit, render, export and `speak`, a
//! thin adapter over `nifelheim-video`. A video project is a directory (`video.json`, speech
//! takes, subtitles). Output carries ids, times, counts and codes, never script text (NFR-08).
//! The speech engine is the mock engine or the isolated worker. The voice profile of a speaker
//! (id or exact name, checked for rights and model capability before any speech) is handed to
//! the engine; without one the model default speaks, or `--fixed-voice` of the model.

use std::{
    collections::{BTreeMap, BTreeSet},
    io::Read,
    path::{Path, PathBuf},
};

use nifelheim_audio::{AudioBuffer, ExportProfile, decode_wav, export_audio};
use nifelheim_core::voices::ProductionVoice;
use nifelheim_domain::{Capability, ErrorClass, JobId, ModelRef, SafePath};
use nifelheim_engine::{CancellationToken, Engine, GenerateRequest};
use nifelheim_transcribe::LanguageChoice;
use nifelheim_video::{
    AudioTargets, CodeMode, ExportTargets, MAX_SCRIPT_BYTES, MediaMeta, Mode, Notice, PROJECT_FILE,
    SpeakRequest, SpeakStatus, SpeakerProfile, SynthRequest, Synthesizer, TextOptions, VideoError,
    VideoProject, automatic, build_segments, codes, conflicts, export_languages, export_with,
    file_sha256, measure_rates, parse_script, probe, project_from_script, project_from_text,
    render_plan_with, render_takes, speak, underfilled,
};
use serde_json::{Value, json};

use crate::{
    audiobook_cmd::{asr_from, read_limited},
    cli::{
        EngineKind, SpeakSchemaArg, VideoAddTrackArgs, VideoAutoArgs, VideoCodeArg, VideoCommand,
        VideoConflictsArgs, VideoDubArgs, VideoEditArgs, VideoEditOp, VideoEngineArgs,
        VideoExportArgs, VideoImportArgs, VideoModeArg, VideoPlanArgs, VideoRateArgs,
        VideoRenderArgs, VideoRetimeArgs, VideoSpeakArgs, VideoTextArgs,
    },
    ctx::{Ctx, check_user_path},
    engine::{AnyEngine, spawn_worker},
    error::{CliError, EXIT_INVALID_INPUT},
    files,
    fmt::print_json,
};

/// Staging directory of the engines below the data directory (as the core's job runner).
const STAGING: &str = "staging";

/// The message of a video error: the code, where it happened (line or entry of the script, a
/// reason, the file) and, for a script without time marks, the way out.
fn video_message(e: &VideoError) -> String {
    let mut msg = format!("video: {}", e.code());
    if let Some(d) = e.detail() {
        let mut parts = Vec::new();
        if let Some(l) = d.line {
            parts.push(format!("line {l}"));
        }
        if let Some(n) = d.entry {
            parts.push(format!("entry {n}"));
        }
        if let Some(r) = &d.reason {
            parts.push(r.clone());
        }
        if !parts.is_empty() {
            msg.push_str(&format!(" ({})", parts.join(", ")));
        }
        if let Some(p) = &d.path {
            msg.push_str(&format!(": {}", p.display()));
        }
        if d.reason.as_deref() == Some("no_time_mark") {
            msg.push_str("; a script needs time marks like `[00:03.500 - 00:07.000] text`, for plain text use --text");
        }
    }
    msg
}

fn video_err(e: &VideoError) -> CliError {
    let exit = match e.class() {
        ErrorClass::InvalidInput | ErrorClass::UnsupportedCapability => EXIT_INVALID_INPUT,
        ErrorClass::ResourceExhausted => crate::error::EXIT_RESOURCES,
        ErrorClass::Cancelled => crate::error::EXIT_CANCELLED,
        ErrorClass::WorkerFailure => crate::error::EXIT_FAILURE,
    };
    CliError::new(exit, e.code().to_owned(), video_message(e))
}

fn ve(e: VideoError) -> CliError {
    video_err(&e)
}

fn load(dir: &Path) -> Result<VideoProject, CliError> {
    check_user_path(dir, "project directory")?;
    VideoProject::load(dir).map_err(|e| ve(e.with_path(dir)))
}

fn save(p: &VideoProject, dir: &Path) -> Result<(), CliError> {
    p.save(dir).map_err(|e| ve(e.with_path(dir)))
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

fn findings(code: &str, n: usize) -> CliError {
    CliError::new(EXIT_INVALID_INPUT, code, format!("{n} finding(s)"))
}

pub async fn run(ctx: &Ctx, cmd: VideoCommand) -> Result<(), CliError> {
    let j = ctx.json;
    match cmd {
        VideoCommand::Probe { video } => probe_cmd(&video, j),
        VideoCommand::Import(a) => import(a, j).await,
        VideoCommand::Show { dir } => show(&dir, j),
        VideoCommand::Plan(a) => plan(&a, j),
        VideoCommand::Conflicts(a) => conflicts_cmd(&a, j),
        VideoCommand::Retime(a) => retime(&a, j),
        VideoCommand::Edit(a) => edit(a, j),
        VideoCommand::Track(a) => add_track(&a, j),
        VideoCommand::Auto(a) => auto(ctx, a).await,
        VideoCommand::Open { dir, item } => open(&dir, &item, j),
        VideoCommand::Render(a) => render(ctx, a).await,
        VideoCommand::Export(a) => export_cmd(a, j),
        VideoCommand::Rate(a) => rate_cmd(a, j),
        VideoCommand::Speak(a) => speak_cmd(ctx, a).await,
        VideoCommand::Dub(a) => dub(ctx, a).await,
    }
}

fn probe_cmd(video: &Path, j: bool) -> Result<(), CliError> {
    check_user_path(video, "video file")?;
    let info = probe(video).map_err(ve)?;
    print_ok(j, json!({"media": info}), || {
        println!(
            "{:?} {} ms {}x{} audio streams {}",
            info.container,
            info.duration_ms,
            info.video.width,
            info.video.height,
            info.audio.len()
        );
    });
    Ok(())
}

fn read_script(path: &Path) -> Result<String, CliError> {
    read_text_file(path, "script file")
}

/// A UTF-8 text file; errors name the file.
fn read_text_file(path: &Path, what: &str) -> Result<String, CliError> {
    let named = |mut e: CliError| {
        e.message = format!("{} ({})", e.message, path.display());
        e
    };
    let bytes = read_limited(path, MAX_SCRIPT_BYTES as u64, what).map_err(named)?;
    String::from_utf8(bytes)
        .map_err(|_| named(CliError::invalid(format!("{what}: not valid UTF-8"))))
}

fn text_options(a: &VideoTextArgs) -> TextOptions {
    TextOptions {
        lead_in_ms: a.lead_in,
        tail_ms: a.tail,
        code: match a.code {
            VideoCodeArg::Skip => CodeMode::Skip,
            VideoCodeArg::Speak => CodeMode::Speak,
        },
    }
}

/// What an import with `--text` tells about the times it made up.
fn text_note(i: &nifelheim_video::TextImport) -> Value {
    json!({"timing": i.timing, "warnings": i.warnings})
}

fn print_text_note(i: &nifelheim_video::TextImport) {
    for w in &i.warnings {
        println!("warning {} {}", w.code, w.count);
    }
    println!("note {}", i.timing.hint);
}

/// The project of a video and its script, text or transcription: the shared part of `import`
/// and `dub`.
fn project_from_text_file(
    video: &Path,
    text: &Path,
    language: &str,
    speaker: &str,
    opts: &VideoTextArgs,
) -> Result<(VideoProject, nifelheim_video::TextImport), CliError> {
    check_user_path(text, "text file")?;
    let info = probe(video).map_err(|e| ve(e.with_path(video)))?;
    let media = MediaMeta::from_info(
        &info,
        Some(file_sha256(video).map_err(|e| ve(e.with_path(video)))?),
    );
    let (mut project, import) = project_from_text(
        media,
        language,
        &read_text_file(text, "text file")?,
        speaker,
        &text_options(opts),
    )
    .map_err(|e| ve(e.with_path(text)))?;
    project.source_path = Some(absolute(video)?);
    Ok((project, import))
}

fn absolute(path: &Path) -> Result<String, CliError> {
    std::path::absolute(path)
        .map(|p| p.to_string_lossy().into_owned())
        .map_err(|_| CliError::invalid("video file: invalid path"))
}

async fn import(a: VideoImportArgs, j: bool) -> Result<(), CliError> {
    check_user_path(&a.dir, "project directory")?;
    check_user_path(&a.video, "video file")?;
    if a.dir.join(PROJECT_FILE).exists() && !a.force {
        return Err(CliError::invalid(
            "project directory already holds a project; pass --force to replace it",
        ));
    }
    let mut text_import = None;
    let info = probe(&a.video).map_err(|e| ve(e.with_path(&a.video)))?;
    let media = MediaMeta::from_info(
        &info,
        Some(file_sha256(&a.video).map_err(|e| ve(e.with_path(&a.video)))?),
    );
    let mut project = if let Some(text) = &a.text {
        let (p, i) =
            project_from_text_file(&a.video, text, &a.language, &a.speaker, &a.text_options)?;
        text_import = Some(i);
        p
    } else if a.transcribe {
        let asr = asr_from(a.asr_fake.as_deref(), a.asr_model.as_deref(), &a.asr_binary)?
            .ok_or_else(|| {
                CliError::invalid("a recognizer is needed: pass --asr-model <ggml file>")
            })?;
        let language = LanguageChoice::parse(&a.language)
            .map_err(|e| CliError::invalid(format!("transcribe: {}", e.code())))?;
        let work = a.dir.join("work");
        std::fs::create_dir_all(&work)
            .map_err(|e| CliError::failure("io_error", format!("i/o error: {:?}", e.kind())))?;
        nifelheim_video::import_with_audio(&asr, &a.video, media, &work, &language, &a.speaker)
            .await
            .map_err(ve)?
    } else {
        let script = a
            .script
            .as_deref()
            .ok_or_else(|| CliError::invalid("a script is needed: pass --script <file>"))?;
        project_from_script(media, &a.language, &read_script(script)?, &a.speaker)
            .map_err(|e| ve(e.with_path(script)))?
    };
    project.source_path = Some(absolute(&a.video)?);
    save(&project, &a.dir)?;
    let t = &project.tracks[0];
    let mut doc = json!({
        "language": t.language, "segments": t.segments.len(),
        "durationMs": project.media.duration_ms, "audioStreams": project.media.audio_streams,
        "reviewItems": project.review.len(),
    });
    if let (Some(i), Some(o)) = (&text_import, doc.as_object_mut())
        && let Value::Object(extra) = text_note(i)
    {
        o.extend(extra);
    }
    print_ok(j, doc, || {
        println!(
            "language {} segments {} review items {}",
            t.language,
            t.segments.len(),
            project.review.len()
        );
        if let Some(i) = &text_import {
            print_text_note(i);
        }
    });
    Ok(())
}

fn show(dir: &Path, j: bool) -> Result<(), CliError> {
    let p = load(dir)?;
    let tracks: Vec<Value> = p
        .tracks
        .iter()
        .map(|t| {
            let segments: Vec<Value> = t
                .segments
                .iter()
                .map(|s| {
                    json!({
                        "id": s.id, "sceneId": s.scene_id, "speaker": s.speaker,
                        "startMs": s.start_ms, "targetEndMs": s.target_end_ms,
                        "pinned": s.pinned, "revision": s.revision,
                        "tempoPermille": s.retime.map(|r| r.tempo_permille),
                        "speech": s.valid_take(t).is_some(),
                    })
                })
                .collect();
            json!({"language": t.language, "speakers": t.speakers, "segments": segments})
        })
        .collect();
    print_ok(
        j,
        json!({
            "revision": p.revision, "mode": p.mode, "selection": p.selection,
            "durationMs": p.media.duration_ms, "audioStreams": p.media.audio_streams,
            "mix": p.settings.mix, "limits": p.settings.limits,
            "tracks": tracks, "review": p.review, "proposals": p.proposals.len(),
        }),
        || {
            println!("revision {} mode {:?}", p.revision, p.mode);
            for t in &p.tracks {
                println!("track {} segments {}", t.language, t.segments.len());
            }
            for r in &p.review {
                println!("review {} over {} ms", r.id, r.over_ms);
            }
        },
    );
    Ok(())
}

fn print_notice(n: &Notice) {
    println!(
        "notice {} {} {} speech {} ms window {} ms fills {} % (below {} %, {:?})",
        n.code,
        n.track,
        n.segment.as_deref().unwrap_or("video"),
        n.speech_ms,
        n.window_ms,
        n.fill_percent,
        n.threshold_percent,
        n.basis
    );
}

fn plan(a: &VideoPlanArgs, j: bool) -> Result<(), CliError> {
    let p = load(&a.dir)?;
    let plan = render_plan_with(&p, &a.track, a.underfill_threshold).map_err(ve)?;
    if j {
        print_json(&json!({"ok": plan.ready(), "plan": plan}));
    } else {
        println!(
            "plan {} fingerprint {}",
            plan.language,
            &plan.fingerprint[..12]
        );
        for b in &plan.blockers {
            println!("blocker {} {}", b.code, b.segment.as_deref().unwrap_or("-"));
        }
        plan.notices.iter().for_each(print_notice);
        if plan.ready() {
            println!("ready");
        }
    }
    if plan.ready() {
        Ok(())
    } else {
        Err(findings("plan_blocked", plan.blockers.len()))
    }
}

fn conflicts_cmd(a: &VideoConflictsArgs, j: bool) -> Result<(), CliError> {
    let p = load(&a.dir)?;
    let langs: Vec<String> = match &a.track {
        Some(t) => vec![t.clone()],
        None => p.tracks.iter().map(|t| t.language.clone()).collect(),
    };
    let mut all = Vec::new();
    let mut notices = Vec::new();
    for l in &langs {
        all.extend(conflicts(&p, l).map_err(ve)?);
        notices.extend(underfilled(&p, l, a.underfill_threshold).map_err(ve)?);
    }
    if j {
        print_json(&json!({"ok": all.is_empty(), "conflicts": all, "notices": notices}));
    } else {
        notices.iter().for_each(print_notice);
        if all.is_empty() {
            println!("ok");
        }
    }
    if !j && !all.is_empty() {
        for c in &all {
            println!(
                "conflict {} {} {} need {} ms budget {} ms over {} ms ({:?})",
                c.track,
                c.segment,
                c.kind.as_str(),
                c.need_ms,
                c.budget_ms,
                c.over_ms,
                c.basis
            );
        }
    }
    if all.is_empty() {
        Ok(())
    } else {
        Err(findings("conflicts", all.len()))
    }
}

fn retime(a: &VideoRetimeArgs, j: bool) -> Result<(), CliError> {
    let mut p = load(&a.dir)?;
    if a.undo {
        p.undo_retime(&a.track, &a.segment).map_err(ve)?;
        p.save(&a.dir).map_err(ve)?;
        print_ok(j, json!({"undone": true}), || {
            println!("retiming taken back")
        });
        return Ok(());
    }
    if let (Some(tempo), Some(cut)) = (a.tempo, a.pause_cut) {
        let r = p.set_retime(&a.track, &a.segment, tempo, cut).map_err(ve)?;
        p.save(&a.dir).map_err(ve)?;
        print_ok(j, json!({"retime": r}), || {
            println!("tempo {} pause cut {} ms", r.tempo_permille, r.pause_cut_ms);
        });
        return Ok(());
    }
    let plan = p.propose_retime(&a.track, &a.segment).map_err(ve)?;
    if a.apply {
        let plan = p.apply_retime(&a.track, &a.segment).map_err(ve)?;
        p.save(&a.dir).map_err(ve)?;
        let open = !plan.resolves();
        print_ok(j, json!({"applied": plan}), || {
            println!(
                "applied tempo {} pause cut {} ms, {} ms still too long",
                plan.tempo_permille, plan.pause_cut_ms, plan.remaining_over_ms
            );
        });
        return if open {
            Err(findings("retime_incomplete", 1))
        } else {
            Ok(())
        };
    }
    print_ok(j, json!({"proposal": plan}), || match &plan {
        Some(pl) => println!(
            "proposal tempo {} pause cut {} ms need {} -> {} ms budget {} ms remaining {} ms ({:?})",
            pl.tempo_permille,
            pl.pause_cut_ms,
            pl.need_before_ms,
            pl.need_after_ms,
            pl.budget_ms,
            pl.remaining_over_ms,
            pl.basis
        ),
        None => println!("fits"),
    });
    Ok(())
}

fn edit(a: VideoEditArgs, j: bool) -> Result<(), CliError> {
    let mut p = load(&a.dir)?;
    match &a.op {
        VideoEditOp::Text {
            track,
            segment,
            text,
        } => p.set_text(track, segment, text),
        VideoEditOp::Timing {
            track,
            segment,
            start_ms,
            end_ms,
        } => p.set_timing(track, segment, *start_ms, *end_ms),
        VideoEditOp::Speaker {
            track,
            segment,
            name,
        } => p.set_speaker(track, segment, name),
        VideoEditOp::Profile {
            track,
            speaker,
            voice,
            model,
        } => p.set_profile(
            track,
            speaker,
            nifelheim_video::SpeakerProfile {
                voice: voice.clone(),
                model: model.clone(),
            },
        ),
        VideoEditOp::Mix { speaker_gain } => {
            let mut m = p.settings.mix;
            m.speaker_gain_db = speaker_gain.unwrap_or(m.speaker_gain_db);
            p.set_mix(m)
        }
        VideoEditOp::Loudness {
            target,
            peak_ceiling,
            tolerance,
            off,
        } => {
            let d = nifelheim_audio::LoudnessTarget::default();
            p.set_speaker_loudness((!off).then(|| nifelheim_audio::LoudnessTarget {
                integrated_lufs: target.unwrap_or(d.integrated_lufs),
                true_peak_ceiling_dbtp: peak_ceiling.unwrap_or(d.true_peak_ceiling_dbtp),
                tolerance_lu: tolerance.unwrap_or(d.tolerance_lu),
            }))
        }
        VideoEditOp::Mode { mode } => {
            p.switch_mode(match mode {
                VideoModeArg::Automatic => Mode::Automatic,
                VideoModeArg::Edit => Mode::Edit,
            });
            Ok(())
        }
        VideoEditOp::Adopt { track, segment } => p.adopt_proposal(track, segment),
        VideoEditOp::Discard { track, segment } => p.discard_proposal(track, segment),
    }
    .map_err(ve)?;
    p.save(&a.dir).map_err(ve)?;
    print_ok(
        j,
        json!({"revision": p.revision, "reviewItems": p.review.len()}),
        || println!("revision {} review items {}", p.revision, p.review.len()),
    );
    Ok(())
}

fn add_track(a: &VideoAddTrackArgs, j: bool) -> Result<(), CliError> {
    let mut p = load(&a.dir)?;
    let bytes = read_limited(&a.texts, 8 << 20, "texts file")?;
    let texts: std::collections::BTreeMap<String, String> = serde_json::from_slice(&bytes)
        .map_err(|_| CliError::invalid("texts file: expected a JSON object segment id -> text"))?;
    p.add_track(
        &a.language,
        &a.from,
        &texts,
        std::collections::BTreeMap::new(),
    )
    .map_err(ve)?;
    p.save(&a.dir).map_err(ve)?;
    print_ok(
        j,
        json!({"language": a.language, "segments": texts.len(), "reviewItems": p.review.len()}),
        || println!("track {} with {} segments", a.language, texts.len()),
    );
    Ok(())
}

/// The mock engine or the worker as a speech synthesizer.
struct EngineSynth<'a> {
    engine: &'a AnyEngine,
    data_dir: PathBuf,
    model: ModelRef,
    /// Cleared voice profiles by the reference the project holds (id or name).
    voices: BTreeMap<String, ProductionVoice>,
    /// Built-in speaker of the model for lines without a voice profile.
    fixed_voice: Option<String>,
}

impl EngineSynth<'_> {
    fn generate_request(&self, job: JobId, text: String, voice: Option<&str>) -> GenerateRequest {
        let production = voice.and_then(|v| self.voices.get(v));
        GenerateRequest {
            job_id: job,
            model: self.model.clone(),
            capability: Capability::Tts,
            text,
            voice: production.map(|p| p.voice.id),
            reference_audio_path: production.and_then(|p| p.reference_audio_path.clone()),
            reference_text: production.and_then(|p| p.reference_text.clone()),
            voice_design_prompt: production.and_then(|p| p.voice_design_prompt.clone()),
            speaker: if production.is_none() {
                self.fixed_voice.clone()
            } else {
                None
            },
            style: None,
            style_intensity: None,
            output_dir: SafePath::new(format!("{STAGING}/video-{job}"))
                .expect("a staging path is valid"),
        }
    }
}

impl Synthesizer for EngineSynth<'_> {
    async fn synthesize(&self, request: SynthRequest) -> Result<AudioBuffer, VideoError> {
        let job = JobId::new();
        let out = self
            .engine
            .generate(
                self.generate_request(job, request.text, request.voice.as_deref()),
                CancellationToken::new(),
                None,
            )
            .await
            .map_err(|e| VideoError::new(e.class(), e.code()))?;
        let abs = out
            .audio_path
            .components()
            .fold(self.data_dir.clone(), |p, c| p.join(c));
        let buf = std::fs::read(&abs)
            .map_err(VideoError::from)
            .and_then(|b| decode_wav(&b).map_err(VideoError::from));
        let _ = std::fs::remove_dir_all(self.data_dir.join(STAGING).join(format!("video-{job}")));
        buf
    }
}

/// The voice profiles the speakers of a track name (id or exact name).
fn voices_of(p: &VideoProject, track: &str) -> BTreeSet<String> {
    p.track(track)
        .map(|t| {
            t.speakers
                .values()
                .filter_map(|s| s.voice.clone())
                .collect()
        })
        .unwrap_or_default()
}

/// `voices` are resolved and checked (terms, rights, model capability) before the model is
/// loaded, so a blocked or unfit voice fails before any speech. Without voices the core is not
/// opened.
async fn with_synth<T>(
    ctx: &Ctx,
    args: &VideoEngineArgs,
    voices: &BTreeSet<String>,
    f: impl AsyncFnOnce(&EngineSynth) -> Result<T, CliError>,
) -> Result<T, CliError> {
    let manifest = ctx
        .registry
        .get(&args.model)
        .map_err(|_| CliError::invalid("unknown model id (see `nifelheim models list`)"))?;
    let model = manifest.model_ref()?;
    if let Some(id) = &args.fixed_voice {
        if !manifest.capabilities.contains(&Capability::FixedVoice) {
            return Err(CliError::invalid("the model has no built-in speakers"));
        }
        if manifest.fixed_voice(id).is_none() {
            return Err(CliError::invalid(
                "unknown built-in speaker (see `nifelheim models voices <MODEL>`)",
            ));
        }
    }
    let session = if voices.is_empty() {
        None
    } else {
        Some(ctx.open_with(args.engine, None).await?)
    };
    let own = match (&session, args.engine) {
        (Some(_), _) => None,
        (None, EngineKind::Mock) => Some(ctx.mock_engine()),
        (None, EngineKind::Worker) => Some(AnyEngine::with_worker(
            spawn_worker(&ctx.data_dir, &ctx.registry).await?,
            &ctx.data_dir,
            &ctx.registry,
        )),
    };
    let engine: &AnyEngine = match (&session, &own) {
        (Some(s), _) => s.core.engine(),
        (None, Some(e)) => e,
        (None, None) => unreachable!("an engine was opened"),
    };
    let worker = engine.worker().cloned();
    let prepared = async {
        let mut cleared = BTreeMap::new();
        if let Some(s) = &session {
            for reference in voices {
                let production = s.core.voice_for_model(reference, manifest).await?;
                cleared.insert(reference.clone(), production);
            }
        }
        engine
            .load(&model)
            .await
            .map_err(|e| CliError::failure(e.code().to_owned(), format!("engine: {}", e.code())))?;
        Ok::<_, CliError>(cleared)
    }
    .await;
    let result = match prepared {
        Ok(cleared) => {
            let synth = EngineSynth {
                engine,
                data_dir: ctx.data_dir.clone(),
                model,
                voices: cleared,
                fixed_voice: args.fixed_voice.clone(),
            };
            f(&synth).await
        }
        Err(e) => Err(e),
    };
    if let Some(w) = worker {
        let _ = w.shutdown().await;
    }
    result
}

async fn auto(ctx: &Ctx, a: VideoAutoArgs) -> Result<(), CliError> {
    let mut p = load(&a.dir)?;
    let script = match &a.script {
        Some(f) => Some(
            build_segments(
                &parse_script(&read_script(f)?).map_err(ve)?,
                p.media.duration_ms,
                &a.speaker,
            )
            .map_err(ve)?,
        ),
        None => None,
    };
    let voices = voices_of(&p, &a.track);
    let report = with_synth(ctx, &a.engine, &voices, async |synth| {
        automatic(&mut p, &a.dir, &a.track, script, synth)
            .await
            .map_err(ve)
    })
    .await;
    // The project is saved even if a later step failed: finished takes are kept.
    p.save(&a.dir).map_err(ve)?;
    let report = report?;
    print_ok(ctx.json, json!({"report": report}), || {
        println!(
            "rendered {} fresh {} review items {} proposals {}",
            report.render.rendered.len(),
            report.render.fresh.len(),
            report.review_items,
            report.proposals
        );
    });
    if report.review_items > 0 || report.proposals > 0 || report.subtitle_problem.is_some() {
        Err(findings(
            "review_open",
            report.review_items + report.proposals,
        ))
    } else {
        Ok(())
    }
}

fn open(dir: &Path, item: &str, j: bool) -> Result<(), CliError> {
    let mut p = load(dir)?;
    let target = p.open_review(item).map_err(ve)?;
    p.save(dir).map_err(ve)?;
    print_ok(j, json!({"target": target}), || {
        println!(
            "edit mode at {}/{} over {} ms",
            target.item.track, target.item.segment, target.item.over_ms
        );
        if let Some(pl) = &target.proposal {
            println!(
                "proposal tempo {} pause cut {} ms remaining {} ms",
                pl.tempo_permille, pl.pause_cut_ms, pl.remaining_over_ms
            );
        }
    });
    Ok(())
}

async fn render(ctx: &Ctx, a: VideoRenderArgs) -> Result<(), CliError> {
    let mut p = load(&a.dir)?;
    let voices = voices_of(&p, &a.track);
    let out = with_synth(ctx, &a.engine, &voices, async |synth| {
        render_takes(&mut p, &a.dir, &a.track, synth)
            .await
            .map_err(ve)
    })
    .await;
    p.save(&a.dir).map_err(ve)?;
    let out = out?;
    print_ok(
        ctx.json,
        json!({"rendered": out.rendered.len(), "fresh": out.fresh.len()}),
        || println!("rendered {} fresh {}", out.rendered.len(), out.fresh.len()),
    );
    Ok(())
}

/// The blockers of a refused export, printed as the other commands do; exit 3.
fn plan_blocked(p: &VideoProject, track: &str, j: bool) -> Result<(), CliError> {
    let blockers = render_plan_with(p, track, 60).map_err(ve)?.blockers;
    if j {
        print_json(&json!({"ok": false, "blockers": blockers}));
    } else {
        for b in &blockers {
            println!("blocker {} {}", b.code, b.segment.as_deref().unwrap_or("-"));
        }
    }
    Err(findings("plan_blocked", blockers.len()))
}

fn print_export(report: &nifelheim_video::ExportReport) {
    for f in &report.files {
        println!("{} {} bytes {}", f.kind, f.bytes, f.sha256);
    }
    if let Some(v) = &report.verify {
        println!(
            "verified {} ms audio streams {} subtitle streams {} problems {}",
            v.duration_ms,
            v.audio_streams,
            v.subtitle_streams,
            v.problems.len()
        );
    }
}

/// Exit 1 if the written MP4 failed its own check.
fn verify_result(report: &nifelheim_video::ExportReport) -> Result<(), CliError> {
    if report
        .verify
        .as_ref()
        .is_some_and(|v| !v.problems.is_empty())
    {
        Err(CliError::failure(
            "export_invalid",
            "exported MP4 failed the check",
        ))
    } else {
        Ok(())
    }
}

fn export_cmd(a: VideoExportArgs, j: bool) -> Result<(), CliError> {
    let p = load(&a.dir)?;
    let mut targets = ExportTargets::default();
    let mut audio = AudioTargets {
        sample_rate: a.sample_rate,
        ..Default::default()
    };
    for (slot, path, what) in [
        (&mut targets.mp4, &a.mp4, "mp4 file"),
        (&mut targets.wav, &a.wav, "wav file"),
        (&mut audio.m4a, &a.m4a, "m4a file"),
        (&mut targets.srt, &a.srt, "srt file"),
        (&mut targets.vtt, &a.vtt, "vtt file"),
        (&mut audio.timing, &a.timing, "timing file"),
    ] {
        if let Some(path) = path {
            check_user_path(path, what)?;
            *slot = Some(path.clone());
        }
    }
    if let Some(v) = &a.video {
        check_user_path(v, "video file")?;
    }
    if a.audio_only && (targets.mp4.is_some() || (targets.wav.is_none() && audio.m4a.is_none())) {
        return Err(CliError::invalid(
            "--audio-only: pass --wav or --m4a and no --mp4 (nothing is muxed)",
        ));
    }
    if targets.mp4.is_none()
        && targets.wav.is_none()
        && audio.m4a.is_none()
        && targets.srt.is_none()
        && targets.vtt.is_none()
        && audio.timing.is_none()
    {
        return Err(CliError::invalid(
            "nothing to export: pass --mp4, --wav, --m4a, --srt, --vtt or --timing",
        ));
    }
    let result = if a.also_track.is_empty() {
        export_with(&p, &a.dir, &a.track, a.video.as_deref(), &targets, &audio)
    } else {
        if targets.wav.is_some()
            || audio.m4a.is_some()
            || targets.srt.is_some()
            || targets.vtt.is_some()
            || audio.timing.is_some()
        {
            return Err(CliError::invalid(
                "--also-track writes one MP4 only: export audio files and subtitles per language without it",
            ));
        }
        let Some(mp4) = &targets.mp4 else {
            return Err(CliError::invalid("--also-track needs --mp4"));
        };
        let video = p.source_video(a.video.as_deref()).map_err(ve)?;
        let mut langs: Vec<(&str, Option<&str>)> = vec![(a.track.as_str(), None)];
        langs.extend(a.also_track.iter().map(|l| (l.as_str(), None)));
        export_languages(&p, &a.dir, &langs, &video, mp4)
    };
    match result {
        Ok(report) => {
            print_ok(j, json!({"export": report}), || print_export(&report));
            verify_result(&report)
        }
        Err(e) if e.code() == codes::PLAN_BLOCKED => plan_blocked(&p, &a.track, j),
        Err(e) => Err(ve(e)),
    }
}

/// `video dub`: import (or reuse), render, report conflicts, export. A composition of the
/// functions of the single commands; the speech comes from the same engine path as `render`.
/// Sets the same tempo (no pause cut) on every segment of a track; a segment that has it already
/// stays untouched, so a repeated run changes nothing.
fn set_tempo(p: &mut VideoProject, language: &str, tempo: u32) -> Result<(), CliError> {
    let ids: Vec<String> = p
        .track(language)
        .map_err(ve)?
        .segments
        .iter()
        .filter(|s| {
            s.retime
                .is_none_or(|r| r.tempo_permille != tempo || r.pause_cut_ms != 0)
        })
        .map(|s| s.id.clone())
        .collect();
    for id in ids {
        p.set_retime(language, &id, tempo, 0).map_err(ve)?;
    }
    Ok(())
}

async fn dub(ctx: &Ctx, a: VideoDubArgs) -> Result<(), CliError> {
    let j = ctx.json;
    check_user_path(&a.video, "video file")?;
    check_user_path(&a.text, "text file")?;
    check_user_path(&a.out, "output")?;
    let ext = a
        .out
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase);
    let audio_only = a.audio_only || matches!(ext.as_deref(), Some("wav" | "m4a"));
    match (audio_only, ext.as_deref()) {
        (true, Some("wav" | "m4a")) | (false, Some("mp4")) => {}
        (true, _) => {
            return Err(CliError::invalid(
                "output: with --audio-only the output is a .wav or .m4a file",
            ));
        }
        (false, _) => return Err(CliError::invalid("output: expected an .mp4 file")),
    }
    let dir = a
        .project_dir
        .clone()
        .unwrap_or_else(|| a.out.with_extension("dub"));
    check_user_path(&dir, "project directory")?;

    let reuse = dir.join(PROJECT_FILE).exists() && !a.force;
    let mut text_import = None;
    let mut p = if reuse {
        let p = load(&dir)?;
        p.track(&a.language).map_err(|e| {
            ve(e.with_path(&dir)).with_hint(
                "the project has no track for this language; pass --force to import again",
            )
        })?;
        p
    } else {
        let (p, i) =
            project_from_text_file(&a.video, &a.text, &a.language, &a.speaker, &a.text_options)?;
        text_import = Some(i);
        p
    };
    if let Some(voice) = &a.voice {
        p.set_profile(
            &a.language,
            &a.speaker,
            SpeakerProfile {
                voice: Some(voice.clone()),
                model: Some(a.engine.model.clone()),
            },
        )
        .map_err(ve)?;
    }
    if let Some(tempo) = a.tempo {
        let l = p.settings.limits;
        if !(l.min_tempo_permille..=l.max_tempo_permille).contains(&tempo) {
            return Err(CliError::invalid(format!(
                "--tempo: {tempo} is outside the project's limits ({} to {})",
                l.min_tempo_permille, l.max_tempo_permille
            )));
        }
    }
    save(&p, &dir)?;

    let voices = voices_of(&p, &a.language);
    let rendered = with_synth(ctx, &a.engine, &voices, async |synth| {
        render_takes(&mut p, &dir, &a.language, synth)
            .await
            .map_err(ve)
    })
    .await;
    p.refresh_review();
    save(&p, &dir)?;
    let rendered = rendered?;

    if let Some(tempo) = a.tempo {
        set_tempo(&mut p, &a.language, tempo)?;
    }
    // Times from plain text are an estimate by character count: once every sentence is spoken,
    // lay them out by the measured speech. A reused project keeps its times.
    let fit = if text_import.is_some() {
        p.fit_to_takes(&a.language).map_err(ve)?
    } else {
        None
    };
    if a.tempo.is_some() || fit.is_some() {
        p.refresh_review();
        save(&p, &dir)?;
    }

    let found = conflicts(&p, &a.language).map_err(ve)?;
    let notices = underfilled(&p, &a.language, a.underfill_threshold).map_err(ve)?;
    let mut doc = json!({
        "project": dir, "imported": !reuse, "segments": p.track(&a.language).map_err(ve)?.segments.len(),
        "rendered": rendered.rendered.len(), "fresh": rendered.fresh.len(),
        "notices": notices,
    });
    if let (Some(i), Some(o)) = (&text_import, doc.as_object_mut())
        && let Value::Object(extra) = text_note(i)
    {
        o.extend(extra);
    }
    if let Some(f) = &fit {
        doc["timing"]["method"] = json!("measured_takes");
        doc["timing"]["speechMs"] = json!(f.speech_ms);
        doc["timing"]["spanMs"] = json!(f.span_ms);
    }
    if !found.is_empty() {
        if j {
            let mut d = doc;
            d["ok"] = json!(false);
            d["conflicts"] = json!(found);
            print_json(&d);
        } else {
            notices.iter().for_each(print_notice);
            for c in &found {
                println!(
                    "conflict {} {} {} need {} ms budget {} ms over {} ms ({:?})",
                    c.track,
                    c.segment,
                    c.kind.as_str(),
                    c.need_ms,
                    c.budget_ms,
                    c.over_ms,
                    c.basis
                );
            }
            println!(
                "nothing exported: fix the conflicts (`video retime`, `video edit`) and run `video export`"
            );
        }
        return Err(findings("conflicts", found.len()));
    }

    let mut targets = ExportTargets {
        srt: a.srt.clone(),
        vtt: a.vtt.clone(),
        wav: a.wav.clone(),
        ..Default::default()
    };
    let mut audio = AudioTargets {
        timing: a.timing.clone(),
        sample_rate: a.sample_rate,
        ..Default::default()
    };
    if audio_only {
        if ext.as_deref() == Some("m4a") {
            audio.m4a = Some(a.out.clone());
        } else {
            targets.wav = Some(a.out.clone());
        }
        targets
            .srt
            .get_or_insert_with(|| a.out.with_extension("srt"));
        targets
            .vtt
            .get_or_insert_with(|| a.out.with_extension("vtt"));
        audio
            .timing
            .get_or_insert_with(|| a.out.with_extension("timing.json"));
    } else {
        targets.mp4 = Some(a.out.clone());
    }
    for (path, what) in [
        (&targets.srt, "srt file"),
        (&targets.vtt, "vtt file"),
        (&targets.wav, "wav file"),
        (&audio.timing, "timing file"),
    ] {
        if let Some(path) = path {
            check_user_path(path, what)?;
        }
    }
    match export_with(&p, &dir, &a.language, Some(&a.video), &targets, &audio) {
        Ok(report) => {
            doc["ok"] = json!(true);
            doc["export"] = json!(report);
            if j {
                print_json(&doc);
            } else {
                println!(
                    "{} segments, rendered {} fresh {}",
                    doc["segments"],
                    rendered.rendered.len(),
                    rendered.fresh.len()
                );
                if let Some(i) = &text_import {
                    print_text_note(i);
                }
                if let Some(f) = &fit {
                    println!(
                        "timing laid out by the measured speech: {} ms in {} ms",
                        f.speech_ms, f.span_ms
                    );
                }
                notices.iter().for_each(print_notice);
                print_export(&report);
            }
            verify_result(&report)
        }
        Err(e) if e.code() == codes::PLAN_BLOCKED => plan_blocked(&p, &a.language, j),
        Err(e) => Err(ve(e)),
    }
}

fn rate_cmd(a: VideoRateArgs, j: bool) -> Result<(), CliError> {
    let mut p = load(&a.dir)?;
    let rates = measure_rates(&p, &a.track).map_err(ve)?;
    let mut adopted = Vec::new();
    if a.adopt {
        for (model, rate) in &rates {
            if let Some(model) = model {
                p.adopt_rate(model, rate.clone()).map_err(ve)?;
                adopted.push(model.clone());
            }
        }
        p.save(&a.dir).map_err(ve)?;
    }
    let list: Vec<Value> = rates
        .iter()
        .map(|(m, r)| {
            json!({"model": m, "charsPerSecond": r.chars_per_second, "chars": r.chars,
                   "speechMs": r.speech_ms, "takes": r.takes, "source": r.source})
        })
        .collect();
    print_ok(j, json!({"rates": list, "adopted": adopted}), || {
        for (m, r) in &rates {
            println!(
                "{} {:.2} chars/s over {} takes ({} chars, {} ms)",
                m.as_deref().unwrap_or("(engine default model)"),
                r.chars_per_second,
                r.takes,
                r.chars,
                r.speech_ms
            );
        }
        for m in &adopted {
            println!("adopted {m}");
        }
        if a.adopt && adopted.len() < rates.len() {
            println!(
                "not adopted: segments without a named model (set one with `edit profile --model`)"
            );
        }
    });
    Ok(())
}

fn read_request(path: &Path) -> Result<Vec<u8>, CliError> {
    if path.as_os_str() == "-" {
        let mut buf = Vec::new();
        std::io::stdin()
            .lock()
            .take(8 << 20)
            .read_to_end(&mut buf)
            .map_err(|e| CliError::failure("io_error", format!("i/o error: {:?}", e.kind())))?;
        return Ok(buf);
    }
    read_limited(path, 8 << 20, "request file")
}

async fn speak_cmd(ctx: &Ctx, a: VideoSpeakArgs) -> Result<(), CliError> {
    if let Some(which) = a.schema {
        print!(
            "{}",
            match which {
                SpeakSchemaArg::Request => nifelheim_video::REQUEST_SCHEMA,
                SpeakSchemaArg::Result => nifelheim_video::RESULT_SCHEMA,
            }
        );
        return Ok(());
    }
    let input = a
        .input
        .as_deref()
        .ok_or_else(|| CliError::invalid("--in is required"))?;
    let out = a
        .out
        .as_deref()
        .ok_or_else(|| CliError::invalid("--out is required"))?;
    check_user_path(out, "output")?;
    if out
        .extension()
        .is_none_or(|e| !e.eq_ignore_ascii_case("wav"))
    {
        return Err(CliError::invalid("output: expected a .wav file"));
    }
    let request = SpeakRequest::parse(&read_request(input)?).map_err(ve)?;
    let model = a
        .model
        .clone()
        .or_else(|| request.model.clone())
        .ok_or_else(|| CliError::invalid("no model: pass --model or set `model` in the request"))?;
    let (result, wav) = with_synth(
        ctx,
        &VideoEngineArgs {
            model,
            engine: a.engine,
            fixed_voice: None,
        },
        &request.voice.iter().cloned().collect(),
        async |synth| speak(&request, synth).await.map_err(ve),
    )
    .await?;
    export_audio(
        &wav,
        ExportProfile::Wav,
        &std::path::absolute(out).map_err(|_| CliError::invalid("output: invalid path"))?,
    )
    .map_err(|e| CliError::failure("audio_error", e.to_string()))?;
    let mut report = json!(result);
    report["voiceApplied"] = json!(request.voice.is_some());
    let doc = serde_json::to_vec_pretty(&report).expect("plain data serializes");
    if let Some(r) = &a.result {
        files::write_atomic(r, "result file", &doc)?;
    }
    print_ok(ctx.json, json!({"result": report}), || {
        for s in &result.segments {
            println!(
                "{} {}-{} ms {}",
                s.id,
                s.start_ms,
                s.end_ms,
                match s.status {
                    SpeakStatus::Ok => "ok",
                    SpeakStatus::Retimed => "retimed",
                    SpeakStatus::Overlong => "overlong",
                    SpeakStatus::Overlap => "overlap",
                }
            );
        }
        println!("{} ms conflicts {}", result.duration_ms, result.conflicts);
    });
    if result.conflicts > 0 {
        Err(findings("speak_conflicts", result.conflicts as usize))
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use nifelheim_core::voices::{Voice, VoiceKind};
    use nifelheim_domain::VoiceId;
    use nifelheim_models::Registry;

    use super::*;
    use crate::engine::WavMockEngine;

    fn production(
        kind: VoiceKind,
        reference: Option<&str>,
        prompt: Option<&str>,
    ) -> ProductionVoice {
        ProductionVoice {
            voice: Voice {
                schema_version: 1,
                id: VoiceId::new(),
                name: "Stimme".into(),
                kind,
                created_at_ms: 0,
                updated_at_ms: 0,
                references: Vec::new(),
                consent: None,
                representations: Vec::new(),
                design: None,
                sound: None,
            },
            reference_audio_path: reference.map(|r| SafePath::new(r).unwrap()),
            reference_text: reference.map(|_| "Referenz".to_owned()),
            voice_design_prompt: prompt.map(str::to_owned),
        }
    }

    #[test]
    fn the_request_carries_the_profile_the_project_names() {
        let registry = Registry::builtin();
        let engine = AnyEngine::Mock(Box::new(WavMockEngine::new(
            Path::new("/nonexistent"),
            &registry,
            Duration::ZERO,
        )));
        let design = production(VoiceKind::Design, None, Some("ruhig, sachlich"));
        let clone = production(VoiceKind::Clone, Some("voices/x/refs/a.wav"), None);
        let (design_id, clone_id) = (design.voice.id, clone.voice.id);
        let synth = EngineSynth {
            engine: &engine,
            data_dir: PathBuf::from("/nonexistent"),
            model: registry.get("voxcpm2-8bit").unwrap().model_ref().unwrap(),
            voices: BTreeMap::from([("Erklaerer".into(), design), ("Klon".into(), clone)]),
            fixed_voice: Some("serena".into()),
        };
        let job = JobId::new();

        let r = synth.generate_request(job, "Text".into(), Some("Erklaerer"));
        assert_eq!(r.voice, Some(design_id));
        assert_eq!(r.voice_design_prompt.as_deref(), Some("ruhig, sachlich"));
        assert_eq!((r.reference_audio_path, r.speaker), (None, None));

        let r = synth.generate_request(job, "Text".into(), Some("Klon"));
        assert_eq!(r.voice, Some(clone_id));
        assert_eq!(r.reference_text.as_deref(), Some("Referenz"));
        assert_eq!(
            r.reference_audio_path.as_ref().map(SafePath::as_str),
            Some("voices/x/refs/a.wav")
        );
        assert_eq!((r.voice_design_prompt, r.speaker), (None, None));

        // No profile: the built-in speaker, or the model default without one.
        let r = synth.generate_request(job, "Text".into(), None);
        assert_eq!((r.voice, r.speaker.as_deref()), (None, Some("serena")));
        assert!(r.voice_design_prompt.is_none() && r.reference_audio_path.is_none());
    }
}
