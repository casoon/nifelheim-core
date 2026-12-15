//! Dialog production and voice conversion in the core: the project's dialog, a
//! role change that renders only that role, an edited Markdown that renders only the edited
//! line, mixing with tracks, and the replacement workflow with its notice, the untouched source
//! and the timing report. Synthetic text, synthetic audio, a tone engine instead of a model.

mod common;

use std::{
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
};

use common::{Probe, config, install_mock_model};
use nifelheim_audio::{AudioBuffer, Samples, decode_wav, encode_wav, write_wav};
use nifelheim_core::{
    Core, CoreError,
    audiobook::{MontageOptions, RenderRequest, RunOptions},
    casting::{Mode, Target},
    convert::{RedubRequest, conversion_methods, redub_notice, write_ab},
    dialog::{DialogCode, MixdownRequest},
    voices::{ConsentInput, VoiceKind},
};
use nifelheim_domain::{
    AssetId, Capability, ErrorClass, JobId, ModelRef, ModelVariant, ProjectId, VoiceId,
};
use nifelheim_engine::{
    CancellationToken, CapabilityMatrix, Engine, EngineError, GenerateOutput, GenerateRequest,
    HealthReport, MockConfig, MockEngine, ProgressSender,
};
use nifelheim_models::CommercialStatus;
use nifelheim_quality::RetryPolicy;
use nifelheim_transcribe::{DocSegment, FakeTranscriber, TRANSCRIPT_DOC_VERSION, TranscriptDoc};

