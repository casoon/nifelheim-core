//! Voice library: import, quality warnings, consent gate, deletion, representations, design.
//! Only synthetic audio.

mod common;

use std::{path::Path, time::Duration};

use common::*;
use nifelheim_audio::{AudioBuffer, QualityWarning, Samples, encode_wav};
use nifelheim_core::{
    CoreError,
    voices::{
        ConsentInput, DESIGN_SLOTS, DesignPreset, RepresentationKind, TranscriptSource, VoiceBlock,
        VoiceKind,
    },
};
use nifelheim_domain::{Capability, ErrorClass, JobState, SafePath, VoiceId};

fn bursts(seconds: f32, amp: f32, noise: f32) -> AudioBuffer {
    let rate = 24_000u32;
    let mut state = 0x2545_F491_4F6C_DD1Du64;
    let v = (0..(seconds * rate as f32) as usize)
        .map(|i| {
            let t = i as f32 / rate as f32;
            let tone = (2.0 * std::f32::consts::PI * 220.0 * t).sin() * amp;
            let on = i % (rate as usize * 4 / 5) < rate as usize * 2 / 5;
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            let n = (state >> 11) as f32 / (1u64 << 52) as f32 * 2.0 - 1.0;
            (if on { tone } else { 0.0 }) + n * noise
        })
        .collect();
    AudioBuffer {
        sample_rate: rate,
        channels: 1,
        samples: Samples::Float32(v),
    }
}

fn write(dir: &Path, name: &str, buffer: &AudioBuffer) -> std::path::PathBuf {
    let p = dir.join(name);
    std::fs::write(&p, encode_wav(buffer).unwrap()).unwrap();
    p
}

fn consent() -> ConsentInput {
    ConsentInput {
        subject: "Synthetic test voice".into(),
        origin: "generated sine tones".into(),
        authorization: "own test material".into(),
    }
}

fn files_below(dir: &Path) -> Vec<std::path::PathBuf> {
    let mut out = Vec::new();
    if let Ok(entries) = std::fs::read_dir(dir) {
        for e in entries.flatten() {
            let p = e.path();
            if p.is_dir() {
                out.extend(files_below(&p));
            } else {
                out.push(p);
            }
        }
    }
    out
}

#[tokio::test]
async fn import_stores_profile_atomically_and_survives_restart() {
    let dir = tempfile::tempdir().unwrap();
    let wav = write(dir.path(), "in.wav", &bursts(6.0, 0.5, 0.0));
    let (id, reference) = {
        let f = open(dir.path(), Duration::ZERO, |_| {}).await;
        let (voice, reference) = f
            .core
            .import_voice("Sprecherin A", VoiceKind::Clone, &wav)
            .await
            .unwrap();
        assert_eq!(voice.references.len(), 1);
        assert!(voice.references[0].quality.warnings.is_empty());
        // Stored under a generated name, not the user's file name.
        let stored = dir
            .path()
            .join("voices")
            .join(voice.id.to_string())
            .join(voice.references[0].file.as_str());
        assert!(stored.is_file());
        assert!(!stored.to_string_lossy().contains("in.wav"));
        assert_eq!(
            std::fs::read(&stored).unwrap(),
            std::fs::read(&wav).unwrap()
        );
        f.core
            .set_voice_transcript(
                voice.id,
                reference,
                Some("Hallo Welt, das ist ein Test.".into()),
                TranscriptSource::Manual,
            )
            .await
            .unwrap();
        f.core.set_voice_consent(voice.id, consent()).await.unwrap();
        (voice.id, reference)
    };
    // New core on the same data directory ("app restart"): transcript and consent persist.
    let f = open(dir.path(), Duration::ZERO, |_| {}).await;
    let voice = f.core.get_voice(id).await.unwrap();
    let r = voice.reference(reference).unwrap();
    assert_eq!(
        r.transcript.as_deref(),
        Some("Hallo Welt, das ist ein Test.")
    );
    assert_eq!(r.transcript_source, Some(TranscriptSource::Manual));
    assert!(voice.consent.is_some());
    assert_eq!(f.core.list_voices().await.unwrap().len(), 1);
    assert!(temp_files(dir.path()).is_empty());

    // The transcript can be corrected and cleared.
    f.core
        .set_voice_transcript(
            id,
            reference,
            Some("Korrigiert.".into()),
            TranscriptSource::Imported,
        )
        .await
        .unwrap();
    let v = f
        .core
        .set_voice_transcript(id, reference, None, TranscriptSource::Manual)
        .await
        .unwrap();
    assert_eq!(v.reference(reference).unwrap().transcript, None);
}

