use crate::{error::ModelError, manifest::Manifest};

const BUILTIN: [&str; 10] = [
    include_str!("../manifests/voxcpm2-8bit.json"),
    include_str!("../manifests/voxcpm2-bf16.json"),
    include_str!("../manifests/qwen3-tts-1.7b-base-8bit.json"),
    include_str!("../manifests/qwen3-tts-1.7b-base-bf16.json"),
    include_str!("../manifests/qwen3-tts-1.7b-customvoice-bf16.json"),
    include_str!("../manifests/fish-audio-drama-3-4bit.json"),
    include_str!("../manifests/fun-cosyvoice3-0.5b-fp16.json"),
    include_str!("../manifests/ming-3.0-tts-0.5b-bf16.json"),
    include_str!("../manifests/whisper-large-v3-turbo.json"),
    include_str!("../manifests/gemini-3.8-flash-tts.json"),
];

/// Catalog of known model manifests.
#[derive(Debug, Clone)]
pub struct Registry {
    manifests: Vec<Manifest>,
}

impl Registry {
    /// Catalog with the built-in manifests (embedded JSON, validated in tests).
    pub fn builtin() -> Self {
        let manifests = BUILTIN
            .iter()
            .map(|j| Manifest::from_json(j).expect("built-in manifest is valid"))
            .collect();
        Self { manifests }
    }

    /// Builds a catalog from validated manifests; ids must be unique.
    pub fn from_manifests(manifests: Vec<Manifest>) -> Result<Self, ModelError> {
        for (i, m) in manifests.iter().enumerate() {
            m.validate()?;
            if manifests[..i].iter().any(|o| o.id == m.id) {
                return Err(ModelError::InvalidManifest("duplicate model id"));
            }
        }
        Ok(Self { manifests })
    }

    pub fn list(&self) -> &[Manifest] {
        &self.manifests
    }

    pub fn get(&self, id: &str) -> Result<&Manifest, ModelError> {
        self.manifests
            .iter()
            .find(|m| m.id == id)
            .ok_or(ModelError::UnknownModel)
    }
}

#[cfg(test)]
mod tests {
    use nifelheim_domain::ModelVariant;

    use super::*;

    #[test]
    fn builtin_catalog() {
        let r = Registry::builtin();
        assert_eq!(r.list().len(), 10);
        let peaks: Vec<_> = r
            .list()
            .iter()
            .map(|m| (m.id.as_str(), m.peak_ram_mb))
            .collect();
        assert_eq!(
            peaks,
            [
                ("voxcpm2-8bit", 6400),
                ("voxcpm2-bf16", 9700),
                ("qwen3-tts-1.7b-base-8bit", 6500),
                ("qwen3-tts-1.7b-base-bf16", 9421),
                ("qwen3-tts-1.7b-customvoice-bf16", 8900),
                ("fish-audio-drama-3-4bit", 26402),
                ("fun-cosyvoice3-0.5b-fp16", 4606),
                ("ming-3.0-tts-0.5b-bf16", 3475),
                ("whisper-large-v3-turbo", 2000),
                ("gemini-3.8-flash-tts", 0),
            ]
        );
        let cv = r.get("qwen3-tts-1.7b-customvoice-bf16").unwrap();
        assert_eq!(cv.variant, ModelVariant::CustomVoice);
        assert_eq!(cv.revision, "52f4770fd9726457eae3d3b6aa92047a25a10776");
        assert!(matches!(r.get("nope"), Err(ModelError::UnknownModel)));
    }

    #[test]
    fn whisper_manifest_is_a_pinned_recognizer_only() {
        use nifelheim_domain::Capability;
        let w = Registry::builtin()
            .get("whisper-large-v3-turbo")
            .unwrap()
            .clone();
        assert_eq!(w.capabilities, vec![Capability::Asr]);
        assert_eq!(w.source_repo, "ggerganov/whisper.cpp");
        assert_eq!(w.files.len(), 1);
        assert_eq!(
            w.files[0].sha256.as_deref(),
            Some("1fc70f774d38eb169993ac391eea357ef47c88757ef72ee5943879b7e8e2bc69")
        );
    }

