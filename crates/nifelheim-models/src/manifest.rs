use std::collections::HashSet;

use nifelheim_domain::{Capability, ModelRef, ModelVariant, SafePath};
use serde::{Deserialize, Serialize};

use crate::error::ModelError;

/// Current manifest schema version.
pub const SCHEMA_VERSION: u32 = 1;

/// One file of a model snapshot. `None` for size/hash means "unknown": such a file
/// cannot be verified and therefore cannot be installed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ManifestFile {
    /// Path relative to the snapshot root.
    pub path: SafePath,
    pub size_bytes: Option<u64>,
    /// Lowercase hex SHA-256 (64 chars).
    pub sha256: Option<String>,
}

/// License information: SPDX identifier plus free-text hint (attribution, caveats).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct License {
    pub spdx: String,
    pub notice: String,
}

/// Commercial-use status; `Unknown` and `NonCommercial` block in commercial mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CommercialStatus {
    Allowed,
    /// Commercial use is allowed under conditions the user has to meet (for example a revenue
    /// limit); the conditions are in `license.notice`. Does not block commercial mode.
    Conditional,
    NonCommercial,
    Unknown,
}

/// Where a built-in speaker's voice comes from (ADR 0020). `Unknown` blocks commercial mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FixedVoiceProvenance {
    /// Synthetic voice created by the model vendor.
    VendorSynthetic,
    /// Voice licensed by the model vendor from a person.
    VendorLicensed,
    /// Not established; never assume one of the other two.
    Unknown,
}

/// A speaker built into a model (manifest `fixed_voices`, `Capability::FixedVoice`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FixedVoice {
    /// Speaker name the worker expects: `[a-z0-9_-]{1,32}`.
    pub id: String,
    pub display_name: String,
    /// Language tags confirmed for this speaker (a statement about the model, not a quality
    /// verdict).
    #[serde(default)]
    pub languages: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gender: Option<String>,
    /// The speaker used when a job names none; at most one per model.
    #[serde(default, skip_serializing_if = "is_false")]
    pub default: bool,
    pub provenance: FixedVoiceProvenance,
}

fn is_false(b: &bool) -> bool {
    !*b
}

/// Whether `id` is a valid speaker name.
pub fn valid_fixed_voice_id(id: &str) -> bool {
    (1..=32).contains(&id.len())
        && id
            .bytes()
            .all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'_' | b'-'))
}

/// Files from a second repository the model needs (for example a speech tokenizer published
/// on its own), installed under `mount/` inside the model directory.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Component {
    /// Directory inside the model directory the files are placed in.
    pub mount: SafePath,
    pub source_repo: String,
    /// Pinned 40-hex commit revision.
    pub revision: String,
    /// Paths relative to the component repository's snapshot root.
    pub files: Vec<ManifestFile>,
    pub license: License,
}

/// One file to install: where it is downloaded from and where it lands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceFile<'a> {
    pub source_repo: &'a str,
    pub revision: &'a str,
    /// Size, hash and path relative to its repository's snapshot root.
    pub file: &'a ManifestFile,
    /// Path relative to the model directory.
    pub local: SafePath,
}

/// Runtime the model needs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RuntimeRequirement {
    pub name: String,
    /// Runtime version the peak RAM was measured with.
    pub tested_version: String,
}

/// External service a remote model runs at (no files on this machine). Text sent to it leaves
/// the device, so the engine requires the user's consent for this provider first.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RemoteModel {
    /// Provider id, one of [`REMOTE_PROVIDERS`].
    pub provider: String,
    /// Model name at the provider, e.g. `gemini-3.8-flash-tts`.
    pub model: String,
    /// API version the request format was written against, e.g. `v1beta`.
    pub api_version: String,
}

/// Providers the CLI has an engine for.
pub const REMOTE_PROVIDERS: &[&str] = &["gemini"];