#[tokio::test]
async fn defective_reference_warns_but_is_kept() {
    let dir = tempfile::tempdir().unwrap();
    let f = open(dir.path(), Duration::ZERO, |_| {}).await;
    let silent = write(dir.path(), "s.wav", &bursts(5.0, 0.0, 0.0));
    let (v, _) = f
        .core
        .import_voice("Stille", VoiceKind::Clone, &silent)
        .await
        .unwrap();
    assert_eq!(
        v.references[0].quality.warnings,
        vec![QualityWarning::Silent]
    );

    let noisy = write(dir.path(), "n.wav", &bursts(8.0, 0.5, 0.1));
    let (v, _) = f
        .core
        .import_voice("Laut", VoiceKind::Clone, &noisy)
        .await
        .unwrap();
    assert!(
        v.references[0]
            .quality
            .warnings
            .contains(&QualityWarning::Noisy)
    );

    // `check` analyses the file on disk again.
    let check = f.core.check_voice(v.id).await.unwrap();
    assert!(check.references[0].intact);
    assert!(
        check.references[0]
            .quality
            .as_ref()
            .unwrap()
            .warnings
            .contains(&QualityWarning::Noisy)
    );
}

#[tokio::test]
async fn garbage_and_missing_files_are_rejected_without_leftovers() {
    let dir = tempfile::tempdir().unwrap();
    let f = open(dir.path(), Duration::ZERO, |_| {}).await;
    let bad = dir.path().join("bad.wav");
    std::fs::write(&bad, b"not a wav file").unwrap();
    for path in [bad, dir.path().join("missing.wav")] {
        assert!(
            f.core
                .import_voice("X", VoiceKind::Clone, &path)
                .await
                .is_err()
        );
    }
    let wav = write(dir.path(), "ok.wav", &bursts(5.0, 0.5, 0.0));
    for name in ["", "   ", "a\u{0}b"] {
        assert!(matches!(
            f.core.import_voice(name, VoiceKind::Clone, &wav).await,
            Err(CoreError::InvalidInput(_))
        ));
    }
    assert!(f.core.list_voices().await.unwrap().is_empty());
    assert!(
        files_below(&dir.path().join("voices")).is_empty(),
        "failed imports left files"
    );
}

