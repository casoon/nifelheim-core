//! Fixed voices (ADR 0020): manifest speakers, job selection, checks before the worker.
//! Mock engine only; no model, no listening test.

mod common;

use std::{path::Path, time::Duration};

use common::*;
use nifelheim_audio::{AudioBuffer, Samples, encode_wav};
use nifelheim_core::{
    CoreError, FixedVoiceError, NewTtsJob, TtsParams,
    voices::{ConsentInput, VoiceKind},
};
use nifelheim_domain::{Capability, ErrorClass, JobState, ModelVariant, VoiceId};
use nifelheim_models::{
    CommercialStatus, FixedVoice, FixedVoiceProvenance, LicenseMode, Manifest, Registry,
};

fn speaker(id: &str, default: bool, provenance: FixedVoiceProvenance) -> FixedVoice {
    FixedVoice {
        id: id.into(),
        display_name: id.into(),
        languages: vec!["en".into()],
        gender: None,
        default,
        provenance,
    }
}

/// The mock model as a CustomVoice model: serena (default) and ryan are vendor synthetic,
/// mystery has no known provenance.
fn custom_voice(mut m: Manifest) -> Manifest {
    m.variant = ModelVariant::CustomVoice;
    m.capabilities = vec![Capability::Tts, Capability::FixedVoice];
    m.fixed_voices = vec![
        speaker("serena", true, FixedVoiceProvenance::VendorSynthetic),
        speaker("ryan", false, FixedVoiceProvenance::VendorSynthetic),
        speaker("mystery", false, FixedVoiceProvenance::Unknown),
    ];
    m
}

async fn open_with(dir: &Path, manifest: Manifest, mode: LicenseMode) -> Fixture {
    let probe = Probe::new(8_000);
    let mut cfg = config(dir, manifest, &probe);
    cfg.license_mode = mode;
    let failures = Failures::default();
    let engine = WavEngine::new(dir, Duration::ZERO, failures.clone());
    let requests = engine.requests.clone();
    let core = nifelheim_core::Core::open(cfg, engine).await.unwrap();
    nifelheim_core::terms::accept(
        core.data_dir(),
        &nifelheim_core::Actor::human("test"),
        nifelheim_core::terms::TermsLang::De,
    )
    .unwrap();
    let project = core.create_project("Test").await.unwrap().id;
    Fixture {
        core,
        probe,
        project,
        failures,
        requests,
    }
}

async fn open_custom(dir: &Path) -> Fixture {
    let manifest = custom_voice(install_mock_model(dir, CommercialStatus::Allowed).await);
    open_with(dir, manifest, LicenseMode::Commercial).await
}

fn job(f: &Fixture, fixed: Option<&str>) -> NewTtsJob {
    NewTtsJob {
        fixed_voice: fixed.map(str::to_owned),
        ..new_job(f.project, 2)
    }
}

async fn run(f: &Fixture, new: NewTtsJob) -> TtsParams {
    let created = f.core.create_tts_job(new).await.unwrap();
    let params: TtsParams = serde_json::from_value(created.params.clone()).unwrap();
    let mut rx = f.core.subscribe();
    f.core.start_job(created.id).await.unwrap();
    wait_event(&mut rx, state_is(created.id, JobState::Completed)).await;
    params
}

fn code_of(e: &CoreError) -> String {
    e.code()
}

#[tokio::test]
async fn a_chosen_speaker_is_frozen_in_the_job_and_reaches_the_engine() {
    let dir = tempfile::tempdir().unwrap();
    let f = open_custom(dir.path()).await;
    let params = run(&f, job(&f, Some("ryan"))).await;
    assert_eq!(params.fixed_voice.as_deref(), Some("ryan"));
    assert!(params.voice.is_none());
    let requests = f.requests.lock().unwrap().clone();
    assert_eq!(requests.len(), 2);
    for r in &requests {
        assert_eq!(r.speaker.as_deref(), Some("ryan"));
        assert!(r.voice.is_none() && r.reference_audio_path.is_none());
        assert!(r.voice_design_prompt.is_none());
    }
}

