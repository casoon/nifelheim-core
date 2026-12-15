//! Hand-over of a transcript to a video timeline (`ASR-04`): cues with millisecond and frame
//! positions for a given frame rate, in a versioned structure the video studio
//! reads. The structure carries no paths; the source is identified by its kind, duration and
//! optional SHA-256.

use std::fmt;

use serde::{Deserialize, Serialize};

use crate::{EditCode, TranscriptDoc};

pub const TIMELINE_VERSION: u32 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceKind {
    Audio,
    Video,
}

/// A frame rate as a fraction, e.g. 25/1 or 30000/1001.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct FrameRate {
    pub num: u32,
    pub den: u32,
}

impl FrameRate {
    pub fn new(num: u32, den: u32) -> Result<Self, TimelineError> {
        if num == 0 || den == 0 || num / den > 1000 {
            return Err(TimelineError::FrameRate);
        }
        Ok(Self { num, den })
    }

    /// The frame that starts at or nearest to `ms` (half up).
    pub fn frame_at(self, ms: u64) -> u64 {
        let n = u128::from(ms) * u128::from(self.num);
        let d = 1000 * u128::from(self.den);
        u64::try_from((n * 2 + d) / (2 * d)).unwrap_or(u64::MAX)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum TimelineError {
    #[error("transcript is not valid: {}", .0.as_str())]
    Invalid(EditCode),
    #[error("invalid frame rate")]
    FrameRate,
    /// After rounding to frames a cue has no length or overlaps its predecessor.
    #[error("cue {0} does not fit the frame grid")]
    FrameGrid(usize),
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TimelineCue {
    /// `c001`, `c002`, ...: stable within one hand-over.
    pub id: String,
    pub start_ms: u64,
    pub end_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_frame: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end_frame: Option<u64>,
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub speaker: Option<String>,
}

impl fmt::Debug for TimelineCue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TimelineCue")
            .field("id", &self.id)
            .field("start_ms", &self.start_ms)
            .field("end_ms", &self.end_ms)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TimelineSource {
    pub kind: SourceKind,
    pub duration_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TimelineHandoff {
    pub version: u32,
    pub source: TimelineSource,
    /// The effective language of the transcript.
    pub language: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frame_rate: Option<FrameRate>,
    pub cues: Vec<TimelineCue>,
}

impl TimelineHandoff {
    /// Cues in milliseconds from a valid transcript.
    pub fn from_doc(
        doc: &TranscriptDoc,
        kind: SourceKind,
        sha256: Option<String>,
    ) -> Result<Self, TimelineError> {
        if let Some(f) = doc.validate().first() {
            return Err(TimelineError::Invalid(f.code));
        }
        Ok(Self {
            version: TIMELINE_VERSION,
            source: TimelineSource {
                kind,
                duration_ms: doc.duration_ms,
                sha256,
            },
            language: doc.language().to_owned(),
            frame_rate: None,
            cues: doc
                .segments
                .iter()
                .enumerate()
                .map(|(i, s)| TimelineCue {
                    id: format!("c{:03}", i + 1),
                    start_ms: s.start_ms,
                    end_ms: s.end_ms,
                    start_frame: None,
                    end_frame: None,
                    text: s.text.clone(),
                    speaker: s.speaker.clone(),
                })
                .collect(),
        })
    }

    /// Adds frame positions. Fails if rounding to the grid gives a cue no length or lets it
    /// overlap the previous one: the video studio gets a grid it can place cues on.
    pub fn with_frames(mut self, rate: FrameRate) -> Result<Self, TimelineError> {
        let mut prev_end = 0;
        for (i, c) in self.cues.iter_mut().enumerate() {
            let (s, e) = (rate.frame_at(c.start_ms), rate.frame_at(c.end_ms));
            if e <= s || s < prev_end {
                return Err(TimelineError::FrameGrid(i));
            }
            prev_end = e;
            c.start_frame = Some(s);
            c.end_frame = Some(e);
        }
        self.frame_rate = Some(rate);
        Ok(self)
    }

    pub fn to_json(&self) -> Vec<u8> {
        let mut v = serde_json::to_vec_pretty(self).expect("plain data serializes");
        v.push(b'\n');
        v
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{DocSegment, TRANSCRIPT_DOC_VERSION};

    fn doc(segs: &[(u64, u64)]) -> TranscriptDoc {
        TranscriptDoc {
            version: TRANSCRIPT_DOC_VERSION,
            revision: 0,
            duration_ms: 60_000,
            detected_language: "de".into(),
            language_override: Some("en".into()),
            segments: segs
                .iter()
                .map(|(s, e)| DocSegment {
                    start_ms: *s,
                    end_ms: *e,
                    text: "x".into(),
                    speaker: Some("S1".into()),
                })
                .collect(),
        }
    }

    #[test]
    fn frames_round_half_up_on_the_grid() {
        let r = FrameRate::new(25, 1).unwrap();
        assert_eq!(r.frame_at(0), 0);
        assert_eq!(r.frame_at(1_000), 25);
        assert_eq!(r.frame_at(20), 1); // 0.5 frame rounds up
        assert_eq!(r.frame_at(19), 0);
        let ntsc = FrameRate::new(30_000, 1_001).unwrap();
        assert_eq!(ntsc.frame_at(1_001), 30);
    }

    #[test]
    fn handoff_carries_language_speaker_and_frames() {
        let h =
            TimelineHandoff::from_doc(&doc(&[(0, 1_000), (1_000, 2_500)]), SourceKind::Video, None)
                .unwrap()
                .with_frames(FrameRate::new(25, 1).unwrap())
                .unwrap();
        assert_eq!(h.language, "en");
        assert_eq!(h.cues[1].id, "c002");
        assert_eq!(
            (h.cues[1].start_frame, h.cues[1].end_frame),
            (Some(25), Some(63))
        );
        assert_eq!(h.cues[0].speaker.as_deref(), Some("S1"));
        let json = String::from_utf8(h.to_json()).unwrap();
        assert!(json.contains("\"startFrame\""));
        let back: TimelineHandoff = serde_json::from_str(&json).unwrap();
        assert_eq!(back, h);
    }

    #[test]
    fn cues_that_collapse_on_the_grid_are_refused() {
        // 60 to 110 ms at 10 fps: both marks round to frame 1.
        let h = TimelineHandoff::from_doc(&doc(&[(60, 110)]), SourceKind::Audio, None).unwrap();
        assert_eq!(
            h.with_frames(FrameRate::new(10, 1).unwrap()),
            Err(TimelineError::FrameGrid(0))
        );
        assert_eq!(FrameRate::new(0, 1), Err(TimelineError::FrameRate));
    }

    #[test]
    fn an_invalid_transcript_has_no_handoff() {
        assert_eq!(
            TimelineHandoff::from_doc(&doc(&[(0, 1_000), (500, 2_000)]), SourceKind::Audio, None),
            Err(TimelineError::Invalid(EditCode::Overlap))
        );
    }
}
