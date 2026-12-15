//! Adapter for the whisper.cpp command line (`whisper-cli`): local, offline, no download. The
//! model file must exist on disk; the adapter never fetches one.

use std::{
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};

use nifelheim_domain::ErrorClass;
use serde_json::Value;
use tokio::process::Command;

use crate::{
    TranscribeError, TranscribeRequest, Transcriber, Transcript, TranscriptSegment, codes,
};

const AUDIO_EXTENSIONS: [&str; 4] = ["wav", "mp3", "flac", "ogg"];

#[derive(Debug, Clone)]
pub struct WhisperCpp {
    binary: PathBuf,
    model: PathBuf,
    threads: Option<u32>,
    timeout: Duration,
}

impl WhisperCpp {
    /// `binary` is `whisper-cli` (or a path to it), `model` a local ggml model file. Fails
    /// with `model_missing` if the model is not a file; nothing is downloaded.
    pub fn new(
        binary: impl Into<PathBuf>,
        model: impl Into<PathBuf>,
    ) -> Result<Self, TranscribeError> {
        let model = model.into();
        if !model.is_file() {
            return Err(TranscribeError::new(
                ErrorClass::InvalidInput,
                codes::MODEL_MISSING,
            ));
        }
        Ok(Self {
            binary: binary.into(),
            model,
            threads: None,
            timeout: Duration::from_secs(1_800),
        })
    }

    #[must_use]
    pub fn threads(mut self, threads: u32) -> Self {
        self.threads = Some(threads);
        self
    }

    #[must_use]
    pub fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// Command line for one run; `out` is the output path without extension.
    fn command(&self, audio: &Path, language: &str, out: &Path) -> Command {
        let mut c = Command::new(&self.binary);
        c.arg("-m")
            .arg(&self.model)
            .arg("-f")
            .arg(audio)
            .args(["-l", language, "-oj", "-np", "-of"])
            .arg(out);
        if let Some(t) = self.threads {
            c.arg("-t").arg(t.to_string());
        }
        c.stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        c
    }
}

fn valid_language(l: &str) -> bool {
    l == "auto"
        || (!l.is_empty() && l.len() <= 8 && l.bytes().all(|b| b.is_ascii_lowercase() || b == b'-'))
}

/// Parses whisper.cpp's `-oj` output.
pub fn parse_output(json: &str) -> Result<Transcript, TranscribeError> {
    let bad = || TranscribeError::worker(codes::OUTPUT_INVALID);
    let v: Value = serde_json::from_str(json).map_err(|_| bad())?;
    let language = v["result"]["language"].as_str().unwrap_or("").to_owned();
    let items = v["transcription"].as_array().ok_or_else(bad)?;
    let mut segments = Vec::with_capacity(items.len());
    for item in items {
        let start = item["offsets"]["from"].as_u64().ok_or_else(bad)?;
        let end = item["offsets"]["to"].as_u64().ok_or_else(bad)?;
        let text = item["text"].as_str().ok_or_else(bad)?.trim().to_owned();
        if end < start {
            return Err(bad());
        }
        if !text.is_empty() {
            segments.push(TranscriptSegment {
                start_ms: start,
                end_ms: end,
                text,
            });
        }
    }
    Ok(Transcript { language, segments })
}

impl Transcriber for WhisperCpp {
    async fn transcribe(&self, request: TranscribeRequest) -> Result<Transcript, TranscribeError> {
        let language = request.language.as_deref().unwrap_or("auto");
        if !valid_language(language) {
            return Err(TranscribeError::invalid(codes::LANGUAGE_UNSUPPORTED));
        }
        if !request.audio.is_file() {
            return Err(TranscribeError::invalid(codes::AUDIO_MISSING));
        }
        let supported = request
            .audio
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| AUDIO_EXTENSIONS.contains(&e.to_ascii_lowercase().as_str()));
        if !supported {
            return Err(TranscribeError::invalid(codes::AUDIO_UNSUPPORTED));
        }
        let dir = tempfile::tempdir().map_err(|_| TranscribeError::worker(codes::WORKER_FAILED))?;
        let out = dir.path().join("out");
        let mut child = self
            .command(&request.audio, language, &out)
            .spawn()
            .map_err(|e| match e.kind() {
                std::io::ErrorKind::NotFound => {
                    TranscribeError::new(ErrorClass::InvalidInput, codes::BINARY_MISSING)
                }
                _ => TranscribeError::worker(codes::WORKER_FAILED),
            })?;
        let status = match tokio::time::timeout(self.timeout, child.wait()).await {
            Ok(Ok(s)) => s,
            Ok(Err(_)) => return Err(TranscribeError::worker(codes::WORKER_FAILED)),
            Err(_) => {
                let _ = child.kill().await;
                return Err(TranscribeError::worker(codes::TIMEOUT));
            }
        };
        if !status.success() {
            return Err(TranscribeError::worker(codes::WORKER_FAILED));
        }
        let json = tokio::fs::read_to_string(out.with_extension("json"))
            .await
            .map_err(|_| TranscribeError::worker(codes::OUTPUT_INVALID))?;
        parse_output(&json)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const OUT: &str = r#"{"result":{"language":"de"},"transcription":[
        {"timestamps":{"from":"00:00:00,000","to":"00:00:02,000"},"offsets":{"from":0,"to":2000},"text":" Hallo Welt."},
        {"timestamps":{"from":"00:00:02,000","to":"00:00:03,000"},"offsets":{"from":2000,"to":3000},"text":"  "},
        {"timestamps":{"from":"00:00:03,000","to":"00:00:04,500"},"offsets":{"from":3000,"to":4500},"text":" Zweiter Satz."}]}"#;

    #[test]
    fn parses_whisper_cpp_json_and_drops_blank_passages() {
        let t = parse_output(OUT).unwrap();
        assert_eq!(t.language, "de");
        assert_eq!(t.segments.len(), 2);
        assert_eq!(t.segments[1].start_ms, 3000);
        assert_eq!(t.text(), "Hallo Welt. Zweiter Satz.");
    }

    #[test]
    fn rejects_malformed_output() {
        for bad in [
            "",
            "{}",
            r#"{"transcription":[{"offsets":{"from":5,"to":1},"text":"x"}]}"#,
        ] {
            assert_eq!(parse_output(bad).unwrap_err().code(), codes::OUTPUT_INVALID);
        }
    }

    #[test]
    fn language_codes_are_checked() {
        assert!(valid_language("de") && valid_language("auto") && valid_language("pt-br"));
        assert!(!valid_language("") && !valid_language("de;rm") && !valid_language("DE"));
    }

    #[test]
    fn a_missing_model_is_reported_and_never_fetched() {
        let e = WhisperCpp::new("whisper-cli", "/nonexistent/ggml-base.bin").unwrap_err();
        assert_eq!(e.code(), codes::MODEL_MISSING);
        assert_eq!(e.class(), ErrorClass::InvalidInput);
    }
}
