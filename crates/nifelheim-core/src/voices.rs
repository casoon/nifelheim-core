//! Voice library: profiles with reference recordings, consent, transcripts and per-model
//! representations (VOI-01..05, DES data model, SEC-05/06).
//!
//! Layout below the data directory, separate from projects and logs:
//!
//! ```text
//! voices/<voice-id>/profile.json        versioned, written atomically
//! voices/<voice-id>/refs/<asset-id>.wav imported reference recordings (names are generated)
//! voices/<voice-id>/states/...          model-dependent representations (written by workers)
//! ```
//!
//! The directory listing is the index: deleting a profile removes its directory and with it
//! every reference file, representation and index entry (SEC-06). Nothing the user typed ever
//! becomes a path; reference names are generated. A profile without the confirmation of its rights
//! (one checkbox, ADR 0024) is locked for production (VOI-03, SEC-05): the check runs in
//! [`Core::voice_for_production`] before any worker call and therefore holds for every adapter.
//! Errors and logs carry ids and codes, never names, transcripts or audio (NFR-08).

pub mod portable;
pub mod variations;

use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
};

use nifelheim_audio::{ReferenceQuality, RoleSound, analyze_reference, decode_wav};
use nifelheim_domain::{AssetId, SafePath, VoiceId};
use nifelheim_engine::Engine;
use nifelheim_project::{now_ms, sha256_hex, write_atomic};
use serde::{Deserialize, Serialize};

use crate::{Core, CoreError, fsutil::resolve};

/// Directory of the voice library below the data directory.
pub const VOICES_DIR: &str = "voices";
/// Version of `profile.json`.
pub const VOICE_SCHEMA_VERSION: u32 = 1;
/// Number of variant slots of a voice design (DES-02).
pub const DESIGN_SLOTS: usize = 3;
const PROFILE_FILE: &str = "profile.json";
const REFS_DIR: &str = "refs";
const MAX_PROFILE_BYTES: u64 = 4 << 20;
/// Largest accepted reference file.
pub const MAX_REFERENCE_BYTES: u64 = 200 << 20;
pub const MAX_REFERENCES: usize = 32;
pub const MAX_NAME_CHARS: usize = 200;
pub const MAX_TRANSCRIPT_CHARS: usize = 20_000;
pub const MAX_FIELD_CHARS: usize = 2_000;
pub const MAX_PROMPT_CHARS: usize = 4_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VoiceKind {
    /// Cloned from reference recordings (a Base model).
    Clone,
    /// Designed from a description (a VoiceDesign model); kept apart from clones (DES-05).
    Design,
}

impl VoiceKind {
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "clone" => Some(Self::Clone),
            "design" => Some(Self::Design),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TranscriptSource {
    /// Typed or corrected by hand (VOI-02).
    Manual,
    /// Taken from a text file.
    Imported,
    /// Recognized automatically (`nifelheim-transcribe`); a person should check it.
    Asr,
}

/// One reference recording of a profile.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VoiceReference {
    pub id: AssetId,
    /// File relative to the profile directory (`refs/<id>.wav`).
    pub file: SafePath,
    /// Lowercase hex SHA-256 over the file bytes.
    pub sha256: String,
    /// Analysis at import time (VOI-04).
    pub quality: ReferenceQuality,
    /// Transcript of the recording, editable by hand. User text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transcript: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transcript_source: Option<TranscriptSource>,
    pub added_at_ms: i64,
}

/// The one confirmation per voice (VOI-03, ADR 0024): the presence of this record, with its
/// time, is the checkbox. `subject`, `origin` and `authorization` are optional notes; profiles
/// written before ADR 0024 carry all three and stay readable.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Consent {
    /// Whose voice it is and who agreed (optional note).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub subject: String,
    /// Where the recording comes from (optional note).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub origin: String,
    /// What the use is authorized by (optional note).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub authorization: String,
    pub recorded_at_ms: i64,
}

/// Input of [`Core::set_voice_consent`]. `ConsentInput::default()` is the plain confirmation;
/// the three notes may stay empty.
#[derive(Debug, Clone, Default)]
pub struct ConsentInput {
    pub subject: String,
    pub origin: String,
    pub authorization: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DesignPreset {
    #[serde(rename = "tutorial")]
    Tutorial,
    #[serde(rename = "sachbuch")]
    Nonfiction,
    #[serde(rename = "erzaehlung")]
    Narrative,
}

impl DesignPreset {
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "tutorial" => Some(Self::Tutorial),
            "sachbuch" => Some(Self::Nonfiction),
            "erzaehlung" => Some(Self::Narrative),
            _ => None,
        }
    }

    /// Style hint sent with the description. A preset only shapes the voice prompt; it never
    /// touches a text (DES-04).
    pub fn hint(self) -> &'static str {
        match self {
            Self::Tutorial => "clear, even and instructive delivery with a steady pace",
            Self::Nonfiction => "calm, factual and well articulated delivery",
            Self::Narrative => "warm, expressive storytelling delivery with varied pacing",
        }
    }
}

