//! Worker protocol (v1 to v5): one JSON object per line over the worker's stdin (host to worker) and
//! stdout (worker to host). stderr is not part of the protocol and is discarded by the host.
//!
//! Flow: host sends `hello`, worker answers `hello` (version + capabilities). Afterwards each host
//! request carries a `u64` id; the worker answers with `result`, `health` or `error` for that id
//! and may emit `progress` while generating. `cancel` has no reply: the cancelled `generate`
//! ends with `error` of class `cancelled`. Closing stdin asks the worker to exit.
//!
//! Audio is never inlined: the worker writes into the requested `output_dir` and reports a
//! `SafePath` inside it.
//!
//! # Versioning
//!
//! The version is negotiated in the handshake: the host announces [`PROTOCOL_VERSION`], the
//! worker answers with `min(host, own)`. A host accepts any worker answer in
//! `MIN_PROTOCOL_VERSION..=PROTOCOL_VERSION`. Changes within a version range are additive only:
//! new fields are optional (`#[serde(default)]`, omitted when `None`), so old and new peers
//! read each other's lines.
//!
//! - **v1**: initial protocol.
//! - **v2**: `load` may carry `model_dir`, a [`SafePath`] relative to the worker's working
//!   directory that holds the verified model files (the worker then loads from there, offline,
//!   instead of looking into a shared download cache). `health` may report `rss_mb`, the
//!   worker's peak resident memory in MiB. A host sends `model_dir` only to a worker that
//!   answered with version 2 or higher; against a v1 worker such a `load` fails with
//!   `model_dir_unsupported` instead of silently loading from somewhere else.
//! - **v3**: `generate` may carry `reference_audio_path` (a [`SafePath`] relative to the worker's
//!   working directory, the cloning reference), `reference_text` (its transcript) and
//!   `voice_design_prompt` (free text for a voice design model). The three fields are separate
//!   on purpose: cloning, voice design and a style prompt are different model capabilities. A
//!   host sends them only to a worker that answered with version 3 or higher; against an older
//!   worker such a `generate` fails with `voice_reference_unsupported` instead of being
//!   rendered with some default voice. The rights check happens in the core before the request
//!   is built and applies to every adapter.
//! - **v4**: `generate` may carry `speaker`, the name of a built-in speaker of the model
//!   (manifest `fixed_voices`, ADR 0020). It is a field of its own because a fixed voice,
//!   cloning and voice design are different capabilities; setting it together with a v3
//!   voice field is `invalid_input`. A host sends it only to a worker that answered with
//!   version 4 or higher; against an older worker such a `generate` fails with
//!   `speaker_unsupported` (class `unsupported_capability`) instead of being rendered with
//!   some default voice. A v4 worker without `speaker` keeps the earlier default speaker of a
//!   CustomVoice model, so a new worker with an old host changes nothing; the current host
//!   always names the speaker.
//! - **v5**: `generate` may carry `style`, an ONML *standard* style id (never a work's own
//!   style: the host resolves it through `extends` first), and `style_intensity` (0 to 1, only
//!   together with `style`) for a model with the `style_prompt` capability; the worker turns
//!   them into the model's inline cue. A host sends them only to a worker that answered with
//!   version 5 or higher; against an older worker such a `generate` fails with
//!   `style_unsupported` (class `unsupported_capability`) instead of being rendered without
//!   the direction.

use std::fmt;

use nifelheim_domain::{Capability, ErrorClass, JobId, ModelRef, SafePath, VoiceId};
use serde::{Deserialize, Serialize, de::DeserializeOwned};

use crate::{CapabilityMatrix, EngineError};