    #[test]
    fn builtin_manifests_are_fully_verifiable() {
        for m in Registry::builtin().list() {
            assert!(m.is_fully_verifiable());
            assert!(
                m.sources()
                    .iter()
                    .all(|s| s.file.sha256.is_some() && s.file.size_bytes.is_some())
            );
        }
    }

    #[test]
    fn voxcpm2_manifests_declare_voice_design() {
        use nifelheim_domain::Capability;
        let r = Registry::builtin();
        for id in ["voxcpm2-8bit", "voxcpm2-bf16"] {
            let caps = &r.get(id).unwrap().capabilities;
            assert_eq!(
                caps,
                &[
                    Capability::Tts,
                    Capability::VoiceCloning,
                    Capability::VoiceDesign
                ]
            );
        }
    }

    #[test]
    fn drama3_manifest_is_a_conditional_clone_model() {
        use crate::manifest::CommercialStatus;
        use nifelheim_domain::Capability;
        let m = Registry::builtin();
        let m = m.get("fish-audio-drama-3-4bit").unwrap();
        assert_eq!(m.source_repo, "mlx-community/fish-audio-drama-3-4bit");
        assert_eq!(m.revision, "2b0c8028998533972e77359cce56b8bf1c5d6d4a");
        assert_eq!(m.commercial_status, CommercialStatus::Conditional);
        assert_eq!(
            m.capabilities,
            [
                Capability::Tts,
                Capability::VoiceCloning,
                Capability::StylePrompt
            ]
        );
        // The licence text ships with the snapshot and is verified like the weights.
        assert!(m.files.iter().any(|f| f.path.as_str() == "LICENSE"));
        assert!(m.license.notice.contains("500,000 USD"));
        assert!(m.license.notice.contains("Built with Fish Audio"));
    }

    #[test]
    fn cosyvoice3_manifest_brings_its_speech_tokenizer() {
        use crate::manifest::CommercialStatus;
        use nifelheim_domain::Capability;
        let r = Registry::builtin();
        let m = r.get("fun-cosyvoice3-0.5b-fp16").unwrap();
        assert_eq!(m.source_repo, "mlx-community/Fun-CosyVoice3-0.5B-2512-fp16");
        assert_eq!(m.commercial_status, CommercialStatus::Allowed);
        assert_eq!(
            m.capabilities,
            [
                Capability::Tts,
                Capability::VoiceCloning,
                Capability::StylePrompt
            ]
        );
        let [tokenizer] = m.components.as_slice() else {
            panic!("one component expected");
        };
        assert_eq!(tokenizer.source_repo, "mlx-community/S3TokenizerV3");
        let local: Vec<_> = m
            .sources()
            .iter()
            .map(|s| s.local.as_str().to_owned())
            .collect();
        assert!(local.contains(&"speech_tokenizer/model.safetensors".to_owned()));
        assert_eq!(local.len(), 6);
    }

    #[test]
    fn ming3_manifest_is_an_mit_model_with_voice_design_and_style() {
        use crate::manifest::CommercialStatus;
        use nifelheim_domain::Capability;
        let r = Registry::builtin();
        let m = r.get("ming-3.0-tts-0.5b-bf16").unwrap();
        assert_eq!(m.source_repo, "mlx-community/Ming-3.0-tts-0.5B-bf16");
        assert_eq!(m.revision, "283b3c342c6fb69a7a87832c97f9799567efe05d");
        assert_eq!(m.license.spdx, "MIT");
        assert_eq!(m.commercial_status, CommercialStatus::Allowed);
        assert_eq!(
            m.capabilities,
            [
                Capability::Tts,
                Capability::VoiceCloning,
                Capability::VoiceDesign,
                Capability::StylePrompt
            ]
        );
        // The speaker encoder and the licence text are verified like the weights.
        for path in ["campplus.safetensors", "LICENSE"] {
            assert!(m.files.iter().any(|f| f.path.as_str() == path));
        }
    }