/// One generated candidate of a voice design: a reference clip of the profile.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DesignVariant {
    pub reference: AssetId,
    pub created_at_ms: i64,
}

/// Voice design data (DES-01..04): description, structured style, preset, three variant slots.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DesignSpec {
    pub preset: DesignPreset,
    /// Free voice description. User text.
    pub description: String,
    /// Structured style entries (e.g. `pace` = `slow`), sorted by key.
    #[serde(default)]
    pub style: BTreeMap<String, String>,
    /// Exactly [`DESIGN_SLOTS`] slots; each filled independently.
    pub variants: Vec<Option<DesignVariant>>,
    /// Chosen slot (0-based).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chosen: Option<usize>,
}

impl DesignSpec {
    /// The `voice_design_prompt` for the worker: preset hint, description, style entries.
    pub fn prompt(&self) -> String {
        let mut parts = vec![self.description.trim().to_owned()];
        parts.push(self.preset.hint().to_owned());
        parts.extend(self.style.iter().map(|(k, v)| format!("{k}: {v}")));
        parts.retain(|p| !p.is_empty());
        parts.join("; ")
    }
}

/// Model-dependent form of a profile (VOI-05).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum RepresentationKind {
    /// The model uses a reference clip of the profile directly.
    ReferenceClip { reference: AssetId },
    /// The model keeps its own state file inside the profile directory.
    ModelState { file: SafePath, sha256: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Representation {
    /// Catalog model id this form is made for.
    pub model_id: String,
    pub kind: RepresentationKind,
    pub created_at_ms: i64,
}

/// Why a profile may not be used for production.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum VoiceBlock {
    /// The confirmation of the rights to this voice is missing (VOI-03, SEC-05).
    NoConsent,
    /// A clone profile without any reference recording.
    NoReference,
    /// A design profile without a description.
    NoDesign,
    /// A reference file is missing or changed since import.
    ReferenceDamaged,
}

impl VoiceBlock {
    pub fn code(self) -> &'static str {
        match self {
            Self::NoConsent => "no_consent",
            Self::NoReference => "no_reference",
            Self::NoDesign => "no_design",
            Self::ReferenceDamaged => "reference_damaged",
        }
    }
}

impl std::fmt::Display for VoiceBlock {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::NoConsent => "the confirmation of the rights to this voice is missing",
            Self::NoReference => "the profile has no reference recording",
            Self::NoDesign => "the profile has no voice description",
            Self::ReferenceDamaged => "a reference file is missing or was changed",
        })
    }
}

/// A voice profile as stored in `profile.json`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Voice {
    pub schema_version: u32,
    pub id: VoiceId,
    /// Display name only, never a path.
    pub name: String,
    pub kind: VoiceKind,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
    #[serde(default)]
    pub references: Vec<VoiceReference>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub consent: Option<Consent>,
    #[serde(default)]
    pub representations: Vec<Representation>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub design: Option<DesignSpec>,
    /// Sound of this voice at assembly in every project; a casting can override it field by
    /// field (ADR 0027).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sound: Option<RoleSound>,
}

impl Voice {
    /// `None` if the profile may be used for production. File integrity is checked separately
    /// ([`VoiceBlock::ReferenceDamaged`]).
    pub fn production_block(&self) -> Option<VoiceBlock> {
        if self.consent.is_none() {
            return Some(VoiceBlock::NoConsent);
        }
        match self.kind {
            VoiceKind::Clone if self.references.is_empty() => Some(VoiceBlock::NoReference),
            VoiceKind::Design
                if self
                    .design
                    .as_ref()
                    .is_none_or(|d| d.description.trim().is_empty()) =>
            {
                Some(VoiceBlock::NoDesign)
            }
            _ => None,
        }
    }

    pub fn reference(&self, id: AssetId) -> Option<&VoiceReference> {
        self.references.iter().find(|r| r.id == id)
    }

