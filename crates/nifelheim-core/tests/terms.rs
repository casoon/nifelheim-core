//! Terms of use (ADR 0024): only a person accepts, the acceptance names version and checksum,
//! voices and exports are blocked without it and free after it. Only synthetic data.

mod common;

use std::time::Duration;

use common::*;
use nifelheim_core::{
    Actor, CoreError,
    audiobook::ExportRequest,
    dialog::MixdownRequest,
    terms::{self, TERMS_FILE, Terms, TermsLang},
    voices::{ConsentInput, DesignPreset, VoiceKind},
};
use nifelheim_onml::parse;

const BOOK: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<book xmlns="urn:opennarration:onml:1" version="1.0" lang="de-DE">
  <meta><title>Probebuch</title><author>Test Autor</author></meta>
  <roles><role id="narrator" name="Erzaehler"/></roles>
  <body><chapter id="c1" title="Eins"><say id="s1" role="narrator">Ein Satz.</say></chapter></body>
</book>"#;

/// A fixture whose terms are not accepted yet (the shared fixture accepts them).
async fn unaccepted(dir: &std::path::Path) -> Fixture {
    let f = open(dir, Duration::ZERO, |_| {}).await;
    std::fs::remove_file(dir.join(TERMS_FILE)).unwrap();
    f
}

fn write_wav_file(dir: &std::path::Path) -> std::path::PathBuf {
    use nifelheim_audio::{AudioBuffer, Samples, encode_wav};
    let p = dir.join("in.wav");
    let buffer = AudioBuffer {
        sample_rate: 24_000,
        channels: 1,
        samples: Samples::Float32(
            (0..24_000 * 6)
                .map(|i| (i as f32 * 0.03).sin() * 0.4)
                .collect(),
        ),
    };
    std::fs::write(&p, encode_wav(&buffer).unwrap()).unwrap();
    p
}

fn code(e: &CoreError) -> String {
    e.code()
}

#[tokio::test]
async fn only_a_person_accepts() {
    let dir = tempfile::tempdir().unwrap();
    let f = unaccepted(dir.path()).await;
    assert!(!f.core.terms_status().unwrap().accepted);

    let err = f
        .core
        .terms_accept(&Actor::agent("mcp-client"), TermsLang::De)
        .unwrap_err();
    assert_eq!(code(&err), "terms_requires_human");
    let err = f
        .core
        .terms_accept(&Actor::default(), TermsLang::En)
        .unwrap_err();
    assert_eq!(code(&err), "terms_requires_human");
    assert!(!dir.path().join(TERMS_FILE).exists());
    assert!(!f.core.terms_status().unwrap().accepted);

    f.core
        .terms_accept(&Actor::human("jo"), TermsLang::De)
        .unwrap();
    assert!(f.core.terms_status().unwrap().accepted);
}

#[tokio::test]
async fn the_record_names_version_checksum_time_program_and_actor() {
    let dir = tempfile::tempdir().unwrap();
    let f = unaccepted(dir.path()).await;
    let record = f
        .core
        .terms_accept(&Actor::human("jo"), TermsLang::En)
        .unwrap();
    let terms = Terms::builtin(TermsLang::En);
    assert_eq!(record.version, terms.version);
    assert_eq!(record.sha256, terms.sha256);
    assert_eq!(record.sha256.len(), 64);
    assert_eq!(record.lang, TermsLang::En);
    assert_eq!(record.actor, "human:jo");
    assert_eq!(record.program_version, env!("CARGO_PKG_VERSION"));
    assert!(record.accepted_at.ends_with('Z') && record.accepted_at.len() == 20);
    assert!(record.accepted_at_ms > 1_700_000_000_000);

    let line = std::fs::read_to_string(dir.path().join(TERMS_FILE)).unwrap();
    let on_disk: serde_json::Value = serde_json::from_str(line.trim()).unwrap();
    assert_eq!(on_disk["sha256"], terms.sha256);
    assert_eq!(on_disk["actor"], "human:jo");
    // The status reports it.
    let status = f.core.terms_status().unwrap();
    assert_eq!(status.accepted_record.unwrap(), record);
}

