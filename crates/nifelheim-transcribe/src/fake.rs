//! Deterministic transcriber for tests: answers from a table, no model, no process. Results
//! from it say nothing about recognition quality.

use std::{
    collections::BTreeMap,
    sync::{
        Mutex,
        atomic::{AtomicUsize, Ordering},
    },
};

use nifelheim_domain::ErrorClass;

use crate::{
    TranscribeError, TranscribeRequest, Transcriber, Transcript, TranscriptSegment, codes,
};

#[derive(Default)]
pub struct FakeTranscriber {
    by_file_name: Mutex<BTreeMap<String, String>>,
    default_text: Mutex<Option<String>>,
    fail_with: Mutex<Option<&'static str>>,
    calls: AtomicUsize,
}

impl FakeTranscriber {
    pub fn new() -> Self {
        Self::default()
    }

    /// Answer for the audio file with this file name.
    #[must_use]
    pub fn with(self, file_name: &str, text: &str) -> Self {
        self.by_file_name
            .lock()
            .expect("lock")
            .insert(file_name.to_owned(), text.to_owned());
        self
    }

    /// Answer for every other file. Without it, an unknown file is `audio_missing`.
    #[must_use]
    pub fn with_default(self, text: &str) -> Self {
        *self.default_text.lock().expect("lock") = Some(text.to_owned());
        self
    }

    /// Every call fails with this worker error code.
    #[must_use]
    pub fn failing(self, code: &'static str) -> Self {
        *self.fail_with.lock().expect("lock") = Some(code);
        self
    }

    pub fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

impl Transcriber for FakeTranscriber {
    async fn transcribe(&self, request: TranscribeRequest) -> Result<Transcript, TranscribeError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        if let Some(code) = *self.fail_with.lock().expect("lock") {
            return Err(TranscribeError::new(ErrorClass::WorkerFailure, code));
        }
        let name = request
            .audio
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default();
        let text = self
            .by_file_name
            .lock()
            .expect("lock")
            .get(name)
            .cloned()
            .or_else(|| self.default_text.lock().expect("lock").clone())
            .ok_or_else(|| TranscribeError::invalid(codes::AUDIO_MISSING))?;
        Ok(Transcript {
            language: request.language.unwrap_or_else(|| "de".to_owned()),
            segments: if text.is_empty() {
                Vec::new()
            } else {
                vec![TranscriptSegment {
                    start_ms: 0,
                    end_ms: 1_000,
                    text,
                }]
            },
        })
    }
}
