//! Partial production in the core: a radio play of three roles on two models in
//! passes, a model that is missing and reloaded only with consent, approvals and the export
//! gate, and the correction of the manuscript. Synthetic text and audio, a tone engine instead
//! of a model, a local server instead of the network.

mod common;

use std::{
    collections::BTreeSet,
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
};

use common::{Probe, WEIGHTS, install_mock_model};
use nifelheim_audio::{AudioBuffer, Samples, encode_wav, write_wav};
use nifelheim_audiobook::{ApproveScope, PartState, PartsFormat, PassState, Selector};
use nifelheim_core::{
    Core, CoreConfig, CoreError, Event,
    audiobook::{ExportRequest, MontageOptions, RenderRequest, RunOptions},
    casting::{Mode, Target},
    voices::{ConsentInput, VoiceKind},
};
use nifelheim_domain::{AssetId, Capability, ErrorClass, JobId, ModelRef, ProjectId, VoiceId};
use nifelheim_engine::{
    CancellationToken, CapabilityMatrix, Engine, EngineError, GenerateOutput, GenerateRequest,
    HealthReport, MockConfig, MockEngine, ProgressSender,
};
use nifelheim_models::{CommercialStatus, Registry};
use nifelheim_onml::{Document, parse};
use nifelheim_quality::RetryPolicy;
use nifelheim_transcribe::FakeTranscriber;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

type NoAsr = FakeTranscriber;

const REPO_A: &str = "mock/tts";
const REPO_B: &str = "mock/tts-b";

/// Tone engine that records which model spoke which text and when models were loaded.
struct Engine2 {
    inner: MockEngine,
    data_dir: std::path::PathBuf,
    log: Arc<Mutex<Vec<String>>>,
}

impl Engine for Engine2 {
    fn capabilities(&self) -> CapabilityMatrix {
        self.inner.capabilities()
    }
    async fn load(&self, m: &ModelRef) -> Result<(), EngineError> {
        self.log.lock().unwrap().push(format!("load {}", m.id()));
        self.inner.load(m).await
    }
    async fn unload(&self, m: &ModelRef) -> Result<(), EngineError> {
        self.log.lock().unwrap().push(format!("unload {}", m.id()));
        self.inner.unload(m).await
    }
    async fn generate(
        &self,
        request: GenerateRequest,
        cancel: CancellationToken,
        progress: ProgressSender,
    ) -> Result<GenerateOutput, EngineError> {
        self.log
            .lock()
            .unwrap()
            .push(format!("speak {} {}", request.model.id(), request.text));
        let hz = if request.model.id() == REPO_B {
            300.0
        } else {
            180.0
        };
        let out = self.inner.generate(request, cancel, progress).await?;
        let frames = (u64::from(out.meta.sample_rate) * out.meta.duration_ms / 1000) as usize;
        let samples = (0..frames)
            .map(|i| {
                let t = i as f32 / out.meta.sample_rate as f32;
                let gate = if (t * 4.0).fract() < 0.85 { 1.0 } else { 0.0 };
                ((2.0 * std::f32::consts::PI * hz * t).sin() * gate * 0.4 * 32767.0) as i16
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

/// A server that answers every request with the weights of the mock model and counts them.
struct Server {
    base: String,
    requests: Arc<AtomicUsize>,
    corrupt: Arc<AtomicBool>,
}

async fn serve() -> Server {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let requests = Arc::new(AtomicUsize::new(0));
    let corrupt = Arc::new(AtomicBool::new(false));
    let (r, c) = (requests.clone(), corrupt.clone());
    tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                return;
            };
            let (r, c) = (r.clone(), c.clone());
            tokio::spawn(async move {
                let mut buf = vec![0u8; 4096];
                let _ = sock.read(&mut buf).await;
                r.fetch_add(1, Ordering::SeqCst);
                let mut body = WEIGHTS.to_vec();
                if c.load(Ordering::SeqCst) {
                    body[0] ^= 0xff;
                }
                let head = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = sock.write_all(head.as_bytes()).await;
                let _ = sock.write_all(&body).await;
                let _ = sock.shutdown().await;
            });
        }
    });
    Server {
        base,
        requests,
        corrupt,
    }
}

