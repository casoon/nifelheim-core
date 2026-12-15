//! Worker protocol of the transcription worker, version 1: one JSON object per line over the
//! worker's stdin (host to worker) and stdout (worker to host). stderr is not part of the
//! protocol and is discarded.
//!
//! Flow: the host sends `hello`, the worker answers `hello` (version, name, languages). Each
//! `transcribe` carries a `u64` id; the worker answers with `result` or `error` for that id,
//! one request at a time. `shutdown` (or closing stdin) asks the worker to exit. The audio
//! path is an absolute path of a local file, or relative to the worker's working directory;
//! audio is never inlined. Changes within a version are additive only (optional fields).

use nifelheim_domain::ErrorClass;
use serde::{Deserialize, Serialize, de::DeserializeOwned};

use crate::{TranscribeError, Transcript, codes};

pub const PROTOCOL_VERSION: u32 = 1;
/// Upper bound for one protocol line (without newline); transcripts of long recordings fit.
pub const MAX_LINE_BYTES: usize = 8 << 20;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum HostMessage {
    Hello {
        protocol_version: u32,
    },
    Transcribe {
        id: u64,
        audio_path: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        language: Option<String>,
    },
    Shutdown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum WorkerMessage {
    Hello {
        protocol_version: u32,
        worker: String,
        #[serde(default)]
        languages: Vec<String>,
    },
    Result {
        id: u64,
        transcript: Transcript,
    },
    Error {
        id: u64,
        class: ErrorClass,
        code: String,
    },
}

impl WorkerMessage {
    pub fn error(id: u64, e: &TranscribeError) -> Self {
        Self::Error {
            id,
            class: e.class(),
            code: e.code().to_owned(),
        }
    }
}

pub fn encode_line<T: Serialize>(message: &T) -> Result<String, TranscribeError> {
    let mut line =
        serde_json::to_string(message).map_err(|_| TranscribeError::worker(codes::PROTOCOL))?;
    if line.len() > MAX_LINE_BYTES {
        return Err(TranscribeError::worker(codes::PROTOCOL));
    }
    line.push('\n');
    Ok(line)
}

pub fn decode_line<T: DeserializeOwned>(line: &str) -> Result<T, TranscribeError> {
    if line.len() > MAX_LINE_BYTES {
        return Err(TranscribeError::worker(codes::PROTOCOL));
    }
    serde_json::from_str(line.trim_end()).map_err(|_| TranscribeError::worker(codes::PROTOCOL))
}
