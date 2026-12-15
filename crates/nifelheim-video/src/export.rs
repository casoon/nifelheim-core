//! Export (`VID-05`): the muxed MP4 (video copied, speaker track(s) and subtitles inside; the
//! original sound of the video is dropped), the separate WAV track and SRT/VTT, and the check of
//! the written MP4 with `ffprobe` and `ffmpeg`.

use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
};

use nifelheim_audio::{
    AudioBuffer, ExportProfile, LoudnessTarget, MasterFormat, MultiMuxSpec, MuxSpec, SpeechTrack,
    SubtitleInput, apply_gain, encoder_available, export_audio, measure_loudness, mux_mp4,
    mux_mp4_multi, plan_gain, resample,
};
use nifelheim_transcribe::{check_cues, parse_srt};
use serde::Serialize;

use crate::{
    VideoError, VideoProject, assemble_speech, codes, file_sha256, need_in, probe, render_plan,
    subtitle_files, to_mono_f32, to_pcm16,
};

/// Output rates of the audio files (ADR 0026): 48 kHz by default, 44.1 kHz on request.
pub const AUDIO_RATES: [u32; 2] = [48_000, 44_100];

/// Version of the `timing.json` document.
pub const TIMING_VERSION: u32 = 1;

/// Where an export writes. A file that is `None` is not made.
#[derive(Debug, Clone, Default)]
pub struct ExportTargets {
    pub mp4: Option<PathBuf>,
    pub wav: Option<PathBuf>,
    pub srt: Option<PathBuf>,
    pub vtt: Option<PathBuf>,
}

