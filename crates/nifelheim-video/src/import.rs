//! Import (`VID-01`, `DUB-03`, `ASR-04`): a silent video with a script, or a video with sound
//! through transcription (the recognizer is a trait; tests use a fake).

use std::path::Path;

use nifelheim_transcribe::{
    LanguageChoice, SourceKind, TimelineHandoff, Transcriber, TranscriptDoc, extract_audio,
    transcribe_doc,
};

use crate::{
    MediaMeta, Segment, TextImport, TextOptions, VideoError, VideoProject, build_segments, codes,
    lines_from_text, parse_script,
};

/// Project of a video and its script. The script is Markdown with time marks or SRT/VTT.
pub fn project_from_script(
    media: MediaMeta,
    language: &str,
    script: &str,
    default_speaker: &str,
) -> Result<VideoProject, VideoError> {
    let segments = build_segments(&parse_script(script)?, media.duration_ms, default_speaker)?;
    let mut p = VideoProject::new(media);
    p.add_source_track(language, segments)?;
    Ok(p)
}

/// Project of a video and a plain text without time marks: sentences, laid over the video by
/// length ([`lines_from_text`], a heuristic). The report carries the warnings and the note on
/// the timing.
pub fn project_from_text(
    media: MediaMeta,
    language: &str,
    text: &str,
    default_speaker: &str,
    options: &TextOptions,
) -> Result<(VideoProject, TextImport), VideoError> {
    let import = lines_from_text(text, media.duration_ms, options)?;
    let segments = build_segments(&import.lines, media.duration_ms, default_speaker)?;
    let mut p = VideoProject::new(media);
    p.add_source_track(language, segments)?;
    Ok((p, import))
}

/// Project from a transcript of the video's sound: the segments come from the hand-over
/// structure of the transcription studio (`ASR-04`), the language is the transcript's.
pub fn project_from_transcript(
    media: MediaMeta,
    doc: &TranscriptDoc,
    default_speaker: &str,
) -> Result<VideoProject, VideoError> {
    let handoff = TimelineHandoff::from_doc(doc, SourceKind::Video, media.sha256.clone())
        .map_err(|_| VideoError::invalid(codes::SCRIPT_INVALID))?;
    if handoff.cues.is_empty() {
        return Err(VideoError::invalid(codes::SCRIPT_INVALID));
    }
    let segments = handoff
        .cues
        .iter()
        .map(|c| Segment {
            id: c.id.clone(),
            scene_id: c.id.clone(),
            speaker: c
                .speaker
                .clone()
                .unwrap_or_else(|| default_speaker.to_owned()),
            text: c.text.clone(),
            start_ms: c.start_ms,
            target_end_ms: c.end_ms,
            pinned: false,
            revision: 0,
            retime: None,
            take: None,
        })
        .collect();
    let mut p = VideoProject::new(media);
    p.add_source_track(&handoff.language, segments)?;
    Ok(p)
}

/// Project from the sound of `video`: the first audio stream is extracted (ffmpeg) into
/// `work_dir/original.wav`, transcribed, and turned into segments. A silent video is refused
/// with `no_audio_stream`.
pub async fn import_with_audio<T: Transcriber>(
    asr: &T,
    video: &Path,
    media: MediaMeta,
    work_dir: &Path,
    language: &LanguageChoice,
    default_speaker: &str,
) -> Result<VideoProject, VideoError> {
    if media.audio_streams == 0 {
        return Err(VideoError::invalid(codes::NO_AUDIO_STREAM));
    }
    let wav = work_dir.join("original.wav");
    let extracted = extract_audio(video, &wav)?;
    let (doc, _adjusted) = transcribe_doc(
        asr,
        wav,
        extracted.duration_ms.min(media.duration_ms),
        language,
    )
    .await?;
    project_from_transcript(media, &doc, default_speaker)
}