#[tokio::test]
async fn profile_without_consent_is_locked_for_every_job() {
    let dir = tempfile::tempdir().unwrap();
    let f = open(dir.path(), Duration::ZERO, |_| {}).await;
    let wav = write(dir.path(), "in.wav", &bursts(6.0, 0.5, 0.0));
    let (voice, reference) = f
        .core
        .import_voice("Gesperrt", VoiceKind::Clone, &wav)
        .await
        .unwrap();
    f.core
        .set_voice_transcript(
            voice.id,
            reference,
            Some("Referenztext".into()),
            TranscriptSource::Manual,
        )
        .await
        .unwrap();

    // No consent: job creation is refused before any engine call.
    let mut job = new_job(f.project, 2);
    job.voice = Some(voice.id);
    let err = f.core.create_tts_job(job.clone()).await.unwrap_err();
    assert!(
        matches!(err, CoreError::VoiceBlocked(VoiceBlock::NoConsent)),
        "{err:?}"
    );
    assert_eq!(err.code(), "voice_blocked_no_consent");
    assert!(f.requests.lock().unwrap().is_empty());
    assert!(matches!(
        f.core.voice_for_production(voice.id).await,
        Err(CoreError::VoiceBlocked(VoiceBlock::NoConsent))
    ));

    // Over-long or control-character notes are refused when the confirmation is recorded.
    for bad in [
        ConsentInput {
            subject: "x".repeat(10_000),
            ..consent()
        },
        ConsentInput {
            origin: "a\u{7}b".into(),
            ..consent()
        },
    ] {
        assert!(f.core.set_voice_consent(voice.id, bad).await.is_err());
    }
    assert!(f.core.get_voice(voice.id).await.unwrap().consent.is_none());

    // The plain checkbox (ADR 0024) is enough: the three notes are optional.
    let plain = f
        .core
        .set_voice_consent(voice.id, ConsentInput::default())
        .await
        .unwrap();
    assert!(plain.production_block().is_none());
    f.core.revoke_voice_consent(voice.id).await.unwrap();
    assert!(matches!(
        f.core.voice_for_production(voice.id).await,
        Err(CoreError::VoiceBlocked(VoiceBlock::NoConsent))
    ));

    // Documented: the job runs and the worker request carries reference audio and text.
    f.core.set_voice_consent(voice.id, consent()).await.unwrap();
    let created = f.core.create_tts_job(job.clone()).await.unwrap();
    let mut rx = f.core.subscribe();
    f.core.start_job(created.id).await.unwrap();
    wait_event(&mut rx, state_is(created.id, JobState::Completed)).await;
    let requests = f.requests.lock().unwrap().clone();
    assert_eq!(requests.len(), 2);
    let rel = format!("voices/{}/{}", voice.id, voice.references[0].file.as_str());
    for r in &requests {
        assert_eq!(r.reference_audio_path.as_ref().unwrap().as_str(), rel);
        assert_eq!(r.reference_text.as_deref(), Some("Referenztext"));
        assert_eq!(r.voice_design_prompt, None);
        assert!(
            dir.path()
                .join(r.reference_audio_path.as_ref().unwrap().as_str())
                .is_file()
        );
    }
}

#[tokio::test]
async fn withdrawn_consent_stops_a_paused_job_before_the_worker() {
    let dir = tempfile::tempdir().unwrap();
    let f = open(dir.path(), Duration::ZERO, |_| {}).await;
    let wav = write(dir.path(), "in.wav", &bursts(6.0, 0.5, 0.0));
    let (voice, _) = f
        .core
        .import_voice("Widerruf", VoiceKind::Clone, &wav)
        .await
        .unwrap();
    f.core.set_voice_consent(voice.id, consent()).await.unwrap();
    let mut job = new_job(f.project, 1);
    job.voice = Some(voice.id);
    let created = f.core.create_tts_job(job).await.unwrap();
    f.core.revoke_voice_consent(voice.id).await.unwrap();

    let mut rx = f.core.subscribe();
    f.core.start_job(created.id).await.unwrap();
    wait_event(&mut rx, |e| {
        matches!(e, nifelheim_core::Event::JobStateChanged { job_id, state: JobState::Failed { .. }, .. } if *job_id == created.id)
    })
    .await;
    assert!(f.requests.lock().unwrap().is_empty(), "worker was called");
}

#[tokio::test]
async fn reference_changed_after_job_creation_stops_the_job_before_the_worker() {
    let dir = tempfile::tempdir().unwrap();
    let f = open(dir.path(), Duration::ZERO, |_| {}).await;
    let wav = write(dir.path(), "in.wav", &bursts(6.0, 0.5, 0.0));
    let (voice, _) = f
        .core
        .import_voice("Nachtraeglich", VoiceKind::Clone, &wav)
        .await
        .unwrap();
    f.core.set_voice_consent(voice.id, consent()).await.unwrap();
    let mut job = new_job(f.project, 1);
    job.voice = Some(voice.id);
    let created = f.core.create_tts_job(job).await.unwrap();
    let stored = dir
        .path()
        .join("voices")
        .join(voice.id.to_string())
        .join(voice.references[0].file.as_str());
    std::fs::write(&stored, b"tampered").unwrap();

    let mut rx = f.core.subscribe();
    f.core.start_job(created.id).await.unwrap();
    wait_event(&mut rx, |e| {
        matches!(e, nifelheim_core::Event::JobStateChanged { job_id, state: JobState::Failed { .. }, .. } if *job_id == created.id)
    })
    .await;
    assert!(f.requests.lock().unwrap().is_empty(), "worker was called");
}