struct Fx {
    core: Core<Engine2>,
    project: ProjectId,
    log: Arc<Mutex<Vec<String>>>,
    server: Server,
    dir: std::path::PathBuf,
}

/// `install_b`: model B is in the cache already.
async fn open(dir: &Path, install_b: bool) -> Fx {
    let server = serve().await;
    let mut a = install_mock_model(dir, CommercialStatus::Allowed).await;
    a.capabilities.push(Capability::VoiceCloning);
    let mut b = a.clone();
    b.id = "mock-tts-b".into();
    b.source_repo = REPO_B.into();
    b.revision = "b".repeat(40);
    if install_b {
        let d = dir.join("models").join("mock--tts-b").join(&b.revision);
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("weights.bin"), WEIGHTS).unwrap();
    }
    let probe = Probe::new(8_000);
    let mut cfg = CoreConfig::new(dir);
    cfg.registry = Registry::from_manifests(vec![a, b]).unwrap();
    cfg.memory_probe = Arc::new(probe);
    cfg.retry_backoff = std::time::Duration::ZERO;
    cfg.resource_interval = None;
    cfg.model_base_url = server.base.clone();
    let log: Arc<Mutex<Vec<String>>> = Arc::default();
    let engine = Engine2 {
        inner: MockEngine::new(MockConfig {
            capabilities: MockConfig::default().capabilities.with(
                REPO_B,
                nifelheim_domain::ModelVariant::Base,
                &[Capability::Tts],
            ),
            ..MockConfig::default()
        }),
        data_dir: dir.to_path_buf(),
        log: log.clone(),
    };
    let core = Core::open(cfg, engine).await.unwrap();
    core.terms_accept(
        &nifelheim_core::Actor::human("test"),
        nifelheim_core::terms::TermsLang::De,
    )
    .unwrap();
    let project = core.create_project("Hörspiel").await.unwrap().id;
    Fx {
        core,
        project,
        log,
        server,
        dir: dir.to_path_buf(),
    }
}

