//! Directed comparisons. Only the selected take is persisted.
use super::*;
use crate::{STAGING_DIR, audiobook::EngineSynth};
use nifelheim_audio::{
    AudioBuffer, LoudnessTarget, MasterFormat, QualityWarning, apply_gain, encode_wav,
    measure_loudness, plan_gain,
};
use nifelheim_domain::{Capability, ErrorClass, JobId};

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Direction {
    Warmer,
    Calmer,
    Clearer,
    Livelier,
}

impl Direction {
    fn cue(self) -> &'static str {
        match self {
            Self::Warmer => "warmer and gentler",
            Self::Calmer => "calmer and more relaxed",
            Self::Clearer => "clearer and more articulate",
            Self::Livelier => "livelier and more expressive",
        }
    }
}

/// Session-local recording tied to the selected source. No caller-supplied WAV on save.
#[derive(Clone)]
pub struct Variation {
    id: AssetId,
    source: VoiceId,
    reference: AssetId,
    strength: usize,
    wav: Vec<u8>,
}
impl Variation {
    pub fn id(&self) -> AssetId {
        self.id
    }
    pub fn strength(&self) -> usize {
        self.strength
    }
    pub fn wav(&self) -> &[u8] {
        &self.wav
    }
}

fn selected(voice: &Voice, reference: AssetId) -> Result<&VoiceReference, CoreError> {
    voice
        .design
        .as_ref()
        .and_then(|d| d.variants.get(d.chosen?)?.as_ref())
        .filter(|v| v.reference == reference)
        .and_then(|_| voice.reference(reference))
        .ok_or(CoreError::InvalidInput("chosen variant"))
}

fn usable(audio: &AudioBuffer, strict: bool) -> Result<Option<(f64, f64)>, CoreError> {
    let measured = measure_loudness(audio)?;
    let Some(plan) = plan_gain(&measured, &LoudnessTarget::default()) else {
        return Ok(None);
    };
    let level = measured.integrated_lufs.unwrap();
    if strict {
        // Check clipping before attenuation and the noise floor at playback gain.
        let raw = analyze_reference(audio);
        if raw.warnings.iter().any(|w| {
            matches!(
                w,
                QualityWarning::Clipping | QualityWarning::MostlySilent | QualityWarning::Noisy
            )
        }) || analyze_reference(&apply_gain(audio, plan.gain_db, MasterFormat::Float32))
            .warnings
            .contains(&QualityWarning::Noisy)
        {
            return Ok(None);
        }
    }
    Ok(Some((level, level + plan.gain_db)))
}