struct ToneEngine {
    inner: MockEngine,
    data_dir: std::path::PathBuf,
    calls: Arc<AtomicUsize>,
    texts: Arc<Mutex<Vec<String>>>,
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
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.texts.lock().unwrap().push(request.text.clone());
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

struct Fx {
    core: Core<ToneEngine>,
    project: ProjectId,
    calls: Arc<AtomicUsize>,
    texts: Arc<Mutex<Vec<String>>>,
}

async fn open(dir: &Path, project: Option<ProjectId>) -> Fx {
    let mut manifest = install_mock_model(dir, CommercialStatus::Allowed).await;
    manifest.capabilities.push(Capability::VoiceCloning);
    let probe = Probe::new(8_000);
    let cfg = config(dir, manifest, &probe);
    let calls: Arc<AtomicUsize> = Arc::default();
    let texts: Arc<Mutex<Vec<String>>> = Arc::default();
    let engine = ToneEngine {
        inner: MockEngine::new(MockConfig::default()),
        data_dir: dir.to_path_buf(),
        calls: calls.clone(),
        texts: texts.clone(),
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
        None => core.create_project("Dialog").await.unwrap().id,
    };
    Fx {
        core,
        project,
        calls,
        texts,
    }
}

fn model() -> ModelRef {
    ModelRef::new("mock/tts", ModelVariant::Base, "a".repeat(40)).unwrap()
}

fn tone_wav(dir: &Path, name: &str, seconds: usize) -> std::path::PathBuf {
    let rate = 24_000u32;
    let samples = (0..rate as usize * seconds)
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
            &tone_wav(dir, &format!("{name}.wav"), 6),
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

const MD: &str = "---\ntitel: Drei Stimmen\nsprache: de\n---\n\n[anna | friendly]\nGuten Morgen, Ben.\n\n[Pause: 1500ms]\n\n[ben | -3 dB]\nGuten Morgen, Anna.\n\n[clara]\nIch bin hier.\n\n[Pause: 400ms]\n\n[anna]\nDann koennen wir anfangen.\n";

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

type NoAsr = FakeTranscriber;

fn rendered(r: &nifelheim_core::audiobook::RunReport) -> Vec<&str> {
    r.rendered.iter().map(|x| x.segment.as_str()).collect()
}

async fn cast_dialog(f: &Fx, dir: &Path) -> [VoiceId; 3] {
    f.core.import_dialog_markdown(f.project, MD).await.unwrap();
    let doc = f.core.dialog(f.project).await.unwrap().to_document();
    f.core
        .set_casting_model(f.project, Some(model()))
        .await
        .unwrap();
    f.core
        .set_casting_mode(f.project, Mode::Ensemble)
        .await
        .unwrap();
    let mut ids = Vec::new();
    for role in ["anna", "ben", "clara"] {
        let v = voice(f, dir, role, true).await;
        f.core
            .assign_casting_voice(f.project, &doc, Target::Role(role.into()), v)
            .await
            .unwrap();
        ids.push(v);
    }
    ids.try_into().unwrap()
}

#[tokio::test]
async fn dialog_import_render_role_change_edit_and_mixdown() {
    let dir = tempfile::tempdir().unwrap();
    let f = open(dir.path(), None).await;
    let [_, ben, _] = cast_dialog(&f, dir.path()).await;

    // The import counted lines and pauses; the dialog survives a restart.
    let again = f.core.dialog(f.project).await.unwrap();
    assert_eq!(again.lines().count(), 4);
    assert_eq!(again.roles(), vec!["anna", "ben", "clara"]);

    // The plan has no findings, the export is blocked before anything is rendered.
    let plan = f
        .core
        .dialog_plan(f.project, MontageOptions::default())
        .await
        .unwrap();
    assert!(plan.ready(), "{:?}", plan.findings);
    let blocked = f
        .core
        .dialog_mixdown(f.project, MixdownRequest::default())
        .await;
    assert!(matches!(blocked, Err(CoreError::ExportBlocked(b)) if b.len() == 4));

    let r = f
        .core
        .dialog_render::<NoAsr>(f.project, &checked(), None)
        .await
        .unwrap()
        .report
        .unwrap();
    assert_eq!(r.rendered.len(), 4);
    assert!(r.review.is_empty() && r.failed.is_none());
    assert_eq!(f.calls.load(Ordering::SeqCst), 4);

    // A second run renders nothing.
    f.core
        .dialog_render::<NoAsr>(f.project, &checked(), None)
        .await
        .unwrap();
    assert_eq!(f.calls.load(Ordering::SeqCst), 4);

    // Another profile for ben: exactly ben's line is rendered again (`AT-06`, `DIA-02`).
    let doc = f.core.dialog(f.project).await.unwrap().to_document();
    let other = voice(&f, dir.path(), "ben2", true).await;
    assert_ne!(other, ben);
    f.core
        .assign_casting_voice(f.project, &doc, Target::Role("ben".into()), other)
        .await
        .unwrap();
    let r = f
        .core
        .dialog_render::<NoAsr>(f.project, &checked(), None)
        .await
        .unwrap()
        .report
        .unwrap();
    assert_eq!(rendered(&r), vec!["d0002"]);
    assert_eq!(f.calls.load(Ordering::SeqCst), 5);

    // Edited Markdown: one text changed, one volume changed, one pause longer.
    let edited = MD
        .replace("Ich bin hier.", "Ich bin gleich da.")
        .replace("[ben | -3 dB]", "[ben | 2 dB]")
        .replace("[Pause: 400ms]", "[Pause: 900ms]");
    let imp = f
        .core
        .import_dialog_markdown(f.project, &edited)
        .await
        .unwrap();
    assert_eq!(
        (
            imp.lines,
            imp.pauses,
            imp.kept_ids,
            imp.new_ids,
            imp.removed
        ),
        (4, 2, 3, 1, 1)
    );
    let r = f
        .core
        .dialog_render::<NoAsr>(f.project, &checked(), None)
        .await
        .unwrap()
        .report
        .unwrap();
    assert_eq!(rendered(&r), vec!["d0005"], "only the edited line");
    assert_eq!(f.calls.load(Ordering::SeqCst), 6);
    let spoken = f.texts.lock().unwrap().last().cloned().unwrap();
    assert_eq!(spoken, "Ich bin gleich da.");

    // Mix with tracks: gate, files, one time base, no text in the report.
    let rep = f
        .core
        .dialog_mixdown(
            f.project,
            MixdownRequest {
                tracks: true,
                ..MixdownRequest::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(rep.clipped_samples, 0);
    let root = f.core.open_project(f.project).await.unwrap().root;
    let out = root.join("exports/dialog");
    let frames = |name: &str| {
        decode_wav(&std::fs::read(out.join(name)).unwrap())
            .unwrap()
            .frames()
    };
    let mix_frames = frames("mix.wav");
    assert_eq!(mix_frames, rep.frames);
    for role in ["anna", "ben", "clara"] {
        assert_eq!(frames(&format!("{role}.wav")), mix_frames, "{role}");
    }
    assert_eq!(rep.files.len(), 4);
    let json = std::fs::read_to_string(out.join("dialog-report.json")).unwrap();
    assert!(!json.contains("Guten Morgen") && !json.contains("gleich da"));
    assert!(
        rep.placements
            .windows(2)
            .all(|w| w[0].start_frame + w[0].frames <= w[1].start_frame)
    );
    // The 900 ms pause sits between the edited line (d0005) and d0004, the 1500 ms one after d0001.
    let at = |id: &str| {
        rep.placements
            .iter()
            .find(|p| p.segment == id)
            .unwrap()
            .clone()
    };
    assert_eq!(
        at("d0002").start_frame - (at("d0001").start_frame + at("d0001").frames),
        36_000
    );
    assert_eq!(
        at("d0004").start_frame - (at("d0005").start_frame + at("d0005").frames),
        21_600
    );
}

#[tokio::test]
async fn invalid_markdown_changes_nothing_and_names_only_a_code() {
    let dir = tempfile::tempdir().unwrap();
    let f = open(dir.path(), None).await;
    f.core.import_dialog_markdown(f.project, MD).await.unwrap();
    let before = f.core.dialog_markdown(f.project).await.unwrap();
    let e = f
        .core
        .import_dialog_markdown(f.project, "[anna | loud]\nText\n")
        .await
        .unwrap_err();
    assert!(
        matches!(&e, CoreError::Dialog(d) if d.code == DialogCode::UnknownStyle),
        "{e}"
    );
    assert_eq!(e.class(), ErrorClass::InvalidInput);
    assert!(!e.to_string().contains("Text"));
    let e = f
        .core
        .import_dialog_markdown(f.project, "kein Kopf\n")
        .await
        .unwrap_err();
    assert!(matches!(&e, CoreError::Dialog(d) if d.line == Some(1)));
    assert_eq!(f.core.dialog_markdown(f.project).await.unwrap(), before);
}

fn transcript(duration_ms: u64) -> TranscriptDoc {
    let seg = |s, e, t: &str| DocSegment {
        start_ms: s,
        end_ms: e,
        text: t.into(),
        speaker: None,
    };
    TranscriptDoc {
        version: TRANSCRIPT_DOC_VERSION,
        revision: 3,
        duration_ms,
        detected_language: "de".into(),
        language_override: None,
        segments: vec![
            seg(500, 1_700, "Der erste Satz."),
            seg(2_500, 3_500, "Und ein langer zweiter Satz folgt hier."),
            seg(5_000, 5_800, "Ende."),
        ],
    }
}

fn redub_request(dir: &Path, source: &Path, voice: VoiceId, accept: bool) -> RedubRequest {
    RedubRequest {
        source: source.to_owned(),
        transcript: transcript(6_000),
        voice,
        model: model(),
        out_dir: dir.join("out"),
        accept_notice: accept,
        trim: nifelheim_audio::TrimPolicy::NONE,
        stop: Arc::new(AtomicBool::new(false)),
    }
}

#[tokio::test]
async fn the_replacement_workflow_needs_the_notice_keeps_the_source_and_reports_timing() {
    let dir = tempfile::tempdir().unwrap();
    let f = open(dir.path(), None).await;
    let v = voice(&f, dir.path(), "ziel", true).await;
    let source = tone_wav(dir.path(), "original.wav", 6);
    let before = std::fs::read(&source).unwrap();

    // The notice comes first: nothing runs without it.
    let e = f
        .core
        .convert_redub(redub_request(dir.path(), &source, v, false))
        .await
        .unwrap_err();
    assert!(matches!(e, CoreError::NoticeRequired("timing_may_differ")));
    assert_eq!(f.calls.load(Ordering::SeqCst), 0);
    assert!(redub_notice().text.contains("Timing"));

    let rep = f
        .core
        .convert_redub(redub_request(dir.path(), &source, v, true))
        .await
        .unwrap();
    assert_eq!(f.calls.load(Ordering::SeqCst), 3);
    // VC-01: the original is byte for byte what it was.
    assert_eq!(std::fs::read(&source).unwrap(), before);
    assert!(rep.source.unchanged);
    assert_eq!(rep.source.sha256, nifelheim_project::sha256_hex(&before));

    // VC-04: per segment and in total. The mock speaks 60 ms per character.
    assert_eq!(rep.timing.segments.len(), 3);
    let t = &rep.timing.segments;
    assert_eq!(t[0].output_ms, 15 * 60);
    assert_eq!(t[0].duration_delta_ms, 15 * 60 - 1_200);
    assert_eq!(t[1].output_ms, 39 * 60);
    assert_eq!(t[1].duration_delta_ms, 39 * 60 - 1_000);
    assert_eq!(t[1].start_shift_ms, 0);
    assert_eq!(rep.timing.source_duration_ms, 6_000);
    assert_eq!(rep.timing.total_delta_ms, 0);
    assert_eq!(rep.timing.max_abs_duration_delta_ms, 1_340);
    assert_eq!(rep.method.as_str(), "redub");

    // Files and the text-free report.
    let out = dir.path().join("out");
    let wav = decode_wav(&std::fs::read(out.join("output.wav")).unwrap()).unwrap();
    assert_eq!(wav.frames(), 6 * 24_000);
    let json = std::fs::read_to_string(out.join("conversion.json")).unwrap();
    assert!(
        json.contains("\"timing_may_differ\"") && json.contains("\"noticeAcknowledged\": true")
    );
    assert!(!json.contains("erste Satz"));
    assert_eq!(f.texts.lock().unwrap()[0], "Der erste Satz.");

    // A/B at one time point: both windows from the same moment, B matched in loudness.
    let ab = write_ab(
        &source,
        &out.join("output.wav"),
        600,
        500,
        &dir.path().join("ab"),
    )
    .unwrap();
    assert_eq!(ab.window_ms, 500);
    assert!(ab.levels.a_rms_dbfs.is_some() && ab.levels.b_rms_dbfs.is_some());
    assert!(dir.path().join("ab/a.wav").is_file() && dir.path().join("ab/b.wav").is_file());
    assert_eq!(std::fs::read(&source).unwrap(), before);
}

#[tokio::test]
async fn conversion_is_refused_for_unverified_models_blocked_voices_and_mismatched_input() {
    let dir = tempfile::tempdir().unwrap();
    let f = open(dir.path(), None).await;
    let v = voice(&f, dir.path(), "ziel", true).await;
    let no_consent = voice(&f, dir.path(), "ohne", false).await;
    let source = tone_wav(dir.path(), "original.wav", 6);

    // Direct conversion: no model passed the gate.
    let e = f.core.convert_direct(&model()).unwrap_err();
    assert_eq!(e.code(), "vc_unsupported");
    assert_eq!(e.class(), ErrorClass::UnsupportedCapability);
    let methods = conversion_methods();
    assert!(methods[0].available && !methods[1].available);
    assert_eq!(methods[1].reason, Some("vc_unsupported"));

    // A voice without consent never reaches the engine.
    let e = f
        .core
        .convert_redub(redub_request(dir.path(), &source, no_consent, true))
        .await
        .unwrap_err();
    assert!(matches!(e, CoreError::VoiceBlocked(_)), "{e}");
    assert_eq!(f.calls.load(Ordering::SeqCst), 0);

    // A transcript of another recording.
    let mut req = redub_request(dir.path(), &source, v, true);
    req.transcript.duration_ms = 9_000;
    assert!(matches!(
        f.core.convert_redub(req).await,
        Err(CoreError::InvalidInput(_))
    ));
    // An invalid transcript.
    let mut req = redub_request(dir.path(), &source, v, true);
    req.transcript.segments[1].start_ms = 100;
    assert!(f.core.convert_redub(req).await.is_err());
    // Output into the source directory under the source's name is refused.
    let mut req = redub_request(dir.path(), &source, v, true);
    let named = dir.path().join("out");
    std::fs::create_dir_all(&named).unwrap();
    let clash = tone_wav(&named, "output.wav", 6);
    req.source = clash.clone();
    let before = std::fs::read(&clash).unwrap();
    assert!(f.core.convert_redub(req).await.is_err());
    assert_eq!(std::fs::read(&clash).unwrap(), before);
    assert_eq!(f.calls.load(Ordering::SeqCst), 0);

    // Stop flag: nothing is written.
    let mut req = redub_request(dir.path(), &source, v, true);
    req.out_dir = dir.path().join("stopped");
    req.stop.store(true, Ordering::SeqCst);
    let e = f.core.convert_redub(req).await.unwrap_err();
    assert_eq!(e.class(), ErrorClass::Cancelled);
    assert!(!dir.path().join("stopped/output.wav").exists());
}
