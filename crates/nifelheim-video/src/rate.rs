//! Measuring the speech rate of a model (`DUB-01`) from takes that were really rendered. The
//! functions only compute; nothing here renders, and no value is preset: until a measurement
//! is adopted into the settings the estimate uses the setting `chars_per_second`.

use std::collections::BTreeMap;

use crate::{SpeechRate, TextPiece, VideoError, VideoProject, codes, parse_text};

/// Spoken text and the speech it was voiced as: the length of the speech pieces of a take,
/// without explicit pauses (they are a property of the script, not of the model). The speech
/// pieces include the model's own silence at the edges.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RateSample {
    /// Characters of the spoken text (pause marks not counted).
    pub chars: u64,
    pub speech_ms: u64,
}

/// The rate over all `samples`: total characters over total speech time, so long segments
/// weigh more than short ones. `None` if there is nothing to measure (no sample, no text or
/// no speech time).
pub fn measure_rate(samples: &[RateSample], source: &str) -> Option<SpeechRate> {
    let chars: u64 = samples.iter().map(|s| s.chars).sum();
    let speech_ms: u64 = samples.iter().map(|s| s.speech_ms).sum();
    if chars == 0 || speech_ms == 0 {
        return None;
    }
    Some(SpeechRate {
        chars_per_second: chars as f64 * 1000.0 / speech_ms as f64,
        chars,
        speech_ms,
        takes: u32::try_from(samples.len()).unwrap_or(u32::MAX),
        source: source.to_owned(),
    })
}

/// Measures the rate per model from the current takes of a track. Segments whose speaker has
/// no model are collected under `None` (the engine's default model, which has no name here and
/// so cannot be adopted into the settings). Stale or missing takes are not counted. Returns
/// nothing for a model without a measurable take.
pub fn measure_rates(
    project: &VideoProject,
    language: &str,
) -> Result<BTreeMap<Option<String>, SpeechRate>, VideoError> {
    let t = project.track(language)?;
    let mut by_model: BTreeMap<Option<String>, Vec<RateSample>> = BTreeMap::new();
    for s in &t.segments {
        let Some(take) = s.valid_take(t) else {
            continue;
        };
        let chars: u64 = parse_text(&s.text)
            .iter()
            .map(|p| match p {
                TextPiece::Speech(x) => x.chars().count() as u64,
                TextPiece::Pause(_) => 0,
            })
            .sum();
        let model = t.speakers.get(&s.speaker).and_then(|p| p.model.clone());
        by_model.entry(model).or_default().push(RateSample {
            chars,
            speech_ms: take.speech_ms(),
        });
    }
    if by_model.is_empty() {
        return Err(VideoError::invalid(codes::SPEECH_MISSING));
    }
    Ok(by_model
        .into_iter()
        .filter_map(|(m, v)| measure_rate(&v, "rendered takes").map(|r| (m, r)))
        .collect())
}

impl VideoProject {
    /// Stores a measured rate for `model` in the settings; the estimate of every segment of a
    /// speaker with that model uses it from then on.
    pub fn adopt_rate(&mut self, model: &str, rate: SpeechRate) -> Result<(), VideoError> {
        let mut settings = self.settings.clone();
        settings.speech_rates.insert(model.to_owned(), rate);
        settings.check()?;
        self.settings = settings;
        self.revision += 1;
        Ok(())
    }
}
