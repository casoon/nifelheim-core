//! The editable transcript (`ASR-02`, `ASR-03`, `ASR-05`): recognized segments with time marks
//! that the user corrects. Every editing operation is transactional: it validates the result
//! (monotone, no overlaps, every segment inside the source duration and of a minimum length)
//! and leaves the transcript untouched if the result would be invalid.
//!
//! User text never appears in `Debug` output or in error values (NFR-08).

use std::fmt;

use serde::{Deserialize, Serialize};

use crate::{Transcript, TranscriptSegment};

pub const TRANSCRIPT_DOC_VERSION: u32 = 1;
/// Size limit for a transcript file read from disk.
pub const MAX_TRANSCRIPT_BYTES: u64 = 32 << 20;
/// Shortest segment the editor accepts, in milliseconds. A technical lower bound (a segment
/// must be able to carry a frame of a timeline), not a readability rule for subtitles.
pub const MIN_SEGMENT_MS: u64 = 50;
const MAX_SPEAKER_CHARS: usize = 64;

/// Why an edit or a document was refused. Codes only.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, thiserror::Error)]
#[error("transcript edit refused: {}", .0.as_str())]
pub struct EditError(pub EditCode);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum EditCode {
    IndexOutOfRange,
    /// A segment ends before it starts or has no length.
    InvalidTime,
    /// A segment starts before the previous one ends, or the order is wrong.
    Overlap,
    /// A segment ends after the source duration.
    BeyondSource,
    TooShort,
    EmptyText,
    InvalidSplit,
    SpeakerConflict,
    InvalidSpeaker,
    InvalidLanguage,
    /// The file is not a transcript of a supported version.
    InvalidDocument,
    TooNew,
}

impl EditCode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::IndexOutOfRange => "index_out_of_range",
            Self::InvalidTime => "invalid_time",
            Self::Overlap => "overlap",
            Self::BeyondSource => "beyond_source",
            Self::TooShort => "too_short",
            Self::EmptyText => "empty_text",
            Self::InvalidSplit => "invalid_split",
            Self::SpeakerConflict => "speaker_conflict",
            Self::InvalidSpeaker => "invalid_speaker",
            Self::InvalidLanguage => "invalid_language",
            Self::InvalidDocument => "invalid_document",
            Self::TooNew => "too_new",
        }
    }
}

impl From<EditCode> for EditError {
    fn from(c: EditCode) -> Self {
        Self(c)
    }
}

/// A finding of [`TranscriptDoc::validate`]: a code and the segment it concerns.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Finding {
    pub code: EditCode,
    /// Zero-based segment index; `None` for the document as a whole.
    pub segment: Option<usize>,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DocSegment {
    pub start_ms: u64,
    pub end_ms: u64,
    /// User content: redacted from `Debug`.
    pub text: String,
    /// Speaker label (`ASR-05`), set by a diarizer or by hand.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub speaker: Option<String>,
}

impl fmt::Debug for DocSegment {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DocSegment")
            .field("start_ms", &self.start_ms)
            .field("end_ms", &self.end_ms)
            .field("text_chars", &self.text.chars().count())
            .finish_non_exhaustive()
    }
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TranscriptDoc {
    pub version: u32,
    /// Counts accepted edits.
    #[serde(default)]
    pub revision: u64,
    /// Duration of the source audio: the limit for every time mark.
    pub duration_ms: u64,
    /// Language the recognizer reported.
    pub detected_language: String,
    /// Language the user forced (`ASR-02`); wins over the detected one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub language_override: Option<String>,
    pub segments: Vec<DocSegment>,
}

impl fmt::Debug for TranscriptDoc {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TranscriptDoc")
            .field("revision", &self.revision)
            .field("duration_ms", &self.duration_ms)
            .field("segments", &self.segments.len())
            .finish_non_exhaustive()
    }
}

/// `^[a-z]{2,3}(-[A-Za-z0-9]{2,8})*$`, at most 16 characters.
pub fn is_language_code(s: &str) -> bool {
    let mut parts = s.split('-');
    let primary = parts.next().unwrap_or("");
    s.len() <= 16
        && (2..=3).contains(&primary.len())
        && primary.bytes().all(|b| b.is_ascii_lowercase())
        && parts.all(|p| (2..=8).contains(&p.len()) && p.bytes().all(|b| b.is_ascii_alphanumeric()))
}