impl<E: Engine + 'static> Core<E> {
    /// Screen an initial design job before filling free slots. Returns only rejected slots
    /// so the caller can retry those through its normal job queue.
    pub async fn fill_checked_variants(
        &self,
        id: VoiceId,
        files: Vec<(usize, PathBuf)>,
    ) -> Result<Vec<usize>, CoreError> {
        self.voices_blocking(true, move |lib| {
            let voice = lib.production(id)?.voice;
            let spec = voice.design.ok_or(CoreError::InvalidInput("design"))?;
            let mut retry = Vec::new();
            let mut target = LoudnessTarget::default().integrated_lufs;
            let mut accepted = BTreeMap::new();
            for (slot, file) in files {
                if spec
                    .variants
                    .get(slot)
                    .ok_or(CoreError::InvalidInput("slot"))?
                    .is_some()
                {
                    continue;
                }
                let audio = decode_wav(&Library::prepare(&file)?.bytes)?;
                if let Some((level, ceiling)) = usable(&audio, true)? {
                    target = target.min(ceiling);
                    accepted.insert(slot, (audio, level));
                } else {
                    retry.push(slot)
                }
            }
            for (slot, (audio, level)) in accepted {
                let matched = apply_gain(&audio, target - level, MasterFormat::Pcm16);
                let prepared = Prepared {
                    quality: analyze_reference(&matched),
                    bytes: encode_wav(&matched)?,
                };
                lib.put_variant(id, slot, prepared)?;
            }
            Ok(retry)
        })
        .await
    }

    /// Generate up to three previews. A missing strength exhausted its retry budget.
    pub async fn design_variations(
        &self,
        id: VoiceId,
        reference: AssetId,
        model_id: &str,
        text: &str,
        direction: Direction,
        strict: bool,
    ) -> Result<Vec<Variation>, CoreError> {
        let text = text_field(text, 500, "sample")?;
        let mut production = self.voice_for_production(id).await?;
        let r = selected(&production.voice, reference)?;
        production.reference_audio_path = Some(SafePath::new(format!(
            "{VOICES_DIR}/{id}/{}",
            r.file.as_str()
        ))?);
        production.reference_text = r.transcript.clone();
        let inner = &self.inner;
        let manifest = inner.registry.get(model_id)?;
        for cap in [Capability::VoiceDesign, Capability::VoiceCloning] {
            if !manifest.capabilities.contains(&cap) {
                return Err(nifelheim_domain::DomainError::UnsupportedCapability(cap).into());
            }
        }
        let model = manifest.model_ref()?;
        self.ensure_model_ready(&model).await?;
        let staging = SafePath::new(format!("{STAGING_DIR}/variation-{}", JobId::new()))?;
        let mut synth = EngineSynth {
            engine: &inner.engine,
            data_dir: inner.data_dir(),
            model: model.clone(),
            models: BTreeMap::new(),
            voices: BTreeMap::from([(id, production)]),
            staging: staging.clone(),
        };
        inner.engine.load(&model).await?;
        let result = async {
            let mut takes = Vec::new();
            let mut target = LoudnessTarget::default().integrated_lufs;
            for (strength, amount) in ["slightly", "moderately", "much"].iter().enumerate() {
                synth.voices.get_mut(&id).unwrap().voice_design_prompt = Some(format!(
                    "Same speaker, {amount} {} delivery, clean studio recording",
                    direction.cue()
                ));
                for _ in 0..if strict { 3 } else { 1 } {
                    let audio = synth.synth_text(&text, Some(id)).await.map_err(|_| {
                        CoreError::Engine(nifelheim_engine::EngineError::new(
                            ErrorClass::WorkerFailure,
                            "design_job_stopped",
                        ))
                    })?;
                    if let Some((level, ceiling)) = usable(&audio, strict)? {
                        target = target.min(ceiling);
                        takes.push((strength, audio, level));
                        break;
                    }
                }
            }
            let mut previews: Vec<Variation> = Vec::new();
            for (strength, audio, level) in takes {
                let wav = encode_wav(&apply_gain(&audio, target - level, MasterFormat::Pcm16))?;
                if !previews.iter().any(|v| v.wav == wav) {
                    previews.push(Variation {
                        id: AssetId::new(),
                        source: id,
                        reference,
                        strength,
                        wav,
                    });
                }
            }
            Ok(previews)
        }
        .await;
        let _ = inner.engine.unload(&model).await;
        let _ = tokio::fs::remove_dir_all(resolve(inner.data_dir(), &staging)).await;
        result
    }

    /// Recheck rights and selection under the library write lock. Consent never transfers.
    pub async fn save_variation(&self, take: Variation, name: &str) -> Result<Voice, CoreError> {
        crate::terms::ensure_accepted(self.inner.data_dir())?;
        let name = name.to_owned();
        self.voices_blocking(true, move |lib| {
            let current = lib.production(take.source)?;
            selected(&current.voice, take.reference)?;
            let quality = analyze_reference(&decode_wav(&take.wav)?);
            lib.import_prepared(
                &name,
                VoiceKind::Clone,
                Prepared {
                    bytes: take.wav,
                    quality,
                },
            )
            .map(|(voice, _)| voice)
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn quality_checks_noise_after_gain_and_clipping_before_gain() {
        let sample = |peak: f32, floor: f32| AudioBuffer {
            sample_rate: 24000,
            channels: 1,
            samples: nifelheim_audio::Samples::Float32(
                (0..96000)
                    .map(|i| (i as f32 * 0.1).sin() * if i % 24000 < 18000 { peak } else { floor })
                    .collect(),
            ),
        };
        assert!(usable(&sample(0.3, 0.0001), true).unwrap().is_some());
        assert!(usable(&sample(0.01, 0.003), true).unwrap().is_none());
        assert!(usable(&sample(1.0, 0.0), true).unwrap().is_none());
        assert!(usable(&sample(0.3, 0.1), false).unwrap().is_some());
        assert!(usable(&sample(0.0, 0.0), false).unwrap().is_none());
    }
}