/// Versioned model manifest (JSON).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    pub schema_version: u32,
    /// Catalog id, e.g. `voxcpm2-8bit`.
    pub id: String,
    pub variant: ModelVariant,
    /// Quantization / precision, e.g. `8bit`, `bf16`.
    pub quantization: String,
    pub display_name: String,
    /// Source repository id, e.g. `mlx-community/VoxCPM2-8bit`.
    pub source_repo: String,
    /// Pinned 40-hex commit revision.
    pub revision: String,
    pub files: Vec<ManifestFile>,
    /// Total download size; `None` = unknown.
    pub size_bytes: Option<u64>,
    pub license: License,
    pub commercial_status: CommercialStatus,
    /// Language tags confirmed for this model (not necessarily exhaustive).
    pub languages: Vec<String>,
    pub capabilities: Vec<Capability>,
    /// Measured peak RAM in MiB (runtime, not file size; MOD-04).
    pub peak_ram_mb: u32,
    pub runtime: RuntimeRequirement,
    /// Minimum macOS version; `None` = unknown.
    pub min_macos: Option<String>,
    /// Built-in speakers (ADR 0020). Non-empty exactly when `capabilities` has `fixed_voice`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fixed_voices: Vec<FixedVoice>,
    /// Files from further repositories, each under its own `mount` directory.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub components: Vec<Component>,
    /// Set for a model that runs at an external service: then `files` and `components` are
    /// empty and nothing is downloaded or verified on this machine.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote: Option<RemoteModel>,
}

impl Manifest {
    /// Built-in speaker by exact id.
    pub fn fixed_voice(&self, id: &str) -> Option<&FixedVoice> {
        self.fixed_voices.iter().find(|v| v.id == id)
    }

    /// The speaker marked `default`, if any.
    pub fn default_fixed_voice(&self) -> Option<&FixedVoice> {
        self.fixed_voices.iter().find(|v| v.default)
    }

    /// Parses and validates a manifest from JSON.
    pub fn from_json(json: &str) -> Result<Self, ModelError> {
        let m: Self = serde_json::from_str(json)?;
        m.validate()?;
        Ok(m)
    }

    pub fn to_json(&self) -> Result<String, ModelError> {
        Ok(serde_json::to_string_pretty(self)?)
    }

    /// Domain reference (source repo, variant, revision).
    pub fn model_ref(&self) -> Result<ModelRef, ModelError> {
        ModelRef::new(&self.source_repo, self.variant, &self.revision)
            .map_err(|_| ModelError::InvalidManifest("model reference"))
    }