#[tokio::test]
async fn design_profile_job_carries_the_prompt_and_no_reference_to_the_worker() {
    let dir = tempfile::tempdir().unwrap();
    let f = open(dir.path(), Duration::ZERO, |_| {}).await;
    let design = f
        .core
        .create_design_voice(
            "Designstimme",
            DesignPreset::Narrative,
            "warme, ruhige Stimme",
            std::collections::BTreeMap::new(),
        )
        .await
        .unwrap();
    f.core
        .set_voice_consent(design.id, consent())
        .await
        .unwrap();
    let mut job = new_job(f.project, 2);
    job.voice = Some(design.id);
    let created = f.core.create_tts_job(job).await.unwrap();
    let mut rx = f.core.subscribe();
    f.core.start_job(created.id).await.unwrap();
    wait_event(&mut rx, state_is(created.id, JobState::Completed)).await;
    let requests = f.requests.lock().unwrap().clone();
    assert_eq!(requests.len(), 2);
    let prompt = design.design.as_ref().unwrap().prompt();
    for r in &requests {
        assert_eq!(r.voice_design_prompt.as_deref(), Some(prompt.as_str()));
        assert!(r.reference_audio_path.is_none());
        assert!(r.reference_text.is_none());
    }
}

#[tokio::test]
async fn changed_reference_file_blocks_production() {
    let dir = tempfile::tempdir().unwrap();
    let f = open(dir.path(), Duration::ZERO, |_| {}).await;
    let wav = write(dir.path(), "in.wav", &bursts(6.0, 0.5, 0.0));
    let (voice, _) = f
        .core
        .import_voice("Beschaedigt", VoiceKind::Clone, &wav)
        .await
        .unwrap();
    f.core.set_voice_consent(voice.id, consent()).await.unwrap();
    f.core.voice_for_production(voice.id).await.unwrap();
    let stored = dir
        .path()
        .join("voices")
        .join(voice.id.to_string())
        .join(voice.references[0].file.as_str());
    std::fs::write(&stored, b"tampered").unwrap();
    assert!(matches!(
        f.core.voice_for_production(voice.id).await,
        Err(CoreError::VoiceBlocked(VoiceBlock::ReferenceDamaged))
    ));
    let check = f.core.check_voice(voice.id).await.unwrap();
    assert_eq!(check.blocked, Some(VoiceBlock::ReferenceDamaged));
    assert!(!check.references[0].intact);
}

#[tokio::test]
async fn delete_removes_every_file_and_index_entry_but_not_projects() {
    let dir = tempfile::tempdir().unwrap();
    let f = open(dir.path(), Duration::ZERO, |_| {}).await;
    let wav = write(dir.path(), "in.wav", &bursts(6.0, 0.5, 0.0));
    let (keep, _) = f
        .core
        .import_voice("Bleibt", VoiceKind::Clone, &wav)
        .await
        .unwrap();
    let (gone, _) = f
        .core
        .import_voice("Geht", VoiceKind::Clone, &wav)
        .await
        .unwrap();
    f.core.add_voice_reference(gone.id, &wav).await.unwrap();
    let voices = dir.path().join("voices");
    let gone_dir = voices.join(gone.id.to_string());
    assert!(files_below(&gone_dir).len() >= 3);

    f.core.delete_voice(gone.id).await.unwrap();
    assert!(!gone_dir.exists());
    assert!(matches!(
        f.core.get_voice(gone.id).await,
        Err(CoreError::NotFound("voice"))
    ));
    let listed = f.core.list_voices().await.unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].id, keep.id);
    assert!(matches!(
        f.core.delete_voice(gone.id).await,
        Err(CoreError::NotFound("voice"))
    ));
    // No byte of the deleted profile remains anywhere below the data directory.
    let needle = gone.id.to_string();
    for p in files_below(dir.path()) {
        assert!(!p.to_string_lossy().contains(&needle), "{}", p.display());
        if let Ok(text) = std::fs::read_to_string(&p) {
            assert!(!text.contains(&needle), "{}", p.display());
        }
    }
    assert_eq!(f.core.list_projects().await.unwrap().len(), 1);
}

