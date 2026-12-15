//! Voice conversion workflows in the core (ADR 0011).
//!
//! * **Replacement workflow** *transcription + re-voicing* (`VC-03`): the corrected transcript of
//!   a recording is spoken again with the target voice and laid on the timeline of the original.
//!   It is a separate, labeled method, and the notice that timing and prosody can differ must
//!   be acknowledged before it starts. The result states the timing deviation per segment and in
//!   total (`VC-04`). The source recording is only read (`VC-01`): its hash is recorded before
//!   and checked after.
//! * **Direct conversion** (`VC-02`) is refused with `vc_unsupported` until a model has passed
//!   the manual gate; nothing is converted here.
//! * **A/B pair** with synchronous start and a loudness match computed on the two windows.
//!
//! Reports carry ids, hashes, counts and timings, never transcript text (NFR-08).

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use nifelheim_audio::{AudioBuffer, MasterFormat, TrimPolicy, apply_gain, decode_wav, encode_wav};
pub use nifelheim_audiobook::convert::{
    AbLevels, MAX_MATCH_DB, Method, REDUB_NOTICE, REDUB_NOTICE_CODE, SegmentTiming, TimingReport,
};
use nifelheim_audiobook::convert::{Redubbed, ab_pair, place_on_timeline};
use nifelheim_domain::{ErrorClass, ModelRef, SafePath, VoiceId};
use nifelheim_engine::{ConversionSupport, Engine, EngineError, VC_UNSUPPORTED};
use nifelheim_project::{sha256_hex, write_atomic};
use nifelheim_transcribe::TranscriptDoc;
use serde::Serialize;

use crate::{
    Core, CoreError, STAGING_DIR,
    audiobook::{EngineSynth, frames_to_ms},
    fsutil::resolve,
    pronunciation,
};

/// Output files of a conversion, fixed names inside the output directory.
pub const OUTPUT_FILE: &str = "output.wav";
pub const REPORT_FILE: &str = "conversion.json";
pub const CONVERSION_VERSION: u32 = 1;
const MAX_SOURCE_BYTES: u64 = 1 << 30;
/// How far the transcript duration may differ from the source, in milliseconds.
const DURATION_TOLERANCE_MS: u64 = 50;

/// The text to show before the replacement workflow starts.
#[derive(Debug, Clone, Copy, Serialize)]
pub struct Notice {
    pub code: &'static str,
    pub text: &'static str,
}

