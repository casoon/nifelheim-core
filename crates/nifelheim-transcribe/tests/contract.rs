//! Protocol, fake, process adapter and whisper.cpp adapter. Everything here uses synthetic
//! audio and fixed texts. The runs against `whisper-cli` use whisper.cpp's own test model
//! (empty vocabulary behaviour): they prove that the adapter starts the program, passes the
//! arguments and reads its output, not that anything is recognized correctly.

use std::{path::PathBuf, time::Duration};

use nifelheim_domain::ErrorClass;
use nifelheim_transcribe::{
    FakeTranscriber, ProcessTranscriber, TranscribeRequest, Transcriber, WhisperCpp, WorkerClient,
    WorkerConfig, codes, serve,
};
use tokio::io::BufReader;

fn req(name: &str) -> TranscribeRequest {
    TranscribeRequest::new(name, Some("de"))
}

#[tokio::test]
async fn fake_answers_by_file_name_and_fails_on_request() {
    let fake = FakeTranscriber::new()
        .with("a.wav", "Hallo Welt")
        .with("silence.wav", "");
    assert_eq!(
        fake.transcribe(req("/x/a.wav")).await.unwrap().text(),
        "Hallo Welt"
    );
    assert!(
        fake.transcribe(req("silence.wav"))
            .await
            .unwrap()
            .segments
            .is_empty()
    );
    assert_eq!(
        fake.transcribe(req("unknown.wav"))
            .await
            .unwrap_err()
            .code(),
        codes::AUDIO_MISSING
    );
    assert_eq!(fake.calls(), 3);
    let failing = FakeTranscriber::new().failing("out_of_memory");
    let e = failing.transcribe(req("a.wav")).await.unwrap_err();
    assert_eq!(
        (e.class(), e.code()),
        (ErrorClass::WorkerFailure, "out_of_memory")
    );
    assert!(e.retryable());
}

#[tokio::test]
async fn debug_output_hides_text_and_paths() {
    let t = FakeTranscriber::new()
        .with_default("Geheimer Satz")
        .transcribe(req("/private/secret.wav"))
        .await
        .unwrap();
    let shown = format!("{t:?} {:?}", req("/private/secret.wav"));
    assert!(!shown.contains("Geheimer") && !shown.contains("secret"));
}

/// Host and worker over an in-memory pipe: handshake, result, error with class and code.
#[tokio::test]
async fn protocol_round_trip_over_streams() {
    let (host_io, worker_io) = tokio::io::duplex(1 << 16);
    let (host_r, host_w) = tokio::io::split(host_io);
    let (worker_r, worker_w) = tokio::io::split(worker_io);
    let fake = FakeTranscriber::new().with("ok.wav", "Ein Satz.");
    let server = tokio::spawn(async move {
        serve(
            &fake,
            "fake",
            &["de", "en"],
            BufReader::new(worker_r),
            worker_w,
        )
        .await
    });
    let client = WorkerClient::connect(BufReader::new(host_r), host_w, Duration::from_secs(5))
        .await
        .unwrap();
    assert_eq!(
        (client.worker(), client.languages()),
        ("fake", &["de".to_owned(), "en".to_owned()][..])
    );
    assert_eq!(
        client.transcribe(req("ok.wav")).await.unwrap().text(),
        "Ein Satz."
    );
    let e = client.transcribe(req("unknown.wav")).await.unwrap_err();
    assert_eq!(
        (e.class(), e.code()),
        (ErrorClass::InvalidInput, codes::AUDIO_MISSING)
    );
    // Control characters in the path never reach the wire.
    assert_eq!(
        client.transcribe(req("a\nb.wav")).await.unwrap_err().code(),
        codes::AUDIO_MISSING
    );
    client.shutdown().await.unwrap();
    server.await.unwrap().unwrap();
}

