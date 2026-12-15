//! Subtitle sync (`VID-05`): subtitles of a language follow the segments' time marks and are
//! checked to end inside the video. Export and parsers are those of the transcription studio.

use nifelheim_transcribe::{
    DocSegment, SubtitleFormat, TRANSCRIPT_DOC_VERSION, TranscriptDoc, check_cues,
    export_subtitles, parse_srt, parse_vtt,
};

use crate::{VideoError, VideoProject, codes, text::spoken_text};

/// The subtitles of a language as a transcript document on the time base of the video. A
/// cue runs over the segment's window; pause markers are not text. Refused with the first
/// finding's code (`overlap`, `beyond_source`, `too_short`, ...) if the cues would not be
/// valid.
pub fn subtitle_doc(project: &VideoProject, language: &str) -> Result<TranscriptDoc, VideoError> {
    let t = project.track(language)?;
    let doc = TranscriptDoc {
        version: TRANSCRIPT_DOC_VERSION,
        revision: 0,
        duration_ms: project.media.duration_ms,
        detected_language: t.language.clone(),
        language_override: None,
        segments: t
            .segments
            .iter()
            .map(|s| DocSegment {
                start_ms: s.start_ms,
                end_ms: s.target_end_ms,
                text: spoken_text(&s.text),
                speaker: None,
            })
            .collect(),
    };
    if let Some(f) = doc.validate().first() {
        return Err(VideoError::invalid(f.code.as_str()));
    }
    Ok(doc)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Subtitles {
    pub srt: String,
    pub vtt: String,
    pub cues: usize,
}

/// SRT and WebVTT of a language, each read back with the independent parsers and checked
/// against the duration of the video before they are returned.
pub fn subtitle_files(project: &VideoProject, language: &str) -> Result<Subtitles, VideoError> {
    let doc = subtitle_doc(project, language)?;
    let bad = || VideoError::failure(codes::SUBTITLES_INVALID);
    let srt = export_subtitles(&doc, SubtitleFormat::Srt).map_err(|_| bad())?;
    let vtt = export_subtitles(&doc, SubtitleFormat::Vtt).map_err(|_| bad())?;
    for cues in [
        parse_srt(&srt).map_err(|_| bad())?,
        parse_vtt(&vtt).map_err(|_| bad())?,
    ] {
        if cues.len() != doc.segments.len() || !check_cues(&cues, doc.duration_ms).is_empty() {
            return Err(bad());
        }
    }
    Ok(Subtitles {
        srt,
        vtt,
        cues: doc.segments.len(),
    })
}