#[tokio::test]
async fn ids_from_users_cannot_escape_the_library() {
    let dir = tempfile::tempdir().unwrap();
    let f = open(dir.path(), Duration::ZERO, |_| {}).await;
    assert!("../projects".parse::<VoiceId>().is_err());
    assert!(matches!(
        f.core.get_voice(VoiceId::new()).await,
        Err(CoreError::NotFound("voice"))
    ));
    // Foreign directories in voices/ are ignored.
    std::fs::create_dir_all(dir.path().join("voices/not-an-id")).unwrap();
    assert!(f.core.list_voices().await.unwrap().is_empty());
}

#[tokio::test]
async fn compatible_models_share_one_import() {
    let dir = tempfile::tempdir().unwrap();
    let f = open(dir.path(), Duration::ZERO, |_| {}).await;
    let wav = write(dir.path(), "in.wav", &bursts(6.0, 0.5, 0.0));
    let (voice, reference) = f
        .core
        .import_voice("Zwei Modelle", VoiceKind::Clone, &wav)
        .await
        .unwrap();
    // Without any stored representation both models use the same reference clip.
    for model in ["org/model-a", "org/model-b"] {
        let r = voice.representation_for(model).unwrap();
        assert_eq!(r.kind, RepresentationKind::ReferenceClip { reference });
    }
    // A model-specific state is preferred for its model only.
    let states = dir
        .path()
        .join("voices")
        .join(voice.id.to_string())
        .join("states");
    std::fs::create_dir_all(&states).unwrap();
    std::fs::write(states.join("a.bin"), b"state").unwrap();
    let state = RepresentationKind::ModelState {
        file: SafePath::new("states/a.bin").unwrap(),
        sha256: String::new(),
    };
    let voice = f
        .core
        .add_voice_representation(voice.id, "org/model-a", state)
        .await
        .unwrap();
    assert!(matches!(
        voice.representation_for("org/model-a").unwrap().kind,
        RepresentationKind::ModelState { .. }
    ));
    assert_eq!(
        voice.representation_for("org/model-b").unwrap().kind,
        RepresentationKind::ReferenceClip { reference }
    );
    // Invalid targets are refused.
    let bad = RepresentationKind::ModelState {
        file: SafePath::new("refs/x.wav").unwrap(),
        sha256: String::new(),
    };
    assert!(
        f.core
            .add_voice_representation(voice.id, "org/model-a", bad)
            .await
            .is_err()
    );
    assert!(
        f.core
            .add_voice_representation(
                voice.id,
                "bad id",
                RepresentationKind::ReferenceClip { reference }
            )
            .await
            .is_err()
    );
}