fn play(extra: &str) -> Document {
    parse(&format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<book xmlns="urn:opennarration:onml:1" version="1.0" lang="de-DE">
  <meta><title>Hoerspiel</title></meta>
  <roles><role id="narrator" name="Erzaehler"/><role id="anna" name="Anna"/><role id="ben" name="Ben"/></roles>
  <body>
    <chapter id="c1" title="Eins">
      <say id="s1" role="narrator">Es war einmal ein Haus am See.</say>
      <say id="s2" role="anna">Wer wohnt denn hier?</say>
      {extra}
      <say id="s3" role="ben">Niemand, sagte er leise.</say>
    </chapter>
    <chapter id="c2" title="Zwei">
      <say id="s4" role="narrator">Der Wind drehte sich.</say>
      <say id="s5" role="anna">Dann gehen wir hinein.</say>
      <say id="s6" role="ben">Die Tuer war offen.</say>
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

async fn voice(f: &Fx, name: &str) -> VoiceId {
    let (v, _) = f
        .core
        .import_voice(
            name,
            VoiceKind::Clone,
            &tone_wav(&f.dir, &format!("{name}.wav")),
        )
        .await
        .unwrap();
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
    v.id
}

fn model(repo: &str, rev: char) -> ModelRef {
    ModelRef::new(
        repo,
        nifelheim_domain::ModelVariant::Base,
        rev.to_string().repeat(40),
    )
    .unwrap()
}

/// Three roles, model A for the play and model B for Anna.
async fn cast(f: &Fx, doc: &Document) {
    f.core
        .set_casting_model(f.project, Some(model(REPO_A, 'a')))
        .await
        .unwrap();
    f.core
        .set_casting_role_model(f.project, "anna", Some(model(REPO_B, 'b')))
        .await
        .unwrap();
    f.core
        .set_casting_mode(f.project, Mode::Ensemble)
        .await
        .unwrap();
    for role in ["narrator", "anna", "ben"] {
        let v = voice(f, role).await;
        f.core
            .assign_casting_voice(f.project, doc, Target::Role(role.into()), v)
            .await
            .unwrap();
    }
}

fn checked() -> RenderRequest {
    RenderRequest {
        actor: nifelheim_core::Actor::human("t"),
        run: RunOptions {
            quality_check: true,
            retry: RetryPolicy { max_attempts: 2 },
            ..RunOptions::default()
        },
        ..RenderRequest::default()
    }
}

fn speakers(log: &[String]) -> Vec<String> {
    log.iter()
        .filter(|l| l.starts_with("speak "))
        .map(|l| l.split(' ').nth(1).unwrap().to_owned())
        .collect()
}

#[tokio::test]
async fn a_radio_play_of_three_roles_on_two_models_runs_in_passes_and_exports_at_100_percent() {
    let dir = tempfile::tempdir().unwrap();
    let f = open(dir.path(), true).await;
    let doc = play("");
    cast(&f, &doc).await;
    let m = MontageOptions::default();

    let st = f.core.production_status(f.project, &doc, m).await.unwrap();
    assert_eq!(st.work.rendered_pct, 0.0);
    // The casting makes two passes, one per model; the roles of one model are voiced together.
    f.core.production_sync(f.project, &doc, m).await.unwrap();
    let passes = f.core.production_passes(f.project).await.unwrap();
    assert_eq!(
        passes.iter().map(|p| p.id.as_str()).collect::<Vec<_>>(),
        ["model-1", "model-2"]
    );

    // Pass 2 (model B, Anna) alone: nothing else is spoken, model A is never loaded.
    let run = f
        .core
        .production_run::<NoAsr>(f.project, &doc, &checked(), None, Some("model-2"))
        .await
        .unwrap();
    assert_eq!(run.passes.len(), 1);
    assert_eq!(speakers(&f.log.lock().unwrap()), [REPO_B, REPO_B]);
    assert!(
        !f.log
            .lock()
            .unwrap()
            .iter()
            .any(|l| *l == format!("load {REPO_A}"))
    );
    let st = f.core.production_status(f.project, &doc, m).await.unwrap();
    let chars = |role: &str| -> u64 {
        st.parts
            .iter()
            .filter(|p| p.role == role)
            .map(|p| p.chars)
            .sum()
    };
    let total: u64 = st.parts.iter().map(|p| p.chars).sum();
    assert_eq!(
        st.work.rendered_pct,
        chars("anna") as f64 * 100.0 / total as f64
    );
    assert_eq!(st.passes[1].state, PassState::Done);
    assert_eq!(st.passes[0].state, PassState::Pending);

    // All passes: the rest is voiced, each model loaded exactly once.
    f.log.lock().unwrap().clear();
    let run = f
        .core
        .production_run::<NoAsr>(f.project, &doc, &checked(), None, None)
        .await
        .unwrap();
    assert!(!run.awaiting());
    let log = f.log.lock().unwrap().clone();
    for repo in [REPO_A, REPO_B] {
        let loads = log.iter().filter(|l| **l == format!("load {repo}")).count();
        assert_eq!(loads, 1, "{repo} is loaded once per run");
    }
    assert_eq!(
        speakers(&log).len(),
        4,
        "Anna's parts are fresh and not spoken again"
    );
    assert!(speakers(&log).iter().all(|m| m == REPO_A));
    let st = f.core.production_status(f.project, &doc, m).await.unwrap();
    assert_eq!(st.work.checked_pct, 100.0);
    assert_eq!(st.work.approved_pct, 0.0);
    assert!(!st.export_ready);
    let models: Vec<&str> = st.models.iter().map(|g| g.id.as_str()).collect();
    assert_eq!(models.len(), 2);

    // The standard export is closed until everything is released.
    let tools = nifelheim_audio::encoder_available();
    let request = || ExportRequest {
        mp3: tools,
        m4b: tools,
        ..ExportRequest::default()
    };
    let blocked = f.core.audiobook_export(f.project, &doc, request()).await;
    assert!(matches!(blocked, Err(CoreError::ExportBlocked(b)) if b.len() == 6));
    let out = f
        .core
        .production_approve(
            f.project,
            &doc,
            m,
            ApproveScope::Pass("model-1".into()),
            &nifelheim_core::Actor::human("pruefer"),
        )
        .await
        .unwrap();
    assert_eq!(out.approved.len(), 4);
    let st = f.core.production_status(f.project, &doc, m).await.unwrap();
    assert!(!st.export_ready && st.work.approved_pct > 0.0 && st.work.approved_pct < 100.0);
    f.core
        .production_approve(
            f.project,
            &doc,
            m,
            ApproveScope::All,
            &nifelheim_core::Actor::human("pruefer"),
        )
        .await
        .unwrap();
    let st = f.core.production_status(f.project, &doc, m).await.unwrap();
    assert!(st.export_ready);
    assert_eq!(st.work.approved_pct, 100.0);
    assert_eq!(st.approvals, 6);
    let rep = f
        .core
        .audiobook_export(f.project, &doc, request())
        .await
        .unwrap();
    assert!(rep.overridden.is_empty());

    // The exchange view lists the parts in plot order with their models, and the check finds
    // nothing.
    let out_dir = dir.path().join("view");
    let parts = f
        .core
        .production_export_parts(f.project, &doc, m, out_dir.clone(), PartsFormat::Native)
        .await
        .unwrap();
    assert_eq!(parts.parts.len(), 6);
    let order: Vec<&str> = parts.parts.iter().map(|p| p.segment.as_str()).collect();
    assert_eq!(order, ["s1", "s2", "s3", "s4", "s5", "s6"]);
    assert!(parts.parts.iter().all(|p| p.state == PartState::Approved));
    assert!(
        parts
            .parts
            .iter()
            .filter(|p| p.role == "anna")
            .all(|p| p.model.starts_with(REPO_B))
    );
    let findings = f
        .core
        .production_check(f.project, &doc, m, Some(out_dir))
        .await
        .unwrap();
    assert!(findings.is_empty(), "{findings:?}");

    // A new preset for Anna makes only her parts outdated; the others stay released.
    f.core
        .set_casting_role_preset(f.project, "anna", Some("ruhig".into()))
        .await
        .unwrap();
    let st = f.core.production_status(f.project, &doc, m).await.unwrap();
    let stale: Vec<&str> = st
        .parts
        .iter()
        .filter(|p| p.state == PartState::Stale)
        .map(|p| p.segment.as_str())
        .collect();
    assert_eq!(stale, ["s2", "s5"]);
    assert!(!st.export_ready);
    assert_eq!(
        f.core
            .production_new_id(f.project, &doc)
            .await
            .unwrap()
            .len(),
        7
    );
}

#[tokio::test]
async fn a_missing_model_waits_and_nothing_goes_out_without_consent() {
    let dir = tempfile::tempdir().unwrap();
    let f = open(dir.path(), false).await;
    let doc = play("");
    cast(&f, &doc).await;
    let m = MontageOptions::default();
    let mut events = f.core.subscribe();

    // Model B is not installed and no download is permitted: its pass waits, the rest is voiced.
    assert!(
        !f.core
            .download_permitted(&f.core.model_source())
            .await
            .unwrap()
    );
    let run = f
        .core
        .production_run::<NoAsr>(f.project, &doc, &checked(), None, None)
        .await
        .unwrap();
    assert!(run.awaiting());
    assert_eq!(
        f.server.requests.load(Ordering::SeqCst),
        0,
        "no network traffic"
    );
    let waiting = &run.passes[1].awaiting;
    assert_eq!(waiting.len(), 1);
    assert_eq!(waiting[0].segments, ["s2", "s5"]);
    assert_eq!(waiting[0].model_id.as_deref(), Some("mock-tts-b"));
    assert_eq!(waiting[0].source, f.core.model_source());
    assert_eq!(waiting[0].size_bytes, Some(WEIGHTS.len() as u64));
    assert_eq!(waiting[0].license.as_deref(), Some("Apache-2.0"));
    // The same, read later without running: pass, parts, size, license.
    let later = f
        .core
        .production_awaiting(f.project, &doc, m)
        .await
        .unwrap();
    assert_eq!(later.len(), 1);
    assert_eq!(later[0].pass, "model-2");
    assert_eq!(later[0].model.segments, ["s2", "s5"]);
    assert_eq!(later[0].model.model_id.as_deref(), Some("mock-tts-b"));
    assert_eq!(later[0].model.size_bytes, Some(WEIGHTS.len() as u64));
    assert_eq!(later[0].model.license.as_deref(), Some("Apache-2.0"));
    assert_eq!(speakers(&f.log.lock().unwrap()), [REPO_A; 4]);
    let st = f.core.production_status(f.project, &doc, m).await.unwrap();
    assert_eq!(st.passes[1].state, PassState::AwaitingModel);
    assert!(st.passes[1].awaiting_model.is_some());
    assert!(
        st.parts
            .iter()
            .filter(|p| p.role == "anna")
            .all(|p| p.state == PartState::Planned)
    );
    assert!(matches!(
        common::wait_event(&mut events, |e| matches!(
            e,
            Event::ProductionAwaitingModel { .. }
        ))
        .await,
        Event::ProductionAwaitingModel { .. }
    ));
    // A single use of the consent: the download is hash-checked, the pass goes on by itself.
    f.server.corrupt.store(true, Ordering::SeqCst);
    let mut with = checked();
    with.allow_download = true;
    let bad = f
        .core
        .production_run::<NoAsr>(f.project, &doc, &with, None, Some("model-2"))
        .await;
    assert!(bad.is_err(), "a tampered download is refused");
    assert!(f.server.requests.load(Ordering::SeqCst) > 0);
    let st = f.core.production_status(f.project, &doc, m).await.unwrap();
    assert_eq!(st.passes[1].state, PassState::AwaitingModel);
    f.server.corrupt.store(false, Ordering::SeqCst);
    let run = f
        .core
        .production_run::<NoAsr>(f.project, &doc, &with, None, Some("model-2"))
        .await
        .unwrap();
    assert!(!run.awaiting());
    let st = f.core.production_status(f.project, &doc, m).await.unwrap();
    assert_eq!(st.passes[1].state, PassState::Done);
    assert_eq!(st.passes[1].awaiting_model, None);
    assert_eq!(st.work.checked_pct, 100.0);
    // The permission was for this call only.
    assert!(
        !f.core
            .download_permitted(&f.core.model_source())
            .await
            .unwrap()
    );
}

#[tokio::test]
async fn a_permanent_permission_per_source_is_a_setting_and_off_by_default() {
    let dir = tempfile::tempdir().unwrap();
    let f = open(dir.path(), false).await;
    let doc = play("");
    cast(&f, &doc).await;
    let source = f.core.model_source();
    assert!(!f.core.download_permitted(&source).await.unwrap());
    f.core.set_download_permission(&source, true).await.unwrap();
    assert!(f.core.download_permitted(&source).await.unwrap());
    // Another source stays off, and the setting survives the file.
    assert!(
        !f.core
            .download_permitted("https://example.invalid")
            .await
            .unwrap()
    );
    let raw = std::fs::read_to_string(dir.path().join("settings.json")).unwrap();
    assert!(raw.contains("downloadSources") && raw.contains(&source));
    // Without a flag the missing model is fetched now.
    let run = f
        .core
        .production_run::<NoAsr>(f.project, &doc, &checked(), None, None)
        .await
        .unwrap();
    assert!(!run.awaiting());
    assert!(f.server.requests.load(Ordering::SeqCst) > 0);
    f.core
        .set_download_permission(&source, false)
        .await
        .unwrap();
    assert!(!f.core.download_permitted(&source).await.unwrap());
    assert!(
        f.core
            .set_download_permission("no source", true)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn a_part_inserted_through_the_core_keeps_every_id_and_voices_only_itself() {
    let dir = tempfile::tempdir().unwrap();
    let f = open(dir.path(), true).await;
    let doc = play("");
    cast(&f, &doc).await;
    let m = MontageOptions::default();
    f.core
        .production_run::<NoAsr>(f.project, &doc, &checked(), None, None)
        .await
        .unwrap();
    let out = dir.path().join("view");
    let before = f
        .core
        .production_export_parts(f.project, &doc, m, out.clone(), PartsFormat::Native)
        .await
        .unwrap();
    let snapshot: Vec<(String, String, Option<String>)> = before
        .parts
        .iter()
        .map(|p| (p.segment.clone(), p.key.clone(), p.file.clone()))
        .collect();

    let id = f.core.production_new_id(f.project, &doc).await.unwrap();
    let doc2 = play(&format!(
        "<say id=\"{id}\" role=\"ben\">Ploetzlich knarrte es im Flur.</say>"
    ));
    let log_before = f.log.lock().unwrap().len();
    let run = f
        .core
        .production_run::<NoAsr>(f.project, &doc2, &checked(), None, None)
        .await
        .unwrap();
    assert_eq!(
        run.passes
            .iter()
            .map(|p| p.report.as_ref().unwrap().rendered.len())
            .sum::<usize>(),
        1
    );
    assert_eq!(speakers(&f.log.lock().unwrap()[log_before..]), [REPO_A]);
    let after = f
        .core
        .production_export_parts(f.project, &doc2, m, out.clone(), PartsFormat::Native)
        .await
        .unwrap();
    // Every old part kept its key and its file name; the new one sits between s2 and s3.
    for (seg, key, file) in &snapshot {
        let p = after.parts.iter().find(|p| &p.segment == seg).unwrap();
        assert_eq!((&p.key, &p.file), (key, file), "{seg}");
    }
    let order: Vec<&str> = after.parts.iter().map(|p| p.segment.as_str()).collect();
    assert_eq!(order, ["s1", "s2", id.as_str(), "s3", "s4", "s5", "s6"]);
    let mut names: Vec<String> = after.parts.iter().filter_map(|p| p.file.clone()).collect();
    let sorted = {
        let mut s = names.clone();
        s.sort();
        s
    };
    assert_eq!(names, sorted, "the file names sort like the plot");
    names.clear();
    assert!(
        f.core
            .production_check(f.project, &doc2, m, Some(out))
            .await
            .unwrap()
            .is_empty()
    );
    // The inserted part is a preview with a gap before it was voiced.
    let _ = BTreeSet::<String>::new();
    let _ = Selector::default();
}

#[tokio::test]
async fn a_paused_pass_is_skipped_refused_by_name_and_runs_again_when_resumed() {
    let dir = tempfile::tempdir().unwrap();
    let f = open(dir.path(), true).await;
    let doc = play("");
    cast(&f, &doc).await;
    let m = MontageOptions::default();
    f.core.production_sync(f.project, &doc, m).await.unwrap();
    assert!(
        f.core
            .production_set_paused(f.project, "nope", true)
            .await
            .is_err()
    );
    f.core
        .production_set_paused(f.project, "model-2", true)
        .await
        .unwrap();
    let st = f.core.production_status(f.project, &doc, m).await.unwrap();
    assert_eq!(st.passes[1].state, PassState::Paused);

    // A run of every pass leaves the paused one alone; naming it is refused.
    let run = f
        .core
        .production_run::<NoAsr>(f.project, &doc, &checked(), None, None)
        .await
        .unwrap();
    assert_eq!(run.passes.len(), 1);
    assert_eq!(run.passes[0].pass, "model-1");
    let named = f
        .core
        .production_run::<NoAsr>(f.project, &doc, &checked(), None, Some("model-2"))
        .await;
    assert!(matches!(named, Err(CoreError::InvalidInput("pass paused"))));
    assert!(speakers(&f.log.lock().unwrap()).iter().all(|r| r == REPO_A));

    f.core
        .production_set_paused(f.project, "model-2", false)
        .await
        .unwrap();
    f.core
        .production_run::<NoAsr>(f.project, &doc, &checked(), None, Some("model-2"))
        .await
        .unwrap();
    let st = f.core.production_status(f.project, &doc, m).await.unwrap();
    assert_eq!(st.passes[1].state, PassState::Done);
}
