//! Engine for remote models at the Gemini API (`remote.provider == "gemini"` in the manifest).
//!
//! Unlike the worker, this engine sends the text of a segment, its direction and the voice
//! description off the machine. Choosing a remote model is that decision; local models never
//! reach this engine.
//!
//! Mapping of a request:
//! - text: sent as is; inline pauses stay ONML's business (segment montage), not tags.
//! - direction: the ONML standard style and its intensity become a short English delivery
//!   note in `speech_metadata.style` (always with a natural pace: Gemini narrates slowly when
//!   only the mood is given).
//! - voice: a built-in speaker (`speaker`) is a prebuilt Gemini voice; a design profile
//!   (`voice_design_prompt`) becomes a stored Gemini voice, created once per description and
//!   kept in `gemini-voices.json` in the data directory.
//!
//! The API key comes from `GEMINI_API_KEY`, else from the macOS keychain item of that name. It
//! is never logged or written anywhere.

use std::{
    collections::{BTreeMap, HashSet},
    path::{Path, PathBuf},
    sync::Mutex,
    time::Duration,
};

use base64::Engine as _;
use nifelheim_audio::{AudioBuffer, Samples, decode_wav, write_wav};
use nifelheim_domain::{AssetId, ErrorClass, JobId, ModelRef, SafePath};
use nifelheim_engine::{
    AudioMeta, CancellationToken, CapabilityMatrix, Engine, EngineError, GenerateOutput,
    GenerateRequest, HealthReport, ProgressSender,
};
use nifelheim_models::{Manifest, Registry};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

const PROVIDER: &str = "gemini";
const DEFAULT_BASE_URL: &str = "https://generativelanguage.googleapis.com";
/// Overrides the API base URL (tests point it at a local server).
const BASE_URL_ENV: &str = "NIFELHEIM_GEMINI_BASE_URL";
const KEY_ENV: &str = "GEMINI_API_KEY";
const VOICES_FILE: &str = "gemini-voices.json";
/// Raw PCM from the API (when no WAV header is sent) is 24 kHz mono 16-bit.
const PCM_RATE: u32 = 24_000;
const ATTEMPTS: u32 = 3;

fn err(class: ErrorClass, code: &'static str) -> EngineError {
    EngineError::new(class, code)
}

pub struct GeminiEngine {
    data_dir: PathBuf,
    base_url: String,
    client: reqwest::Client,
    manifests: Vec<Manifest>,
    loaded: Mutex<HashSet<ModelRef>>,
    voices: tokio::sync::Mutex<()>,
}

