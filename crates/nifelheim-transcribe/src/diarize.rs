//! Optional local speaker separation (`ASR-05`, KANN): a trait for a diarizer module, a fake
//! for tests and the assignment of speaker turns to transcript segments. No diarization model
//! ships with nifelheim; the labels are always correctable by hand
//! (`TranscriptDoc::set_speaker`, `rename_speaker`).

use std::{
    collections::BTreeMap,
    future::Future,
    path::PathBuf,
    sync::{
        Mutex,
        atomic::{AtomicUsize, Ordering},
    },
};

use serde::{Deserialize, Serialize};

use crate::{TranscribeError, TranscriptDoc};

/// A stretch of audio in which one speaker talks.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SpeakerTurn {
    pub start_ms: u64,
    pub end_ms: u64,
    pub speaker: String,
}

/// Separates speakers of a local audio file. Offline like every recognizer; errors carry codes
/// only.
pub trait Diarizer: Send + Sync {
    fn diarize(
        &self,
        audio: PathBuf,
    ) -> impl Future<Output = Result<Vec<SpeakerTurn>, TranscribeError>> + Send;
}

/// Answers from a table by file name. Results say nothing about separation quality.
#[derive(Default)]
pub struct FakeDiarizer {
    by_file_name: Mutex<BTreeMap<String, Vec<SpeakerTurn>>>,
    calls: AtomicUsize,
}

impl FakeDiarizer {
    pub fn new() -> Self {
        Self::default()
    }

    #[must_use]
    pub fn with(self, file_name: &str, turns: Vec<SpeakerTurn>) -> Self {
        self.by_file_name
            .lock()
            .expect("lock")
            .insert(file_name.to_owned(), turns);
        self
    }

    pub fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

impl Diarizer for FakeDiarizer {
    async fn diarize(&self, audio: PathBuf) -> Result<Vec<SpeakerTurn>, TranscribeError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let name = audio
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default();
        self.by_file_name
            .lock()
            .expect("lock")
            .get(name)
            .cloned()
            .ok_or_else(|| {
                TranscribeError::new(nifelheim_domain::ErrorClass::InvalidInput, "audio_missing")
            })
    }
}

/// Gives every segment the speaker whose turns overlap it most; a tie goes to the speaker
/// that appears first. Segments without any overlap keep no speaker. Existing labels are
/// replaced. Returns how many segments got a speaker. Bumps the revision once.
pub fn assign_speakers(doc: &mut TranscriptDoc, turns: &[SpeakerTurn]) -> usize {
    let mut assigned = 0;
    for seg in &mut doc.segments {
        let mut best: Option<(&str, u64)> = None;
        let mut order: Vec<&str> = Vec::new();
        let mut overlap: BTreeMap<&str, u64> = BTreeMap::new();
        for t in turns {
            let lo = seg.start_ms.max(t.start_ms);
            let hi = seg.end_ms.min(t.end_ms);
            if hi > lo {
                if !order.contains(&t.speaker.as_str()) {
                    order.push(&t.speaker);
                }
                *overlap.entry(&t.speaker).or_default() += hi - lo;
            }
        }
        for sp in order {
            let o = overlap[sp];
            if best.is_none_or(|(_, b)| o > b) {
                best = Some((sp, o));
            }
        }
        seg.speaker = best.map(|(s, _)| s.to_owned());
        assigned += usize::from(seg.speaker.is_some());
    }
    doc.revision += 1;
    assigned
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{DocSegment, TRANSCRIPT_DOC_VERSION};

    fn doc() -> TranscriptDoc {
        let seg = |s, e| DocSegment {
            start_ms: s,
            end_ms: e,
            text: "x".into(),
            speaker: None,
        };
        TranscriptDoc {
            version: TRANSCRIPT_DOC_VERSION,
            revision: 0,
            duration_ms: 10_000,
            detected_language: "de".into(),
            language_override: None,
            segments: vec![seg(0, 2_000), seg(2_000, 4_000), seg(6_000, 8_000)],
        }
    }

    fn turn(s: u64, e: u64, who: &str) -> SpeakerTurn {
        SpeakerTurn {
            start_ms: s,
            end_ms: e,
            speaker: who.into(),
        }
    }

    #[test]
    fn the_speaker_with_the_largest_overlap_wins() {
        let mut d = doc();
        let n = assign_speakers(
            &mut d,
            &[
                turn(0, 1_500, "A"),
                turn(1_500, 3_500, "B"),
                turn(3_500, 4_000, "A"),
            ],
        );
        assert_eq!(n, 2);
        assert_eq!(d.segments[0].speaker.as_deref(), Some("A"));
        assert_eq!(d.segments[1].speaker.as_deref(), Some("B"));
        assert_eq!(d.segments[2].speaker, None, "no turn there");
        assert!(d.validate().is_empty());
        assert_eq!(d.revision, 1);
    }

    #[test]
    fn a_tie_goes_to_the_first_speaker_and_the_result_is_correctable() {
        let mut d = doc();
        assign_speakers(&mut d, &[turn(0, 1_000, "B"), turn(1_000, 2_000, "A")]);
        assert_eq!(d.segments[0].speaker.as_deref(), Some("B"));
        d.set_speaker(0, Some("A")).unwrap();
        assert_eq!(d.rename_speaker("A", "Anna").unwrap(), 1);
        assert_eq!(d.segments[0].speaker.as_deref(), Some("Anna"));
    }

    #[tokio::test]
    async fn the_fake_answers_by_file_name() {
        let f = FakeDiarizer::new().with("a.wav", vec![turn(0, 1, "A")]);
        assert_eq!(f.diarize("x/a.wav".into()).await.unwrap().len(), 1);
        assert_eq!(
            f.diarize("b.wav".into()).await.unwrap_err().code(),
            "audio_missing"
        );
        assert_eq!(f.calls(), 2);
    }
}
