//! Casting in the core: persistence, rights check through the voice library, capability
//! matrix from the model catalog, Automatik/Bearbeiten across a restart. Synthetic data only.

mod common;

use std::{collections::BTreeSet, path::Path, time::Duration};

use common::*;
use nifelheim_audio::{AudioBuffer, Samples, encode_wav};
use nifelheim_core::{
    CoreError,
    casting::{Code, Mode, Proposal, Target, UnsupportedStyle},
    voices::{ConsentInput, VoiceKind},
};
use nifelheim_domain::{ProjectId, VoiceId};
use nifelheim_models::Registry;
use nifelheim_onml::{Document, parse};

const BOOK: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<book xmlns="urn:opennarration:onml:1" version="1.0" lang="de-DE">
  <meta><title>Probe</title></meta>
  <roles>
    <role id="narrator" name="Erzaehler"/>
    <role id="anna" name="Anna"/>
  </roles>
  <body>
    <chapter id="c1" title="Eins">
      <say id="s1" role="narrator">Der erste Satz.</say>
      <say id="s2" role="anna" style="whispered">Psst.</say>
    </chapter>
  </body>
</book>"#;

fn doc() -> Document {
    parse(BOOK).unwrap()
}

fn tone(dir: &Path, name: &str) -> std::path::PathBuf {
    let rate = 24_000u32;
    let samples = (0..rate as usize * 6)
        .map(|i| (2.0 * std::f32::consts::PI * 220.0 * i as f32 / rate as f32).sin() * 0.4)
        .collect();
    let p = dir.join(name);
    std::fs::write(
        &p,
        encode_wav(&AudioBuffer {
            sample_rate: rate,
            channels: 1,
            samples: Samples::Float32(samples),
        })
        .unwrap(),
    )
    .unwrap();
    p
}

fn consent() -> ConsentInput {
    ConsentInput {
        subject: "Synthetic test voice".into(),
        origin: "generated sine tones".into(),
        authorization: "own test material".into(),
    }
}

async fn fixture(dir: &Path) -> Fixture {
    open(dir, Duration::ZERO, |c| c.registry = Registry::builtin()).await
}

async fn voice(f: &Fixture, dir: &Path, name: &str, consented: bool) -> VoiceId {
    let wav = tone(dir, &format!("{name}.wav"));
    let (v, _) = f
        .core
        .import_voice(name, VoiceKind::Clone, &wav)
        .await
        .unwrap();
    if consented {
        f.core.set_voice_consent(v.id, consent()).await.unwrap();
    }
    v.id
}

fn model(id: &str) -> nifelheim_domain::ModelRef {
    Registry::builtin().get(id).unwrap().model_ref().unwrap()
}

fn codes(plan: &nifelheim_core::casting::CastPlan) -> Vec<(&'static str, Option<String>)> {
    plan.findings
        .iter()
        .map(|e| {
            (
                e.code.as_str(),
                e.element.clone().or_else(|| e.role.clone()),
            )
        })
        .collect()
}

#[tokio::test]
async fn direction_matrix_is_derived_from_the_catalog_per_revision() {
    let dir = tempfile::tempdir().unwrap();
    let f = fixture(dir.path()).await;
    let matrix = f.core.direction_matrix();
    let base = model("qwen3-tts-1.7b-base-8bit");
    let custom = model("qwen3-tts-1.7b-customvoice-bf16");
    let s = matrix.support_for(&base).unwrap();
    assert!(s.voice_cloning && !s.style_prompt && s.pause);
    let s = matrix.support_for(&custom).unwrap();
    assert!(s.style_prompt && !s.voice_cloning);
    // A revision the catalog does not list supports nothing: it is unknown.
    let other = nifelheim_domain::ModelRef::new(base.id(), base.variant(), "deadbeef").unwrap();
    assert!(matrix.support_for(&other).is_none());
}