#[tokio::test]
async fn design_profile_has_three_slots_and_seals_the_chosen_variant() {
    let dir = tempfile::tempdir().unwrap();
    let f = open(dir.path(), Duration::ZERO, |_| {}).await;
    let mut style = std::collections::BTreeMap::new();
    style.insert("pace".to_owned(), "slow".to_owned());
    let design = f
        .core
        .create_design_voice(
            "Erzaehler",
            DesignPreset::Narrative,
            "tiefe, ruhige Stimme",
            style,
        )
        .await
        .unwrap();
    let spec = design.design.as_ref().unwrap();
    assert_eq!(spec.variants.len(), DESIGN_SLOTS);
    assert!(spec.prompt().contains("tiefe, ruhige Stimme"));
    assert!(spec.prompt().contains("pace: slow"));
    // Locked until consent is documented, even though it has a description.
    assert!(matches!(
        f.core.voice_for_production(design.id).await,
        Err(CoreError::VoiceBlocked(VoiceBlock::NoConsent))
    ));
    f.core
        .set_voice_consent(design.id, consent())
        .await
        .unwrap();
    let production = f.core.voice_for_production(design.id).await.unwrap();
    assert!(
        production
            .voice_design_prompt
            .unwrap()
            .contains("pace: slow")
    );
    assert!(production.reference_audio_path.is_none());

    // Three variants are independent; replacing one removes its old clip.
    for (slot, amp) in [(0, 0.3), (1, 0.4), (2, 0.5)] {
        let wav = write(dir.path(), "v.wav", &bursts(5.0, amp, 0.0));
        f.core
            .set_design_variant(design.id, slot, &wav)
            .await
            .unwrap();
    }
    assert!(matches!(
        f.core
            .set_design_variant(design.id, DESIGN_SLOTS, &dir.path().join("v.wav"))
            .await,
        Err(CoreError::InvalidInput(_))
    ));
    let before = f.core.get_voice(design.id).await.unwrap();
    assert_eq!(before.references.len(), 3);
    let wav = write(dir.path(), "v.wav", &bursts(5.0, 0.6, 0.0));
    let after = f.core.set_design_variant(design.id, 1, &wav).await.unwrap();
    assert_eq!(after.references.len(), 3);

    // Choosing needs a filled slot; sealing needs a choice.
    assert!(
        f.core
            .save_design_variant_as_profile(design.id, "X")
            .await
            .is_err()
    );
    f.core.choose_design_variant(design.id, 2).await.unwrap();
    let sealed = f
        .core
        .save_design_variant_as_profile(design.id, "Erzaehler fix")
        .await
        .unwrap();
    assert_eq!(sealed.kind, VoiceKind::Clone);
    assert_eq!(sealed.references.len(), 1);
    assert!(sealed.consent.is_some());
    f.core.voice_for_production(sealed.id).await.unwrap();
    // The sealed profile is independent of the design profile.
    f.core.delete_voice(design.id).await.unwrap();
    f.core.voice_for_production(sealed.id).await.unwrap();
}

#[tokio::test]
async fn fill_design_variant_fills_free_slots_only() {
    let dir = tempfile::tempdir().unwrap();
    let f = open(dir.path(), Duration::ZERO, |_| {}).await;
    let design = f
        .core
        .create_design_voice(
            "Erzaehler",
            DesignPreset::Narrative,
            "ruhig",
            Default::default(),
        )
        .await
        .unwrap();
    let first = write(dir.path(), "a.wav", &bursts(5.0, 0.3, 0.0));
    let second = write(dir.path(), "b.wav", &bursts(5.0, 0.6, 0.0));

    f.core
        .fill_design_variant(design.id, 1, &first)
        .await
        .unwrap();
    let filled = f.core.get_voice(design.id).await.unwrap();
    let variants = &filled.design.as_ref().unwrap().variants;
    assert!(variants[0].is_none() && variants[1].is_some() && variants[2].is_none());
    assert_eq!(filled.references.len(), 1);

    // An occupied slot stays as it is, without an error.
    f.core
        .fill_design_variant(design.id, 1, &second)
        .await
        .unwrap();
    let after = f.core.get_voice(design.id).await.unwrap();
    assert_eq!(after.design, filled.design);
    assert_eq!(after.references, filled.references);

    assert!(matches!(
        f.core
            .fill_design_variant(design.id, DESIGN_SLOTS, &first)
            .await,
        Err(CoreError::InvalidInput(_))
    ));
    let (clone, _) = f
        .core
        .import_voice("Klon", VoiceKind::Clone, &first)
        .await
        .unwrap();
    assert!(matches!(
        f.core.fill_design_variant(clone.id, 0, &first).await,
        Err(CoreError::InvalidInput(_))
    ));
}