#[tokio::test]
async fn voices_jobs_and_exports_are_blocked_without_the_acceptance_and_free_after_it() {
    let dir = tempfile::tempdir().unwrap();
    let f = unaccepted(dir.path()).await;
    let wav = write_wav_file(dir.path());
    let doc = parse(BOOK).unwrap();

    let blocked = |e: CoreError| assert_eq!(code(&e), "terms_not_accepted", "{e}");
    blocked(
        f.core
            .import_voice("A", VoiceKind::Clone, &wav)
            .await
            .unwrap_err(),
    );
    blocked(
        f.core
            .create_design_voice("D", DesignPreset::Nonfiction, "calm", Default::default())
            .await
            .unwrap_err(),
    );
    blocked(
        f.core
            .create_tts_job(new_job(f.project, 1))
            .await
            .unwrap_err(),
    );
    blocked(
        f.core
            .audiobook_export(f.project, &doc, ExportRequest::default())
            .await
            .unwrap_err(),
    );
    blocked(
        f.core
            .dialog_mixdown(f.project, MixdownRequest::default())
            .await
            .unwrap_err(),
    );
    assert!(f.core.list_voices().await.unwrap().is_empty());

    f.core
        .terms_accept(&Actor::human("jo"), TermsLang::De)
        .unwrap();
    let (voice, _) = f
        .core
        .import_voice("A", VoiceKind::Clone, &wav)
        .await
        .unwrap();
    // The voice still needs its own single confirmation; the terms are not that.
    assert_eq!(
        code(&f.core.voice_for_production(voice.id).await.unwrap_err()),
        "voice_blocked_no_consent"
    );
    f.core
        .set_voice_consent(voice.id, ConsentInput::default())
        .await
        .unwrap();
    f.core.voice_for_production(voice.id).await.unwrap();
    f.core.create_tts_job(new_job(f.project, 1)).await.unwrap();
}

#[tokio::test]
async fn a_withdrawn_acceptance_blocks_a_queued_job_at_run_time() {
    let dir = tempfile::tempdir().unwrap();
    let f = open(dir.path(), Duration::ZERO, |_| {}).await;
    let job = f.core.create_tts_job(new_job(f.project, 1)).await.unwrap();
    // The protocol is lost (or the text changed): the run must not start.
    std::fs::remove_file(dir.path().join(TERMS_FILE)).unwrap();
    let mut rx = f.core.subscribe();
    f.core.start_job(job.id).await.unwrap();
    let ev = wait_event(&mut rx, |e| {
        matches!(e, nifelheim_core::Event::JobStateChanged { job_id, state, .. }
            if *job_id == job.id && !matches!(state, nifelheim_domain::JobState::Queued | nifelheim_domain::JobState::Running))
    })
    .await;
    assert!(
        !format!("{ev:?}").contains("Completed"),
        "job must not complete: {ev:?}"
    );
    assert!(f.requests.lock().unwrap().is_empty());
}

#[test]
fn a_changed_text_or_version_needs_a_new_acceptance_and_the_log_only_grows() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path();
    let v1 = Terms::new(TermsLang::De, "# T\n\nVersion: 1\n\nText eins.\n").unwrap();
    let same_version_other_text = Terms::new(
        TermsLang::De,
        "# T\n\nVersion: 1\n\nText eins, geaendert.\n",
    )
    .unwrap();
    let v2 = Terms::new(TermsLang::De, "# T\n\nVersion: 2\n\nText eins.\n").unwrap();
    assert_eq!(v1.version, "1");
    assert_ne!(v1.sha256, same_version_other_text.sha256);
    assert!(Terms::new(TermsLang::De, "no version line").is_err());

    let human = Actor::human("jo");
    assert!(
        !terms::status_for(data, std::slice::from_ref(&v1))
            .unwrap()
            .accepted
    );
    terms::accept_for(data, &v1, &human, "t").unwrap();
    assert!(
        terms::status_for(data, std::slice::from_ref(&v1))
            .unwrap()
            .accepted
    );
    assert!(terms::ensure_accepted_for(data, std::slice::from_ref(&v1)).is_ok());
    let first = std::fs::read(data.join(TERMS_FILE)).unwrap();

    // Same version number, other text: not accepted. New version: not accepted.
    for changed in [&same_version_other_text, &v2] {
        let err = terms::ensure_accepted_for(data, std::slice::from_ref(changed)).unwrap_err();
        assert_eq!(code(&err), "terms_not_accepted");
    }
    // Accepting the new version appends; the old line stays byte for byte.
    terms::accept_for(data, &v2, &human, "t").unwrap();
    let second = std::fs::read(data.join(TERMS_FILE)).unwrap();
    assert!(second.starts_with(&first) && second.len() > first.len());
    assert!(terms::ensure_accepted_for(data, std::slice::from_ref(&v2)).is_ok());
    // The old text is still accepted as what it was (history is not rewritten).
    assert!(terms::ensure_accepted_for(data, std::slice::from_ref(&v1)).is_ok());
    let status = terms::status_for(data, std::slice::from_ref(&v2)).unwrap();
    assert_eq!(status.records, 2);
    assert_eq!(status.accepted_record.unwrap().version, "2");

    // Garbage lines never count as an acceptance.
    let dir2 = tempfile::tempdir().unwrap();
    std::fs::write(
        dir2.path().join(TERMS_FILE),
        "not json\n{\"version\":\"1\"}\n",
    )
    .unwrap();
    assert!(
        !terms::status_for(dir2.path(), std::slice::from_ref(&v1))
            .unwrap()
            .accepted
    );
}
