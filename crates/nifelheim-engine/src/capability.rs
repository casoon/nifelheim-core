use nifelheim_domain::{Capability, ModelRef, ModelVariant};
use serde::{Deserialize, Serialize};

/// Capabilities of one model variant. The revision is not part of the key.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CapabilityEntry {
    pub model_id: String,
    pub variant: ModelVariant,
    pub capabilities: Vec<Capability>,
}

/// Capability matrix per model and variant.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CapabilityMatrix {
    pub entries: Vec<CapabilityEntry>,
}

impl CapabilityMatrix {
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds capabilities for a model variant, merging into an existing entry (no duplicates).
    pub fn with(
        mut self,
        model_id: impl Into<String>,
        variant: ModelVariant,
        capabilities: &[Capability],
    ) -> Self {
        let model_id = model_id.into();
        let idx = self
            .entries
            .iter()
            .position(|e| e.model_id == model_id && e.variant == variant);
        let entry = match idx {
            Some(i) => &mut self.entries[i],
            None => {
                self.entries.push(CapabilityEntry {
                    model_id,
                    variant,
                    capabilities: Vec::new(),
                });
                self.entries.last_mut().expect("just pushed")
            }
        };
        for c in capabilities {
            if !entry.capabilities.contains(c) {
                entry.capabilities.push(*c);
            }
        }
        self
    }

    /// Capabilities of the given model variant (empty if unknown).
    pub fn capabilities_for(&self, model: &ModelRef) -> &[Capability] {
        self.entries
            .iter()
            .find(|e| e.model_id == model.id() && e.variant == model.variant())
            .map_or(&[], |e| e.capabilities.as_slice())
    }

    pub fn supports(&self, model: &ModelRef, capability: Capability) -> bool {
        self.capabilities_for(model).contains(&capability)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn m(variant: ModelVariant) -> ModelRef {
        ModelRef::new("org/m", variant, "r1").unwrap()
    }

    #[test]
    fn per_variant_lookup() {
        let matrix = CapabilityMatrix::new()
            .with("org/m", ModelVariant::Base, &[Capability::Tts])
            .with(
                "org/m",
                ModelVariant::VoiceDesign,
                &[Capability::Tts, Capability::VoiceDesign],
            );
        assert!(matrix.supports(&m(ModelVariant::Base), Capability::Tts));
        assert!(!matrix.supports(&m(ModelVariant::Base), Capability::VoiceDesign));
        assert!(matrix.supports(&m(ModelVariant::VoiceDesign), Capability::VoiceDesign));
        assert!(
            matrix
                .capabilities_for(&m(ModelVariant::CustomVoice))
                .is_empty()
        );
    }

    #[test]
    fn with_merges_without_duplicates() {
        let matrix = CapabilityMatrix::new()
            .with("a", ModelVariant::Base, &[Capability::Tts])
            .with("a", ModelVariant::Base, &[Capability::Tts, Capability::Asr]);
        assert_eq!(matrix.entries.len(), 1);
        assert_eq!(
            matrix.entries[0].capabilities,
            vec![Capability::Tts, Capability::Asr]
        );
    }

    #[test]
    fn serde_roundtrip() {
        let matrix = CapabilityMatrix::new().with("a", ModelVariant::Base, &[Capability::Tts]);
        let json = serde_json::to_string(&matrix).unwrap();
        assert_eq!(
            serde_json::from_str::<CapabilityMatrix>(&json).unwrap(),
            matrix
        );
    }
}