/// More delivery files for [`export_with`]: the speaker track without the video.
#[derive(Debug, Clone, Default)]
pub struct AudioTargets {
    /// The speaker track as AAC in M4A (always 48 kHz), same time base as the WAV.
    pub m4a: Option<PathBuf>,
    /// Machine-readable timing of the segments (`timing.json`).
    pub timing: Option<PathBuf>,
    /// Sample rate of the WAV and of the timing: 48000 (default) or 44100.
    pub sample_rate: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportedFile {
    pub kind: &'static str,
    pub sha256: String,
    pub bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VerifyReport {
    pub duration_ms: u64,
    pub audio_streams: u32,
    pub subtitle_streams: u32,
    pub subtitle_cues: usize,
    /// Language tags of the audio streams in file order (`None`: untagged).
    pub audio_languages: Vec<Option<String>>,
    /// Codes of what is wrong; empty means the file passed.
    pub problems: Vec<&'static str>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportReport {
    pub plan_fingerprint: String,
    pub duration_ms: u64,
    pub files: Vec<ExportedFile>,
    /// The check of the written MP4; `None` if no MP4 was asked for.
    pub verify: Option<VerifyReport>,
    /// What the loudness setting did to the speaker track, per language in the order exported;
    /// empty if the setting is off.
    pub speaker_loudness: Vec<SpeakerLoudness>,
}

/// The loudness of the speaker track of one language before and after the gain of the
/// settings (EBU R128 integrated loudness, measured on the track itself, before it is encoded).
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SpeakerLoudness {
    pub language: String,
    pub target_lufs: f64,
    pub before_lufs: Option<f64>,
    pub after_lufs: Option<f64>,
    pub gain_db: f64,
    /// The true-peak ceiling held the gain back: the target is not reached.
    pub peak_limited: bool,
    /// The result lies within the tolerance of the target and below the ceiling.
    pub within_target: bool,
}

/// The speaker track after the loudness setting. With the setting off, or for silence, the
/// track is returned as it is.
fn normalized(
    language: &str,
    speech: AudioBuffer,
    target: Option<&LoudnessTarget>,
) -> Result<(AudioBuffer, Option<SpeakerLoudness>), VideoError> {
    let Some(target) = target else {
        return Ok((speech, None));
    };
    let before = measure_loudness(&speech)?;
    let Some(gain) = plan_gain(&before, target) else {
        return Ok((speech, None));
    };
    let out = apply_gain(&speech, gain.gain_db, MasterFormat::Pcm16);
    let after = measure_loudness(&out)?;
    let report =
        nifelheim_audio::MasterReport::new(*target, before, after, gain.gain_db, gain.peak_limited);
    Ok((
        out,
        Some(SpeakerLoudness {
            language: language.to_owned(),
            target_lufs: target.integrated_lufs,
            before_lufs: before.integrated_lufs,
            after_lufs: after.integrated_lufs,
            gain_db: gain.gain_db,
            peak_limited: gain.peak_limited,
            within_target: report.within_target,
        }),
    ))
}

/// Attaches the file an error concerns.
fn at<T, E>(r: Result<T, E>, path: &Path) -> Result<T, VideoError>
where
    VideoError: From<E>,
{
    r.map_err(|e| VideoError::from(e).with_path(path))
}

/// Creates the folder a target file goes into (and its parents).
fn ensure_parent(path: &Path) -> Result<(), VideoError> {
    match path.parent().filter(|d| !d.as_os_str().is_empty()) {
        Some(dir) => fs::create_dir_all(dir).map_err(|e| VideoError::io_at(dir, &e)),
        None => Ok(()),
    }
}

fn write_text(path: &Path, text: &str) -> Result<(), VideoError> {
    ensure_parent(path)?;
    let dir = path
        .parent()
        .filter(|d| !d.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let write = || -> Result<(), VideoError> {
        let mut staged = tempfile::NamedTempFile::new_in(dir)?;
        staged.write_all(text.as_bytes())?;
        staged.as_file().sync_all()?;
        staged
            .persist(path)
            .map_err(|e| VideoError::from(e.error))?;
        Ok(())
    };
    write().map_err(|e| e.with_path(path))
}

fn described(kind: &'static str, path: &Path) -> Result<ExportedFile, VideoError> {
    Ok(ExportedFile {
        kind,
        sha256: at(file_sha256(path), path)?,
        bytes: fs::metadata(path)
            .map_err(|e| VideoError::io_at(path, &e))?
            .len(),
    })
}

/// The speaker track as a delivery file: mono 16 bit at 48 kHz (or 44.1 kHz), exactly as long
/// as the video (rounded to the nearest sample), time zero is the start of the video.
fn delivery_audio(
    speech: &AudioBuffer,
    duration_ms: u64,
    sample_rate: Option<u32>,
) -> Result<AudioBuffer, VideoError> {
    let rate = sample_rate.unwrap_or(AUDIO_RATES[0]);
    if !AUDIO_RATES.contains(&rate) {
        return Err(VideoError::invalid(codes::SAMPLE_RATE_INVALID));
    }
    let mut samples = if speech.sample_rate == rate {
        to_mono_f32(speech)
    } else {
        to_mono_f32(&resample(speech, rate)?)
    };
    let frames = ((u128::from(duration_ms) * u128::from(rate) + 500) / 1000) as usize;
    samples.resize(frames, 0.0);
    Ok(to_pcm16(&samples, rate))
}

/// `timing.json`: what a foreign tool needs to check that the audio fits the video.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct TimingDoc<'a> {
    version: u32,
    language: &'a str,
    /// Duration of the video and of the audio (they are the same), in milliseconds.
    duration_ms: u64,
    sample_rate: u32,
    /// Number of samples of the audio: `round(durationMs * sampleRate / 1000)`.
    frames: u64,
    /// Time zero of the audio is the start of the video.
    audio_starts_at_ms: u64,
    segments: Vec<TimingSegment>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct TimingSegment {
    id: String,
    scene_id: String,
    speaker: String,
    start_ms: u64,
    target_end_ms: u64,
    /// Where the speech actually ends: start plus the placed length.
    end_ms: u64,
    /// Length of the take at normal tempo, pauses included (`null`: not rendered).
    take_ms: Option<u64>,
    /// Length as placed (retiming applied).
    placed_ms: u64,
    text: String,
}

fn timing_json(
    project: &VideoProject,
    language: &str,
    audio: &AudioBuffer,
) -> Result<String, VideoError> {
    let t = project.track(language)?;
    let segments = t
        .segments
        .iter()
        .map(|s| {
            let need = need_in(s, t, &project.settings);
            let placed = need.with_retime(s.retime.as_ref());
            TimingSegment {
                id: s.id.clone(),
                scene_id: s.scene_id.clone(),
                speaker: s.speaker.clone(),
                start_ms: s.start_ms,
                target_end_ms: s.target_end_ms,
                end_ms: s.start_ms + placed,
                take_ms: s.valid_take(t).map(|_| need.natural_ms()),
                placed_ms: placed,
                text: crate::spoken_text(&s.text),
            }
        })
        .collect();
    let doc = TimingDoc {
        version: TIMING_VERSION,
        language,
        duration_ms: project.media.duration_ms,
        sample_rate: audio.sample_rate,
        frames: ((u128::from(project.media.duration_ms) * u128::from(audio.sample_rate) + 500)
            / 1000) as u64,
        audio_starts_at_ms: 0,
        segments,
    };
    let mut text = serde_json::to_string_pretty(&doc).expect("plain data serializes");
    text.push('\n');
    Ok(text)
}

/// Checks a written MP4: it has a video stream, at least one audio stream, the expected
/// number of subtitle streams, ends within `tolerance_ms` of the video duration, and its
/// subtitle cues (read back with ffmpeg) lie inside that duration and do not overlap.
pub fn verify_mp4(
    path: &Path,
    duration_ms: u64,
    expect_subtitles: u32,
) -> Result<VerifyReport, VideoError> {
    verify(path, duration_ms, None, expect_subtitles)
}

/// [`verify_mp4`] for a file with one speaker track per language: exactly `expect_audio` audio
/// streams, each tagged with a language, no tag twice.
pub fn verify_mp4_tracks(
    path: &Path,
    duration_ms: u64,
    expect_audio: u32,
    expect_subtitles: u32,
) -> Result<VerifyReport, VideoError> {
    verify(path, duration_ms, Some(expect_audio), expect_subtitles)
}

fn verify(
    path: &Path,
    duration_ms: u64,
    expect_audio: Option<u32>,
    expect_subtitles: u32,
) -> Result<VerifyReport, VideoError> {
    const TOLERANCE_MS: u64 = 200;
    let info = probe(path)?;
    let mut problems = Vec::new();
    if info.duration_ms.abs_diff(duration_ms) > TOLERANCE_MS {
        problems.push("duration_mismatch");
    }
    if info.audio.is_empty() {
        problems.push("no_audio_stream");
    } else if let Some(n) = expect_audio {
        if info.audio.len() != n as usize {
            problems.push("audio_stream_count");
        }
        let tags: Vec<Option<&str>> = info.audio.iter().map(|a| a.language.as_deref()).collect();
        let distinct = tags.iter().collect::<std::collections::BTreeSet<_>>().len();
        if n > 1 && (tags.iter().any(Option::is_none) || distinct != tags.len()) {
            problems.push("audio_language_tags");
        }
    }
    if info.subtitle_streams != expect_subtitles {
        problems.push("subtitle_stream_count");
    }
    let mut cues = 0;
    if info.subtitle_streams > 0 {
        let dir = tempfile::tempdir()?;
        let out = dir.path().join("sub.srt");
        let ok = std::process::Command::new("ffmpeg")
            .args(["-nostdin", "-loglevel", "error", "-y", "-i"])
            .arg(std::path::absolute(path)?)
            .args(["-map", "0:s:0", "-f", "srt"])
            .arg(&out)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|s| s.success());
        match ok.then(|| fs::read_to_string(&out).ok()).flatten() {
            Some(text) => match parse_srt(&text) {
                Ok(c) => {
                    cues = c.len();
                    if !check_cues(&c, info.duration_ms.max(duration_ms)).is_empty() {
                        problems.push("subtitles_outside_duration");
                    }
                }
                Err(_) => problems.push("subtitles_unreadable"),
            },
            None => problems.push("subtitles_unreadable"),
        }
    }
    Ok(VerifyReport {
        duration_ms: info.duration_ms,
        audio_streams: u32::try_from(info.audio.len()).unwrap_or(u32::MAX),
        subtitle_streams: info.subtitle_streams,
        subtitle_cues: cues,
        audio_languages: info.audio.iter().map(|a| a.language.clone()).collect(),
        problems,
    })
}

/// Exports one language. Refused with `plan_blocked` while the plan has blockers (conflicts,
/// missing or stale speech, findings): nothing is written then. Folders of the target files are
/// created. For the MP4 the video is `video`, else the one recorded at import; either way it
/// must be the file the project was made for (hash check, `media_changed`). The audio files
/// (WAV, M4A) need no video: they are as long as the video and start at its start.
pub fn export(
    project: &VideoProject,
    dir: &Path,
    language: &str,
    video: Option<&Path>,
    targets: &ExportTargets,
) -> Result<ExportReport, VideoError> {
    export_with(
        project,
        dir,
        language,
        video,
        targets,
        &AudioTargets::default(),
    )
}

/// [`export`] with the audio-only deliverables (M4A, `timing.json`, sample rate).
pub fn export_with(
    project: &VideoProject,
    dir: &Path,
    language: &str,
    video: Option<&Path>,
    targets: &ExportTargets,
    audio: &AudioTargets,
) -> Result<ExportReport, VideoError> {
    let plan = render_plan(project, language)?;
    if !plan.ready() {
        return Err(VideoError::invalid(codes::PLAN_BLOCKED));
    }
    let video = if targets.mp4.is_some() {
        let v = project.source_video(video)?;
        if let Some(expected) = &project.media.sha256
            && &at(file_sha256(&v), &v)? != expected
        {
            return Err(VideoError::invalid(codes::MEDIA_CHANGED).with_path(&v));
        }
        if !encoder_available() {
            return Err(VideoError::failure(codes::ENCODER_MISSING));
        }
        Some(v)
    } else {
        None
    };
    if audio.sample_rate.is_some_and(|r| !AUDIO_RATES.contains(&r)) {
        return Err(VideoError::invalid(codes::SAMPLE_RATE_INVALID));
    }
    for p in [
        &targets.mp4,
        &targets.wav,
        &audio.m4a,
        &targets.srt,
        &targets.vtt,
        &audio.timing,
    ]
    .into_iter()
    .flatten()
    {
        ensure_parent(p)?;
    }
    let (speech, loudness) = normalized(
        language,
        assemble_speech(project, dir, language)?,
        project.settings.speaker_loudness.as_ref(),
    )?;
    let subs = subtitle_files(project, language)?;
    let mut files = Vec::new();
    let delivery = (targets.wav.is_some() || audio.m4a.is_some() || audio.timing.is_some())
        .then(|| delivery_audio(&speech, project.media.duration_ms, audio.sample_rate))
        .transpose()?;
    if let (Some(p), Some(d)) = (&targets.wav, &delivery) {
        at(export_audio(d, ExportProfile::Wav, p), p)?;
        files.push(described("wav", p)?);
    }
    if let (Some(p), Some(d)) = (&audio.m4a, &delivery) {
        at(export_audio(d, ExportProfile::M4a, p), p)?;
        files.push(described("m4a", p)?);
    }
    if let Some(p) = &targets.srt {
        write_text(p, &subs.srt)?;
        files.push(described("srt", p)?);
    }
    if let Some(p) = &targets.vtt {
        write_text(p, &subs.vtt)?;
        files.push(described("vtt", p)?);
    }
    if let (Some(p), Some(d)) = (&audio.timing, &delivery) {
        write_text(p, &timing_json(project, language, d)?)?;
        files.push(described("timing", p)?);
    }
    let mut verify = None;
    if let (Some(p), Some(video)) = (&targets.mp4, &video) {
        let work = tempfile::tempdir()?;
        let wav = work.path().join("speech.wav");
        export_audio(&speech, ExportProfile::Wav, &wav)?;
        let srt = work.path().join("subtitles.srt");
        fs::write(&srt, &subs.srt)?;
        let mix = project.settings.mix;
        let spec = MuxSpec {
            video,
            speech: &wav,
            speaker_gain_db: mix.speaker_gain_db,
            subtitles: vec![SubtitleInput {
                srt: &srt,
                language,
            }],
            audio_language: Some(language),
            duration_ms: project.media.duration_ms,
        };
        at(mux_mp4(&spec, p), p)?;
        files.push(described("mp4", p)?);
        verify = Some(at(verify_mp4(p, project.media.duration_ms, 1), p)?);
    }
    Ok(ExportReport {
        plan_fingerprint: plan.fingerprint,
        duration_ms: project.media.duration_ms,
        files,
        verify,
        speaker_loudness: loudness.into_iter().collect(),
    })
}

/// Exports one MP4 with a speaker track and a subtitle track per language (`DUB-04`): the video
/// is copied once, the first language is the default track, every track is tagged with its
/// language and named by the given title (`None`: the language tag). All languages share the
/// scenes; each one needs a ready plan of its own, otherwise nothing is written
/// (`plan_blocked`). The loudness setting applies to every track alike.
pub fn export_languages(
    project: &VideoProject,
    dir: &Path,
    languages: &[(&str, Option<&str>)],
    video: &Path,
    mp4: &Path,
) -> Result<ExportReport, VideoError> {
    if languages.is_empty() {
        return Err(VideoError::invalid(codes::PLAN_BLOCKED));
    }
    let tags: std::collections::BTreeSet<&str> = languages.iter().map(|(l, _)| *l).collect();
    if tags.len() != languages.len() {
        return Err(VideoError::invalid(codes::PROJECT_INVALID));
    }
    let mut plans = Vec::new();
    for (l, _) in languages {
        let plan = render_plan(project, l)?;
        if !plan.ready() {
            return Err(VideoError::invalid(codes::PLAN_BLOCKED));
        }
        plans.push(plan);
    }
    if let Some(expected) = &project.media.sha256
        && &at(file_sha256(video), video)? != expected
    {
        return Err(VideoError::invalid(codes::MEDIA_CHANGED).with_path(video));
    }
    if !encoder_available() {
        return Err(VideoError::failure(codes::ENCODER_MISSING));
    }
    ensure_parent(mp4)?;
    let work = tempfile::tempdir()?;
    let mut loudness = Vec::new();
    let mut wavs = Vec::new();
    let mut srts = Vec::new();
    for (l, _) in languages {
        let (speech, report) = normalized(
            l,
            assemble_speech(project, dir, l)?,
            project.settings.speaker_loudness.as_ref(),
        )?;
        loudness.extend(report);
        let wav = work.path().join(format!("speech-{l}.wav"));
        export_audio(&speech, ExportProfile::Wav, &wav)?;
        wavs.push(wav);
        let srt = work.path().join(format!("subtitles-{l}.srt"));
        fs::write(&srt, subtitle_files(project, l)?.srt)?;
        srts.push(srt);
    }
    let mix = project.settings.mix;
    let spec = MultiMuxSpec {
        video,
        tracks: languages
            .iter()
            .zip(&wavs)
            .map(|((l, title), wav)| SpeechTrack {
                speech: wav,
                language: l,
                title: Some(title.unwrap_or(l)),
                speaker_gain_db: mix.speaker_gain_db,
            })
            .collect(),
        subtitles: languages
            .iter()
            .zip(&srts)
            .map(|((l, _), srt)| SubtitleInput { srt, language: l })
            .collect(),
        duration_ms: project.media.duration_ms,
    };
    at(mux_mp4_multi(&spec, mp4), mp4)?;
    let n = u32::try_from(languages.len()).unwrap_or(u32::MAX);
    Ok(ExportReport {
        plan_fingerprint: plans
            .iter()
            .map(|p| p.fingerprint.as_str())
            .collect::<Vec<_>>()
            .join("+"),
        duration_ms: project.media.duration_ms,
        files: vec![described("mp4", mp4)?],
        verify: Some(verify_mp4_tracks(mp4, project.media.duration_ms, n, n)?),
        speaker_loudness: loudness,
    })
}
