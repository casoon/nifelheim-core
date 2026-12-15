//! `casting.json`: who speaks which role, kept apart from the `.onml` (`VAML-03`, `REGIE-01`,
//! `BOOK-03`). Switching between single narrator and ensemble changes the mode only; both
//! kinds of bindings stay stored, role ids and the ONML text are never touched.

use std::{collections::BTreeMap, fmt, str::FromStr};

use nifelheim_audio::RoleSound;
use nifelheim_domain::{ModelRef, VoiceId};
use nifelheim_onml::is_valid_id;
use serde::{Deserialize, Serialize};

use crate::{audibility::Audibility, error::CastingError};

pub const CASTING_VERSION: u32 = 3;
pub const CASTING_FILE: &str = "casting.json";
pub const MAX_CASTING_BYTES: u64 = 4 << 20;
const MAX_ENTRIES: usize = 4096;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    SingleNarrator,
    Ensemble,
}

impl Mode {
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "single_narrator" => Some(Self::SingleNarrator),
            "ensemble" => Some(Self::Ensemble),
            _ => None,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::SingleNarrator => "single_narrator",
            Self::Ensemble => "ensemble",
        }
    }
}

/// What happens to a style or parameter the model revision cannot realize (VTEST-03).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UnsupportedStyle {
    /// A blocking finding: the segment waits for a decision.
    Review,
    /// A controlled, reported fallback to the standard value. The voice never changes.
    Fallback,
}

impl UnsupportedStyle {
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "review" => Some(Self::Review),
            "fallback" => Some(Self::Fallback),
            _ => None,
        }
    }
}

/// What a binding is attached to: the single narrator or one role of the document.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum Target {
    Single,
    Role(String),
}

impl fmt::Display for Target {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Single => f.write_str("single"),
            Self::Role(r) => write!(f, "role:{r}"),
        }
    }
}

impl FromStr for Target {
    type Err = CastingError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        if s == "single" {
            return Ok(Self::Single);
        }
        match s.strip_prefix("role:") {
            Some(role) if is_valid_id(role) => Ok(Self::Role(role.to_owned())),
            _ => Err(CastingError::Invalid("target")),
        }
    }
}

/// A manual assignment fixed as a revision (`operating-modes.md`): automatic runs leave it alone.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Pin {
    pub voice: VoiceId,
    pub revision: u64,
}

/// The model of one role in the ensemble: its own model and an optional preset
/// of that model. A role without an entry, or an entry without a model, uses the work's
/// default `model`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RoleModel {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<ModelRef>,
    /// Name of a preset of the model; part of the fingerprint, otherwise opaque here.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preset: Option<String>,
}

/// `id@revision`: how a model revision appears in fingerprints, plans and maps.
pub fn model_key(model: &ModelRef) -> String {
    format!("{}@{}", model.id(), model.revision())
}

fn valid_preset(p: &str) -> bool {
    !p.is_empty()
        && p.len() <= 64
        && p.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NoteCode {
    /// Several candidate voices; nothing was applied.
    AmbiguousVoice,
    /// A proposal without a voice.
    NoProposal,
    /// A proposal differs from a pinned assignment; the pin stays.
    PinnedConflict,
    /// A proposal for a role the document does not have.
    UnknownRole,
}

impl NoteCode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::AmbiguousVoice => "ambiguous_voice",
            Self::NoProposal => "no_proposal",
            Self::PinnedConflict => "pinned_conflict",
            Self::UnknownRole => "unknown_role",
        }
    }
}

/// An open question the automatic run collected for the review list. Ids only.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Note {
    pub code: NoteCode,
    pub target: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub candidates: Vec<VoiceId>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Casting {
    pub version: u32,
    /// Counts every change of bindings, pins and options; a plan revision is bound to it.
    #[serde(default)]
    pub revision: u64,
    pub mode: Mode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<ModelRef>,
    pub unsupported_style: UnsupportedStyle,
    /// Voice of the single narrator reading.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub single_voice: Option<VoiceId>,
    /// Voice per role id for the ensemble.
    #[serde(default)]
    pub voices: BTreeMap<String, VoiceId>,
    /// Model (and preset) per role id for the ensemble; added in version 2.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub role_models: BTreeMap<String, RoleModel>,
    /// Pinned targets, keyed by [`Target`] text.
    #[serde(default)]
    pub pins: BTreeMap<String, Pin>,
    #[serde(default)]
    pub notes: Vec<Note>,
    #[serde(default)]
    pub audibility: Audibility,
    /// Sound per target (`single` or `role:<id>`, keyed like [`Casting::pins`]), applied at
    /// assembly over the values of the voice profile, field by field (ADR 0027); added in
    /// version 3.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub role_sound: BTreeMap<String, RoleSound>,
}

