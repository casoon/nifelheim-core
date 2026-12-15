//! Lock of approved parts against agents (ADR 0021): derived from the approval, lifted by an
//! explicit step with a reason, protocol and snapshot, rate limit, a person is never locked.
//! Synthetic text and audio, a tone engine instead of a model.

mod common;

use std::{
    collections::BTreeSet,
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
};

use common::{Probe, config, install_mock_model};
use nifelheim_audio::{AudioBuffer, Samples, encode_wav, write_wav};
use nifelheim_audiobook::{ApproveScope, LockState};
use nifelheim_core::{
    Actor, Core, CoreError, Event,
    audiobook::{ListeningRating, MontageOptions, RenderRequest, RunOptions, Verdict},
    casting::{Mode, Target},
    locks::{AggregateState, AuditAction, LockChange, LockScope},
    voices::{ConsentInput, VoiceKind},
};
use nifelheim_domain::{AssetId, Capability, ErrorClass, JobId, ModelRef, ProjectId, VoiceId};
use nifelheim_engine::{
    CancellationToken, CapabilityMatrix, Engine, EngineError, GenerateOutput, GenerateRequest,
    HealthReport, MockConfig, MockEngine, ProgressSender,
};
use nifelheim_models::CommercialStatus;
use nifelheim_onml::{Document, parse};
use nifelheim_quality::RetryPolicy;
use nifelheim_transcribe::FakeTranscriber;

/// Writes speech-like tone audio of the mock engine's duration into the requested directory.
struct ToneEngine {
    inner: MockEngine,
    data_dir: std::path::PathBuf,
    calls: Arc<AtomicUsize>,
    /// Fail (without retry) the n-th call, counted from 1; 0 = never.
    fail_on: Arc<AtomicUsize>,
    texts: Arc<Mutex<Vec<String>>>,
    requests: Arc<Mutex<Vec<GenerateRequest>>>,
}

impl Engine for ToneEngine {
    fn capabilities(&self) -> CapabilityMatrix {
        self.inner.capabilities()
    }
    async fn load(&self, m: &ModelRef) -> Result<(), EngineError> {
        self.inner.load(m).await
    }
    async fn unload(&self, m: &ModelRef) -> Result<(), EngineError> {
        self.inner.unload(m).await
    }
    async fn generate(
        &self,
        request: GenerateRequest,
        cancel: CancellationToken,
        progress: ProgressSender,
    ) -> Result<GenerateOutput, EngineError> {
        let n = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
        self.texts.lock().unwrap().push(request.text.clone());
        self.requests.lock().unwrap().push(request.clone());
        if self.fail_on.load(Ordering::SeqCst) == n {
            return Err(EngineError::new(
                ErrorClass::InvalidInput,
                "injected_failure",
            ));
        }
        let out = self.inner.generate(request, cancel, progress).await?;
        let frames = (u64::from(out.meta.sample_rate) * out.meta.duration_ms / 1000) as usize;
        let samples = (0..frames)
            .map(|i| {
                let t = i as f32 / out.meta.sample_rate as f32;
                let gate = if (t * 4.0).fract() < 0.85 { 1.0 } else { 0.0 };
                ((2.0 * std::f32::consts::PI * 180.0 * t).sin() * gate * 0.4 * 32767.0) as i16
            })
            .collect();
        let buffer = AudioBuffer {
            sample_rate: out.meta.sample_rate,
            channels: 1,
            samples: Samples::Pcm16(samples),
        };
        write_wav(&self.data_dir, AssetId::new(), &out.audio_path, &buffer)
            .map_err(|_| EngineError::new(ErrorClass::WorkerFailure, "write_failed"))?;
        Ok(out)
    }
    async fn cancel(&self, job: JobId) -> Result<(), EngineError> {
        self.inner.cancel(job).await
    }
    async fn health(&self) -> Result<HealthReport, EngineError> {
        self.inner.health().await
    }
}