#[tokio::test]
async fn unknown_voice_in_a_job_is_not_found() {
    let dir = tempfile::tempdir().unwrap();
    let f = open(dir.path(), Duration::ZERO, |_| {}).await;
    let mut job = new_job(f.project, 1);
    job.voice = Some(VoiceId::new());
    assert!(matches!(
        f.core.create_tts_job(job).await,
        Err(CoreError::NotFound("voice"))
    ));
}

async fn clone_voice(f: &Fixture, dir: &Path, with_consent: bool) -> VoiceId {
    let wav = write(dir, "cap.wav", &bursts(6.0, 0.5, 0.0));
    let (voice, reference) = f
        .core
        .import_voice("Klon", VoiceKind::Clone, &wav)
        .await
        .unwrap();
    f.core
        .set_voice_transcript(
            voice.id,
            reference,
            Some("Text".into()),
            TranscriptSource::Manual,
        )
        .await
        .unwrap();
    if with_consent {
        f.core.set_voice_consent(voice.id, consent()).await.unwrap();
    }
    voice.id
}

async fn design_voice(f: &Fixture) -> VoiceId {
    let v = f
        .core
        .create_design_voice(
            "Design",
            DesignPreset::Narrative,
            "warme Stimme",
            std::collections::BTreeMap::new(),
        )
        .await
        .unwrap();
    f.core.set_voice_consent(v.id, consent()).await.unwrap();
    v.id
}

#[tokio::test]
async fn clone_on_model_without_cloning_is_refused_before_the_worker() {
    let dir = tempfile::tempdir().unwrap();
    let f = open_with_caps(dir.path(), vec![Capability::Tts, Capability::VoiceDesign]).await;
    let id = clone_voice(&f, dir.path(), true).await;
    let mut job = new_job(f.project, 2);
    job.voice = Some(id);
    let err = f.core.create_tts_job(job).await.unwrap_err();
    assert!(
        matches!(
            &err,
            CoreError::UnsupportedCapability { model_id, capability: Capability::VoiceCloning }
                if model_id == MODEL_ID
        ),
        "{err:?}"
    );
    assert_eq!(err.code(), "unsupported_capability");
    assert_eq!(err.class(), ErrorClass::UnsupportedCapability);
    assert!(f.core.jobs(Some(f.project)).await.unwrap().is_empty());
    assert!(f.requests.lock().unwrap().is_empty());
}

#[tokio::test]
async fn design_on_model_without_voice_design_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let f = open_with_caps(dir.path(), vec![Capability::Tts, Capability::VoiceCloning]).await;
    let id = design_voice(&f).await;
    let mut job = new_job(f.project, 1);
    job.voice = Some(id);
    let err = f.core.create_tts_job(job).await.unwrap_err();
    assert!(
        matches!(
            err,
            CoreError::UnsupportedCapability {
                capability: Capability::VoiceDesign,
                ..
            }
        ),
        "{err:?}"
    );
    assert!(f.requests.lock().unwrap().is_empty());
}

#[tokio::test]
async fn base_model_without_voice_requirement_and_capable_models_still_work() {
    let dir = tempfile::tempdir().unwrap();
    // Plain TTS needs only Tts.
    let f = open_with_caps(dir.path(), vec![Capability::Tts]).await;
    f.core.create_tts_job(new_job(f.project, 1)).await.unwrap();
    // Capable model: clone and design profiles are accepted.
    let dir2 = tempfile::tempdir().unwrap();
    let f = open(dir2.path(), Duration::ZERO, |_| {}).await;
    for id in [
        clone_voice(&f, dir2.path(), true).await,
        design_voice(&f).await,
    ] {
        let mut job = new_job(f.project, 1);
        job.voice = Some(id);
        f.core.create_tts_job(job).await.unwrap();
    }
}