impl Default for Casting {
    fn default() -> Self {
        Self {
            version: CASTING_VERSION,
            revision: 0,
            mode: Mode::SingleNarrator,
            model: None,
            unsupported_style: UnsupportedStyle::Review,
            single_voice: None,
            voices: BTreeMap::new(),
            role_models: BTreeMap::new(),
            pins: BTreeMap::new(),
            notes: Vec::new(),
            audibility: Audibility::default(),
            role_sound: BTreeMap::new(),
        }
    }
}

impl Casting {
    pub fn new() -> Self {
        Self::default()
    }

    /// The voice bound to `target`, whatever the current mode.
    pub fn binding(&self, target: &Target) -> Option<VoiceId> {
        match target {
            Target::Single => self.single_voice,
            Target::Role(r) => self.voices.get(r).copied(),
        }
    }

    /// The voice a role is spoken by in the current mode: the single voice for every role, or
    /// the role's own binding in the ensemble.
    pub fn effective_voice(&self, role: &str) -> Option<VoiceId> {
        match self.mode {
            Mode::SingleNarrator => self.single_voice,
            Mode::Ensemble => self.voices.get(role).copied(),
        }
    }

    /// The model a role is spoken with: in the ensemble the role's own, else the work's default;
    /// the single narrator always uses the default.
    pub fn model_for(&self, role: &str) -> Option<&ModelRef> {
        match self.mode {
            Mode::Ensemble => self
                .role_models
                .get(role)
                .and_then(|r| r.model.as_ref())
                .or(self.model.as_ref()),
            Mode::SingleNarrator => self.model.as_ref(),
        }
    }

    /// The preset of the role's model (ensemble only).
    pub fn preset_for(&self, role: &str) -> Option<&str> {
        match self.mode {
            Mode::Ensemble => self.role_models.get(role)?.preset.as_deref(),
            Mode::SingleNarrator => None,
        }
    }

    /// The sound the casting sets for `target` (ADR 0027).
    pub fn sound_for(&self, target: &Target) -> Option<&RoleSound> {
        self.role_sound.get(&target.to_string())
    }

    pub fn pin_of(&self, target: &Target) -> Option<&Pin> {
        self.pins.get(&target.to_string())
    }

    pub(crate) fn bind(&mut self, target: &Target, voice: Option<VoiceId>) {
        match (target, voice) {
            (Target::Single, v) => self.single_voice = v,
            (Target::Role(r), Some(v)) => {
                self.voices.insert(r.clone(), v);
            }
            (Target::Role(r), None) => {
                self.voices.remove(r);
            }
        }
    }

    pub(crate) fn drop_notes(&mut self, target: &Target) {
        let key = target.to_string();
        self.notes.retain(|n| n.target != key);
    }

    /// Switches between single narrator and ensemble. Only `mode` changes: bindings, role ids
    /// and pins stay as they are.
    pub fn set_mode(&mut self, mode: Mode) {
        if self.mode != mode {
            self.mode = mode;
            self.revision += 1;
        }
    }

    pub fn set_model(&mut self, model: Option<ModelRef>) {
        if self.model != model {
            self.model = model;
            self.revision += 1;
        }
    }

    /// Sets the model of a role (`None`: back to the default). Only the segments of this role
    /// become stale: their fingerprint contains the model, the others do not.
    pub fn set_role_model(&mut self, role: &str, model: Option<ModelRef>) {
        let before = self.role_models.clone();
        let entry = self.role_models.entry(role.to_owned()).or_default();
        entry.model = model;
        if *entry == RoleModel::default() {
            self.role_models.remove(role);
        }
        if before != self.role_models {
            self.revision += 1;
        }
    }

    /// Sets or clears the preset of a role's model.
    pub fn set_role_preset(
        &mut self,
        role: &str,
        preset: Option<String>,
    ) -> Result<(), CastingError> {
        if preset.as_deref().is_some_and(|p| !valid_preset(p)) {
            return Err(CastingError::Invalid("preset"));
        }
        let before = self.role_models.clone();
        let entry = self.role_models.entry(role.to_owned()).or_default();
        entry.preset = preset;
        if *entry == RoleModel::default() {
            self.role_models.remove(role);
        }
        if before != self.role_models {
            self.revision += 1;
        }
        Ok(())
    }

    pub fn set_unsupported_style(&mut self, policy: UnsupportedStyle) {
        if self.unsupported_style != policy {
            self.unsupported_style = policy;
            self.revision += 1;
        }
    }

    /// Sets or clears the sound of a target. `None` or settings without any field remove the
    /// entry; a field set to its neutral value stays, because it overrides the voice profile.
    pub fn set_role_sound(
        &mut self,
        target: &Target,
        sound: Option<RoleSound>,
    ) -> Result<(), CastingError> {
        if let Some(s) = &sound {
            s.validate()
                .map_err(|_| CastingError::Invalid("role sound"))?;
        }
        let key = target.to_string();
        let changed = match sound.filter(|s| *s != RoleSound::default()) {
            Some(s) => self.role_sound.insert(key, s) != Some(s),
            None => self.role_sound.remove(&key).is_some(),
        };
        if changed {
            self.revision += 1;
        }
        Ok(())
    }