#[tokio::test]
async fn a_silent_worker_times_out_and_garbage_is_a_protocol_error() {
    // Worker end that never answers.
    let (host_io, _worker_io) = tokio::io::duplex(1 << 10);
    let (r, w) = tokio::io::split(host_io);
    let e = WorkerClient::connect(BufReader::new(r), w, Duration::from_millis(50))
        .await
        .err()
        .unwrap();
    assert_eq!(e.code(), codes::TIMEOUT);

    // Worker end that answers nonsense.
    let (host_io, worker_io) = tokio::io::duplex(1 << 10);
    let (r, w) = tokio::io::split(host_io);
    tokio::spawn(async move {
        use tokio::io::AsyncWriteExt;
        let mut worker_io = worker_io;
        let _ = worker_io.write_all(b"not json\n").await;
        tokio::time::sleep(Duration::from_millis(200)).await;
    });
    let e = WorkerClient::connect(BufReader::new(r), w, Duration::from_secs(2))
        .await
        .err()
        .unwrap();
    assert_eq!(e.code(), codes::PROTOCOL);
}

#[tokio::test]
async fn process_worker_end_to_end() {
    let mut config = WorkerConfig::new(env!("CARGO_BIN_EXE_fake_worker"));
    config.timeout = Duration::from_secs(10);
    let worker = ProcessTranscriber::spawn(config).await.unwrap();
    assert_eq!(worker.worker(), "fake-worker");
    assert_eq!(
        worker.transcribe(req("x.wav")).await.unwrap().text(),
        "hallo welt"
    );
    let e = worker.transcribe(req("fail.wav")).await.unwrap_err();
    assert_eq!(
        (e.class(), e.code()),
        (ErrorClass::WorkerFailure, "out_of_memory")
    );
    // The worker survives an error.
    assert!(worker.transcribe(req("y.wav")).await.is_ok());
    worker.shutdown(Duration::from_secs(5)).await.unwrap();
}

#[tokio::test]
async fn a_missing_worker_program_is_binary_missing() {
    let e = ProcessTranscriber::spawn(WorkerConfig::new("/nonexistent/nifelheim-asr-worker"))
        .await
        .err()
        .unwrap();
    assert_eq!(e.code(), codes::BINARY_MISSING);
}

fn whisper_cli() -> Option<PathBuf> {
    [
        "/opt/homebrew/bin/whisper-cli",
        "/usr/local/bin/whisper-cli",
    ]
    .into_iter()
    .map(PathBuf::from)
    .find(|p| p.is_file())
}

fn whisper_test_model() -> Option<PathBuf> {
    ["/opt/homebrew/share/whisper.cpp/for-tests-ggml-tiny.bin"]
        .into_iter()
        .map(PathBuf::from)
        .find(|p| p.is_file())
}

fn wav_file(dir: &std::path::Path) -> PathBuf {
    let path = dir.join("tone.wav");
    let mut w = hound_free_wav(16_000, 1);
    std::fs::write(&path, std::mem::take(&mut w)).unwrap();
    path
}

/// A 1 s mono PCM16 sine as a WAV file, written by hand (no extra dependency).
fn hound_free_wav(rate: u32, secs: u32) -> Vec<u8> {
    let n = rate * secs;
    let mut data = Vec::with_capacity(n as usize * 2);
    for i in 0..n {
        let s =
            ((2.0 * std::f32::consts::PI * 220.0 * i as f32 / rate as f32).sin() * 8000.0) as i16;
        data.extend_from_slice(&s.to_le_bytes());
    }
    let mut out = Vec::new();
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data.len() as u32).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&rate.to_le_bytes());
    out.extend_from_slice(&(rate * 2).to_le_bytes());
    out.extend_from_slice(&2u16.to_le_bytes());
    out.extend_from_slice(&16u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&(data.len() as u32).to_le_bytes());
    out.extend_from_slice(&data);
    out
}

#[tokio::test]
async fn whisper_cpp_rejects_bad_input_without_running_anything() {
    let dir = tempfile::tempdir().unwrap();
    let model = dir.path().join("model.bin");
    std::fs::write(&model, b"x").unwrap();
    let w = WhisperCpp::new("/nonexistent/whisper-cli", &model).unwrap();
    let e = |r: Result<_, nifelheim_transcribe::TranscribeError>| -> String {
        let r: Result<nifelheim_transcribe::Transcript, _> = r;
        r.unwrap_err().code().to_owned()
    };
    assert_eq!(
        e(w.transcribe(req("/no/such.wav")).await),
        codes::AUDIO_MISSING
    );
    let txt = dir.path().join("a.txt");
    std::fs::write(&txt, b"x").unwrap();
    assert_eq!(
        e(w.transcribe(TranscribeRequest::new(&txt, Some("de"))).await),
        codes::AUDIO_UNSUPPORTED
    );
    let wav = wav_file(dir.path());
    assert_eq!(
        e(w.transcribe(TranscribeRequest::new(&wav, Some("de;rm")))
            .await),
        codes::LANGUAGE_UNSUPPORTED
    );
    assert_eq!(
        e(w.transcribe(TranscribeRequest::new(&wav, Some("de"))).await),
        codes::BINARY_MISSING
    );
}