#[tokio::test]
async fn no_choice_uses_and_freezes_the_manifest_default() {
    let dir = tempfile::tempdir().unwrap();
    let f = open_custom(dir.path()).await;
    let params = run(&f, job(&f, None)).await;
    assert_eq!(params.fixed_voice.as_deref(), Some("serena"));
    let requests = f.requests.lock().unwrap().clone();
    assert!(
        requests
            .iter()
            .all(|r| r.speaker.as_deref() == Some("serena"))
    );
}

#[tokio::test]
async fn no_default_means_an_explicit_choice_is_required() {
    let dir = tempfile::tempdir().unwrap();
    let mut manifest =
        custom_voice(install_mock_model(dir.path(), CommercialStatus::Allowed).await);
    manifest.fixed_voices[0].default = false;
    let f = open_with(dir.path(), manifest, LicenseMode::Commercial).await;
    let err = f.core.create_tts_job(job(&f, None)).await.unwrap_err();
    assert!(matches!(
        err,
        CoreError::FixedVoice(FixedVoiceError::Required)
    ));
    assert_eq!(code_of(&err), "fixed_voice_required");
    assert_eq!(err.class(), ErrorClass::InvalidInput);
    // An explicit choice still works.
    f.core.create_tts_job(job(&f, Some("ryan"))).await.unwrap();
    assert!(f.requests.lock().unwrap().is_empty());
}