    pub fn set_audibility(&mut self, audibility: Audibility) {
        if self.audibility != audibility {
            self.audibility = audibility;
            self.revision += 1;
        }
    }

    /// Checks the shape of a loaded or edited file.
    pub fn validate_shape(&self) -> Result<(), CastingError> {
        if self.version != CASTING_VERSION {
            return Err(CastingError::Invalid("version"));
        }
        if self.voices.len() > MAX_ENTRIES
            || self.pins.len() > MAX_ENTRIES
            || self.notes.len() > MAX_ENTRIES
        {
            return Err(CastingError::Invalid("too many entries"));
        }
        if self.voices.keys().any(|k| !is_valid_id(k)) {
            return Err(CastingError::Invalid("role id"));
        }
        if self.role_models.len() > MAX_ENTRIES
            || self.role_models.keys().any(|k| !is_valid_id(k))
            || self
                .role_models
                .values()
                .any(|r| r.preset.as_deref().is_some_and(|p| !valid_preset(p)))
        {
            return Err(CastingError::Invalid("role model"));
        }
        if self.role_sound.len() > MAX_ENTRIES
            || self
                .role_sound
                .iter()
                .any(|(k, s)| k.parse::<Target>().is_err() || s.validate().is_err())
        {
            return Err(CastingError::Invalid("role sound"));
        }
        for (key, pin) in &self.pins {
            let target: Target = key.parse()?;
            if self.binding(&target) != Some(pin.voice) {
                return Err(CastingError::Invalid("pin does not match its binding"));
            }
            if pin.revision > self.revision {
                return Err(CastingError::Invalid("pin revision"));
            }
        }
        if self
            .notes
            .iter()
            .any(|n| n.target.parse::<Target>().is_err())
        {
            return Err(CastingError::Invalid("note target"));
        }
        Ok(())
    }

    pub fn to_json(&self) -> Result<Vec<u8>, CastingError> {
        let mut bytes =
            serde_json::to_vec_pretty(self).map_err(|_| CastingError::Invalid("serialize"))?;
        bytes.push(b'\n');
        Ok(bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn target_text_roundtrip() {
        for t in [Target::Single, Target::Role("anna".into())] {
            assert_eq!(t.to_string().parse::<Target>().unwrap(), t);
        }
        for bad in [
            "",
            "role:",
            "role:1x",
            "role:a b",
            "Single",
            "voice:x",
            "role:a/../b",
        ] {
            assert!(bad.parse::<Target>().is_err(), "{bad:?}");
        }
    }

    #[test]
    fn mode_switch_changes_only_the_mode() {
        let mut c = Casting::new();
        let v = VoiceId::new();
        c.single_voice = Some(v);
        c.voices.insert("anna".into(), VoiceId::new());
        let before = c.clone();
        c.set_mode(Mode::Ensemble);
        assert_eq!(c.mode, Mode::Ensemble);
        assert_eq!(c.voices, before.voices);
        assert_eq!(c.single_voice, before.single_voice);
        assert_eq!(c.pins, before.pins);
        c.set_mode(Mode::SingleNarrator);
        assert_eq!(c.effective_voice("anna"), Some(v));
        c.set_mode(Mode::Ensemble);
        assert_eq!(
            c.effective_voice("anna"),
            before.voices.get("anna").copied()
        );
        assert_eq!(c.effective_voice("narrator"), None);
    }

    #[test]
    fn json_uses_the_documented_keys() {
        let mut c = Casting::new();
        c.set_mode(Mode::Ensemble);
        c.voices.insert("narrator".into(), VoiceId::new());
        let v: serde_json::Value = serde_json::from_slice(&c.to_json().unwrap()).unwrap();
        assert_eq!(v["version"], 3);
        assert_eq!(v["mode"], "ensemble");
        assert!(v.get("roleSound").is_none());
        assert_eq!(v["unsupportedStyle"], "review");
        assert!(v["voices"]["narrator"].is_string());
    }

    #[test]
    fn shape_rejects_a_pin_that_differs_from_the_binding() {
        let mut c = Casting::new();
        let v = VoiceId::new();
        c.voices.insert("anna".into(), v);
        c.pins.insert(
            "role:anna".into(),
            Pin {
                voice: VoiceId::new(),
                revision: 0,
            },
        );
        assert!(c.validate_shape().is_err());
        c.pins.get_mut("role:anna").unwrap().voice = v;
        assert!(c.validate_shape().is_ok());
        c.voices.insert("1bad".into(), v);
        assert!(c.validate_shape().is_err());
    }
}
