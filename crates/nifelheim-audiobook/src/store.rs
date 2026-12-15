//! Reading and writing `casting.json`: atomic, versioned, with a migration scaffold.

use std::path::{Path, PathBuf};

use nifelheim_project::write_atomic;
use serde_json::Value;

use crate::{
    casting::{CASTING_FILE, CASTING_VERSION, Casting, MAX_CASTING_BYTES},
    error::CastingError,
};

/// One step from version `from` to `from + 1`, working on the JSON document.
type Step = fn(&mut Value) -> Result<(), CastingError>;

/// Migrations of `casting.json`: entry `n` upgrades version `n + 1` to `n + 2`.
///
/// 1 to 2: version 2 adds `roleModels`. A version 1 file has none, so every role
/// keeps the work's model and nothing changes in meaning; only the version number moves.
///
/// 2 to 3: version 3 adds `roleSound` (ADR 0027). A version 2 file has none, so every role
/// keeps the sound of its voice profile; only the version number moves.
const MIGRATIONS: &[Step] = &[v1_to_v2_role_models, v2_to_v3_role_sound];

fn v1_to_v2_role_models(_: &mut Value) -> Result<(), CastingError> {
    Ok(())
}

fn v2_to_v3_role_sound(_: &mut Value) -> Result<(), CastingError> {
    Ok(())
}

/// What a migration did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Migration {
    pub from: u32,
    pub to: u32,
}

pub fn casting_path(project_root: &Path) -> PathBuf {
    project_root.join(CASTING_FILE)
}

fn backup_path(path: &Path, version: u32) -> PathBuf {
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(format!(".v{version}.bak"));
    path.with_file_name(name)
}

fn migrate_value(
    value: &mut Value,
    current: u32,
    steps: &[Step],
) -> Result<Option<Migration>, CastingError> {
    let found = value
        .get("version")
        .and_then(Value::as_u64)
        .and_then(|v| u32::try_from(v).ok())
        .filter(|v| *v >= 1)
        .ok_or(CastingError::Invalid("version"))?;
    if found > current {
        return Err(CastingError::TooNew {
            found,
            supported: current,
        });
    }
    for from in found..current {
        let step = steps
            .get(from as usize - 1)
            .ok_or(CastingError::Invalid("missing migration"))?;
        step(value)?;
        value["version"] = (from + 1).into();
    }
    Ok((found < current).then_some(Migration {
        from: found,
        to: current,
    }))
}

/// Parses `casting.json` bytes of any supported version.
pub fn parse_casting(bytes: &[u8]) -> Result<(Casting, Option<Migration>), CastingError> {
    parse_with(bytes, CASTING_VERSION, MIGRATIONS)
}

fn parse_with(
    bytes: &[u8],
    current: u32,
    steps: &[Step],
) -> Result<(Casting, Option<Migration>), CastingError> {
    let mut value: Value =
        serde_json::from_slice(bytes).map_err(|_| CastingError::Invalid("json"))?;
    let migration = migrate_value(&mut value, current, steps)?;
    let casting: Casting =
        serde_json::from_value(value).map_err(|_| CastingError::Invalid("shape"))?;
    casting.validate_shape()?;
    Ok((casting, migration))
}

/// Loads the casting of a project; `None` before the first one was saved. An older file is
/// migrated: the original is kept as `casting.json.v<N>.bak`, then the new file is written.
pub fn load_casting(project_root: &Path) -> Result<Option<Casting>, CastingError> {
    load_with(project_root, CASTING_VERSION, MIGRATIONS)
}