/// Runs the installed `whisper-cli` with whisper.cpp's test model. Skipped (with a message)
/// where either is missing. Proves the adapter plumbing only.
#[tokio::test]
async fn whisper_cpp_adapter_runs_the_installed_binary_with_the_test_model() {
    let (Some(bin), Some(model)) = (whisper_cli(), whisper_test_model()) else {
        eprintln!("skipped: whisper-cli or its test model is not installed");
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let wav = wav_file(dir.path());
    let w = WhisperCpp::new(bin, model)
        .unwrap()
        .timeout(Duration::from_secs(120));
    let t = w
        .transcribe(TranscribeRequest::new(&wav, Some("de")))
        .await
        .unwrap();
    assert_eq!(t.language, "de");
}

/// Real recognition: needs a real ggml model, e.g.
/// `NIFELHEIM_WHISPER_MODEL=~/models/ggml-base.bin cargo test -p nifelheim-transcribe -- --ignored`.
/// Transcribes whisper.cpp's English sample `jfk.wav` and looks for a known phrase. Not run
/// in the automatic gate.
#[tokio::test]
#[ignore = "needs a real whisper.cpp model (NIFELHEIM_WHISPER_MODEL)"]
async fn whisper_cpp_recognizes_the_sample_with_a_real_model() {
    let model = std::env::var("NIFELHEIM_WHISPER_MODEL").expect("NIFELHEIM_WHISPER_MODEL");
    let bin = whisper_cli().expect("whisper-cli");
    let sample = PathBuf::from("/opt/homebrew/share/whisper.cpp/jfk.wav");
    let w = WhisperCpp::new(bin, model).unwrap();
    let t = w
        .transcribe(TranscribeRequest::new(sample, Some("en")))
        .await
        .unwrap();
    assert!(t.text().to_lowercase().contains("fellow americans"));
}

/// Long audio is cut at pauses: four copies of `jfk.wav` with a second of silence between
/// them (about 48 s, more than one whisper.cpp window) must come back with all four phrases,
/// in order and with time stamps inside the input. Needs a real model and `ffmpeg`.
#[tokio::test]
#[ignore = "needs a real whisper.cpp model (NIFELHEIM_WHISPER_MODEL) and ffmpeg"]
async fn whisper_cpp_keeps_every_sentence_of_long_audio() {
    let model = std::env::var("NIFELHEIM_WHISPER_MODEL").expect("NIFELHEIM_WHISPER_MODEL");
    let bin = whisper_cli().expect("whisper-cli");
    let sample = "/opt/homebrew/share/whisper.cpp/jfk.wav";
    let dir = tempfile::tempdir().unwrap();
    let long = dir.path().join("long.wav");
    let filter = "[0:a]apad=pad_dur=1,asplit=4[a0][a1][a2][a3];\
                  [a0][a1][a2][a3]concat=n=4:v=0:a=1[out]";
    let ok = std::process::Command::new("ffmpeg")
        .args(["-nostdin", "-v", "error", "-y", "-i", sample])
        .args(["-filter_complex", filter, "-map", "[out]"])
        .arg(&long)
        .status()
        .unwrap()
        .success();
    assert!(ok);
    let t = WhisperCpp::new(bin, model)
        .unwrap()
        .transcribe(TranscribeRequest::new(&long, Some("en")))
        .await
        .unwrap();
    assert_eq!(
        t.text().to_lowercase().matches("fellow americans").count(),
        4
    );
    assert!(
        t.segments
            .windows(2)
            .all(|w| w[0].start_ms <= w[1].start_ms)
    );
    assert!(t.segments.iter().all(|s| s.end_ms <= 48_000));
}