    /// Every file of the model directory: the main snapshot, then each component's files under
    /// its `mount`.
    pub fn sources(&self) -> Vec<SourceFile<'_>> {
        let main = self.files.iter().map(|f| SourceFile {
            source_repo: &self.source_repo,
            revision: &self.revision,
            file: f,
            local: f.path.clone(),
        });
        let parts = self.components.iter().flat_map(|c| {
            c.files.iter().filter_map(move |f| {
                let local = SafePath::new(format!("{}/{}", c.mount.as_str(), f.path.as_str()));
                Some(SourceFile {
                    source_repo: &c.source_repo,
                    revision: &c.revision,
                    file: f,
                    local: local.ok()?,
                })
            })
        });
        main.chain(parts).collect()
    }

    /// Whether the model runs at an external service.
    pub fn is_remote(&self) -> bool {
        self.remote.is_some()
    }

    /// Whether every file has a known size and SHA-256.
    pub fn is_fully_verifiable(&self) -> bool {
        self.sources()
            .iter()
            .all(|s| s.file.sha256.is_some() && s.file.size_bytes.is_some())
    }

    pub fn validate(&self) -> Result<(), ModelError> {
        let bad = ModelError::InvalidManifest;
        if self.schema_version != SCHEMA_VERSION {
            return Err(ModelError::UnsupportedSchema(self.schema_version));
        }
        let id_ok = !self.id.is_empty()
            && self.id.len() <= 128
            && self
                .id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'));
        if !id_ok {
            return Err(bad("id"));
        }
        if self.display_name.trim().is_empty() || self.quantization.trim().is_empty() {
            return Err(bad("display name or quantization"));
        }
        self.model_ref()?;
        if self.revision.len() != 40 || !is_lower_hex(&self.revision) {
            return Err(bad("revision must be a 40-hex commit"));
        }
        if let Some(r) = &self.remote {
            if !self.files.is_empty() || !self.components.is_empty() {
                return Err(bad("remote model with files"));
            }
            if !REMOTE_PROVIDERS.contains(&r.provider.as_str())
                || r.model.trim().is_empty()
                || r.api_version.trim().is_empty()
            {
                return Err(bad("remote provider, model or api version"));
            }
        } else if self.files.is_empty() {
            return Err(bad("no files"));
        }
        for c in &self.components {
            ModelRef::new(&c.source_repo, self.variant, &c.revision)
                .map_err(|_| bad("component reference"))?;
            if c.revision.len() != 40 || !is_lower_hex(&c.revision) {
                return Err(bad("component revision must be a 40-hex commit"));
            }
            if c.files.is_empty() || c.license.spdx.trim().is_empty() {
                return Err(bad("component files or license"));
            }
            let mount = c.mount.as_str();
            let prefix = format!("{mount}/");
            if self.files.iter().any(|f| {
                let p = f.path.as_str();
                p == mount || p.starts_with(&prefix)
            }) {
                return Err(bad("component mount overlaps model files"));
            }
        }
        let sources = self.sources();
        let expected =
            self.files.len() + self.components.iter().map(|c| c.files.len()).sum::<usize>();
        if sources.len() != expected {
            return Err(bad("component path too long"));
        }
        let mut seen = HashSet::new();
        for s in &sources {
            if !seen.insert(s.local.as_str()) {
                return Err(bad("duplicate file path"));
            }
            if let Some(h) = &s.file.sha256
                && !(h.len() == 64 && is_lower_hex(h))
            {
                return Err(bad("sha256 must be 64 lowercase hex chars"));
            }
        }
        // A file may not sit where another file needs a directory.
        for path in &seen {
            let mut dir = *path;
            while let Some((parent, _)) = dir.rsplit_once('/') {
                if seen.contains(parent) {
                    return Err(bad("file path used as directory"));
                }
                dir = parent;
            }
        }
        if self.license.spdx.trim().is_empty() {
            return Err(bad("license spdx"));
        }
        if self.capabilities.is_empty() || self.languages.is_empty() {
            return Err(bad("capabilities and languages"));
        }
        let has_capability = self.capabilities.contains(&Capability::FixedVoice);
        if has_capability != !self.fixed_voices.is_empty() {
            return Err(bad("fixed_voices and capability fixed_voice disagree"));
        }
        let mut speakers = HashSet::new();
        for v in &self.fixed_voices {
            if !valid_fixed_voice_id(&v.id) {
                return Err(bad("fixed voice id"));
            }
            if !speakers.insert(v.id.as_str()) {
                return Err(bad("duplicate fixed voice id"));
            }
            if v.display_name.trim().is_empty() || v.languages.iter().any(|l| l.trim().is_empty()) {
                return Err(bad("fixed voice display name or languages"));
            }
        }
        if self.fixed_voices.iter().filter(|v| v.default).count() > 1 {
            return Err(bad("more than one default fixed voice"));
        }
        if self.peak_ram_mb == 0 && self.remote.is_none() {
            return Err(bad("peak_ram_mb"));
        }
        if self.runtime.name.trim().is_empty() {
            return Err(bad("runtime"));
        }
        Ok(())
    }
}

