use std::{fmt, path::PathBuf};

use serde::{Deserialize, Serialize};

/// What to transcribe. The path is user data and stays out of `Debug`.
#[derive(Clone, PartialEq, Eq)]
pub struct TranscribeRequest {
    /// Audio file (WAV, MP3, FLAC or Ogg). Local only.
    pub audio: PathBuf,
    /// Language code such as `de`; `None` lets the recognizer detect it.
    pub language: Option<String>,
}

impl TranscribeRequest {
    pub fn new(audio: impl Into<PathBuf>, language: Option<&str>) -> Self {
        Self {
            audio: audio.into(),
            language: language.map(str::to_owned),
        }
    }
}

impl fmt::Debug for TranscribeRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TranscribeRequest")
            .field("language", &self.language)
            .finish_non_exhaustive()
    }
}

/// One recognized passage with its position in the audio.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TranscriptSegment {
    pub start_ms: u64,
    pub end_ms: u64,
    /// Recognized text. User content: redacted from `Debug`.
    pub text: String,
}

impl fmt::Debug for TranscriptSegment {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TranscriptSegment")
            .field("start_ms", &self.start_ms)
            .field("end_ms", &self.end_ms)
            .field("text_chars", &self.text.chars().count())
            .finish()
    }
}

/// Result of a transcription.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Transcript {
    /// Language the recognizer used or detected.
    pub language: String,
    pub segments: Vec<TranscriptSegment>,
}

impl Transcript {
    /// The recognized text, passages joined by single spaces.
    pub fn text(&self) -> String {
        self.segments
            .iter()
            .map(|s| s.text.trim())
            .filter(|t| !t.is_empty())
            .collect::<Vec<_>>()
            .join(" ")
    }
}

impl fmt::Debug for Transcript {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Transcript")
            .field("language", &self.language)
            .field("segments", &self.segments.len())
            .finish()
    }
}