/// Whitespace collapsed to single spaces, trimmed.
fn clean(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn valid_speaker(s: &str) -> bool {
    let n = s.chars().count();
    (1..=MAX_SPEAKER_CHARS).contains(&n) && !s.chars().any(char::is_control) && s.trim() == s
}

impl TranscriptDoc {
    /// A transcript of an audio file of `duration_ms`. Recognizers round and overshoot a
    /// little at the edges, so this normalizes instead of refusing: ends are clamped to the
    /// duration, a start before the previous end moves up to it, segments that end up empty,
    /// shorter than [`MIN_SEGMENT_MS`] or without text are dropped. The second value counts the
    /// segments that were changed or dropped.
    pub fn from_transcript(
        transcript: &Transcript,
        duration_ms: u64,
    ) -> Result<(Self, usize), EditError> {
        if !is_language_code(&transcript.language) {
            return Err(EditCode::InvalidLanguage.into());
        }
        let mut adjusted = 0;
        let mut segments: Vec<DocSegment> = Vec::new();
        let mut floor = 0u64;
        for s in &transcript.segments {
            let text = clean(&s.text);
            let start = s.start_ms.max(floor);
            let end = s.end_ms.min(duration_ms);
            if text.is_empty() || end <= start || end - start < MIN_SEGMENT_MS {
                adjusted += 1;
                continue;
            }
            if start != s.start_ms || end != s.end_ms || text != s.text {
                adjusted += 1;
            }
            floor = end;
            segments.push(DocSegment {
                start_ms: start,
                end_ms: end,
                text,
                speaker: None,
            });
        }
        Ok((
            Self {
                version: TRANSCRIPT_DOC_VERSION,
                revision: 0,
                duration_ms,
                detected_language: transcript.language.clone(),
                language_override: None,
                segments,
            },
            adjusted,
        ))
    }

    /// The language that counts: the override, else the detected one.
    pub fn language(&self) -> &str {
        self.language_override
            .as_deref()
            .unwrap_or(&self.detected_language)
    }

    /// Every finding of the whole document; empty means valid.
    pub fn validate(&self) -> Vec<Finding> {
        let mut out = Vec::new();
        let mut push = |code, segment| out.push(Finding { code, segment });
        if self.version != TRANSCRIPT_DOC_VERSION {
            push(EditCode::InvalidDocument, None);
        }
        if !is_language_code(&self.detected_language)
            || self
                .language_override
                .as_deref()
                .is_some_and(|l| !is_language_code(l))
        {
            push(EditCode::InvalidLanguage, None);
        }
        let mut prev_end = 0u64;
        for (i, s) in self.segments.iter().enumerate() {
            let at = Some(i);
            if s.end_ms <= s.start_ms {
                push(EditCode::InvalidTime, at);
            } else if s.end_ms - s.start_ms < MIN_SEGMENT_MS {
                push(EditCode::TooShort, at);
            }
            if s.end_ms > self.duration_ms {
                push(EditCode::BeyondSource, at);
            }
            if s.start_ms < prev_end {
                push(EditCode::Overlap, at);
            }
            if s.text.trim().is_empty() {
                push(EditCode::EmptyText, at);
            }
            if s.speaker.as_deref().is_some_and(|sp| !valid_speaker(sp)) {
                push(EditCode::InvalidSpeaker, at);
            }
            prev_end = prev_end.max(s.end_ms);
        }
        out
    }

    /// Applies `f` to a copy and keeps the result only if it is valid.
    fn edit(
        &mut self,
        f: impl FnOnce(&mut Self) -> Result<(), EditError>,
    ) -> Result<(), EditError> {
        let mut next = self.clone();
        f(&mut next)?;
        if let Some(first) = next.validate().first() {
            return Err(first.code.into());
        }
        next.revision += 1;
        *self = next;
        Ok(())
    }

    fn at(&mut self, index: usize) -> Result<&mut DocSegment, EditError> {
        self.segments
            .get_mut(index)
            .ok_or_else(|| EditCode::IndexOutOfRange.into())
    }

    pub fn set_text(&mut self, index: usize, text: &str) -> Result<(), EditError> {
        self.edit(|d| {
            d.at(index)?.text = clean(text);
            Ok(())
        })
    }

    pub fn set_times(&mut self, index: usize, start_ms: u64, end_ms: u64) -> Result<(), EditError> {
        self.edit(|d| {
            let s = d.at(index)?;
            s.start_ms = start_ms;
            s.end_ms = end_ms;
            Ok(())
        })
    }

    /// Splits segment `index` at `at_ms` into two; `text_a` and `text_b` are the texts of the
    /// halves. Both keep the speaker.
    pub fn split(
        &mut self,
        index: usize,
        at_ms: u64,
        text_a: &str,
        text_b: &str,
    ) -> Result<(), EditError> {
        self.edit(|d| {
            let s = d.at(index)?.clone();
            if at_ms <= s.start_ms || at_ms >= s.end_ms {
                return Err(EditCode::InvalidSplit.into());
            }
            let a = DocSegment {
                end_ms: at_ms,
                text: clean(text_a),
                ..s.clone()
            };
            let b = DocSegment {
                start_ms: at_ms,
                text: clean(text_b),
                ..s
            };
            d.segments.splice(index..=index, [a, b]);
            Ok(())
        })
    }

    /// Joins segment `index` and the next one. Differing speakers are a conflict.
    pub fn merge(&mut self, index: usize) -> Result<(), EditError> {
        self.edit(|d| {
            if index + 1 >= d.segments.len() {
                return Err(EditCode::IndexOutOfRange.into());
            }
            let b = d.segments.remove(index + 1);
            let a = &mut d.segments[index];
            if a.speaker != b.speaker {
                return Err(EditCode::SpeakerConflict.into());
            }
            a.end_ms = b.end_ms;
            a.text = clean(&format!("{} {}", a.text, b.text));
            Ok(())
        })
    }

    pub fn delete(&mut self, index: usize) -> Result<(), EditError> {
        self.edit(|d| {
            d.at(index)?;
            d.segments.remove(index);
            Ok(())
        })
    }

    /// Inserts a segment at its place in time order; returns its index.
    pub fn insert(&mut self, start_ms: u64, end_ms: u64, text: &str) -> Result<usize, EditError> {
        let mut index = 0;
        self.edit(|d| {
            index = d.segments.partition_point(|s| s.start_ms <= start_ms);
            d.segments.insert(
                index,
                DocSegment {
                    start_ms,
                    end_ms,
                    text: clean(text),
                    speaker: None,
                },
            );
            Ok(())
        })?;
        Ok(index)
    }

    /// Sets or clears the speaker of one segment (manual correction, `ASR-05`).
    pub fn set_speaker(&mut self, index: usize, speaker: Option<&str>) -> Result<(), EditError> {
        self.edit(|d| {
            d.at(index)?.speaker = speaker.map(str::to_owned);
            Ok(())
        })
    }

    /// Renames a speaker everywhere; merging into an existing label is allowed. Returns how many
    /// segments changed.
    pub fn rename_speaker(&mut self, from: &str, to: &str) -> Result<usize, EditError> {
        let mut n = 0;
        self.edit(|d| {
            for s in d
                .segments
                .iter_mut()
                .filter(|s| s.speaker.as_deref() == Some(from))
            {
                s.speaker = Some(to.to_owned());
                n += 1;
            }
            if n == 0 {
                return Err(EditCode::IndexOutOfRange.into());
            }
            Ok(())
        })?;
        Ok(n)
    }

    /// Sets or clears the language override (`ASR-02`).
    pub fn set_language_override(&mut self, language: Option<&str>) -> Result<(), EditError> {
        self.edit(|d| {
            d.language_override = language.map(str::to_owned);
            Ok(())
        })
    }

    /// Distinct speaker labels in order of first appearance.
    pub fn speakers(&self) -> Vec<&str> {
        let mut out: Vec<&str> = Vec::new();
        for s in self.segments.iter().filter_map(|s| s.speaker.as_deref()) {
            if !out.contains(&s) {
                out.push(s);
            }
        }
        out
    }

    /// The segments as a plain [`Transcript`] (language: the effective one).
    pub fn to_transcript(&self) -> Transcript {
        Transcript {
            language: self.language().to_owned(),
            segments: self
                .segments
                .iter()
                .map(|s| TranscriptSegment {
                    start_ms: s.start_ms,
                    end_ms: s.end_ms,
                    text: s.text.clone(),
                })
                .collect(),
        }
    }

    /// Parses and validates a transcript file.
    pub fn parse(bytes: &[u8]) -> Result<Self, EditError> {
        if bytes.len() as u64 > MAX_TRANSCRIPT_BYTES {
            return Err(EditCode::InvalidDocument.into());
        }
        let value: serde_json::Value =
            serde_json::from_slice(bytes).map_err(|_| EditError(EditCode::InvalidDocument))?;
        if value
            .get("version")
            .and_then(serde_json::Value::as_u64)
            .is_some_and(|v| v > u64::from(TRANSCRIPT_DOC_VERSION))
        {
            return Err(EditCode::TooNew.into());
        }
        let doc: Self =
            serde_json::from_value(value).map_err(|_| EditError(EditCode::InvalidDocument))?;
        match doc.validate().first() {
            Some(f) => Err(f.code.into()),
            None => Ok(doc),
        }
    }

    /// Pretty JSON with a trailing newline.
    pub fn to_json(&self) -> Vec<u8> {
        let mut v = serde_json::to_vec_pretty(self).expect("plain data serializes");
        v.push(b'\n');
        v
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn doc() -> TranscriptDoc {
        TranscriptDoc {
            version: TRANSCRIPT_DOC_VERSION,
            revision: 0,
            duration_ms: 10_000,
            detected_language: "de".into(),
            language_override: None,
            segments: vec![
                DocSegment {
                    start_ms: 0,
                    end_ms: 2_000,
                    text: "eins".into(),
                    speaker: None,
                },
                DocSegment {
                    start_ms: 2_000,
                    end_ms: 5_000,
                    text: "zwei".into(),
                    speaker: None,
                },
                DocSegment {
                    start_ms: 6_000,
                    end_ms: 9_000,
                    text: "drei".into(),
                    speaker: None,
                },
            ],
        }
    }

    #[test]
    fn a_valid_document_has_no_findings() {
        assert!(doc().validate().is_empty());
    }

    #[test]
    fn edits_that_break_monotony_or_duration_are_refused_and_change_nothing() {
        let mut d = doc();
        let before = d.clone();
        let cases = [
            (d.clone().set_times(1, 1_500, 5_000), EditCode::Overlap),
            (d.clone().set_times(1, 5_000, 2_000), EditCode::InvalidTime),
            (
                d.clone().set_times(2, 6_000, 10_001),
                EditCode::BeyondSource,
            ),
            (d.clone().set_times(0, 0, 10), EditCode::TooShort),
            (d.clone().set_text(0, "  \n "), EditCode::EmptyText),
            (d.clone().set_text(9, "x"), EditCode::IndexOutOfRange),
            (
                d.clone().set_speaker(0, Some(" x")),
                EditCode::InvalidSpeaker,
            ),
            (
                d.clone().set_language_override(Some("DE")),
                EditCode::InvalidLanguage,
            ),
        ];
        for (result, code) in cases {
            assert_eq!(result, Err(EditError(code)), "{code:?}");
        }
        assert!(d.set_times(1, 1_500, 5_000).is_err());
        assert_eq!(d, before, "a refused edit leaves the transcript alone");
    }

    #[test]
    fn accepted_edits_count_revisions_and_keep_the_order() {
        let mut d = doc();
        d.set_times(1, 2_500, 4_000).unwrap();
        d.set_text(0, "  eins\n  null ").unwrap();
        assert_eq!(d.segments[0].text, "eins null");
        assert_eq!(d.revision, 2);
        let at = d.insert(5_000, 5_500, "dazwischen").unwrap();
        assert_eq!(at, 2);
        assert!(d.validate().is_empty());
        assert_eq!(
            d.insert(5_200, 5_900, "x"),
            Err(EditError(EditCode::Overlap))
        );
    }

    #[test]
    fn split_and_merge_are_inverse_for_the_times() {
        let mut d = doc();
        d.split(1, 3_000, "zw", "ei").unwrap();
        assert_eq!(d.segments.len(), 4);
        assert_eq!(
            (d.segments[1].end_ms, d.segments[2].start_ms),
            (3_000, 3_000)
        );
        d.merge(1).unwrap();
        assert_eq!(d.segments[1], doc().segments[1].clone().tap_text("zw ei"));
        assert_eq!(
            d.split(1, 2_000, "a", "b"),
            Err(EditError(EditCode::InvalidSplit))
        );
        assert_eq!(d.merge(2), Err(EditError(EditCode::IndexOutOfRange)));
    }

    impl DocSegment {
        fn tap_text(mut self, t: &str) -> Self {
            self.text = t.into();
            self
        }
    }

    #[test]
    fn speakers_can_be_set_renamed_and_conflict_on_merge() {
        let mut d = doc();
        d.set_speaker(0, Some("S1")).unwrap();
        d.set_speaker(1, Some("S2")).unwrap();
        assert_eq!(d.merge(0), Err(EditError(EditCode::SpeakerConflict)));
        assert_eq!(d.rename_speaker("S2", "S1").unwrap(), 1);
        d.merge(0).unwrap();
        assert_eq!(d.speakers(), vec!["S1"]);
        assert!(d.rename_speaker("nobody", "x").is_err());
    }

    #[test]
    fn language_override_wins_and_is_validated() {
        let mut d = doc();
        assert_eq!(d.language(), "de");
        d.set_language_override(Some("en-GB")).unwrap();
        assert_eq!(d.language(), "en-GB");
        assert_eq!(d.detected_language, "de");
        d.set_language_override(None).unwrap();
        assert_eq!(d.language(), "de");
    }

    #[test]
    fn from_transcript_normalizes_recognizer_output() {
        let t = Transcript {
            language: "de".into(),
            segments: vec![
                TranscriptSegment {
                    start_ms: 0,
                    end_ms: 3_000,
                    text: " a ".into(),
                },
                // overlaps the previous one
                TranscriptSegment {
                    start_ms: 2_900,
                    end_ms: 6_000,
                    text: "b".into(),
                },
                // too short after clamping to the duration
                TranscriptSegment {
                    start_ms: 9_990,
                    end_ms: 12_000,
                    text: "c".into(),
                },
                // no text
                TranscriptSegment {
                    start_ms: 7_000,
                    end_ms: 8_000,
                    text: "  ".into(),
                },
            ],
        };
        let (d, adjusted) = TranscriptDoc::from_transcript(&t, 10_000).unwrap();
        assert!(d.validate().is_empty());
        assert_eq!(d.segments.len(), 2);
        assert_eq!(d.segments[1].start_ms, 3_000);
        assert_eq!(adjusted, 4);
    }

    #[test]
    fn parse_validates_and_rejects_newer_versions_and_unknown_fields() {
        let d = doc();
        assert_eq!(TranscriptDoc::parse(&d.to_json()).unwrap(), d);
        let mut v: serde_json::Value = serde_json::from_slice(&d.to_json()).unwrap();
        v["version"] = 2.into();
        assert_eq!(
            TranscriptDoc::parse(v.to_string().as_bytes()),
            Err(EditError(EditCode::TooNew))
        );
        v["version"] = 1.into();
        v["extra"] = 1.into();
        assert!(TranscriptDoc::parse(v.to_string().as_bytes()).is_err());
        let mut broken = doc();
        broken.segments[1].start_ms = 100;
        assert_eq!(
            TranscriptDoc::parse(&broken.to_json()),
            Err(EditError(EditCode::Overlap))
        );
        assert!(TranscriptDoc::parse(b"nope").is_err());
    }

    #[test]
    fn debug_hides_the_text() {
        let s = format!("{:?}", doc());
        assert!(!s.contains("zwei"));
        assert!(!format!("{:?}", doc().segments[0]).contains("eins"));
    }

    #[test]
    fn language_codes() {
        for ok in ["de", "en-GB", "yue", "zh-Hans"] {
            assert!(is_language_code(ok), "{ok}");
        }
        for bad in ["", "d", "DE", "de_DE", "de-", "german", "de-x"] {
            assert!(!is_language_code(bad), "{bad}");
        }
    }
}