/// Newest protocol version this crate speaks.
pub const PROTOCOL_VERSION: u32 = 5;
/// Oldest worker version a host still accepts.
pub const MIN_PROTOCOL_VERSION: u32 = 1;
/// First version that supports `model_dir` in `load` and `rss_mb` in `health`.
pub const MODEL_DIR_PROTOCOL_VERSION: u32 = 2;
/// First version that supports `reference_audio_path`, `reference_text` and
/// `voice_design_prompt` in `generate`.
pub const VOICE_REFERENCE_PROTOCOL_VERSION: u32 = 3;
/// First version that supports `speaker` in `generate`.
pub const FIXED_VOICE_PROTOCOL_VERSION: u32 = 4;
/// First version that supports `style` and `style_intensity` in `generate`.
pub const STYLE_PROTOCOL_VERSION: u32 = 5;
/// Upper bound for one protocol line (without newline).
pub const MAX_LINE_BYTES: usize = 1 << 20;

/// Protocol-level error. Messages are static: they never echo input (NFR-08).
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ProtocolError {
    #[error("protocol line too long")]
    LineTooLong,
    #[error("malformed json")]
    Syntax,
    #[error("unexpected message shape")]
    Shape,
    #[error("message encoding failed")]
    Encode,
}

/// Text-to-audio request. `text` is user content and is redacted from `Debug`.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct GenerateRequest {
    pub job_id: JobId,
    pub model: ModelRef,
    pub capability: Capability,
    pub text: String,
    pub voice: Option<VoiceId>,
    /// Cloning reference, relative to the worker's working directory (protocol v3, optional).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reference_audio_path: Option<SafePath>,
    /// Transcript of the reference audio (protocol v3, optional). User text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reference_text: Option<String>,
    /// Voice description for a voice design model (protocol v3, optional). User text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub voice_design_prompt: Option<String>,
    /// Built-in speaker of the model (protocol v4, optional): a manifest `fixed_voices` id,
    /// never a library voice id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub speaker: Option<String>,
    /// ONML standard style for a `style_prompt` model (protocol v5, optional).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub style: Option<String>,
    /// Intensity of `style`, 0 to 1 (protocol v5, optional).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub style_intensity: Option<f64>,
    /// Directory the worker must write into; the result path has to lie inside it.
    pub output_dir: SafePath,
}

impl GenerateRequest {
    /// True if the request needs protocol v3 (any voice reference field is set).
    pub fn has_voice_reference(&self) -> bool {
        self.reference_audio_path.is_some()
            || self.reference_text.is_some()
            || self.voice_design_prompt.is_some()
    }
}

impl fmt::Debug for GenerateRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GenerateRequest")
            .field("job_id", &self.job_id)
            .field("model", &self.model)
            .field("capability", &self.capability)
            .field("text_chars", &self.text.chars().count())
            .field("voice", &self.voice)
            .field("reference_audio_path", &self.reference_audio_path)
            .field(
                "reference_text_chars",
                &self.reference_text.as_ref().map(|t| t.chars().count()),
            )
            .field(
                "voice_design_prompt_chars",
                &self.voice_design_prompt.as_ref().map(|t| t.chars().count()),
            )
            .field("speaker", &self.speaker)
            .field("style", &self.style)
            .field("style_intensity", &self.style_intensity)
            .field("output_dir", &self.output_dir)
            .finish()
    }
}

/// Technical metadata of a produced audio file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioMeta {
    pub sample_rate: u32,
    pub channels: u16,
    pub duration_ms: u64,
}

/// Generation result: only a path and metadata, the caller owns writing/promoting the file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GenerateOutput {
    pub audio_path: SafePath,
    pub meta: AudioMeta,
}

/// Progress of a running job (`completed` of `total` steps).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Progress {
    pub job_id: JobId,
    pub completed: u32,
    pub total: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HealthReport {
    pub ok: bool,
    pub loaded: Vec<ModelRef>,
    /// Peak resident memory of the worker process in MiB (protocol v2, optional).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rss_mb: Option<u64>,
    /// Peak active MLX memory in bytes since worker startup.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mlx_peak_bytes: Option<u64>,
    /// Current MLX allocations in bytes at the time of this health request.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mlx_active_bytes: Option<u64>,
    /// Darwin physical footprint of the actual worker at the same instant.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub phys_footprint_bytes: Option<u64>,
}