    /// The form of this profile for `model_id`: a stored representation, else the first
    /// reference clip. A compatible model therefore needs no new file import (VOI-05).
    pub fn representation_for(&self, model_id: &str) -> Option<Representation> {
        self.representations
            .iter()
            .find(|r| r.model_id == model_id)
            .cloned()
            .or_else(|| {
                self.references.first().map(|r| Representation {
                    model_id: model_id.to_owned(),
                    kind: RepresentationKind::ReferenceClip { reference: r.id },
                    created_at_ms: r.added_at_ms,
                })
            })
    }
}

/// A profile cleared for production with what the worker request needs.
#[derive(Debug, Clone)]
pub struct ProductionVoice {
    pub voice: Voice,
    /// Reference clip relative to the data directory (the worker's working directory).
    pub reference_audio_path: Option<SafePath>,
    pub reference_text: Option<String>,
    pub voice_design_prompt: Option<String>,
}

/// Result of [`Core::check_voice`].
#[derive(Debug, Clone)]
pub struct VoiceCheck {
    pub voice_id: VoiceId,
    pub blocked: Option<VoiceBlock>,
    pub references: Vec<ReferenceCheck>,
}

#[derive(Debug, Clone)]
pub struct ReferenceCheck {
    pub id: AssetId,
    /// The file exists and still matches the hash from import.
    pub intact: bool,
    /// Fresh analysis of the file on disk (`None` if it cannot be read).
    pub quality: Option<ReferenceQuality>,
}

fn text_field(value: &str, max: usize, what: &'static str) -> Result<String, CoreError> {
    let v = value.trim();
    if v.is_empty() || v.chars().count() > max || v.chars().any(|c| c.is_control() && c != '\n') {
        return Err(CoreError::InvalidInput(what));
    }
    Ok(v.to_owned())
}

/// An optional note: empty is fine, the length and control character limits stay.
fn note_field(value: &str, max: usize, what: &'static str) -> Result<String, CoreError> {
    if value.trim().is_empty() {
        return Ok(String::new());
    }
    text_field(value, max, what)
}

fn model_id_ok(id: &str) -> Result<(), CoreError> {
    if id.is_empty()
        || id.len() > 200
        || !id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '/'))
    {
        return Err(CoreError::InvalidInput("model id"));
    }
    Ok(())
}

/// Synchronous access to the library directory. All methods block on file I/O.
#[derive(Clone)]
pub(crate) struct Library {
    root: PathBuf,
}

struct Prepared {
    bytes: Vec<u8>,
    quality: ReferenceQuality,
}

impl Library {
    pub(crate) fn new(data_dir: &Path) -> Self {
        Self {
            root: data_dir.join(VOICES_DIR),
        }
    }

    fn dir(&self, id: VoiceId) -> PathBuf {
        self.root.join(id.to_string())
    }

    fn profile_path(&self, id: VoiceId) -> PathBuf {
        self.dir(id).join(PROFILE_FILE)
    }