impl GeminiEngine {
    /// Engine for every Gemini model of the registry; `None` if the catalogue has none.
    pub fn new(data_dir: &Path, registry: &Registry) -> Option<Self> {
        let manifests: Vec<Manifest> = registry
            .list()
            .iter()
            .filter(|m| m.remote.as_ref().is_some_and(|r| r.provider == PROVIDER))
            .cloned()
            .collect();
        if manifests.is_empty() {
            return None;
        }
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(300))
            .build()
            .ok()?;
        Some(Self {
            data_dir: data_dir.to_path_buf(),
            base_url: std::env::var(BASE_URL_ENV)
                .unwrap_or_else(|_| DEFAULT_BASE_URL.to_owned())
                .trim_end_matches('/')
                .to_owned(),
            client,
            manifests,
            loaded: Mutex::new(HashSet::new()),
            voices: tokio::sync::Mutex::new(()),
        })
    }

    /// Whether `model` is one of this engine's models.
    pub fn serves(&self, model: &ModelRef) -> bool {
        self.manifest(model).is_some()
    }

    fn manifest(&self, model: &ModelRef) -> Option<&Manifest> {
        self.manifests
            .iter()
            .find(|m| m.model_ref().is_ok_and(|r| r == *model))
    }

    fn api_key() -> Result<String, EngineError> {
        if let Ok(k) = std::env::var(KEY_ENV)
            && !k.trim().is_empty()
        {
            return Ok(k.trim().to_owned());
        }
        if cfg!(target_os = "macos")
            && let Ok(out) = std::process::Command::new("/usr/bin/security")
                .args(["find-generic-password", "-s", KEY_ENV, "-w"])
                .output()
            && out.status.success()
        {
            let k = String::from_utf8_lossy(&out.stdout).trim().to_owned();
            if !k.is_empty() {
                return Ok(k);
            }
        }
        Err(err(ErrorClass::InvalidInput, "external_key_missing"))
    }

    async fn post(&self, path: &str, body: &Value) -> Result<Value, EngineError> {
        let key = Self::api_key()?;
        let url = format!("{}/v1beta/{path}", self.base_url);
        let mut wait = Duration::from_secs(2);
        for attempt in 1..=ATTEMPTS {
            let response = self
                .client
                .post(&url)
                .header("x-goog-api-key", &key)
                .json(body)
                .send()
                .await
                .map_err(|_| err(ErrorClass::WorkerFailure, "external_unreachable"))?;
            let status = response.status();
            if status.is_success() {
                return response
                    .json()
                    .await
                    .map_err(|_| err(ErrorClass::WorkerFailure, "external_bad_response"));
            }
            let retry = status.as_u16() == 429 || status.is_server_error();
            if !retry || attempt == ATTEMPTS {
                return Err(match status.as_u16() {
                    400 => err(ErrorClass::InvalidInput, "external_rejected"),
                    401 | 403 => err(ErrorClass::InvalidInput, "external_key_invalid"),
                    429 => err(ErrorClass::ResourceExhausted, "external_rate_limited"),
                    _ => err(ErrorClass::WorkerFailure, "external_failed"),
                });
            }
            tokio::time::sleep(wait).await;
            wait *= 2;
        }
        Err(err(ErrorClass::WorkerFailure, "external_failed"))
    }

    /// Gemini voice id for a design description: created once, then reused.
    async fn designed_voice(
        &self,
        manifest: &Manifest,
        prompt: &str,
    ) -> Result<String, EngineError> {
        let _guard = self.voices.lock().await;
        let path = self.data_dir.join(VOICES_FILE);
        let mut known: BTreeMap<String, String> = std::fs::read(&path)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        let model = &manifest.remote.as_ref().expect("remote manifest").model;
        let key = format!(
            "{:x}",
            Sha256::digest(format!("{model}\n{}", prompt.trim()).as_bytes())
        );
        if let Some(id) = known.get(&key) {
            return Ok(id.clone());
        }
        let body = json!({
            "store": true,
            "voice": {
                "model": model,
                "type": "prompted",
                "display_name": format!("nifelheim {}", &key[..8]),
                "language_code": "de-DE",
                "prompted": { "input": prompt.trim() },
            }
        });
        let created = self.post("voices", &body).await?;
        let id = created
            .get("id")
            .or_else(|| created.pointer("/voice/id"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty() && s.len() <= 128)
            .ok_or_else(|| err(ErrorClass::WorkerFailure, "external_bad_response"))?
            .to_owned();
        known.insert(key, id.clone());
        let mut json = serde_json::to_vec_pretty(&known)
            .map_err(|_| err(ErrorClass::WorkerFailure, "write_failed"))?;
        json.push(b'\n');
        nifelheim_project::write_atomic(&path, &json)
            .map_err(|_| err(ErrorClass::WorkerFailure, "write_failed"))?;
        Ok(id)
    }

    async fn voice_for(
        &self,
        manifest: &Manifest,
        request: &GenerateRequest,
    ) -> Result<String, EngineError> {
        if request.reference_audio_path.is_some() {
            return Err(err(
                ErrorClass::UnsupportedCapability,
                "unsupported_capability",
            ));
        }
        if let Some(prompt) = request
            .voice_design_prompt
            .as_deref()
            .filter(|p| !p.trim().is_empty())
        {
            return self.designed_voice(manifest, prompt).await;
        }
        let id = match &request.speaker {
            Some(id) => manifest
                .fixed_voice(id)
                .ok_or_else(|| err(ErrorClass::InvalidInput, "unknown_speaker"))?
                .id
                .clone(),
            None => manifest
                .default_fixed_voice()
                .ok_or_else(|| err(ErrorClass::InvalidInput, "unknown_speaker"))?
                .id
                .clone(),
        };
        Ok(prebuilt_name(&id))
    }
}