pub const fn redub_notice() -> Notice {
    Notice {
        code: REDUB_NOTICE_CODE,
        text: REDUB_NOTICE,
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct MethodInfo {
    pub method: Method,
    pub available: bool,
    /// Why it is not available.
    pub reason: Option<&'static str>,
    /// The notice the user must acknowledge first.
    pub notice: Option<Notice>,
}

/// The methods and whether they can run (`VC-02`, `VC-03`).
pub fn conversion_methods() -> Vec<MethodInfo> {
    vec![
        MethodInfo {
            method: Method::Redub,
            available: true,
            reason: None,
            notice: Some(redub_notice()),
        },
        MethodInfo {
            method: Method::Direct,
            available: !nifelheim_engine::VERIFIED_VC_MODELS.is_empty(),
            reason: nifelheim_engine::VERIFIED_VC_MODELS
                .is_empty()
                .then_some(VC_UNSUPPORTED),
            notice: None,
        },
    ]
}

pub struct RedubRequest {
    /// The source recording (WAV). Only read.
    pub source: PathBuf,
    /// The corrected transcript of the source (`ASR-03`).
    pub transcript: TranscriptDoc,
    pub voice: VoiceId,
    pub model: ModelRef,
    /// Directory for `output.wav` and `conversion.json`.
    pub out_dir: PathBuf,
    /// The user has seen the notice (`VC-03`). Without it nothing starts.
    pub accept_notice: bool,
    pub trim: TrimPolicy,
    /// Set from another task to end the run at the next segment.
    pub stop: Arc<AtomicBool>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceInfo {
    pub sha256: String,
    pub bytes: u64,
    pub sample_rate: u32,
    pub duration_ms: u64,
    /// The file has the same hash after the run (`VC-01`).
    pub unchanged: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OutputInfo {
    pub file: &'static str,
    pub sha256: String,
    pub bytes: u64,
    pub sample_rate: u32,
    pub duration_ms: u64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConversionReport {
    pub version: u32,
    pub method: Method,
    pub notice: Notice,
    pub notice_acknowledged: bool,
    pub source: SourceInfo,
    pub target_voice: VoiceId,
    pub model: String,
    pub language: String,
    pub transcript_revision: u64,
    pub segments: usize,
    pub output: OutputInfo,
    pub timing: TimingReport,
}

fn read_source(path: &Path) -> Result<(Vec<u8>, AudioBuffer), CoreError> {
    let meta = std::fs::metadata(path)?;
    if !meta.is_file() || meta.len() > MAX_SOURCE_BYTES {
        return Err(CoreError::InvalidInput("source"));
    }
    let bytes = std::fs::read(path)?;
    let audio = decode_wav(&bytes).map_err(|_| CoreError::InvalidInput("source is not a WAV"))?;
    Ok((bytes, audio))
}

impl<E: Engine + 'static> Core<E> {
    /// *Transcription + re-voicing* (`VC-03`). See the module description.
    pub async fn convert_redub(
        &self,
        request: RedubRequest,
    ) -> Result<ConversionReport, CoreError> {
        if !request.accept_notice {
            return Err(CoreError::NoticeRequired(REDUB_NOTICE_CODE));
        }
        let doc = &request.transcript;
        if doc.segments.is_empty() {
            return Err(CoreError::InvalidInput("transcript has no segments"));
        }
        if !doc.validate().is_empty() {
            return Err(CoreError::InvalidInput("transcript"));
        }
        let (source_bytes, source_audio) = {
            let path = request.source.clone();
            tokio::task::spawn_blocking(move || read_source(&path))
                .await
                .map_err(|_| CoreError::InvalidInput("task"))??
        };
        let source_ms = frames_to_ms(source_audio.frames(), source_audio.sample_rate);
        if source_ms.abs_diff(doc.duration_ms) > DURATION_TOLERANCE_MS {
            return Err(CoreError::InvalidInput(
                "transcript does not match the source",
            ));
        }
        let source_sha = sha256_hex(&source_bytes);
        self.ensure_model_ready(&request.model).await?;
        let voice = self.inner.production_voice(request.voice).await?;
        let rules = self.pronunciation_rules(None).await?;

        std::fs::create_dir_all(&request.out_dir)?;
        let same_file = |name: &str| {
            std::fs::canonicalize(request.out_dir.join(name)).ok()
                == std::fs::canonicalize(&request.source).ok()
        };
        if same_file(OUTPUT_FILE) || same_file(REPORT_FILE) {
            return Err(CoreError::InvalidInput("output would overwrite the source"));
        }

        let run_id = nifelheim_domain::JobId::new();
        let staging = SafePath::new(format!("{STAGING_DIR}/convert-{run_id}"))?;
        let synth = EngineSynth {
            engine: &self.inner.engine,
            data_dir: self.inner.data_dir(),
            model: request.model.clone(),
            models: BTreeMap::new(),
            voices: [(request.voice, voice)].into_iter().collect(),
            staging: staging.clone(),
        };
        self.inner.engine.load(&request.model).await?;
        let mut speech: Vec<AudioBuffer> = Vec::with_capacity(doc.segments.len());
        let mut failure: Option<CoreError> = None;
        for seg in &doc.segments {
            if request.stop.load(Ordering::SeqCst) {
                failure = Some(EngineError::new(ErrorClass::Cancelled, "cancelled").into());
                break;
            }
            let text = pronunciation::apply(&seg.text, &rules).text;
            match synth.synth_text(&text, Some(request.voice)).await {
                Ok(a) => speech.push(a),
                Err(e) => {
                    let class = if e.retryable {
                        ErrorClass::WorkerFailure
                    } else {
                        ErrorClass::InvalidInput
                    };
                    failure = Some(EngineError::new(class, "synthesis_failed").into());
                    break;
                }
            }
        }
        let _ = self.inner.engine.unload(&request.model).await;
        let _ = tokio::fs::remove_dir_all(resolve(self.inner.data_dir(), &staging)).await;
        if let Some(e) = failure {
            return Err(e);
        }

        let placed: Vec<Redubbed<'_>> = doc
            .segments
            .iter()
            .zip(&speech)
            .map(|(s, a)| Redubbed {
                start_ms: s.start_ms,
                end_ms: s.end_ms,
                audio: a,
            })
            .collect();
        let (audio, timing) = place_on_timeline(source_ms, &placed, &request.trim)?;
        let output = apply_gain(&audio, 0.0, MasterFormat::Pcm16);
        let wav = encode_wav(&output)?;
        let out_path = request.out_dir.join(OUTPUT_FILE);
        write_atomic(&out_path, &wav)?;

        let unchanged = std::fs::read(&request.source)
            .map(|b| sha256_hex(&b) == source_sha)
            .unwrap_or(false);
        let report = ConversionReport {
            version: CONVERSION_VERSION,
            method: Method::Redub,
            notice: redub_notice(),
            notice_acknowledged: true,
            source: SourceInfo {
                sha256: source_sha,
                bytes: source_bytes.len() as u64,
                sample_rate: source_audio.sample_rate,
                duration_ms: source_ms,
                unchanged,
            },
            target_voice: request.voice,
            model: format!("{}@{}", request.model.id(), request.model.revision()),
            language: doc.language().to_owned(),
            transcript_revision: doc.revision,
            segments: doc.segments.len(),
            output: OutputInfo {
                file: OUTPUT_FILE,
                sha256: sha256_hex(&wav),
                bytes: wav.len() as u64,
                sample_rate: output.sample_rate,
                duration_ms: timing.output_duration_ms,
            },
            timing,
        };
        let mut json =
            serde_json::to_vec_pretty(&report).map_err(|_| CoreError::InvalidInput("report"))?;
        json.push(b'\n');
        write_atomic(&request.out_dir.join(REPORT_FILE), &json)?;
        tracing::info!(
            voice_id = %request.voice,
            segments = report.segments,
            source_unchanged = unchanged,
            "redub finished"
        );
        if !unchanged {
            return Err(CoreError::InvalidInput("source changed during the run"));
        }
        Ok(report)
    }

    /// Direct voice conversion (`VC-02`): refused with `vc_unsupported` unless the model passed
    /// the gate. No model has, so this never converts.
    pub fn convert_direct(&self, model: &ModelRef) -> Result<(), CoreError> {
        ConversionSupport::from_gate()
            .check(&self.inner.engine.capabilities(), model)
            .map_err(CoreError::from)
    }
}

/// Result of [`write_ab`].
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AbReport {
    pub at_ms: u64,
    pub window_ms: u64,
    pub levels: AbLevels,
    pub a_file: &'static str,
    pub b_file: &'static str,
}

/// Cuts the A/B pair at `at_ms` out of `source` and `output` (both WAV, read only), matches B to
/// A in loudness and writes `a.wav` and `b.wav` to `out_dir`. Both windows start at the same
/// time of the shared timeline, so they play in sync.
pub fn write_ab(
    source: &Path,
    output: &Path,
    at_ms: u64,
    window_ms: u64,
    out_dir: &Path,
) -> Result<AbReport, CoreError> {
    let (_, a) = read_source(source)?;
    let (_, b) = read_source(output)?;
    let pair = ab_pair(&a, &b, at_ms, window_ms)?;
    std::fs::create_dir_all(out_dir)?;
    for (name, audio) in [("a.wav", &pair.a), ("b.wav", &pair.b)] {
        let target = out_dir.join(name);
        let as_pcm = apply_gain(audio, 0.0, MasterFormat::Pcm16);
        write_atomic(&target, &encode_wav(&as_pcm)?)?;
    }
    Ok(AbReport {
        at_ms,
        window_ms: pair.window_ms,
        levels: pair.levels,
        a_file: "a.wav",
        b_file: "b.wav",
    })
}