    pub(crate) fn load(&self, id: VoiceId) -> Result<Voice, CoreError> {
        let path = self.profile_path(id);
        let meta = match fs::metadata(&path) {
            Ok(m) => m,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Err(CoreError::NotFound("voice"));
            }
            Err(e) => return Err(e.into()),
        };
        if !meta.is_file() || meta.len() > MAX_PROFILE_BYTES {
            return Err(CoreError::VoiceInvalid("profile size"));
        }
        let voice: Voice = serde_json::from_slice(&fs::read(&path)?)
            .map_err(|_| CoreError::VoiceInvalid("profile.json"))?;
        if voice.schema_version > VOICE_SCHEMA_VERSION {
            return Err(CoreError::VoiceInvalid("profile version is too new"));
        }
        if voice.id != id {
            return Err(CoreError::VoiceInvalid("profile id"));
        }
        Ok(voice)
    }

    fn save(&self, voice: &mut Voice) -> Result<(), CoreError> {
        voice.updated_at_ms = now_ms();
        let mut json = serde_json::to_vec_pretty(voice)
            .map_err(|_| CoreError::VoiceInvalid("profile.json"))?;
        json.push(b'\n');
        write_atomic(&self.profile_path(voice.id), &json)?;
        Ok(())
    }

    pub(crate) fn list(&self) -> Result<Vec<Voice>, CoreError> {
        let entries = match fs::read_dir(&self.root) {
            Ok(e) => e,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(e.into()),
        };
        let mut out = Vec::new();
        for entry in entries.flatten() {
            let Some(id) = entry
                .file_name()
                .to_str()
                .and_then(|n| n.parse::<VoiceId>().ok())
            else {
                continue;
            };
            if entry.file_type().is_ok_and(|t| t.is_dir()) {
                out.push(self.load(id)?);
            }
        }
        out.sort_by(|a, b| (&a.name, a.id).cmp(&(&b.name, b.id)));
        Ok(out)
    }

    fn create(&self, name: &str, kind: VoiceKind) -> Result<Voice, CoreError> {
        let now = now_ms();
        let mut voice = Voice {
            schema_version: VOICE_SCHEMA_VERSION,
            id: VoiceId::new(),
            name: text_field(name, MAX_NAME_CHARS, "voice name")?,
            kind,
            created_at_ms: now,
            updated_at_ms: now,
            references: Vec::new(),
            consent: None,
            representations: Vec::new(),
            design: None,
            sound: None,
        };
        fs::create_dir_all(self.dir(voice.id).join(REFS_DIR))?;
        self.save(&mut voice)?;
        Ok(voice)
    }

    /// Reads and analyses a WAV before anything is stored. Quality warnings do not reject.
    fn prepare(source: &Path) -> Result<Prepared, CoreError> {
        let meta = fs::metadata(source)?;
        if !meta.is_file() || meta.len() > MAX_REFERENCE_BYTES {
            return Err(CoreError::InvalidInput("reference file"));
        }
        let bytes = fs::read(source)?;
        let buffer = decode_wav(&bytes)?;
        Ok(Prepared {
            quality: analyze_reference(&buffer),
            bytes,
        })
    }

    fn store_reference(&self, voice: &mut Voice, prepared: Prepared) -> Result<AssetId, CoreError> {
        if voice.references.len() >= MAX_REFERENCES {
            return Err(CoreError::InvalidInput("too many references"));
        }
        let id = AssetId::new();
        let file = SafePath::new(format!("{REFS_DIR}/{id}.wav"))?;
        let dir = self.dir(voice.id);
        fs::create_dir_all(dir.join(REFS_DIR))?;
        write_atomic(&resolve(&dir, &file), &prepared.bytes)?;
        voice.references.push(VoiceReference {
            id,
            file,
            sha256: sha256_hex(&prepared.bytes),
            quality: prepared.quality,
            transcript: None,
            transcript_source: None,
            added_at_ms: now_ms(),
        });
        Ok(id)
    }

    pub(crate) fn import_new(
        &self,
        name: &str,
        kind: VoiceKind,
        source: &Path,
    ) -> Result<(Voice, AssetId), CoreError> {
        self.import_prepared(name, kind, Self::prepare(source)?)
    }

    fn import_prepared(
        &self,
        name: &str,
        kind: VoiceKind,
        prepared: Prepared,
    ) -> Result<(Voice, AssetId), CoreError> {
        let mut voice = self.create(name, kind)?;
        let result = self
            .store_reference(&mut voice, prepared)
            .and_then(|id| self.save(&mut voice).map(|()| id));
        match result {
            Ok(id) => Ok((voice, id)),
            Err(e) => {
                let _ = fs::remove_dir_all(self.dir(voice.id));
                Err(e)
            }
        }
    }

    pub(crate) fn add_reference(
        &self,
        id: VoiceId,
        source: &Path,
    ) -> Result<(Voice, AssetId), CoreError> {
        let prepared = Self::prepare(source)?;
        let mut voice = self.load(id)?;
        let reference = self.store_reference(&mut voice, prepared)?;
        self.save(&mut voice)?;
        Ok((voice, reference))
    }

    pub(crate) fn set_transcript(
        &self,
        id: VoiceId,
        reference: AssetId,
        text: Option<&str>,
        source: TranscriptSource,
    ) -> Result<Voice, CoreError> {
        let mut voice = self.load(id)?;
        let text = text
            .map(|t| text_field(t, MAX_TRANSCRIPT_CHARS, "transcript"))
            .transpose()?;
        let r = voice
            .references
            .iter_mut()
            .find(|r| r.id == reference)
            .ok_or(CoreError::NotFound("reference"))?;
        r.transcript_source = text.as_ref().map(|_| source);
        r.transcript = text;
        self.save(&mut voice)?;
        Ok(voice)
    }

    pub(crate) fn set_consent(
        &self,
        id: VoiceId,
        input: Option<&ConsentInput>,
    ) -> Result<Voice, CoreError> {
        let mut voice = self.load(id)?;
        voice.consent = input
            .map(|i| {
                Ok::<_, CoreError>(Consent {
                    subject: note_field(&i.subject, MAX_FIELD_CHARS, "consent subject")?,
                    origin: note_field(&i.origin, MAX_FIELD_CHARS, "consent origin")?,
                    authorization: note_field(
                        &i.authorization,
                        MAX_FIELD_CHARS,
                        "consent authorization",
                    )?,
                    recorded_at_ms: now_ms(),
                })
            })
            .transpose()?;
        self.save(&mut voice)?;
        Ok(voice)
    }

    /// Sets or clears the sound of a voice (ADR 0027). Settings without any field clear it.
    pub(crate) fn set_sound(
        &self,
        id: VoiceId,
        sound: Option<RoleSound>,
    ) -> Result<Voice, CoreError> {
        let sound = sound.filter(|s| *s != RoleSound::default());
        if let Some(s) = &sound {
            s.validate()
                .map_err(|_| CoreError::InvalidInput("voice sound"))?;
        }
        let mut voice = self.load(id)?;
        if voice.sound != sound {
            voice.sound = sound;
            self.save(&mut voice)?;
        }
        Ok(voice)
    }

    /// Removes the whole profile directory: references, representations and the index entry.
    pub(crate) fn delete(&self, id: VoiceId) -> Result<(), CoreError> {
        self.load(id)?;
        fs::remove_dir_all(self.dir(id))?;
        Ok(())
    }

    fn reference_intact(&self, voice: &Voice, r: &VoiceReference) -> bool {
        fs::read(resolve(&self.dir(voice.id), &r.file)).is_ok_and(|b| sha256_hex(&b) == r.sha256)
    }

    pub(crate) fn check(&self, id: VoiceId) -> Result<VoiceCheck, CoreError> {
        let voice = self.load(id)?;
        let dir = self.dir(id);
        let references: Vec<_> = voice
            .references
            .iter()
            .map(|r| {
                let bytes = fs::read(resolve(&dir, &r.file)).ok();
                ReferenceCheck {
                    id: r.id,
                    intact: bytes.as_ref().is_some_and(|b| sha256_hex(b) == r.sha256),
                    quality: bytes
                        .and_then(|b| decode_wav(&b).ok())
                        .map(|b| analyze_reference(&b)),
                }
            })
            .collect();
        let blocked = voice.production_block().or_else(|| {
            references
                .iter()
                .any(|r| !r.intact)
                .then_some(VoiceBlock::ReferenceDamaged)
        });
        Ok(VoiceCheck {
            voice_id: id,
            blocked,
            references,
        })
    }

    /// The rights check in front of every worker call (VOI-03, SEC-05).
    pub(crate) fn production(&self, id: VoiceId) -> Result<ProductionVoice, CoreError> {
        let voice = self.load(id)?;
        if let Some(block) = voice.production_block() {
            return Err(CoreError::VoiceBlocked(block));
        }
        if voice
            .references
            .iter()
            .any(|r| !self.reference_intact(&voice, r))
        {
            return Err(CoreError::VoiceBlocked(VoiceBlock::ReferenceDamaged));
        }
        let rel_dir = SafePath::new(format!("{VOICES_DIR}/{id}"))?;
        let (reference_audio_path, reference_text) = match (voice.kind, voice.references.first()) {
            (VoiceKind::Clone, Some(r)) => (
                Some(SafePath::new(format!(
                    "{}/{}",
                    rel_dir.as_str(),
                    r.file.as_str()
                ))?),
                r.transcript.clone(),
            ),
            _ => (None, None),
        };
        let voice_design_prompt = voice
            .design
            .as_ref()
            .filter(|_| voice.kind == VoiceKind::Design)
            .map(DesignSpec::prompt);
        Ok(ProductionVoice {
            voice,
            reference_audio_path,
            reference_text,
            voice_design_prompt,
        })
    }

    pub(crate) fn add_representation(
        &self,
        id: VoiceId,
        model_id: &str,
        kind: RepresentationKind,
    ) -> Result<Voice, CoreError> {
        model_id_ok(model_id)?;
        let mut voice = self.load(id)?;
        let kind = match kind {
            RepresentationKind::ReferenceClip { reference } => {
                voice
                    .reference(reference)
                    .ok_or(CoreError::NotFound("reference"))?;
                RepresentationKind::ReferenceClip { reference }
            }
            RepresentationKind::ModelState { file, .. } => {
                if !file.as_str().starts_with("states/") {
                    return Err(CoreError::InvalidInput("state file"));
                }
                let bytes = fs::read(resolve(&self.dir(id), &file))
                    .map_err(|_| CoreError::NotFound("state file"))?;
                RepresentationKind::ModelState {
                    sha256: sha256_hex(&bytes),
                    file,
                }
            }
        };
        voice.representations.retain(|r| r.model_id != model_id);
        voice.representations.push(Representation {
            model_id: model_id.to_owned(),
            kind,
            created_at_ms: now_ms(),
        });
        self.save(&mut voice)?;
        Ok(voice)
    }

    pub(crate) fn create_design(
        &self,
        name: &str,
        preset: DesignPreset,
        description: &str,
        style: BTreeMap<String, String>,
    ) -> Result<Voice, CoreError> {
        let description = text_field(description, MAX_PROMPT_CHARS, "voice description")?;
        for (k, v) in &style {
            text_field(k, 100, "style key")?;
            text_field(v, 500, "style value")?;
        }
        let mut voice = self.create(name, VoiceKind::Design)?;
        voice.design = Some(DesignSpec {
            preset,
            description,
            style,
            variants: vec![None; DESIGN_SLOTS],
            chosen: None,
        });
        self.save(&mut voice)?;
        Ok(voice)
    }

    /// Fills variant slot `slot` with a reference clip (from `source`), replacing an earlier one.
    pub(crate) fn set_variant(
        &self,
        id: VoiceId,
        slot: usize,
        source: &Path,
    ) -> Result<Voice, CoreError> {
        if slot >= DESIGN_SLOTS {
            return Err(CoreError::InvalidInput("variant slot"));
        }
        self.put_variant(id, slot, Self::prepare(source)?)
    }

    fn put_variant(
        &self,
        id: VoiceId,
        slot: usize,
        prepared: Prepared,
    ) -> Result<Voice, CoreError> {
        let mut voice = self.load(id)?;
        let spec = voice
            .design
            .as_ref()
            .ok_or(CoreError::InvalidInput("not a design profile"))?;
        let old = spec.variants[slot].as_ref().map(|v| v.reference);
        let reference = self.store_reference(&mut voice, prepared)?;
        if let Some(old) = old
            && let Some(pos) = voice.references.iter().position(|r| r.id == old)
        {
            let gone = voice.references.remove(pos);
            let _ = fs::remove_file(resolve(&self.dir(id), &gone.file));
        }
        let spec = voice.design.as_mut().expect("checked above");
        spec.variants[slot] = Some(DesignVariant {
            reference,
            created_at_ms: now_ms(),
        });
        if spec.chosen == Some(slot) {
            spec.chosen = None;
        }
        self.save(&mut voice)?;
        Ok(voice)
    }

    pub(crate) fn choose_variant(&self, id: VoiceId, slot: usize) -> Result<Voice, CoreError> {
        let mut voice = self.load(id)?;
        let spec = voice
            .design
            .as_mut()
            .ok_or(CoreError::InvalidInput("not a design profile"))?;
        if spec.variants.get(slot).is_none_or(Option::is_none) {
            return Err(CoreError::InvalidInput("variant slot"));
        }
        spec.chosen = Some(slot);
        self.save(&mut voice)?;
        Ok(voice)
    }

    /// Seals the chosen variant as a reusable clone profile (DES-03): its clip becomes the
    /// reference of a new profile; consent and the description travel with it.
    pub(crate) fn save_variant_as_profile(
        &self,
        id: VoiceId,
        name: &str,
    ) -> Result<Voice, CoreError> {
        let design = self.load(id)?;
        let spec = design
            .design
            .as_ref()
            .ok_or(CoreError::InvalidInput("not a design profile"))?;
        let variant = spec
            .chosen
            .and_then(|s| spec.variants[s].as_ref())
            .ok_or(CoreError::InvalidInput("no variant chosen"))?;
        let reference = design
            .reference(variant.reference)
            .ok_or(CoreError::VoiceInvalid("variant reference"))?;
        let source = resolve(&self.dir(id), &reference.file);
        let (mut voice, new_ref) = self.import_new(name, VoiceKind::Clone, &source)?;
        voice.consent.clone_from(&design.consent);
        if let Some(r) = voice.references.iter_mut().find(|r| r.id == new_ref) {
            r.transcript.clone_from(&reference.transcript);
            r.transcript_source = reference.transcript_source;
        }
        self.save(&mut voice)?;
        Ok(voice)
    }
}