/// Host to worker.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum HostMessage {
    Hello {
        protocol_version: u32,
    },
    /// `model_dir` (v2, optional): directory with the model files, relative to the worker's
    /// working directory. Absent: the worker uses its own model source.
    Load {
        id: u64,
        model: ModelRef,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model_dir: Option<SafePath>,
    },
    Unload {
        id: u64,
        model: ModelRef,
    },
    Generate {
        id: u64,
        request: GenerateRequest,
    },
    Cancel {
        id: u64,
        job_id: JobId,
    },
    Health {
        id: u64,
    },
}

/// Worker to host.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum WorkerMessage {
    Hello {
        protocol_version: u32,
        worker: String,
        capabilities: CapabilityMatrix,
    },
    Progress {
        id: u64,
        progress: Progress,
    },
    /// Success for `load`/`unload` (`output: None`) and `generate` (`output: Some`).
    Result {
        id: u64,
        output: Option<GenerateOutput>,
    },
    Health {
        id: u64,
        report: HealthReport,
    },
    /// `id: None` for errors not tied to a request. `code` is `[a-z0-9_]`, never user text.
    Error {
        id: Option<u64>,
        class: ErrorClass,
        code: String,
    },
}

/// Encodes one message as a single line without trailing newline.
pub fn encode_line<T: Serialize>(msg: &T) -> Result<String, ProtocolError> {
    let line = serde_json::to_string(msg).map_err(|_| ProtocolError::Encode)?;
    if line.len() > MAX_LINE_BYTES {
        return Err(ProtocolError::LineTooLong);
    }
    Ok(line)
}

/// Decodes one line. Errors never contain parts of the input.
pub fn decode_line<T: DeserializeOwned>(line: &str) -> Result<T, ProtocolError> {
    if line.len() > MAX_LINE_BYTES {
        return Err(ProtocolError::LineTooLong);
    }
    serde_json::from_str(line).map_err(|e| match e.classify() {
        serde_json::error::Category::Syntax | serde_json::error::Category::Eof => {
            ProtocolError::Syntax
        }
        _ => ProtocolError::Shape,
    })
}

/// Checks that `path` lies strictly inside `dir` (component-wise, at least one extra component).
pub fn ensure_within(dir: &SafePath, path: &SafePath) -> Result<(), EngineError> {
    let d: Vec<&str> = dir.components().collect();
    let p: Vec<&str> = path.components().collect();
    if p.len() > d.len() && p[..d.len()] == d[..] {
        Ok(())
    } else {
        Err(EngineError::new(
            ErrorClass::WorkerFailure,
            "output_outside_dir",
        ))
    }
}

#[cfg(test)]
mod tests {
    use nifelheim_domain::ModelVariant;

    use super::*;

    const SECRET: &str = "secret-user-text";

    fn model() -> ModelRef {
        ModelRef::new("org/m", ModelVariant::Base, "r1").unwrap()
    }

    fn request() -> GenerateRequest {
        GenerateRequest {
            job_id: JobId::new(),
            model: model(),
            capability: Capability::Tts,
            text: SECRET.into(),
            voice: None,
            reference_audio_path: None,
            reference_text: None,
            voice_design_prompt: None,
            speaker: None,
            style: None,
            style_intensity: None,
            output_dir: SafePath::new("out/job1").unwrap(),
        }
    }

    #[test]
    fn voice_fields_are_optional_and_omitted_when_absent() {
        let plain = request();
        let line = encode_line(&plain).unwrap();
        assert!(!line.contains("reference_") && !line.contains("voice_design_prompt"));
        // A v1/v2 line without the fields still decodes.
        assert_eq!(decode_line::<GenerateRequest>(&line).unwrap(), plain);
        let mut req = request();
        req.reference_audio_path = Some(SafePath::new("voices/v/refs/r.wav").unwrap());
        req.reference_text = Some(SECRET.into());
        req.voice_design_prompt = Some("warm".into());
        assert!(req.has_voice_reference());
        let line = encode_line(&req).unwrap();
        assert_eq!(decode_line::<GenerateRequest>(&line).unwrap(), req);
        assert!(!format!("{req:?}").contains(SECRET));
    }