/// `charon` → `Charon`: the API names prebuilt voices capitalised.
fn prebuilt_name(id: &str) -> String {
    let mut c = id.chars();
    c.next()
        .map(|f| f.to_uppercase().chain(c).collect())
        .unwrap_or_default()
}

/// Delivery note for an ONML standard style. Unknown (declared) styles pass their id through.
pub fn style_note(style: Option<&str>, intensity: Option<f64>) -> String {
    let base = match style.unwrap_or("narrative") {
        "neutral" => "neutral and even",
        "narrative" => "warm, engaged storytelling",
        "atmospheric" => "atmospheric and evocative",
        "suspenseful" => "suspenseful and tense",
        "thoughtful" => "thoughtful and reflective",
        "solemn" => "solemn and dignified",
        "friendly" => "friendly and warm",
        "tender" => "tender and gentle",
        "energetic" => "energetic and lively",
        "angry" => "angry",
        "ironic" => "ironic and dry",
        "sarcastic" => "sarcastic",
        "resigned" => "resigned and weary",
        "sad" => "sad and subdued",
        "fearful" => "fearful and anxious",
        "urgent" => "urgent and pressing",
        "whispered" => "whispered",
        "shouted" => "shouted",
        other => other,
    };
    let degree = match intensity {
        Some(i) if i < 0.34 => "slightly ",
        Some(i) if i > 0.67 => "very ",
        _ => "",
    };
    format!("{degree}{base}, at a natural speaking pace without dragging")
}

/// The audio item of an interaction response (`output_audio` or the first audio step).
fn audio_data(response: &Value) -> Option<&str> {
    if let Some(d) = response
        .pointer("/output_audio/data")
        .and_then(Value::as_str)
    {
        return Some(d);
    }
    response
        .get("steps")?
        .as_array()?
        .iter()
        .filter_map(|s| s.get("content")?.as_array())
        .flatten()
        .find(|c| c.get("type").and_then(Value::as_str) == Some("audio"))?
        .get("data")?
        .as_str()
}

fn decode_audio(bytes: &[u8]) -> Result<AudioBuffer, EngineError> {
    if bytes.starts_with(b"RIFF") {
        return decode_wav(bytes).map_err(|_| err(ErrorClass::WorkerFailure, "external_bad_audio"));
    }
    if bytes.len() < 2 || !bytes.len().is_multiple_of(2) {
        return Err(err(ErrorClass::WorkerFailure, "external_bad_audio"));
    }
    let samples = bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|b| i16::from_le_bytes(*b))
        .collect();
    Ok(AudioBuffer {
        sample_rate: PCM_RATE,
        channels: 1,
        samples: Samples::Pcm16(samples),
    })
}

impl GeminiEngine {
    /// `caps` plus this engine's models.
    pub fn extend(&self, caps: CapabilityMatrix) -> CapabilityMatrix {
        self.manifests.iter().fold(caps, |caps, m| {
            caps.with(&m.source_repo, m.variant, &m.capabilities)
        })
    }
}

impl Engine for GeminiEngine {
    fn capabilities(&self) -> CapabilityMatrix {
        self.extend(CapabilityMatrix::new())
    }

    async fn load(&self, model: &ModelRef) -> Result<(), EngineError> {
        if !self.serves(model) {
            return Err(err(ErrorClass::InvalidInput, "unknown_model"));
        }
        Self::api_key()?;
        self.loaded.lock().expect("lock").insert(model.clone());
        Ok(())
    }

    async fn unload(&self, model: &ModelRef) -> Result<(), EngineError> {
        self.loaded.lock().expect("lock").remove(model);
        Ok(())
    }