    /// Speakers of the pinned CustomVoice snapshot (`talker_config.spk_id` of its config.json).
    /// The Python worker test hard-codes the same list, so a drift on either side fails.
    const CUSTOMVOICE_SPEAKERS: [&str; 9] = [
        "serena", "vivian", "uncle_fu", "ryan", "aiden", "ono_anna", "sohee", "eric", "dylan",
    ];

    #[test]
    fn customvoice_manifest_declares_its_fixed_voices() {
        use nifelheim_domain::Capability;
        let r = Registry::builtin();
        let cv = r.get("qwen3-tts-1.7b-customvoice-bf16").unwrap();
        assert!(cv.capabilities.contains(&Capability::FixedVoice));
        let ids: Vec<_> = cv.fixed_voices.iter().map(|v| v.id.as_str()).collect();
        assert_eq!(ids, CUSTOMVOICE_SPEAKERS);
        assert_eq!(cv.default_fixed_voice().unwrap().id, "serena");
        // Only CustomVoice and the remote Gemini model have built-in speakers.
        for m in r.list().iter().filter(|m| m.id != cv.id && !m.is_remote()) {
            assert!(m.fixed_voices.is_empty());
            assert!(!m.capabilities.contains(&Capability::FixedVoice));
        }
    }

    #[test]
    fn the_gemini_manifest_is_remote_without_files() {
        let r = Registry::builtin();
        let m = r.get("gemini-3.8-flash-tts").unwrap();
        let remote = m.remote.as_ref().unwrap();
        assert_eq!(
            (remote.provider.as_str(), remote.model.as_str()),
            ("gemini", "gemini-3.8-flash-tts")
        );
        assert!(m.files.is_empty() && m.components.is_empty());
        assert_eq!(m.default_fixed_voice().unwrap().id, "charon");

        let mut local = m.clone();
        local.remote = None;
        assert!(local.validate().is_err(), "a local model needs files");
        let mut bad = m.clone();
        bad.remote.as_mut().unwrap().provider = "elsewhere".into();
        assert!(bad.validate().is_err(), "unknown provider");
    }

    /// Alternative B of ADR 0020 as a test, not as runtime: the manifest list must match the
    /// `config.json` of the pinned snapshot. Skipped when the snapshot is not in the local
    /// Hugging Face cache or the model cache (always the case in CI).
    #[test]
    fn fixed_voices_match_the_pinned_config_json() {
        let r = Registry::builtin();
        let cv = r.get("qwen3-tts-1.7b-customvoice-bf16").unwrap();
        let repo_dir = format!("models--{}", cv.source_repo.replace('/', "--"));
        let Some(home) = std::env::var_os("HOME") else {
            return;
        };
        let path = std::path::Path::new(&home)
            .join(".cache/huggingface/hub")
            .join(repo_dir)
            .join("snapshots")
            .join(&cv.revision)
            .join("config.json");
        let Ok(text) = std::fs::read_to_string(path) else {
            return;
        };
        let config: serde_json::Value = serde_json::from_str(&text).unwrap();
        let spk = config["talker_config"]["spk_id"].as_object().unwrap();
        let mut from_config: Vec<&str> = spk.keys().map(String::as_str).collect();
        let mut from_manifest: Vec<&str> = cv.fixed_voices.iter().map(|v| v.id.as_str()).collect();
        from_config.sort_unstable();
        from_manifest.sort_unstable();
        assert_eq!(from_manifest, from_config);
    }

    #[test]
    fn duplicate_ids_rejected() {
        let m = Registry::builtin().list()[0].clone();
        assert!(Registry::from_manifests(vec![m.clone(), m]).is_err());
    }
}