    #[test]
    fn speaker_is_optional_and_omitted_when_absent() {
        let line = encode_line(&request()).unwrap();
        assert!(!line.contains("speaker"));
        let mut req = request();
        req.speaker = Some("serena".into());
        let line = encode_line(&req).unwrap();
        assert!(line.contains(r#""speaker":"serena""#));
        assert_eq!(decode_line::<GenerateRequest>(&line).unwrap(), req);
        assert!(format!("{req:?}").contains("serena"));
        // A v3 line without the field decodes with `None`.
        let v3 = line.replace(r#","speaker":"serena""#, "");
        assert_eq!(decode_line::<GenerateRequest>(&v3).unwrap().speaker, None);
    }

    #[test]
    fn host_messages_roundtrip() {
        let msgs = vec![
            HostMessage::Hello {
                protocol_version: PROTOCOL_VERSION,
            },
            HostMessage::Load {
                id: 1,
                model: model(),
                model_dir: None,
            },
            HostMessage::Load {
                id: 6,
                model: model(),
                model_dir: Some(SafePath::new("models/org--m/r1").unwrap()),
            },
            HostMessage::Unload {
                id: 2,
                model: model(),
            },
            HostMessage::Generate {
                id: 3,
                request: request(),
            },
            HostMessage::Cancel {
                id: 4,
                job_id: JobId::new(),
            },
            HostMessage::Health { id: 5 },
        ];
        for m in msgs {
            let line = encode_line(&m).unwrap();
            assert!(!line.contains('\n'));
            assert_eq!(decode_line::<HostMessage>(&line).unwrap(), m);
        }
    }

    #[test]
    fn worker_messages_roundtrip() {
        let job_id = JobId::new();
        let msgs = vec![
            WorkerMessage::Hello {
                protocol_version: PROTOCOL_VERSION,
                worker: "w".into(),
                capabilities: CapabilityMatrix::new().with(
                    "org/m",
                    ModelVariant::Base,
                    &[Capability::Tts],
                ),
            },
            WorkerMessage::Progress {
                id: 3,
                progress: Progress {
                    job_id,
                    completed: 1,
                    total: 4,
                },
            },
            WorkerMessage::Result {
                id: 3,
                output: Some(GenerateOutput {
                    audio_path: SafePath::new("out/job1/a.wav").unwrap(),
                    meta: AudioMeta {
                        sample_rate: 24_000,
                        channels: 1,
                        duration_ms: 10,
                    },
                }),
            },
            WorkerMessage::Result {
                id: 1,
                output: None,
            },
            WorkerMessage::Health {
                id: 5,
                report: HealthReport {
                    ok: true,
                    loaded: vec![model()],
                    rss_mb: None,
                    phys_footprint_bytes: None,
                    mlx_active_bytes: None,
                    mlx_peak_bytes: None,
                },
            },
            WorkerMessage::Health {
                id: 6,
                report: HealthReport {
                    ok: true,
                    loaded: vec![],
                    rss_mb: Some(6400),
                    phys_footprint_bytes: None,
                    mlx_active_bytes: None,
                    mlx_peak_bytes: None,
                },
            },
            WorkerMessage::Error {
                id: None,
                class: ErrorClass::WorkerFailure,
                code: "boom".into(),
            },
        ];
        for m in msgs {
            let line = encode_line(&m).unwrap();
            assert_eq!(decode_line::<WorkerMessage>(&line).unwrap(), m);
        }
    }

    #[test]
    fn wire_format_is_stable() {
        let line = encode_line(&HostMessage::Hello {
            protocol_version: 1,
        })
        .unwrap();
        assert_eq!(line, r#"{"type":"hello","protocol_version":1}"#);
        let line = encode_line(&HostMessage::Hello {
            protocol_version: PROTOCOL_VERSION,
        })
        .unwrap();
        assert_eq!(line, r#"{"type":"hello","protocol_version":5}"#);
    }

    #[test]
    fn v2_fields_are_optional_on_the_wire() {
        // A v1 peer's lines (no new fields) still decode, and `None` is not serialized.
        let old_load =
            r#"{"type":"load","id":1,"model":{"id":"org/m","variant":"base","revision":"r1"}}"#;
        assert_eq!(
            decode_line::<HostMessage>(old_load).unwrap(),
            HostMessage::Load {
                id: 1,
                model: model(),
                model_dir: None
            }
        );
        let new_load = encode_line(&HostMessage::Load {
            id: 1,
            model: model(),
            model_dir: Some(SafePath::new("models/a").unwrap()),
        })
        .unwrap();
        assert!(new_load.contains(r#""model_dir":"models/a""#));
        assert!(!old_load.contains("model_dir"));
        let old_health = r#"{"type":"health","id":2,"report":{"ok":true,"loaded":[]}}"#;
        assert!(matches!(
            decode_line::<WorkerMessage>(old_health).unwrap(),
            WorkerMessage::Health {
                report: HealthReport { rss_mb: None, .. },
                ..
            }
        ));
        let health = encode_line(&WorkerMessage::Health {
            id: 2,
            report: HealthReport {
                ok: true,
                loaded: vec![],
                rss_mb: None,
                phys_footprint_bytes: None,
                mlx_active_bytes: None,
                mlx_peak_bytes: None,
            },
        })
        .unwrap();
        assert!(!health.contains("rss_mb"));
    }

    #[test]
    fn model_dir_must_be_a_safe_path() {
        for bad in ["../x", "/abs", "a//b", "a/./b"] {
            let line = format!(
                r#"{{"type":"load","id":1,"model":{{"id":"org/m","variant":"base","revision":"r1"}},"model_dir":"{bad}"}}"#
            );
            assert_eq!(
                decode_line::<HostMessage>(&line).unwrap_err(),
                ProtocolError::Shape,
                "{bad}"
            );
        }
    }

    #[test]
    fn debug_redacts_text() {
        let dbg = format!(
            "{:?}",
            HostMessage::Generate {
                id: 1,
                request: request()
            }
        );
        assert!(!dbg.contains(SECRET));
        assert!(dbg.contains("text_chars"));
    }

    #[test]
    fn decode_errors_do_not_echo_input() {
        let unknown = format!(r#"{{"type":"{SECRET}"}}"#);
        let e = decode_line::<WorkerMessage>(&unknown).unwrap_err();
        assert_eq!(e, ProtocolError::Shape);
        assert!(!format!("{e} {e:?}").contains(SECRET));
        assert_eq!(
            decode_line::<WorkerMessage>(SECRET).unwrap_err(),
            ProtocolError::Syntax
        );
    }

    #[test]
    fn decode_rejects_unsafe_paths_and_long_lines() {
        let bad = r#"{"type":"result","id":1,"output":{"audio_path":"../x.wav","meta":{"sample_rate":1,"channels":1,"duration_ms":1}}}"#;
        assert_eq!(
            decode_line::<WorkerMessage>(bad).unwrap_err(),
            ProtocolError::Shape
        );
        let long = "x".repeat(MAX_LINE_BYTES + 1);
        assert_eq!(
            decode_line::<WorkerMessage>(&long).unwrap_err(),
            ProtocolError::LineTooLong
        );
    }

    #[test]
    fn within_dir_check() {
        let dir = SafePath::new("out/job1").unwrap();
        let ok = SafePath::new("out/job1/a.wav").unwrap();
        ensure_within(&dir, &ok).unwrap();
        for bad in [
            "out/job1",
            "out/job10/a.wav",
            "out/a.wav",
            "other/job1/a.wav",
        ] {
            let p = SafePath::new(bad).unwrap();
            let err = ensure_within(&dir, &p).unwrap_err();
            assert_eq!(err.class(), ErrorClass::WorkerFailure);
        }
    }
}