#[tokio::test]
async fn casting_persists_and_the_rights_check_blocks_a_locked_profile() {
    let dir = tempfile::tempdir().unwrap();
    let (project, locked, free) = {
        let f = fixture(dir.path()).await;
        let free = voice(&f, dir.path(), "frei", true).await;
        let locked = voice(&f, dir.path(), "gesperrt", false).await;
        let base = model("qwen3-tts-1.7b-base-8bit");
        f.core
            .set_casting_model(f.project, Some(base))
            .await
            .unwrap();
        f.core
            .set_casting_mode(f.project, Mode::Ensemble)
            .await
            .unwrap();
        f.core
            .assign_casting_voice(f.project, &doc(), Target::Role("narrator".into()), free)
            .await
            .unwrap();
        f.core
            .assign_casting_voice(f.project, &doc(), Target::Role("anna".into()), locked)
            .await
            .unwrap();
        (f.project, locked, free)
    };

    // Restart.
    let f = fixture(dir.path()).await;
    let c = f.core.casting(project).await.unwrap();
    assert_eq!(c.mode, Mode::Ensemble);
    assert_eq!(c.voices["anna"], locked);
    assert!(c.pin_of(&Target::Role("anna".into())).is_some());
    // casting.json is a separate project file, written atomically.
    let root = f.core.open_project(project).await.unwrap().root;
    assert!(root.join("casting.json").is_file());
    assert!(std::fs::read_dir(&root).unwrap().all(|e| {
        !e.unwrap()
            .file_name()
            .to_string_lossy()
            .ends_with(".nifelheim-tmp")
    }));

    // The locked profile is a finding through the existing rights check; the whispered style
    // is one on the clone model; nothing quotes the manuscript.
    let plan = f.core.check_casting(project, &doc()).await.unwrap();
    let found = codes(&plan);
    assert!(
        found.contains(&("voice_blocked", Some("anna".into()))),
        "{found:?}"
    );
    assert!(
        found.contains(&("style_unsupported", Some("s2".into()))),
        "{found:?}"
    );
    let blocked = plan
        .findings
        .iter()
        .find(|e| e.code == Code::VoiceBlocked)
        .unwrap();
    assert_eq!(blocked.detail.as_deref(), Some("no_consent"));
    assert_eq!(blocked.voice, Some(locked));
    assert!(!plan.render_ready());
    let json = serde_json::to_string(&plan).unwrap();
    assert!(!json.contains("Der erste Satz") && !json.contains("Psst"));

    // Documenting consent lifts the lock, revoking it brings the finding back.
    f.core.set_voice_consent(locked, consent()).await.unwrap();
    let plan = f.core.check_casting(project, &doc()).await.unwrap();
    assert!(plan.findings.iter().all(|e| e.code != Code::VoiceBlocked));
    f.core.revoke_voice_consent(locked).await.unwrap();
    let plan = f.core.check_casting(project, &doc()).await.unwrap();
    assert!(plan.findings.iter().any(|e| e.code == Code::VoiceBlocked));

    // A deleted profile is a missing voice, not an error.
    f.core.delete_voice(free).await.unwrap();
    let plan = f.core.check_casting(project, &doc()).await.unwrap();
    assert!(plan.findings.iter().any(|e| e.code == Code::VoiceMissing));
}

#[tokio::test]
async fn fallback_policy_makes_the_clone_model_renderable_with_a_visible_note() {
    let dir = tempfile::tempdir().unwrap();
    let f = fixture(dir.path()).await;
    let v = voice(&f, dir.path(), "frei", true).await;
    f.core
        .set_casting_model(f.project, Some(model("qwen3-tts-1.7b-base-8bit")))
        .await
        .unwrap();
    f.core
        .assign_casting_voice(f.project, &doc(), Target::Single, v)
        .await
        .unwrap();
    let plan = f.core.check_casting(f.project, &doc()).await.unwrap();
    assert!(!plan.render_ready());
    f.core
        .set_casting_unsupported_style(f.project, UnsupportedStyle::Fallback)
        .await
        .unwrap();
    let plan = f.core.check_casting(f.project, &doc()).await.unwrap();
    assert!(plan.render_ready(), "{:?}", plan.findings);
    assert!(plan.review.iter().any(|e| e.code == Code::FallbackApplied));
    assert!(plan.segments.iter().all(|s| s.voice == Some(v)));

    // A style-prompt model takes the style without any fallback.
    f.core
        .set_casting_model(f.project, Some(model("qwen3-tts-1.7b-customvoice-bf16")))
        .await
        .unwrap();
    let plan = f.core.check_casting(f.project, &doc()).await.unwrap();
    assert!(plan.review.iter().all(|e| e.code != Code::FallbackApplied));
    // The clone profile does not fit the custom-voice model, though.
    assert!(
        plan.findings
            .iter()
            .any(|e| e.code == Code::VoiceModelIncompatible)
    );
}