fn load_with(root: &Path, current: u32, steps: &[Step]) -> Result<Option<Casting>, CastingError> {
    let path = casting_path(root);
    let meta = match std::fs::metadata(&path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    if !meta.is_file() || meta.len() > MAX_CASTING_BYTES {
        return Err(CastingError::Invalid("file size"));
    }
    let bytes = std::fs::read(&path)?;
    let (casting, migration) = parse_with(&bytes, current, steps)?;
    if let Some(m) = migration {
        write_atomic(&backup_path(&path, m.from), &bytes)?;
        save_casting(root, &casting)?;
    }
    Ok(Some(casting))
}

/// Writes the casting atomically (temp file, fsync, rename).
pub fn save_casting(project_root: &Path, casting: &Casting) -> Result<(), CastingError> {
    casting.validate_shape()?;
    write_atomic(&casting_path(project_root), &casting.to_json()?)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use nifelheim_domain::VoiceId;

    use crate::casting::Target;

    use super::*;

    #[test]
    fn roundtrip_is_atomic_and_leaves_no_temp_files() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(load_casting(dir.path()).unwrap(), None);
        let mut c = Casting::new();
        c.set_manual(&crate::Target::Role("anna".into()), VoiceId::new());
        save_casting(dir.path(), &c).unwrap();
        assert_eq!(load_casting(dir.path()).unwrap(), Some(c));
        let names: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names, [CASTING_FILE]);
    }

    #[test]
    fn rejects_newer_malformed_and_unknown_fields() {
        let mut v: Value = serde_json::from_slice(&Casting::new().to_json().unwrap()).unwrap();
        v["version"] = 99.into();
        assert_eq!(
            parse_casting(v.to_string().as_bytes()).unwrap_err(),
            CastingError::TooNew {
                found: 99,
                supported: CASTING_VERSION
            }
        );
        assert!(parse_casting(b"{").is_err());
        assert!(parse_casting(b"{}").is_err());
        let mut v: Value = serde_json::from_slice(&Casting::new().to_json().unwrap()).unwrap();
        v["surprise"] = true.into();
        assert!(parse_casting(v.to_string().as_bytes()).is_err());
        let mut v: Value = serde_json::from_slice(&Casting::new().to_json().unwrap()).unwrap();
        v["voices"] = serde_json::json!({"../x": VoiceId::new()});
        assert!(parse_casting(v.to_string().as_bytes()).is_err());
    }

    fn v1_to_v2_rename(value: &mut Value) -> Result<(), CastingError> {
        // Test step: `unsupportedStyle` was called `onUnsupportedStyle` in the old format.
        let old = value
            .as_object_mut()
            .and_then(|o| o.remove("onUnsupportedStyle"))
            .ok_or(CastingError::Invalid("old field"))?;
        value["unsupportedStyle"] = old;
        Ok(())
    }

    #[test]
    fn migration_scaffold_upgrades_step_by_step_with_a_backup() {
        let dir = tempfile::tempdir().unwrap();
        let old = serde_json::json!({
            "version": 1, "mode": "ensemble", "onUnsupportedStyle": "fallback"
        });
        // The scaffold with current = 2 migrates a v1 file; the real current is 1.
        let steps: &[Step] = &[v1_to_v2_rename];
        let mut doc = old.clone();
        let m = migrate_value(&mut doc, 2, steps).unwrap();
        assert_eq!(m, Some(Migration { from: 1, to: 2 }));
        assert_eq!(doc["version"], 2);
        assert_eq!(doc["unsupportedStyle"], "fallback");

        // Backup path naming and a missing step are errors, not silent passes.
        assert_eq!(
            backup_path(&dir.path().join(CASTING_FILE), 1)
                .file_name()
                .unwrap(),
            "casting.json.v1.bak"
        );
        let mut doc = old;
        assert_eq!(
            migrate_value(&mut doc, 3, &[v1_to_v2_rename]).unwrap_err(),
            CastingError::Invalid("missing migration")
        );
    }

    #[test]
    fn a_version_1_file_migrates_without_changing_its_meaning() {
        let dir = tempfile::tempdir().unwrap();
        let voice = VoiceId::new();
        let model = nifelheim_domain::ModelRef::new(
            "org/model",
            nifelheim_domain::ModelVariant::Base,
            "rev1",
        )
        .unwrap();
        let v1 = serde_json::json!({
            "version": 1, "revision": 3, "mode": "ensemble", "model": model,
            "unsupportedStyle": "fallback", "voices": {"anna": voice},
            "pins": {"role:anna": {"voice": voice, "revision": 2}}
        });
        std::fs::write(casting_path(dir.path()), v1.to_string()).unwrap();
        let c = load_casting(dir.path()).unwrap().unwrap();
        assert_eq!(c.version, CASTING_VERSION);
        // The same bindings, the same model for every role, the same pin.
        assert_eq!(c.model_for("anna"), Some(&model));
        assert_eq!(c.model_for("narrator"), Some(&model));
        assert_eq!(c.effective_voice("anna"), Some(voice));
        assert_eq!(c.revision, 3);
        assert!(c.role_models.is_empty());
        assert_eq!(c.pins.len(), 1);
        // The original is kept, the file on disk has the current version.
        let bak = backup_path(&casting_path(dir.path()), 1);
        assert_eq!(std::fs::read(bak).unwrap(), v1.to_string().into_bytes());
        let on_disk: Value =
            serde_json::from_slice(&std::fs::read(casting_path(dir.path())).unwrap()).unwrap();
        assert_eq!(on_disk["version"], CASTING_VERSION);
        assert!(on_disk.get("roleModels").is_none());
        assert!(on_disk.get("roleSound").is_none());
        // A second load is no migration and changes nothing.
        assert_eq!(load_casting(dir.path()).unwrap().unwrap(), c);
    }

    #[test]
    fn a_version_2_file_migrates_to_3_without_role_sound() {
        let dir = tempfile::tempdir().unwrap();
        let v2 = serde_json::json!({
            "version": 2, "revision": 1, "mode": "single_narrator",
            "unsupportedStyle": "review"
        });
        std::fs::write(casting_path(dir.path()), v2.to_string()).unwrap();
        let c = load_casting(dir.path()).unwrap().unwrap();
        assert_eq!(c.version, 3);
        assert!(c.role_sound.is_empty());
        assert_eq!(c.revision, 1);
        let bak = backup_path(&casting_path(dir.path()), 2);
        assert_eq!(std::fs::read(bak).unwrap(), v2.to_string().into_bytes());
    }

    #[test]
    fn role_sound_roundtrips_and_is_validated() {
        use nifelheim_audio::RoleSound;
        let mut c = Casting::new();
        let sound = RoleSound {
            low_shelf_db: Some(-6.0),
            tempo: Some(1.0),
            ..RoleSound::default()
        };
        c.set_role_sound(&Target::Role("anna".into()), Some(sound))
            .unwrap();
        assert_eq!(c.revision, 1);
        // Setting the same value again changes nothing.
        c.set_role_sound(&Target::Role("anna".into()), Some(sound))
            .unwrap();
        assert_eq!(c.revision, 1);
        assert_eq!(c.sound_for(&Target::Role("anna".into())), Some(&sound));
        let (back, _) = parse_casting(&c.to_json().unwrap()).unwrap();
        assert_eq!(back, c);
        // Out of range is refused and changes nothing.
        let loud = RoleSound {
            air_db: Some(20.0),
            ..RoleSound::default()
        };
        assert!(c.set_role_sound(&Target::Single, Some(loud)).is_err());
        assert!(c.sound_for(&Target::Single).is_none());
        // Settings without any field remove the entry.
        c.set_role_sound(&Target::Role("anna".into()), Some(RoleSound::default()))
            .unwrap();
        assert!(c.role_sound.is_empty());
        assert_eq!(c.revision, 2);
        // A bad key or value in a file is refused.
        let mut v: Value = serde_json::from_slice(&Casting::new().to_json().unwrap()).unwrap();
        v["roleSound"] = serde_json::json!({"voice:x": {"tempo": 1.1}});
        assert!(parse_casting(v.to_string().as_bytes()).is_err());
        v["roleSound"] = serde_json::json!({"role:anna": {"tempo": 3.0}});
        assert!(parse_casting(v.to_string().as_bytes()).is_err());
        v["roleSound"] = serde_json::json!({"role:anna": {"reverb": 1.0}});
        assert!(parse_casting(v.to_string().as_bytes()).is_err());
    }

    #[test]
    fn role_models_roundtrip_and_apply_in_the_ensemble_only() {
        let a =
            nifelheim_domain::ModelRef::new("org/a", nifelheim_domain::ModelVariant::Base, "r1")
                .unwrap();
        let b =
            nifelheim_domain::ModelRef::new("org/b", nifelheim_domain::ModelVariant::Base, "r1")
                .unwrap();
        let mut c = Casting::new();
        c.set_model(Some(a.clone()));
        c.set_role_model("anna", Some(b.clone()));
        c.set_role_preset("anna", Some("calm".into())).unwrap();
        assert!(c.set_role_preset("anna", Some("no spaces".into())).is_err());
        // The single narrator ignores role models.
        assert_eq!(c.model_for("anna"), Some(&a));
        assert_eq!(c.preset_for("anna"), None);
        c.set_mode(crate::Mode::Ensemble);
        assert_eq!(c.model_for("anna"), Some(&b));
        assert_eq!(c.model_for("ben"), Some(&a));
        assert_eq!(c.preset_for("anna"), Some("calm"));
        let (back, m) = parse_casting(&c.to_json().unwrap()).unwrap();
        assert_eq!((back, m), (c.clone(), None));
        // Clearing both removes the entry again.
        let rev = c.revision;
        c.set_role_model("anna", None);
        c.set_role_preset("anna", None).unwrap();
        assert!(c.role_models.is_empty() && c.revision > rev);
        let rev = c.revision;
        c.set_role_model("anna", None);
        assert_eq!(c.revision, rev, "no change, no new revision");
    }

    #[test]
    fn current_version_is_not_a_migration() {
        let (c, m) = parse_casting(&Casting::new().to_json().unwrap()).unwrap();
        assert_eq!(c, Casting::new());
        assert_eq!(m, None);
    }
}
