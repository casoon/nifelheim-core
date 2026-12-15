//! Recognition with language choice (`ASR-02`): detect the language or force one, and get an
//! editable transcript.

use std::path::PathBuf;

use nifelheim_domain::ErrorClass;

use crate::{
    TranscribeError, TranscribeRequest, Transcriber, TranscriptDoc, doc::is_language_code,
};

/// What the user wants for the language of a recognition.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LanguageChoice {
    /// Let the recognizer detect it.
    Detect,
    /// Force this language (`de`, `en`, `pt-BR`).
    Fixed(String),
}

impl LanguageChoice {
    pub fn parse(s: &str) -> Result<Self, TranscribeError> {
        if s == "auto" {
            return Ok(Self::Detect);
        }
        if is_language_code(s) {
            Ok(Self::Fixed(s.to_owned()))
        } else {
            Err(TranscribeError::new(
                ErrorClass::InvalidInput,
                crate::codes::LANGUAGE_UNSUPPORTED,
            ))
        }
    }
}

/// Transcribes `audio` and returns the editable transcript plus the number of segments the
/// normalization of the recognizer output changed or dropped. A forced language is recorded as
/// `language_override`; `detected_language` is what the recognizer reported back.
pub async fn transcribe_doc<T: Transcriber>(
    asr: &T,
    audio: PathBuf,
    duration_ms: u64,
    language: &LanguageChoice,
) -> Result<(TranscriptDoc, usize), TranscribeError> {
    let wanted = match language {
        LanguageChoice::Detect => None,
        LanguageChoice::Fixed(l) => Some(l.as_str()),
    };
    let transcript = asr
        .transcribe(TranscribeRequest::new(audio, wanted))
        .await?;
    let (mut doc, adjusted) =
        TranscriptDoc::from_transcript(&transcript, duration_ms).map_err(|_| {
            TranscribeError::new(ErrorClass::WorkerFailure, crate::codes::OUTPUT_INVALID)
        })?;
    doc.language_override = wanted.map(str::to_owned);
    Ok((doc, adjusted))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::FakeTranscriber;

    #[test]
    fn choices_parse() {
        assert_eq!(
            LanguageChoice::parse("auto").unwrap(),
            LanguageChoice::Detect
        );
        assert_eq!(
            LanguageChoice::parse("de").unwrap(),
            LanguageChoice::Fixed("de".into())
        );
        assert_eq!(
            LanguageChoice::parse("Deutsch").unwrap_err().code(),
            "language_unsupported"
        );
    }

    #[tokio::test]
    async fn a_forced_language_is_recorded_beside_the_detected_one() {
        let asr = FakeTranscriber::new().with_default("Hallo Welt");
        let (doc, _) = transcribe_doc(&asr, "a.wav".into(), 5_000, &LanguageChoice::Detect)
            .await
            .unwrap();
        assert_eq!(
            (
                doc.detected_language.as_str(),
                doc.language_override.as_deref()
            ),
            ("de", None)
        );
        let (doc, _) = transcribe_doc(
            &asr,
            "a.wav".into(),
            5_000,
            &LanguageChoice::Fixed("en".into()),
        )
        .await
        .unwrap();
        // The fake reports the language it was asked for, like a recognizer that was told to.
        assert_eq!(doc.detected_language, "en");
        assert_eq!(doc.language_override.as_deref(), Some("en"));
        assert_eq!(doc.language(), "en");
        assert_eq!(doc.segments.len(), 1);
    }

    #[tokio::test]
    async fn silence_is_an_empty_transcript() {
        let asr = FakeTranscriber::new().with_default("");
        let (doc, _) = transcribe_doc(&asr, "a.wav".into(), 5_000, &LanguageChoice::Detect)
            .await
            .unwrap();
        assert!(doc.segments.is_empty());
        assert!(doc.validate().is_empty());
    }
}
