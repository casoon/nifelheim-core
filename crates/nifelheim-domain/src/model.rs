use serde::{Deserialize, Serialize};

use crate::{error::DomainError, id::VoiceId};

/// Model variant (manifest-level distinction).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModelVariant {
    Base,
    VoiceDesign,
    CustomVoice,
}

const MAX_REF_LEN: usize = 128;

fn valid_ref_part(s: &str, allow_slash: bool) -> bool {
    !s.is_empty()
        && s.len() <= MAX_REF_LEN
        && !s.contains("..")
        && !s.starts_with(['-', '/', '.'])
        && !s.ends_with(['/', '.'])
        && s.chars().all(|c| {
            c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') || (allow_slash && c == '/')
        })
}

#[derive(Deserialize)]
struct ModelRefRaw {
    id: String,
    variant: ModelVariant,
    revision: String,
}

/// Reference to a concrete model: ID, variant and revision. Fields are validated.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "ModelRefRaw")]
pub struct ModelRef {
    id: String,
    variant: ModelVariant,
    revision: String,
}

impl ModelRef {
    /// Validates `id` (`[A-Za-z0-9._/-]`, no `..`) and `revision` (same, no `/`).
    pub fn new(
        id: impl Into<String>,
        variant: ModelVariant,
        revision: impl Into<String>,
    ) -> Result<Self, DomainError> {
        let (id, revision) = (id.into(), revision.into());
        if !valid_ref_part(&id, true) {
            return Err(DomainError::InvalidInput("model id"));
        }
        if !valid_ref_part(&revision, false) {
            return Err(DomainError::InvalidInput("model revision"));
        }
        Ok(Self {
            id,
            variant,
            revision,
        })
    }

    pub fn id(&self) -> &str {
        &self.id
    }

    pub const fn variant(&self) -> ModelVariant {
        self.variant
    }

    pub fn revision(&self) -> &str {
        &self.revision
    }
}

impl TryFrom<ModelRefRaw> for ModelRef {
    type Error = DomainError;

    fn try_from(raw: ModelRefRaw) -> Result<Self, Self::Error> {
        Self::new(raw.id, raw.variant, raw.revision)
    }
}

/// Minimal voice profile.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VoiceProfile {
    pub id: VoiceId,
    pub name: String,
    pub description: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn model_ref_accepts_valid() {
        let m = ModelRef::new("org/model-1.5_x", ModelVariant::Base, "a1b2c3").unwrap();
        assert_eq!(m.id(), "org/model-1.5_x");
        assert_eq!(m.variant(), ModelVariant::Base);
        assert_eq!(m.revision(), "a1b2c3");
    }

    #[test]
    fn model_ref_rejects_invalid() {
        let v = ModelVariant::CustomVoice;
        for id in [
            "", "../x", "a/../b", "/abs", "a b", "a;b", "-x", "x/", "a\0b",
        ] {
            assert!(ModelRef::new(id, v, "r1").is_err(), "id {id:?}");
        }
        for rev in ["", "a/b", "..", "r 1", "$x"] {
            assert!(ModelRef::new("m", v, rev).is_err(), "rev {rev:?}");
        }
        assert!(ModelRef::new("m".repeat(129), v, "r").is_err());
    }

    #[test]
    fn model_ref_serde_validates() {
        let m = ModelRef::new("org/m", ModelVariant::VoiceDesign, "r1").unwrap();
        let json = serde_json::to_string(&m).unwrap();
        assert_eq!(serde_json::from_str::<ModelRef>(&json).unwrap(), m);
        let bad = r#"{"id":"../x","variant":"base","revision":"r"}"#;
        assert!(serde_json::from_str::<ModelRef>(bad).is_err());
    }

    #[test]
    fn voice_profile_roundtrip() {
        let v = VoiceProfile {
            id: VoiceId::new(),
            name: "Anna".into(),
            description: None,
        };
        let json = serde_json::to_string(&v).unwrap();
        assert_eq!(serde_json::from_str::<VoiceProfile>(&json).unwrap(), v);
    }
}
