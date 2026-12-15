//! Portable voice packs. External IDs, consent statements and paths are never adopted.
use super::*;
use nifelheim_audio::{decode_flac_limited, encode_wav};

#[derive(Serialize, Deserialize)]
pub struct ProfileInfo {
    pub role: String,
    pub character: String,
    pub models: [String; 2],
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sound: Option<SoundSettings>,
}

/// Preview specifications and production notes, never automatic effects.
#[derive(Serialize, Deserialize)]
pub struct SoundSettings {
    pub target_lufs: f64,
    pub tolerance_lu: f64,
    pub max_true_peak_dbtp: f64,
    pub max_noise_floor_dbfs: f64,
    pub recording: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub direction: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub role_direction: Option<String>,
}

#[derive(Deserialize)]
struct Pack {
    schema: String,
    name: String,
    role: String,
    voice: Description,
    reference: Reference,
    variants: Variants,
    sound: Option<SoundSettings>,
}
#[derive(Deserialize)]
struct Description {
    character: String,
}
#[derive(Deserialize)]
struct Reference {
    file: String,
    sha256: String,
    transcript: Option<String>,
}
#[derive(Deserialize)]
struct Variants {
    quality: Variant,
    compact: Variant,
}
#[derive(Deserialize)]
struct Variant {
    model: String,
}

fn read_file(path: &Path, max: u64) -> Result<Vec<u8>, CoreError> {
    let meta = fs::symlink_metadata(path)?;
    if !meta.is_file() || meta.len() > max {
        return Err(CoreError::VoiceInvalid("portable file"));
    }
    Ok(fs::read(path)?)
}

impl<E: Engine + 'static> Core<E> {
    /// Import a copy. Model downloads and permission to produce are separate user actions.
    pub async fn import_portable_voice(
        &self,
        path: &Path,
        name: Option<&str>,
    ) -> Result<(Voice, AssetId), CoreError> {
        crate::terms::ensure_accepted(self.inner.data_dir())?;
        let path = path.to_owned();
        let name = name.map(str::to_owned);
        let registry = &self.inner.registry;
        let allowed: Vec<_> = registry
            .list()
            .iter()
            .filter(|m| {
                m.capabilities
                    .contains(&nifelheim_domain::Capability::VoiceCloning)
            })
            .map(|m| m.id.clone())
            .collect();
        self.voices_blocking(true, move |lib| {
            let bad = || CoreError::VoiceInvalid("portable profile");
            let pack: Pack =
                serde_json::from_slice(&read_file(&path, MAX_PROFILE_BYTES)?).map_err(|_| bad())?;
            let models = [pack.variants.quality.model, pack.variants.compact.model];
            if pack.schema != "nifelheim-voice-profile/v1"
                || pack.reference.file != "reference.flac"
                || models[0] == models[1]
                || !models.iter().all(|m| allowed.contains(m))
            {
                return Err(bad());
            }
            if let Some(sound) = &pack.sound {
                for note in [
                    Some(&sound.recording),
                    sound.direction.as_ref(),
                    sound.role_direction.as_ref(),
                ]
                .into_iter()
                .flatten()
                {
                    text_field(note, MAX_FIELD_CHARS, "sound note")?;
                }
            }
            let info = ProfileInfo {
                sound: pack.sound,
                role: text_field(&pack.role, MAX_NAME_CHARS, "role")?,
                character: text_field(&pack.voice.character, MAX_FIELD_CHARS, "character")?,
                models,
            };
            let transcript = pack
                .reference
                .transcript
                .map(|s| text_field(&s, MAX_TRANSCRIPT_CHARS, "transcript"))
                .transpose()?;
            let data = read_file(&path.with_file_name("reference.flac"), MAX_REFERENCE_BYTES)?;
            if sha256_hex(&data) != pack.reference.sha256 {
                return Err(bad());
            }
            let audio = decode_flac_limited(&data, MAX_REFERENCE_BYTES as usize / 2)?;
            let prepared = Prepared {
                quality: analyze_reference(&audio),
                bytes: encode_wav(&audio)?,
            };
            let (mut voice, reference) = lib.import_prepared(
                name.as_deref().unwrap_or(&pack.name),
                VoiceKind::Clone,
                prepared,
            )?;
            let result = (|| {
                if let Some(text) = transcript {
                    let r = &mut voice.references[0];
                    r.transcript = Some(text);
                    r.transcript_source = Some(TranscriptSource::Imported);
                    lib.save(&mut voice)?;
                }
                write_atomic(
                    &lib.dir(voice.id).join("portable.json"),
                    &serde_json::to_vec(&info).map_err(|_| bad())?,
                )?;
                Ok(())
            })();
            if let Err(e) = result {
                let _ = fs::remove_dir_all(lib.dir(voice.id));
                return Err(e);
            }
            Ok((voice, reference))
        })
        .await
    }

    /// Character and model suggestions stored separately from the native profile.
    pub async fn portable_voice_info(&self, id: VoiceId) -> Result<Option<ProfileInfo>, CoreError> {
        self.voices_blocking(false, move |lib| {
            let path = lib.dir(id).join("portable.json");
            if !path.try_exists()? {
                return Ok(None);
            }
            serde_json::from_slice(&read_file(&path, MAX_PROFILE_BYTES)?)
                .map(Some)
                .map_err(|_| CoreError::VoiceInvalid("portable metadata"))
        })
        .await
    }
}
