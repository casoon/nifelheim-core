use std::{future::Future, sync::Arc};

use crate::{TranscribeError, TranscribeRequest, Transcript};

/// The transcription contract (`ASR-01`): local audio file in, timed transcript out.
///
/// Semantics every implementation keeps:
/// - Fully offline: nothing is downloaded, a missing model is `model_missing`.
/// - A missing audio file is `audio_missing` (`InvalidInput`), an unsupported container
///   `audio_unsupported`.
/// - Silence or music without speech is an empty transcript, not an error.
/// - Errors carry codes only, never audio paths or recognized text (NFR-08).
pub trait Transcriber: Send + Sync {
    fn transcribe(
        &self,
        request: TranscribeRequest,
    ) -> impl Future<Output = Result<Transcript, TranscribeError>> + Send;
}

impl<T: Transcriber> Transcriber for Arc<T> {
    async fn transcribe(&self, request: TranscribeRequest) -> Result<Transcript, TranscribeError> {
        self.as_ref().transcribe(request).await
    }
}

impl<T: Transcriber> Transcriber for &T {
    async fn transcribe(&self, request: TranscribeRequest) -> Result<Transcript, TranscribeError> {
        (**self).transcribe(request).await
    }
}