#[tokio::test]
async fn rights_gate_comes_before_the_capability_check() {
    let dir = tempfile::tempdir().unwrap();
    let f = open_with_caps(dir.path(), vec![Capability::Tts]).await;
    let id = clone_voice(&f, dir.path(), false).await;
    let mut job = new_job(f.project, 1);
    job.voice = Some(id);
    let err = f.core.create_tts_job(job).await.unwrap_err();
    assert_eq!(err.code(), "voice_blocked_no_consent");
}

#[tokio::test]
async fn design_variations_keep_original_and_require_current_choice() {
    use nifelheim_core::voices::variations::Direction;
    let dir = tempfile::tempdir().unwrap();
    let f = open(dir.path(), Duration::ZERO, |_| {}).await;
    let id = design_voice(&f).await;
    for slot in 0..2 {
        let wav = write(dir.path(), "v.wav", &bursts(4.0, 0.2, 0.0));
        f.core.set_design_variant(id, slot, &wav).await.unwrap();
    }
    let before = f.core.choose_design_variant(id, 1).await.unwrap();
    let reference = before.design.as_ref().unwrap().variants[1]
        .as_ref()
        .unwrap()
        .reference;
    let takes = f
        .core
        .design_variations(
            id,
            reference,
            MODEL_ID,
            "Eine lange Probe der Stimme für diesen Test.",
            Direction::Calmer,
            true,
        )
        .await
        .unwrap();
    assert_eq!(takes.len(), 3);
    {
        let requests = f.requests.lock().unwrap();
        assert_eq!(requests.len(), 4);
        assert!(requests.iter().all(|r| {
            r.reference_audio_path
                .as_ref()
                .unwrap()
                .as_str()
                .contains(&reference.to_string())
                && r.voice_design_prompt.as_deref().unwrap().contains("calmer")
                && r.text == "Eine lange Probe der Stimme für diesen Test."
        }));
    }
    let levels: Vec<_> = takes
        .iter()
        .map(|t| {
            nifelheim_audio::measure_loudness(&nifelheim_audio::decode_wav(t.wav()).unwrap())
                .unwrap()
                .integrated_lufs
                .unwrap()
        })
        .collect();
    assert!(levels.iter().all(|l| (l - levels[0]).abs() < 0.1));
    let take = takes.first().unwrap();
    let saved = f.core.save_variation(take.clone(), "Neu").await.unwrap();
    assert_ne!(saved.id, id);
    assert_eq!(saved.kind, VoiceKind::Clone);
    assert!(saved.consent.is_none());
    assert_eq!(saved.references.len(), 1);
    assert_eq!(f.core.get_voice(id).await.unwrap(), before);
    f.core.choose_design_variant(id, 0).await.unwrap();
    assert!(f.core.save_variation(take.clone(), "Alt").await.is_err());
}

#[tokio::test]
async fn design_checks_retry_only_suspect_empty_slots() {
    let dir = tempfile::tempdir().unwrap();
    let f = open(dir.path(), Duration::ZERO, |_| {}).await;
    let id = design_voice(&f).await;
    let clean = write(dir.path(), "clean.wav", &bursts(4.0, 0.3, 0.0));
    let noisy = write(dir.path(), "noisy.wav", &bursts(4.0, 0.3, 0.1));
    let original = f.core.set_design_variant(id, 0, &clean).await.unwrap();
    let retry = f
        .core
        .fill_checked_variants(id, vec![(0, noisy.clone()), (1, noisy), (2, clean)])
        .await
        .unwrap();
    assert_eq!(retry, vec![1]);
    let slots = f.core.get_voice(id).await.unwrap().design.unwrap().variants;
    assert_eq!(slots[0], original.design.unwrap().variants[0]);
    assert!(slots[1].is_none() && slots[2].is_some());
}
