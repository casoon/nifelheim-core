//! Worker for the process tests: speaks the protocol over stdin/stdout and answers from a
//! `FakeTranscriber`. File names containing `fail` produce a worker error; everything else
//! is the text "hallo welt". Not a recognizer.

use nifelheim_domain::ErrorClass;
use nifelheim_transcribe::{
    FakeTranscriber, TranscribeError, TranscribeRequest, Transcriber, Transcript, serve,
};
use tokio::io::BufReader;

struct Worker(FakeTranscriber);

impl Transcriber for Worker {
    async fn transcribe(&self, request: TranscribeRequest) -> Result<Transcript, TranscribeError> {
        if request.audio.to_str().is_some_and(|p| p.contains("fail")) {
            return Err(TranscribeError::new(
                ErrorClass::WorkerFailure,
                "out_of_memory",
            ));
        }
        self.0.transcribe(request).await
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let worker = Worker(FakeTranscriber::new().with_default("hallo welt"));
    let _ = serve(
        &worker,
        "fake-worker",
        &["de"],
        BufReader::new(tokio::io::stdin()),
        tokio::io::stdout(),
    )
    .await;
}