impl<E: Engine + 'static> Core<E> {
    fn library(&self) -> Library {
        Library::new(self.inner.data_dir())
    }

    async fn voices_blocking<T: Send + 'static>(
        &self,
        write: bool,
        f: impl FnOnce(Library) -> Result<T, CoreError> + Send + 'static,
    ) -> Result<T, CoreError> {
        let lib = self.library();
        let _guard = if write {
            Some(self.inner.voices_lock.lock().await)
        } else {
            None
        };
        tokio::task::spawn_blocking(move || f(lib))
            .await
            .map_err(|_| CoreError::InvalidInput("task"))?
    }

    /// All profiles, sorted by name.
    pub async fn list_voices(&self) -> Result<Vec<Voice>, CoreError> {
        self.voices_blocking(false, |l| l.list()).await
    }

    pub async fn get_voice(&self, id: VoiceId) -> Result<Voice, CoreError> {
        self.voices_blocking(false, move |l| l.load(id)).await
    }

    /// Creates a profile from a WAV file (PCM 16 bit or 32 bit float, mono or stereo). The file
    /// is analysed (VOI-04) and copied under a generated name; warnings do not reject it. The
    /// profile stays locked for production until consent is documented.
    pub async fn import_voice(
        &self,
        name: &str,
        kind: VoiceKind,
        wav: &Path,
    ) -> Result<(Voice, AssetId), CoreError> {
        crate::terms::ensure_accepted(self.data_dir())?;
        let (name, wav) = (name.to_owned(), wav.to_path_buf());
        let out = self
            .voices_blocking(true, move |l| l.import_new(&name, kind, &wav))
            .await?;
        tracing::info!(voice_id = %out.0.id, "voice imported");
        Ok(out)
    }

    /// Adds a further reference recording to a profile.
    pub async fn add_voice_reference(
        &self,
        id: VoiceId,
        wav: &Path,
    ) -> Result<(Voice, AssetId), CoreError> {
        let wav = wav.to_path_buf();
        self.voices_blocking(true, move |l| l.add_reference(id, &wav))
            .await
    }

    /// Sets, replaces or (with `None`) clears the transcript of a reference (VOI-02).
    pub async fn set_voice_transcript(
        &self,
        id: VoiceId,
        reference: AssetId,
        text: Option<String>,
        source: TranscriptSource,
    ) -> Result<Voice, CoreError> {
        self.voices_blocking(true, move |l| {
            l.set_transcript(id, reference, text.as_deref(), source)
        })
        .await
    }

    /// Records the confirmation of the rights to this voice (VOI-03, ADR 0024). The three notes
    /// of [`ConsentInput`] are optional. Without the terms of use accepted the voice cannot be
    /// used anyway (`terms_not_accepted`).
    pub async fn set_voice_consent(
        &self,
        id: VoiceId,
        input: ConsentInput,
    ) -> Result<Voice, CoreError> {
        self.voices_blocking(true, move |l| l.set_consent(id, Some(&input)))
            .await
    }

    /// Sets or clears (`None`) the sound of a voice at assembly (ADR 0027).
    pub async fn set_voice_sound(
        &self,
        id: VoiceId,
        sound: Option<RoleSound>,
    ) -> Result<Voice, CoreError> {
        self.voices_blocking(true, move |l| l.set_sound(id, sound))
            .await
    }

    /// Withdraws the documentation: the profile is locked for production again.
    pub async fn revoke_voice_consent(&self, id: VoiceId) -> Result<Voice, CoreError> {
        self.voices_blocking(true, move |l| l.set_consent(id, None))
            .await
    }

    /// Deletes a profile with all reference files and representations (SEC-06). Jobs and
    /// projects are not touched.
    pub async fn delete_voice(&self, id: VoiceId) -> Result<(), CoreError> {
        self.voices_blocking(true, move |l| l.delete(id)).await?;
        tracing::info!(voice_id = %id, "voice deleted");
        Ok(())
    }

    /// Verifies the reference files and analyses them again (VOI-04).
    pub async fn check_voice(&self, id: VoiceId) -> Result<VoiceCheck, CoreError> {
        self.voices_blocking(false, move |l| l.check(id)).await
    }

    /// The rights check in front of every worker call: fails with [`CoreError::TermsNotAccepted`]
    /// unless a person accepted the terms of use, and with [`CoreError::VoiceBlocked`] unless
    /// the voice is confirmed and its reference files are intact (VOI-03, SEC-05, ADR 0024). Job creation and every job run go through it, so it holds
    /// for each adapter.
    pub async fn voice_for_production(&self, id: VoiceId) -> Result<ProductionVoice, CoreError> {
        self.inner.production_voice(id).await
    }

    /// A profile named by id or by exact name, cleared for production with `manifest`'s model
    /// (video dubbing): the terms and the rights check of [`Self::voice_for_production`], then
    /// the capability the profile needs (clone: `voice_cloning`, design: `voice_design`), so a
    /// mismatch fails here and not in the worker. A name that fits several profiles is refused.
    pub async fn voice_for_model(
        &self,
        reference: &str,
        manifest: &nifelheim_models::Manifest,
    ) -> Result<ProductionVoice, CoreError> {
        let id = match reference.parse::<VoiceId>() {
            Ok(id) => id,
            Err(_) => {
                let mut hits = self
                    .list_voices()
                    .await?
                    .into_iter()
                    .filter(|v| v.name == reference);
                match (hits.next(), hits.next()) {
                    (Some(v), None) => v.id,
                    (None, _) => return Err(CoreError::NotFound("voice")),
                    _ => return Err(CoreError::InvalidInput("voice name is ambiguous")),
                }
            }
        };
        let production = self.voice_for_production(id).await?;
        let required = if production.reference_audio_path.is_some() {
            Some(nifelheim_domain::Capability::VoiceCloning)
        } else if production.voice_design_prompt.is_some() {
            Some(nifelheim_domain::Capability::VoiceDesign)
        } else {
            None
        };
        if let Some(capability) = required
            && !manifest.capabilities.contains(&capability)
        {
            return Err(CoreError::UnsupportedCapability {
                model_id: manifest.id.clone(),
                capability,
            });
        }
        Ok(production)
    }

    /// Registers a model-dependent representation (VOI-05); an existing one for the same model
    /// is replaced.
    pub async fn add_voice_representation(
        &self,
        id: VoiceId,
        model_id: &str,
        kind: RepresentationKind,
    ) -> Result<Voice, CoreError> {
        let model_id = model_id.to_owned();
        self.voices_blocking(true, move |l| l.add_representation(id, &model_id, kind))
            .await
    }

    /// Creates a voice design profile with an empty set of [`DESIGN_SLOTS`] variants.
    pub async fn create_design_voice(
        &self,
        name: &str,
        preset: DesignPreset,
        description: &str,
        style: BTreeMap<String, String>,
    ) -> Result<Voice, CoreError> {
        crate::terms::ensure_accepted(self.data_dir())?;
        let (name, description) = (name.to_owned(), description.to_owned());
        self.voices_blocking(true, move |l| {
            l.create_design(&name, preset, &description, style)
        })
        .await
    }

    /// Stores a generated candidate (a WAV clip) in variant slot `slot` (0-based).
    pub async fn set_design_variant(
        &self,
        id: VoiceId,
        slot: usize,
        wav: &Path,
    ) -> Result<Voice, CoreError> {
        let wav = wav.to_path_buf();
        self.voices_blocking(true, move |l| l.set_variant(id, slot, &wav))
            .await
    }

    /// Fill a free slot after generation, preserving edits made while the job was running.
    pub async fn fill_design_variant(
        &self,
        id: VoiceId,
        slot: usize,
        wav: &Path,
    ) -> Result<(), CoreError> {
        let wav = wav.to_path_buf();
        self.voices_blocking(true, move |lib| {
            let voice = lib.load(id)?;
            let candidate = voice
                .design
                .as_ref()
                .and_then(|d| d.variants.get(slot))
                .ok_or(CoreError::InvalidInput("variant slot"))?;
            if candidate.is_none() {
                lib.set_variant(id, slot, &wav)?;
            }
            Ok(())
        })
        .await
    }

    pub async fn choose_design_variant(
        &self,
        id: VoiceId,
        slot: usize,
    ) -> Result<Voice, CoreError> {
        self.voices_blocking(true, move |l| l.choose_variant(id, slot))
            .await
    }

    /// Seals the chosen variant as a reusable clone profile (DES-03).
    pub async fn save_design_variant_as_profile(
        &self,
        id: VoiceId,
        name: &str,
    ) -> Result<Voice, CoreError> {
        let name = name.to_owned();
        self.voices_blocking(true, move |l| l.save_variant_as_profile(id, &name))
            .await
    }
}

impl<E: Engine + 'static> crate::Inner<E> {
    pub(crate) async fn production_voice(&self, id: VoiceId) -> Result<ProductionVoice, CoreError> {
        crate::terms::ensure_accepted(self.data_dir())?;
        self.voice_rights(id).await
    }

    /// The rights state of a voice without the terms of use: for status and planning views,
    /// which must stay readable before the terms are accepted. Never use it before work.
    pub(crate) async fn voice_rights(&self, id: VoiceId) -> Result<ProductionVoice, CoreError> {
        let lib = Library::new(self.data_dir());
        tokio::task::spawn_blocking(move || lib.production(id))
            .await
            .map_err(|_| CoreError::InvalidInput("task"))?
    }
}