fn is_lower_hex(s: &str) -> bool {
    s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Manifest {
        Manifest::from_json(include_str!("../manifests/voxcpm2-8bit.json")).unwrap()
    }

    #[test]
    fn roundtrip() {
        let m = sample();
        assert_eq!(Manifest::from_json(&m.to_json().unwrap()).unwrap(), m);
    }

    #[test]
    fn rejects_invalid() {
        let mut m = sample();
        m.revision = "main".into();
        assert!(m.validate().is_err());

        let mut m = sample();
        m.files[0].sha256 = Some("ABC".into());
        assert!(m.validate().is_err());

        let mut m = sample();
        m.schema_version = 99;
        assert!(matches!(
            m.validate(),
            Err(ModelError::UnsupportedSchema(99))
        ));

        let mut m = sample();
        m.peak_ram_mb = 0;
        assert!(m.validate().is_err());

        let json = sample()
            .to_json()
            .unwrap()
            .replace("model.safetensors", "../x");
        assert!(Manifest::from_json(&json).is_err());
    }

    fn component(mount: &str, path: &str) -> Component {
        Component {
            mount: SafePath::new(mount).unwrap(),
            source_repo: "mlx-community/S3TokenizerV3".into(),
            revision: "b143914b3e912278104824da706edc9c2d317c4e".into(),
            files: vec![ManifestFile {
                path: SafePath::new(path).unwrap(),
                size_bytes: Some(1),
                sha256: Some("a".repeat(64)),
            }],
            license: License {
                spdx: "Apache-2.0".into(),
                notice: String::new(),
            },
        }
    }

    #[test]
    fn components_are_optional_mounted_and_validated() {
        assert!(sample().components.is_empty());
        assert!(!sample().to_json().unwrap().contains("components"));

        let mut ok = sample();
        ok.components = vec![component("speech_tokenizer", "model.safetensors")];
        ok.validate().unwrap();
        assert_eq!(Manifest::from_json(&ok.to_json().unwrap()).unwrap(), ok);
        let last = ok.sources().pop().unwrap();
        assert_eq!(last.local.as_str(), "speech_tokenizer/model.safetensors");
        assert_eq!(last.file.path.as_str(), "model.safetensors");
        assert_eq!(last.source_repo, "mlx-community/S3TokenizerV3");

        // Overlap with the main snapshot, a file used as a directory, bad pins.
        let main = sample().files[0].path.as_str().to_owned();
        let mut overlap = sample();
        overlap.components = vec![component(&main, "x")];
        let mut nested = sample();
        nested.components = vec![component("a", "b"), component("a/b", "c")];
        let mut unpinned = sample();
        unpinned.components = vec![component("tok", "m")];
        unpinned.components[0].revision = "main".into();
        let mut unlicensed = sample();
        unlicensed.components = vec![component("tok", "m")];
        unlicensed.components[0].license.spdx = " ".into();
        let mut empty = sample();
        empty.components = vec![component("tok", "m")];
        empty.components[0].files.clear();
        for bad in [overlap, nested, unpinned, unlicensed, empty] {
            assert!(bad.validate().is_err());
        }

        let mut unverifiable = sample();
        unverifiable.components = vec![component("tok", "m")];
        unverifiable.components[0].files[0].sha256 = None;
        unverifiable.validate().unwrap();
        assert!(!unverifiable.is_fully_verifiable());
    }

    fn voice(id: &str, default: bool) -> FixedVoice {
        FixedVoice {
            id: id.into(),
            display_name: id.into(),
            languages: vec!["de".into()],
            gender: None,
            default,
            provenance: FixedVoiceProvenance::Unknown,
        }
    }

    fn with_voices(voices: Vec<FixedVoice>) -> Manifest {
        let mut m = sample();
        m.capabilities.push(Capability::FixedVoice);
        m.fixed_voices = voices;
        m
    }

    #[test]
    fn fixed_voices_are_optional_and_validated() {
        // No field = no speakers, and the field is omitted again on output.
        assert!(sample().fixed_voices.is_empty());
        assert!(!sample().to_json().unwrap().contains("fixed_voices"));

        let ok = with_voices(vec![voice("serena", true), voice("uncle_fu", false)]);
        ok.validate().unwrap();
        assert_eq!(Manifest::from_json(&ok.to_json().unwrap()).unwrap(), ok);
        assert_eq!(ok.default_fixed_voice().unwrap().id, "serena");
        assert!(ok.fixed_voice("uncle_fu").is_some() && ok.fixed_voice("x").is_none());

        for bad in [
            vec![voice("Serena", false)],
            vec![voice("", false)],
            vec![voice(&"a".repeat(33), false)],
            vec![voice("a b", false)],
            vec![voice("a", false), voice("a", false)],
            vec![voice("a", true), voice("b", true)],
        ] {
            assert!(with_voices(bad).validate().is_err());
        }

        // Capability and list must agree in both directions.
        let mut no_capability = with_voices(vec![voice("serena", true)]);
        no_capability
            .capabilities
            .retain(|c| *c != Capability::FixedVoice);
        assert!(no_capability.validate().is_err());
        assert!(with_voices(vec![]).validate().is_err());
    }
}