#[tokio::test]
async fn bindings_are_validated_and_mode_switching_leaves_the_onml_alone() {
    let dir = tempfile::tempdir().unwrap();
    let f = fixture(dir.path()).await;
    let v = voice(&f, dir.path(), "frei", true).await;
    let onml = dir.path().join("buch.onml");
    std::fs::write(&onml, BOOK).unwrap();

    let err = f
        .core
        .assign_casting_voice(f.project, &doc(), Target::Role("ghost".into()), v)
        .await
        .unwrap_err();
    assert!(matches!(err, CoreError::InvalidInput("unknown role")));
    let err = f
        .core
        .assign_casting_voice(f.project, &doc(), Target::Single, VoiceId::new())
        .await
        .unwrap_err();
    assert!(matches!(err, CoreError::NotFound(_)));
    let err = f
        .core
        .assign_casting_voice(
            f.project,
            &doc(),
            Target::Role("anna".into()),
            VoiceId::new(),
        )
        .await
        .unwrap_err();
    assert_eq!(err.code(), "not_found");
    // Nothing was written by the failed calls.
    let root = f.core.open_project(f.project).await.unwrap().root;
    assert!(!root.join("casting.json").exists());

    f.core
        .assign_casting_voice(f.project, &doc(), Target::Single, v)
        .await
        .unwrap();
    f.core
        .assign_casting_voice(f.project, &doc(), Target::Role("anna".into()), v)
        .await
        .unwrap();
    for mode in [Mode::Ensemble, Mode::SingleNarrator, Mode::Ensemble] {
        f.core.set_casting_mode(f.project, mode).await.unwrap();
    }
    assert_eq!(std::fs::read(&onml).unwrap(), BOOK.as_bytes());
    let c = f.core.casting(f.project).await.unwrap();
    assert_eq!(c.single_voice, Some(v));
    assert_eq!(c.voices.keys().collect::<Vec<_>>(), ["anna"]);
    // Unknown project.
    assert!(f.core.casting(ProjectId::new()).await.is_err());
}

#[tokio::test]
async fn automatik_and_bearbeiten_across_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    let (project, manual, a, b) = {
        let f = fixture(dir.path()).await;
        let manual = voice(&f, dir.path(), "manuell", true).await;
        let a = voice(&f, dir.path(), "a", true).await;
        let b = voice(&f, dir.path(), "b", true).await;
        let (_, out) = f
            .core
            .auto_cast(
                f.project,
                &doc(),
                vec![
                    Proposal {
                        target: Target::Role("narrator".into()),
                        voices: vec![a],
                    },
                    Proposal {
                        target: Target::Role("anna".into()),
                        voices: vec![a, b],
                    },
                ],
                BTreeSet::new(),
            )
            .await
            .unwrap();
        assert_eq!(out.applied, ["role:narrator"]);
        assert_eq!(out.notes.len(), 1);
        f.core
            .assign_casting_voice(f.project, &doc(), Target::Role("anna".into()), manual)
            .await
            .unwrap();
        (f.project, manual, a, b)
    };

    let f = fixture(dir.path()).await;
    let (c, out) = f
        .core
        .auto_cast(
            project,
            &doc(),
            vec![Proposal {
                target: Target::Role("anna".into()),
                voices: vec![b],
            }],
            BTreeSet::new(),
        )
        .await
        .unwrap();
    assert_eq!(c.voices["anna"], manual);
    assert_eq!(c.voices["narrator"], a);
    assert_eq!(out.kept, ["role:anna"]);
    let plan = f.core.check_casting(project, &doc()).await.unwrap();
    assert!(plan.review.iter().any(|e| e.code == Code::PinnedConflict));

    // Only an explicit adoption replaces the pinned voice.
    let (c, out) = f
        .core
        .auto_cast(
            project,
            &doc(),
            vec![Proposal {
                target: Target::Role("anna".into()),
                voices: vec![b],
            }],
            BTreeSet::from([Target::Role("anna".into())]),
        )
        .await
        .unwrap();
    assert_eq!(out.adopted, ["role:anna"]);
    assert_eq!(c.voices["anna"], b);
}

#[tokio::test]
async fn suggestions_cover_unbound_targets_with_usable_voices_only() {
    let dir = tempfile::tempdir().unwrap();
    let f = fixture(dir.path()).await;
    let a = voice(&f, dir.path(), "a", true).await;
    let b = voice(&f, dir.path(), "b", true).await;
    let _locked = voice(&f, dir.path(), "gesperrt", false).await;

    // Single narrator: one proposal for the single voice, locked profiles are no candidates.
    let p = f.core.suggest_casting(f.project, &doc()).await.unwrap();
    assert_eq!(p.len(), 1);
    assert_eq!(p[0].target, Target::Single);
    let mut got = p[0].voices.clone();
    got.sort();
    let mut want = vec![a, b];
    want.sort();
    assert_eq!(got, want);

    // Ensemble: one proposal per spoken role without a binding.
    f.core
        .set_casting_mode(f.project, Mode::Ensemble)
        .await
        .unwrap();
    f.core
        .assign_casting_voice(f.project, &doc(), Target::Role("anna".into()), a)
        .await
        .unwrap();
    let p = f.core.suggest_casting(f.project, &doc()).await.unwrap();
    assert_eq!(
        p.iter().map(|x| x.target.to_string()).collect::<Vec<_>>(),
        ["role:narrator"]
    );

    // A model that only takes style prompts has no use for clone profiles.
    f.core
        .set_casting_model(f.project, Some(model("qwen3-tts-1.7b-customvoice-bf16")))
        .await
        .unwrap();
    let p = f.core.suggest_casting(f.project, &doc()).await.unwrap();
    assert!(p[0].voices.is_empty());
}