#[tokio::test]
async fn an_unknown_speaker_is_refused_before_the_worker() {
    let dir = tempfile::tempdir().unwrap();
    let f = open_custom(dir.path()).await;
    for bad in ["nobody", "Ryan", "", "ryan "] {
        let err = f.core.create_tts_job(job(&f, Some(bad))).await.unwrap_err();
        assert!(
            matches!(err, CoreError::FixedVoice(FixedVoiceError::Unknown)),
            "{bad:?}: {err:?}"
        );
        assert_eq!(code_of(&err), "fixed_voice_unknown");
    }
    assert!(f.requests.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_model_without_fixed_voices_refuses_a_speaker() {
    let dir = tempfile::tempdir().unwrap();
    let f = open(dir.path(), Duration::ZERO, |_| {}).await;
    let err = f
        .core
        .create_tts_job(job(&f, Some("serena")))
        .await
        .unwrap_err();
    assert!(
        matches!(
            err,
            CoreError::UnsupportedCapability {
                capability: Capability::FixedVoice,
                ..
            }
        ),
        "{err:?}"
    );
    assert_eq!(err.class(), ErrorClass::UnsupportedCapability);
    assert!(f.requests.lock().unwrap().is_empty());
}

#[tokio::test]
async fn voice_and_fixed_voice_exclude_each_other() {
    let dir = tempfile::tempdir().unwrap();
    let f = open_custom(dir.path()).await;
    let new = NewTtsJob {
        voice: Some(VoiceId::new()),
        ..job(&f, Some("ryan"))
    };
    let err = f.core.create_tts_job(new).await.unwrap_err();
    assert!(matches!(
        err,
        CoreError::FixedVoice(FixedVoiceError::Conflict)
    ));
    assert_eq!(code_of(&err), "voice_conflict");
}

fn bursts() -> AudioBuffer {
    let rate = 24_000u32;
    let v = (0..rate as usize * 6)
        .map(|i| {
            let t = i as f32 / rate as f32;
            let on = i % (rate as usize * 4 / 5) < rate as usize * 2 / 5;
            if on {
                (2.0 * std::f32::consts::PI * 220.0 * t).sin() * 0.5
            } else {
                0.0
            }
        })
        .collect();
    AudioBuffer {
        sample_rate: rate,
        channels: 1,
        samples: Samples::Float32(v),
    }
}

#[tokio::test]
async fn a_clone_profile_on_a_speaker_only_model_fails_before_the_worker() {
    let dir = tempfile::tempdir().unwrap();
    let f = open_custom(dir.path()).await;
    let wav = dir.path().join("in.wav");
    std::fs::write(&wav, encode_wav(&bursts()).unwrap()).unwrap();
    let (voice, _) = f
        .core
        .import_voice("Klon", VoiceKind::Clone, &wav)
        .await
        .unwrap();
    f.core
        .set_voice_consent(
            voice.id,
            ConsentInput {
                subject: "Synthetic test voice".into(),
                origin: "generated sine tones".into(),
                authorization: "own test material".into(),
            },
        )
        .await
        .unwrap();
    let new = NewTtsJob {
        voice: Some(voice.id),
        ..job(&f, None)
    };
    let err = f.core.create_tts_job(new).await.unwrap_err();
    assert!(
        matches!(
            err,
            CoreError::UnsupportedCapability {
                capability: Capability::VoiceCloning,
                ..
            }
        ),
        "{err:?}"
    );
    assert!(f.requests.lock().unwrap().is_empty());
}

#[tokio::test]
async fn unknown_provenance_blocks_commercial_mode_only() {
    let dir = tempfile::tempdir().unwrap();
    let f = open_custom(dir.path()).await;
    let err = f
        .core
        .create_tts_job(job(&f, Some("mystery")))
        .await
        .unwrap_err();
    assert!(matches!(
        err,
        CoreError::FixedVoice(FixedVoiceError::BlockedProvenance)
    ));
    assert_eq!(code_of(&err), "fixed_voice_blocked_provenance");
    drop(f);

    let dir = tempfile::tempdir().unwrap();
    let manifest = custom_voice(install_mock_model(dir.path(), CommercialStatus::Allowed).await);
    let f = open_with(dir.path(), manifest, LicenseMode::NonCommercial).await;
    let params = run(&f, job(&f, Some("mystery"))).await;
    assert_eq!(params.fixed_voice.as_deref(), Some("mystery"));
}

#[tokio::test]
async fn the_license_check_of_the_model_still_applies() {
    let dir = tempfile::tempdir().unwrap();
    let mut manifest =
        custom_voice(install_mock_model(dir.path(), CommercialStatus::Unknown).await);
    manifest.commercial_status = CommercialStatus::Unknown;
    let f = open_with(dir.path(), manifest, LicenseMode::Commercial).await;
    let err = f
        .core
        .create_tts_job(job(&f, Some("ryan")))
        .await
        .unwrap_err();
    assert!(matches!(err, CoreError::ModelBlocked(_)), "{err:?}");
}

#[tokio::test]
async fn an_older_job_without_a_speaker_gets_the_default_when_it_starts() {
    let dir = tempfile::tempdir().unwrap();
    // Created while the model had no fixed voices (before ADR 0020): no `fixed_voice` param.
    let id = {
        let f = open(dir.path(), Duration::ZERO, |_| {}).await;
        let created = f.core.create_tts_job(new_job(f.project, 1)).await.unwrap();
        assert!(created.params.get("fixed_voice").is_none());
        created.id
    };
    let manifest = custom_voice(install_mock_model(dir.path(), CommercialStatus::Allowed).await);
    let f = open_with(dir.path(), manifest, LicenseMode::Commercial).await;
    let mut rx = f.core.subscribe();
    f.core.start_job(id).await.unwrap();
    wait_event(&mut rx, state_is(id, JobState::Completed)).await;
    let requests = f.requests.lock().unwrap().clone();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].speaker.as_deref(), Some("serena"));
}

#[test]
fn job_params_without_a_speaker_keep_their_old_shape() {
    let params = TtsParams {
        model_id: "m".into(),
        segments: vec!["a".into()],
        voice: None,
        fixed_voice: None,
        output_dir: None,
    };
    let value = serde_json::to_value(&params).unwrap();
    assert_eq!(
        value,
        serde_json::json!({"model_id":"m","segments":["a"],"voice":null,"output_dir":null})
    );
    let old: TtsParams = serde_json::from_value(value).unwrap();
    assert!(old.fixed_voice.is_none());
}

#[test]
fn the_registry_accepts_the_test_manifest() {
    // Guards the fixture: a manifest the registry rejects would make the tests above vacuous.
    let manifest = custom_voice(Registry::builtin().list()[0].clone());
    Registry::from_manifests(vec![manifest]).unwrap();
}