#[allow(dead_code)]
struct Fx {
    core: Core<ToneEngine>,
    project: ProjectId,
    calls: Arc<AtomicUsize>,
    fail_on: Arc<AtomicUsize>,
    texts: Arc<Mutex<Vec<String>>>,
    requests: Arc<Mutex<Vec<GenerateRequest>>>,
}

async fn open(dir: &Path, project: Option<ProjectId>) -> Fx {
    let mut manifest = install_mock_model(dir, CommercialStatus::Allowed).await;
    manifest.capabilities.push(Capability::VoiceCloning);
    let probe = Probe::new(8_000);
    let cfg = config(dir, manifest, &probe);
    let calls: Arc<AtomicUsize> = Arc::default();
    let fail_on: Arc<AtomicUsize> = Arc::default();
    let texts: Arc<Mutex<Vec<String>>> = Arc::default();
    let requests: Arc<Mutex<Vec<GenerateRequest>>> = Arc::default();
    let engine = ToneEngine {
        inner: MockEngine::new(MockConfig::default()),
        data_dir: dir.to_path_buf(),
        calls: calls.clone(),
        fail_on: fail_on.clone(),
        texts: texts.clone(),
        requests: requests.clone(),
    };
    let core = Core::open(cfg, engine).await.unwrap();
    nifelheim_core::terms::accept(
        core.data_dir(),
        &nifelheim_core::Actor::human("test"),
        nifelheim_core::terms::TermsLang::De,
    )
    .unwrap();
    let project = match project {
        Some(p) => p,
        None => core.create_project("Hörbuch").await.unwrap().id,
    };
    Fx {
        core,
        project,
        calls,
        fail_on,
        texts,
        requests,
    }
}

fn book(s3: &str) -> Document {
    parse(&format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<book xmlns="urn:opennarration:onml:1" version="1.0" lang="de-DE">
  <meta><title>Probebuch</title><author>Test Autor</author></meta>
  <roles><role id="narrator" name="Erzaehler"/><role id="anna" name="Anna"/></roles>
  <body>
    <chapter id="c1" title="Eins">
      <say id="s1" role="narrator">Der erste Satz des Buchs.</say>
      <pause ms="400"/>
      <say id="s2" role="anna">Und der zweite Satz.</say>
    </chapter>
    <chapter id="c2" title="Zwei">
      <say id="s3" role="narrator">{s3}</say>
      <say id="s4" role="anna">Ein vierter Satz folgt hier.</say>
    </chapter>
  </body>
</book>"#
    ))
    .unwrap()
}