    async fn generate(
        &self,
        request: GenerateRequest,
        cancel: CancellationToken,
        _progress: ProgressSender,
    ) -> Result<GenerateOutput, EngineError> {
        if !self.loaded.lock().expect("lock").contains(&request.model) {
            return Err(err(ErrorClass::InvalidInput, "model_not_loaded"));
        }
        let manifest = self
            .manifest(&request.model)
            .ok_or_else(|| err(ErrorClass::InvalidInput, "unknown_model"))?;
        if !manifest.capabilities.contains(&request.capability) {
            return Err(err(
                ErrorClass::UnsupportedCapability,
                "unsupported_capability",
            ));
        }
        if request.text.trim().is_empty() {
            return Err(err(ErrorClass::InvalidInput, "empty_text"));
        }
        if request.speaker.is_some() && request.has_voice_reference() {
            return Err(err(ErrorClass::InvalidInput, "speaker_conflict"));
        }
        if request.style_intensity.is_some() && request.style.is_none() {
            return Err(err(ErrorClass::InvalidInput, "invalid_style"));
        }
        let path = SafePath::new(format!("{}/{}.wav", request.output_dir, request.job_id))
            .map_err(|_| err(ErrorClass::InvalidInput, "invalid_output_dir"))?;
        if cancel.is_cancelled() {
            return Err(err(ErrorClass::Cancelled, "cancelled"));
        }
        let call = async {
            let voice = self.voice_for(manifest, &request).await?;
            let body = json!({
                "model": manifest.remote.as_ref().expect("remote manifest").model,
                "input": [{
                    "type": "user_input",
                    "content": [{
                        "type": "text",
                        "text": request.text,
                        "annotations": [{
                            "type": "speech_metadata",
                            "style": style_note(request.style.as_deref(), request.style_intensity),
                        }],
                    }],
                }],
                "response_format": { "type": "audio" },
                "generation_config": { "speech_config": [{ "voice": voice }] },
            });
            self.post("interactions", &body).await
        };
        let response = tokio::select! {
            r = call => r?,
            () = cancel.cancelled() => return Err(err(ErrorClass::Cancelled, "cancelled")),
        };
        let data = audio_data(&response)
            .ok_or_else(|| err(ErrorClass::WorkerFailure, "external_bad_response"))?;
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(data)
            .map_err(|_| err(ErrorClass::WorkerFailure, "external_bad_audio"))?;
        let buffer = decode_audio(&bytes)?;
        let frames = buffer.frames() as u64;
        let meta = AudioMeta {
            sample_rate: buffer.sample_rate,
            channels: buffer.channels,
            duration_ms: frames * 1000 / u64::from(buffer.sample_rate.max(1)),
        };
        write_wav(&self.data_dir, AssetId::new(), &path, &buffer)
            .map_err(|_| err(ErrorClass::WorkerFailure, "write_failed"))?;
        Ok(GenerateOutput {
            audio_path: path,
            meta,
        })
    }

    async fn cancel(&self, _job: JobId) -> Result<(), EngineError> {
        Ok(())
    }

    async fn health(&self) -> Result<HealthReport, EngineError> {
        let mut loaded: Vec<ModelRef> = self.loaded.lock().expect("lock").iter().cloned().collect();
        loaded.sort_by(|a, b| (a.id(), a.revision()).cmp(&(b.id(), b.revision())));
        Ok(HealthReport {
            ok: true,
            loaded,
            rss_mb: None,
            phys_footprint_bytes: None,
            mlx_active_bytes: None,
            mlx_peak_bytes: None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn style_notes_name_the_pace() {
        assert_eq!(
            style_note(Some("solemn"), Some(0.9)),
            "very solemn and dignified, at a natural speaking pace without dragging"
        );
        assert!(style_note(None, None).starts_with("warm, engaged storytelling"));
        assert!(style_note(Some("my_style"), Some(0.1)).starts_with("slightly my_style"));
    }

    #[test]
    fn prebuilt_voices_are_capitalised() {
        assert_eq!(prebuilt_name("charon"), "Charon");
    }

    #[test]
    fn audio_is_found_in_steps_or_output_audio() {
        let steps =
            json!({"steps":[{"type":"model_output","content":[{"type":"audio","data":"QUJD"}]}]});
        assert_eq!(audio_data(&steps), Some("QUJD"));
        let direct = json!({"output_audio":{"data":"WFla"}});
        assert_eq!(audio_data(&direct), Some("WFla"));
        assert_eq!(audio_data(&json!({})), None);
    }

    #[test]
    fn raw_pcm_is_read_as_24_khz_mono() {
        let b = decode_audio(&[0, 0, 1, 0]).unwrap();
        assert_eq!((b.sample_rate, b.channels, b.frames()), (24_000, 1, 2));
        assert!(decode_audio(&[0]).is_err());
    }
}
