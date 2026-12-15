//! Direction capability matrix per model revision (VTEST-03, Lastenheft S. 40).
//!
//! Abstract director parameters only: no XML, no ONML types (S. 43). The matrix is derived
//! from metadata that already exists: the manifest capabilities and the model variant. Nothing
//! is measured here and nothing is guessed: what is not documented is not supported.

use nifelheim_domain::{Capability, DirectionSupport, ModelRef, ModelVariant};
use serde::{Deserialize, Serialize};

/// Support of one model variant, from its manifest capabilities and variant.
///
/// - Cloning and design come from the manifest capabilities (a `VoiceDesign` variant is a
///   design model by definition).
/// - A style prompt with a fixed voice is documented for the Qwen3 `VoiceDesign` and
///   `CustomVoice` variants, not for `Base` clone variants (plan 07).
/// - Pauses are silence inserted by the montage and therefore independent of the model.
/// - A model with `Capability::StylePrompt` takes an ONML standard style and its intensity as an
///   inline cue; for it style and intensity are supported. Together they mark such a model.
/// - Rate, pitch and gain are not documented for any model revision yet: `false`.
pub fn direction_support(variant: ModelVariant, capabilities: &[Capability]) -> DirectionSupport {
    let inline_cue = capabilities.contains(&Capability::StylePrompt);
    DirectionSupport {
        voice_cloning: capabilities.contains(&Capability::VoiceCloning),
        voice_design: capabilities.contains(&Capability::VoiceDesign)
            || variant == ModelVariant::VoiceDesign,
        style_prompt: inline_cue
            || matches!(
                variant,
                ModelVariant::VoiceDesign | ModelVariant::CustomVoice
            ),
        intensity: inline_cue,
        rate: false,
        pitch: false,
        gain: false,
        pause: true,
    }
}

/// One model revision with its support.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DirectionEntry {
    pub model: ModelRef,
    pub support: DirectionSupport,
}

/// Direction matrix keyed by the exact model revision.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DirectionMatrix {
    pub entries: Vec<DirectionEntry>,
}

impl DirectionMatrix {
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds a revision with the support derived from `capabilities`; an existing entry for the
    /// same revision is replaced.
    pub fn with_model(mut self, model: ModelRef, capabilities: &[Capability]) -> Self {
        let support = direction_support(model.variant(), capabilities);
        self.entries.retain(|e| e.model != model);
        self.entries.push(DirectionEntry { model, support });
        self
    }

    /// Support of exactly this revision; `None` if the revision is unknown.
    pub fn support_for(&self, model: &ModelRef) -> Option<&DirectionSupport> {
        self.entries
            .iter()
            .find(|e| e.model == *model)
            .map(|e| &e.support)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn m(variant: ModelVariant, rev: &str) -> ModelRef {
        ModelRef::new("org/m", variant, rev).unwrap()
    }

    #[test]
    fn clone_base_has_no_style_prompt_but_clones() {
        let s = direction_support(
            ModelVariant::Base,
            &[Capability::Tts, Capability::VoiceCloning],
        );
        assert!(s.voice_cloning && !s.style_prompt && !s.voice_design);
        assert!(s.pause);
    }

    #[test]
    fn custom_voice_and_design_take_a_style_prompt() {
        let c = direction_support(ModelVariant::CustomVoice, &[Capability::Tts]);
        assert!(c.style_prompt && !c.voice_cloning && !c.voice_design);
        let d = direction_support(ModelVariant::VoiceDesign, &[Capability::Tts]);
        assert!(d.style_prompt && d.voice_design);
    }

    #[test]
    fn an_inline_cue_model_supports_style_and_intensity() {
        let s = direction_support(
            ModelVariant::Base,
            &[
                Capability::Tts,
                Capability::VoiceCloning,
                Capability::StylePrompt,
            ],
        );
        assert!(s.voice_cloning && s.style_prompt && s.intensity);
        assert!(!s.rate && !s.pitch && !s.gain);
    }

    #[test]
    fn undocumented_parameters_are_not_supported() {
        let s = direction_support(ModelVariant::VoiceDesign, &[Capability::Tts]);
        assert!(!s.rate && !s.pitch && !s.gain && !s.intensity);
    }

    #[test]
    fn lookup_is_per_revision() {
        let matrix = DirectionMatrix::new()
            .with_model(m(ModelVariant::Base, "r1"), &[Capability::VoiceCloning])
            .with_model(m(ModelVariant::CustomVoice, "r2"), &[Capability::Tts]);
        assert!(matrix.support_for(&m(ModelVariant::Base, "r1")).is_some());
        assert!(matrix.support_for(&m(ModelVariant::Base, "r9")).is_none());
        assert!(
            matrix
                .support_for(&m(ModelVariant::CustomVoice, "r2"))
                .unwrap()
                .style_prompt
        );
        let again = matrix
            .clone()
            .with_model(m(ModelVariant::Base, "r1"), &[Capability::Tts]);
        assert_eq!(again.entries.len(), 2);
        assert!(
            !again
                .support_for(&m(ModelVariant::Base, "r1"))
                .unwrap()
                .voice_cloning
        );
    }

    #[test]
    fn serde_roundtrip() {
        let matrix = DirectionMatrix::new().with_model(m(ModelVariant::Base, "r1"), &[]);
        let json = serde_json::to_string(&matrix).unwrap();
        assert_eq!(
            serde_json::from_str::<DirectionMatrix>(&json).unwrap(),
            matrix
        );
    }
}