fn tone_wav(dir: &Path, name: &str) -> std::path::PathBuf {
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

async fn voice(f: &Fx, dir: &Path, name: &str, consented: bool) -> VoiceId {
    let (v, _) = f
        .core
        .import_voice(
            name,
            VoiceKind::Clone,
            &tone_wav(dir, &format!("{name}.wav")),
        )
        .await
        .unwrap();
    if consented {
        f.core
            .set_voice_consent(
                v.id,
                ConsentInput {
                    subject: "Synthetic test voice".into(),
                    origin: "generated sine tones".into(),
                    authorization: "own test material".into(),
                },
            )
            .await
            .unwrap();
    }
    v.id
}

async fn cast(f: &Fx, doc: &Document, narrator: VoiceId, anna: VoiceId) {
    let model = ModelRef::new(
        "mock/tts",
        nifelheim_domain::ModelVariant::Base,
        "a".repeat(40),
    )
    .unwrap();
    f.core
        .set_casting_model(f.project, Some(model))
        .await
        .unwrap();
    f.core
        .set_casting_mode(f.project, Mode::Ensemble)
        .await
        .unwrap();
    f.core
        .assign_casting_voice(f.project, doc, Target::Role("narrator".into()), narrator)
        .await
        .unwrap();
    f.core
        .assign_casting_voice(f.project, doc, Target::Role("anna".into()), anna)
        .await
        .unwrap();
}

fn human() -> Actor {
    Actor::human("pruefer")
}

fn agent(name: &str) -> Actor {
    Actor::agent(name)
}

fn agent_request(name: &str) -> RenderRequest {
    RenderRequest {
        actor: agent(name),
        run: RunOptions {
            quality_check: true,
            retry: RetryPolicy { max_attempts: 2 },
            ..RunOptions::default()
        },
        ..RenderRequest::default()
    }
}

fn human_request() -> RenderRequest {
    RenderRequest {
        actor: human(),
        ..agent_request("x")
    }
}

type NoAsr = FakeTranscriber;

/// A book of four parts (s1, s2 in chapter c1; s3, s4 in chapter c2), rendered, checked and
/// approved by a person.
async fn approved(dir: &Path) -> (Fx, Document) {
    let f = open(dir, None).await;
    let doc = book("Der dritte Satz kommt nun.");
    let (n, a) = (
        voice(&f, dir, "erzaehler", true).await,
        voice(&f, dir, "anna", true).await,
    );
    cast(&f, &doc, n, a).await;
    f.core
        .audiobook_render::<NoAsr>(f.project, &doc, &human_request(), None)
        .await
        .unwrap();
    let out = f
        .core
        .production_approve(
            f.project,
            &doc,
            MontageOptions::default(),
            ApproveScope::All,
            &human(),
        )
        .await
        .unwrap();
    assert_eq!(out.approved.len(), 4, "{out:?}");
    (f, doc)
}

fn m() -> MontageOptions {
    MontageOptions::default()
}

async fn root(f: &Fx) -> std::path::PathBuf {
    f.core.open_project(f.project).await.unwrap().root
}

fn events(rx: &mut tokio::sync::broadcast::Receiver<Event>) -> Vec<Event> {
    let mut out = Vec::new();
    while let Ok(e) = rx.try_recv() {
        out.push(e);
    }
    out
}

#[tokio::test]
async fn approved_parts_are_locked_for_an_agent_and_never_for_a_person() {
    let dir = tempfile::tempdir().unwrap();
    let (f, doc) = approved(dir.path()).await;
    let mut rx = f.core.subscribe();
    let report = f.core.production_locks(f.project, &doc, m()).await.unwrap();
    assert_eq!(
        (report.locked, report.unlocked, report.open, report.work),
        (4, 0, 0, AggregateState::Locked)
    );
    assert_eq!(report.parts[0].approved_by.as_deref(), Some("pruefer"));

    let a = agent("claude");
    // Every writing path refuses, with a code and ids only.
    let e = f
        .core
        .audiobook_select(f.project, "s1", 1, true, &a)
        .await
        .unwrap_err();
    assert_eq!(
        (e.code(), e.class()),
        ("approved_locked".into(), ErrorClass::InvalidInput)
    );
    assert!(matches!(&e, CoreError::ApprovedLocked { parts, count: 1 } if parts == &["s1"]));
    assert!(!e.to_string().contains("Satz"));
    for r in [
        f.core.audiobook_reject(f.project, "s2", 1, &a).await,
        f.core
            .audiobook_rate(f.project, "s2", 1, rating(Verdict::Reject), &a)
            .await,
    ] {
        assert_eq!(r.unwrap_err().code(), "approved_locked");
    }
    // Releasing stays with a person, so "unlock, change, release again" is not possible.
    for e in [
        f.core
            .audiobook_approve(f.project, "s1", 1, &a)
            .await
            .unwrap_err(),
        f.core
            .audiobook_rate(f.project, "s1", 1, rating(Verdict::Approve), &a)
            .await
            .unwrap_err(),
        f.core
            .production_approve(f.project, &doc, m(), ApproveScope::All, &a)
            .await
            .unwrap_err(),
    ] {
        assert_eq!(e.code(), "approve_requires_human");
        assert_eq!(e.class(), ErrorClass::InvalidInput);
    }

    // Rendering a corrected book: nothing of the approved parts is touched.
    let doc2 = book("Der dritte Satz wurde korrigiert.");
    let calls = f.calls.load(Ordering::SeqCst);
    let out = f
        .core
        .audiobook_render::<NoAsr>(f.project, &doc2, &agent_request("claude"), None)
        .await
        .unwrap();
    assert_eq!(out.skipped_locked.len(), 4);
    assert!(out.report.unwrap().rendered.is_empty());
    assert_eq!(f.calls.load(Ordering::SeqCst), calls);
    // The bypass the render request offers is refused for locked parts.
    let mut req = agent_request("claude");
    req.run.allow_replace = BTreeSet::from(["s3".to_owned()]);
    let e = f
        .core
        .audiobook_render::<NoAsr>(f.project, &doc2, &req, None)
        .await
        .unwrap_err();
    assert_eq!(e.code(), "approved_locked");
    let mut req = agent_request("claude");
    req.run.rerender = BTreeSet::from(["s1".to_owned()]);
    assert_eq!(
        f.core
            .audiobook_render::<NoAsr>(f.project, &doc, &req, None)
            .await
            .unwrap_err()
            .code(),
        "approved_locked"
    );
    assert_eq!(f.calls.load(Ordering::SeqCst), calls);

    // The attempts are published and logged.
    let seen = events(&mut rx);
    assert!(
        seen.iter().any(|e| matches!(e, Event::ApprovedChangeBlocked { count: 4, by, .. } if by == "agent:claude")),
        "{seen:?}"
    );
    let audit = f.core.production_audit(f.project).await.unwrap();
    assert!(audit.iter().all(|e| e.action == AuditAction::Blocked));
    assert!(audit.len() >= 5);

    // A person is never locked: replace the selection of an approved part, render over it.
    f.core
        .audiobook_select(f.project, "s1", 1, true, &human())
        .await
        .unwrap();
    f.core
        .audiobook_reject(f.project, "s4", 1, &human())
        .await
        .unwrap();
    let mut req = human_request();
    req.run.allow_replace = BTreeSet::from(["s3".to_owned()]);
    let out = f
        .core
        .audiobook_render::<NoAsr>(f.project, &doc2, &req, None)
        .await
        .unwrap();
    assert!(out.skipped_locked.is_empty());
    assert_eq!(out.report.unwrap().rendered.len(), 2);
}

fn rating(verdict: Verdict) -> ListeningRating {
    ListeningRating {
        pronunciation: 4,
        naturalness: 4,
        voice_consistency: 4,
        verdict,
        note: None,
    }
}

#[tokio::test]
async fn lifting_the_lock_is_an_explicit_logged_step_and_relocking_works_only_while_unchanged() {
    let dir = tempfile::tempdir().unwrap();
    let (f, doc) = approved(dir.path()).await;
    let root = root(&f).await;
    let production_before = std::fs::read(root.join("production.json")).unwrap();
    let mut rx = f.core.subscribe();
    let a = agent("claude");
    let scope = || LockScope::parse("chapter:c2").unwrap();

    // A reason is required for an agent, and it is short.
    for bad in ["", "   ", &"x".repeat(201)] {
        let e = f
            .core
            .production_unlock(f.project, &doc, m(), scope(), &a, bad)
            .await
            .unwrap_err();
        assert_eq!(e.code(), "invalid_input", "{bad:?}");
    }
    assert!(LockScope::parse("everything").is_err() && LockScope::parse("segment:").is_err());
    assert!(!root.join("locks.json").exists());

    let out = f
        .core
        .production_unlock(
            f.project,
            &doc,
            m(),
            scope(),
            &a,
            "fix the corrected sentence",
        )
        .await
        .unwrap();
    assert_eq!(out.unlocked, vec!["s3", "s4"]);
    let snapshot = out.snapshot.clone().unwrap();
    // The text state of before: document, production state, casting.
    let snap = root.join("audiobook/history").join(&snapshot);
    assert!(snap.join("document.onml").is_file());
    assert!(snap.join("production.json").is_file());
    assert!(snap.join("casting.json").is_file());
    assert_eq!(
        std::fs::read_to_string(snap.join("document.onml")).unwrap(),
        nifelheim_onml::write(&doc)
    );
    // Idempotent: nothing happens a second time, no second snapshot.
    let again = f
        .core
        .production_unlock(
            f.project,
            &doc,
            m(),
            scope(),
            &a,
            "fix the corrected sentence",
        )
        .await
        .unwrap();
    assert_eq!(
        (again.unlocked.len(), again.already.len(), again.snapshot),
        (0, 2, None)
    );

    let report = f.core.production_locks(f.project, &doc, m()).await.unwrap();
    assert_eq!(report.work, AggregateState::Partial);
    let c2 = report.chapters.iter().find(|c| c.chapter == "c2").unwrap();
    assert_eq!((c2.state, c2.unlocked), (AggregateState::Unlocked, 2));
    assert_eq!(report.parts[2].unlocked_by.as_deref(), Some("agent:claude"));
    assert_eq!(
        report.parts[2].unlocked_reason.as_deref(),
        Some("fix the corrected sentence")
    );

    // The protocol line is there, with the actor, scope, count, snapshot and reason.
    let audit = f.core.production_audit(f.project).await.unwrap();
    let line = audit.last().unwrap();
    assert_eq!(
        (
            line.action,
            line.actor.as_str(),
            line.scope.as_str(),
            line.count
        ),
        (AuditAction::Unlock, "agent:claude", "chapter:c2", 2)
    );
    assert_eq!(line.snapshot.as_deref(), Some(snapshot.as_str()));
    let raw = std::fs::read_to_string(root.join("audiobook/audit.jsonl")).unwrap();
    assert!(
        !raw.contains("Satz") && !raw.contains(dir.path().to_str().unwrap()),
        "{raw}"
    );
    assert!(events(&mut rx).iter().any(|e| matches!(
        e,
        Event::ApprovalLockChanged { state: LockChange::Unlocked, count: 2, by, scope, .. }
            if by == "agent:claude" && scope == "chapter:c2"
    )));

    // The agent changes the unlocked part; the locked ones stay as they are.
    let doc2 = book("Der dritte Satz wurde korrigiert.");
    let out = f
        .core
        .audiobook_render::<NoAsr>(f.project, &doc2, &agent_request("claude"), None)
        .await
        .unwrap();
    assert_eq!(out.skipped_locked, vec!["s1", "s2"]);
    let rendered = out.report.unwrap().rendered;
    assert_eq!(rendered.len(), 1);
    assert_eq!(
        (rendered[0].segment.as_str(), rendered[0].version),
        ("s3", 2)
    );
    let audit = f.core.production_audit(f.project).await.unwrap();
    assert!(
        audit
            .iter()
            .any(|e| e.action == AuditAction::ChangeInUnlocked && e.count == 1)
    );

    // s3 changed: its lock cannot be set again; s4 is unchanged and can.
    let report = f
        .core
        .production_locks(f.project, &doc2, m())
        .await
        .unwrap();
    let s3 = report.parts.iter().find(|p| p.segment == "s3").unwrap();
    assert_eq!((s3.state, s3.broken_unlock), (LockState::Open, true));
    let r = f
        .core
        .production_relock(f.project, &doc2, m(), scope(), &a)
        .await
        .unwrap();
    assert_eq!(
        (r.relocked.as_slice(), r.changed.as_slice()),
        (&["s4".to_owned()][..], &["s3".to_owned()][..])
    );
    let report = f
        .core
        .production_locks(f.project, &doc2, m())
        .await
        .unwrap();
    assert_eq!(report.locked, 3);
    // The new version needs the approval of a person; the agent cannot give it.
    assert_eq!(
        f.core
            .audiobook_approve(f.project, "s3", 2, &a)
            .await
            .unwrap_err()
            .code(),
        "approve_requires_human"
    );
    f.core
        .audiobook_approve(f.project, "s3", 2, &human())
        .await
        .unwrap();
    let audit = f.core.production_audit(f.project).await.unwrap();
    assert_eq!(audit.last().unwrap().action, AuditAction::Relock);
    assert!(events(&mut rx).iter().any(|e| matches!(
        e,
        Event::ApprovalLockChanged {
            state: LockChange::Locked,
            count: 1,
            ..
        }
    )));

    // A person lifts and sets again too, logged under their name, without a reason.
    let r = f
        .core
        .production_unlock(f.project, &doc2, m(), LockScope::All, &human(), "")
        .await
        .unwrap();
    assert_eq!(r.unlocked.len(), 4);
    f.core
        .production_relock(f.project, &doc2, m(), LockScope::All, &human())
        .await
        .unwrap();
    // production.json (which refuses unknown fields) was never touched by any of this.
    let production_after = std::fs::read(root.join("production.json")).unwrap();
    assert_eq!(
        production_before, production_after,
        "lifting and setting the lock never writes production.json"
    );
    assert!(
        !String::from_utf8(production_after)
            .unwrap()
            .contains("unlock")
    );
}

#[tokio::test]
async fn the_rate_limit_stops_a_flood_of_lifts_and_only_a_person_changes_it() {
    let dir = tempfile::tempdir().unwrap();
    let (f, doc) = approved(dir.path()).await;
    assert_eq!(f.core.unlock_limit().await.unwrap(), 20);
    let a = agent("a");
    let e = f.core.set_unlock_limit(2, &a).await.unwrap_err();
    assert_eq!(e.code(), "setting_requires_human");
    f.core.set_unlock_limit(2, &human()).await.unwrap();
    assert_eq!(f.core.unlock_limit().await.unwrap(), 2);

    for s in ["s1", "s2"] {
        let scope = LockScope::parse(&format!("segment:{s}")).unwrap();
        f.core
            .production_unlock(f.project, &doc, m(), scope.clone(), &a, "work")
            .await
            .unwrap();
        f.core
            .production_relock(f.project, &doc, m(), scope, &a)
            .await
            .unwrap();
    }
    let third = LockScope::parse("segment:s3").unwrap();
    let e = f
        .core
        .production_unlock(f.project, &doc, m(), third.clone(), &a, "work")
        .await
        .unwrap_err();
    assert_eq!(
        (e.code(), e.class()),
        ("unlock_rate_limited".into(), ErrorClass::ResourceExhausted)
    );
    // Nothing was unlocked by the refused call.
    assert_eq!(
        f.core
            .production_locks(f.project, &doc, m())
            .await
            .unwrap()
            .locked,
        4
    );
    // The limit counts per client; a person is not limited.
    f.core
        .production_unlock(f.project, &doc, m(), third.clone(), &agent("b"), "work")
        .await
        .unwrap();
    f.core
        .production_unlock(
            f.project,
            &doc,
            m(),
            LockScope::parse("segment:s4").unwrap(),
            &human(),
            "",
        )
        .await
        .unwrap();

    // The whole book once per hour and project, whoever asks.
    f.core.set_unlock_limit(50, &human()).await.unwrap();
    f.core
        .production_relock(f.project, &doc, m(), LockScope::All, &human())
        .await
        .unwrap();
    f.core
        .production_unlock(
            f.project,
            &doc,
            m(),
            LockScope::All,
            &agent("c"),
            "whole book",
        )
        .await
        .unwrap();
    f.core
        .production_relock(f.project, &doc, m(), LockScope::All, &agent("c"))
        .await
        .unwrap();
    let e = f
        .core
        .production_unlock(
            f.project,
            &doc,
            m(),
            LockScope::All,
            &agent("d"),
            "whole book",
        )
        .await
        .unwrap_err();
    assert!(matches!(e, CoreError::UnlockRateLimited("all")), "{e:?}");
    f.core
        .production_unlock(f.project, &doc, m(), LockScope::All, &human(), "")
        .await
        .unwrap();
}

#[tokio::test]
async fn a_protocol_or_snapshot_that_fails_stops_the_lift() {
    let dir = tempfile::tempdir().unwrap();
    let (f, doc) = approved(dir.path()).await;
    let root = root(&f).await;
    let a = agent("claude");
    let scope = || LockScope::parse("segment:s1").unwrap();
    let locked = || async {
        f.core
            .production_locks(f.project, &doc, m())
            .await
            .unwrap()
            .locked
    };

    // The protocol cannot be written.
    std::fs::create_dir_all(root.join("audiobook/audit.jsonl")).unwrap();
    assert!(
        f.core
            .production_unlock(f.project, &doc, m(), scope(), &a, "x")
            .await
            .is_err()
    );
    assert_eq!(locked().await, 4);
    assert!(!root.join("locks.json").exists());
    std::fs::remove_dir(root.join("audiobook/audit.jsonl")).unwrap();

    // No snapshot is possible.
    let history = root.join("audiobook/history");
    std::fs::remove_dir_all(&history).ok();
    std::fs::write(&history, b"not a directory").unwrap();
    assert!(
        f.core
            .production_unlock(f.project, &doc, m(), scope(), &a, "x")
            .await
            .is_err()
    );
    assert_eq!(locked().await, 4);
    assert!(!root.join("locks.json").exists());
    std::fs::remove_file(&history).unwrap();
    assert!(
        f.core
            .production_unlock(f.project, &doc, m(), scope(), &a, "x")
            .await
            .is_ok()
    );
    assert_eq!(locked().await, 3);
}

#[tokio::test]
async fn an_old_production_file_still_reads_and_the_lock_is_derived_without_a_new_file() {
    let dir = tempfile::tempdir().unwrap();
    let (f, doc) = approved(dir.path()).await;
    let root = root(&f).await;
    // Approved before this feature existed: no locks.json, production.json as it was.
    assert!(!root.join("locks.json").exists());
    assert_eq!(
        f.core
            .production_locks(f.project, &doc, m())
            .await
            .unwrap()
            .locked,
        4
    );
    // production.json refuses unknown fields: that is why the exception lives in its own file.
    let mut state: serde_json::Value =
        serde_json::from_slice(&std::fs::read(root.join("production.json")).unwrap()).unwrap();
    state["unlocks"] = serde_json::json!([]);
    let other = tempfile::tempdir().unwrap();
    std::fs::write(
        other.path().join("production.json"),
        serde_json::to_vec(&state).unwrap(),
    )
    .unwrap();
    assert!(nifelheim_audiobook::ProductionStore::open(other.path()).is_err());
    assert!(nifelheim_audiobook::ProductionStore::open(&root).is_ok());
}

#[tokio::test]
async fn changes_to_the_document_or_the_casting_by_an_agent_are_checked_against_the_locks() {
    let dir = tempfile::tempdir().unwrap();
    let (f, doc) = approved(dir.path()).await;
    let a = agent("claude");
    let doc2 = book("Der dritte Satz wurde korrigiert.");
    f.core
        .ensure_document_unlocked(f.project, &a, &doc, &doc, m())
        .await
        .unwrap();
    let e = f
        .core
        .ensure_document_unlocked(f.project, &a, &doc, &doc2, m())
        .await
        .unwrap_err();
    assert!(
        matches!(&e, CoreError::ApprovedLocked { parts, .. } if parts == &["s3"]),
        "{e:?}"
    );
    f.core
        .ensure_document_unlocked(f.project, &human(), &doc, &doc2, m())
        .await
        .unwrap();

    // Another voice for a role changes the speech of its parts.
    let casting_before = f.core.casting(f.project).await.unwrap();
    let other = voice(&f, dir.path(), "anna2", true).await;
    let e = f
        .core
        .update_casting_as(f.project, &a, &doc, m(), move |c| {
            c.set_manual(&Target::Role("anna".into()), other);
            Ok(())
        })
        .await
        .unwrap_err();
    assert!(
        matches!(&e, CoreError::ApprovedLocked { parts, count: 2 } if parts == &["s2", "s4"]),
        "{e:?}"
    );
    assert_eq!(f.core.casting(f.project).await.unwrap(), casting_before);
    // Lifted for exactly these parts, the agent may.
    for s in ["s2", "s4"] {
        f.core
            .production_unlock(
                f.project,
                &doc,
                m(),
                LockScope::parse(&format!("segment:{s}")).unwrap(),
                &a,
                "other voice",
            )
            .await
            .unwrap();
    }
    f.core
        .update_casting_as(f.project, &a, &doc, m(), move |c| {
            c.set_manual(&Target::Role("anna".into()), other);
            Ok(())
        })
        .await
        .unwrap();
}
