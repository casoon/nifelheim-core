//! Audiobook production in the core: plan, resumable render with the quality check, release,
//! export gate and mastering, dictionary effect, ASR transcript of a voice reference.
//! Synthetic text, synthetic audio, a tone engine instead of a model.

mod common;

use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
};

use common::{Probe, config, install_mock_model};
use nifelheim_audio::{AudioBuffer, Samples, encode_wav, write_wav};
use nifelheim_core::{
    Core, CoreError,
    audiobook::{ExportRequest, MontageOptions, RenderRequest, RunOptions},
    casting::{Mode, Target},
    voices::{ConsentInput, TranscriptSource, VoiceKind},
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

struct Fx {
    core: Core<ToneEngine>,
    project: ProjectId,
    calls: Arc<AtomicUsize>,
    fail_on: Arc<AtomicUsize>,
    texts: Arc<Mutex<Vec<String>>>,
    requests: Arc<Mutex<Vec<GenerateRequest>>>,
}

async fn open(dir: &Path, project: Option<ProjectId>) -> Fx {
    open_with(dir, project, false).await
}

/// `style_prompt`: the model takes an inline style cue (manifest and mock engine).
async fn open_with(dir: &Path, project: Option<ProjectId>, style_prompt: bool) -> Fx {
    let mut manifest = install_mock_model(dir, CommercialStatus::Allowed).await;
    manifest.capabilities.push(Capability::VoiceCloning);
    let mut mock = MockConfig::default();
    if style_prompt {
        manifest.capabilities.push(Capability::StylePrompt);
        mock.capabilities = CapabilityMatrix::new().with(
            "mock/tts",
            nifelheim_domain::ModelVariant::Base,
            &[Capability::Tts, Capability::StylePrompt],
        );
    }
    let probe = Probe::new(8_000);
    let cfg = config(dir, manifest, &probe);
    let calls: Arc<AtomicUsize> = Arc::default();
    let fail_on: Arc<AtomicUsize> = Arc::default();
    let texts: Arc<Mutex<Vec<String>>> = Arc::default();
    let requests: Arc<Mutex<Vec<GenerateRequest>>> = Arc::default();
    let engine = ToneEngine {
        inner: MockEngine::new(mock),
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

fn export_request() -> ExportRequest {
    // Chapter MP3s and the M4B need ffmpeg; the master WAV does not.
    let tools = nifelheim_audio::encoder_available();
    ExportRequest {
        mp3: tools,
        m4b: tools,
        ..ExportRequest::default()
    }
}

#[tokio::test]
async fn render_check_export_and_a_corrected_sentence_renders_one_segment() {
    let dir = tempfile::tempdir().unwrap();
    let f = open(dir.path(), None).await;
    let doc = book("Der dritte Satz kommt nun.");
    let (n, a) = (
        voice(&f, dir.path(), "erzaehler", true).await,
        voice(&f, dir.path(), "anna", true).await,
    );
    cast(&f, &doc, n, a).await;

    let out = f
        .core
        .audiobook_render::<NoAsr>(f.project, &doc, &checked(), None)
        .await
        .unwrap();
    let report = out.report.unwrap();
    assert_eq!(
        (report.rendered.len(), f.calls.load(Ordering::SeqCst)),
        (4, 4)
    );
    assert!(report.review.is_empty() && report.failed.is_none());
    // The engine was asked for the spoken text of each segment and nothing else.
    assert_eq!(f.texts.lock().unwrap().len(), 4);

    let status = f
        .core
        .audiobook_status(f.project, &doc, MontageOptions::default())
        .await
        .unwrap();
    // Checked is not enough for the standard export: every part must be released.
    assert_eq!(status.blockers.len(), 4);
    assert!(
        status
            .blockers
            .iter()
            .all(|b| b.code.as_str() == "not_approved")
    );
    assert!(matches!(
        f.core.audiobook_export(f.project, &doc, export_request()).await,
        Err(CoreError::ExportBlocked(b)) if b.len() == 4
    ));
    for s in status.segments.iter().map(|s| s.segment.clone()) {
        f.core
            .audiobook_approve(f.project, &s, 1, &nifelheim_core::Actor::human("t"))
            .await
            .unwrap();
    }

    // Export: master WAV at the loudness target, chapter marks, report on disk.
    let rep = f
        .core
        .audiobook_export(f.project, &doc, export_request())
        .await
        .unwrap();
    assert!(rep.loudness.within_target, "{:?}", rep.loudness);
    assert!((rep.loudness.after.integrated_lufs.unwrap() + 18.0).abs() <= 1.0);
    assert_eq!(rep.chapters.len(), 2);
    // The output rate is the standard 48 kHz, not the rate of the first segment; the converted
    // segments are listed (the fake engine delivers 24 kHz).
    assert_eq!(rep.sample_rate, 48_000);
    assert!(!rep.resampled_segments.is_empty());
    let other = f
        .core
        .audiobook_export(
            f.project,
            &doc,
            ExportRequest {
                name: "cd".into(),
                sample_rate: 44_100,
                ..export_request()
            },
        )
        .await
        .unwrap();
    assert_eq!(other.sample_rate, 44_100);
    assert!((other.chapters[1].end_ms as i64 - rep.chapters[1].end_ms as i64).abs() <= 2);
    assert!(matches!(
        f.core
            .audiobook_export(
                f.project,
                &doc,
                ExportRequest {
                    sample_rate: 32_000,
                    ..export_request()
                },
            )
            .await,
        Err(CoreError::InvalidInput(_))
    ));
    assert_eq!(rep.chapters[0].start_ms, 0);
    assert_eq!(rep.chapters[1].start_ms, rep.chapters[0].end_ms);
    assert!(rep.files.iter().any(|f| f.kind == "wav"));
    let project_dir = f.core.open_project(f.project).await.unwrap().root;
    assert!(project_dir.join("exports/export/master.wav").is_file());
    assert!(
        project_dir
            .join("exports/export/export-report.json")
            .is_file()
    );
    assert!(rep.overridden.is_empty());

    // Correct one sentence: exactly one segment is held, then rendered with permission.
    let approved: Vec<String> = status.segments.iter().map(|s| s.segment.clone()).collect();
    for s in &approved {
        f.core
            .audiobook_approve(f.project, s, 1, &nifelheim_core::Actor::human("t"))
            .await
            .unwrap();
    }
    let doc2 = book("Der dritte Satz wurde korrigiert.");
    let held = f
        .core
        .audiobook_render::<NoAsr>(f.project, &doc2, &checked(), None)
        .await
        .unwrap()
        .report
        .unwrap();
    assert_eq!(held.held, vec!["s3"]);
    assert_eq!(f.calls.load(Ordering::SeqCst), 4);
    let blocked = f
        .core
        .audiobook_export(f.project, &doc2, export_request())
        .await;
    assert!(
        matches!(blocked, Err(CoreError::ExportBlocked(b)) if b.len() == 1 && b[0].segment == "s3")
    );

    let mut req = checked();
    req.run.allow_replace = BTreeSet::from(["s3".to_owned()]);
    let r = f
        .core
        .audiobook_render::<NoAsr>(f.project, &doc2, &req, None)
        .await
        .unwrap()
        .report
        .unwrap();
    assert_eq!((r.rendered.len(), f.calls.load(Ordering::SeqCst)), (1, 5));
    let st = f
        .core
        .audiobook_status(f.project, &doc2, MontageOptions::default())
        .await
        .unwrap();
    // The new version of s3 is checked, not yet released.
    assert_eq!(st.blockers.len(), 1);
    assert_eq!(st.blockers[0].code.as_str(), "not_approved");
    f.core
        .audiobook_approve(f.project, "s3", 2, &nifelheim_core::Actor::human("t"))
        .await
        .unwrap();
    let st = f
        .core
        .audiobook_status(f.project, &doc2, MontageOptions::default())
        .await
        .unwrap();
    assert!(st.blockers.is_empty());
    // The other segments are untouched: still version 1.
    for s in st.segments.iter().filter(|s| s.segment != "s3") {
        assert_eq!((s.selected, s.versions), (Some(1), 1), "{}", s.segment);
    }
}

/// The export writes `timemap.json` (ADR 0018): segments, pauses and chapters in master frames,
/// bound to the master by its PCM hash; the check catches a changed master or map.
#[tokio::test]
async fn the_export_writes_a_timemap_that_matches_the_master() {
    let dir = tempfile::tempdir().unwrap();
    let f = open(dir.path(), None).await;
    let doc = book("Der dritte Satz kommt nun.");
    let (n, a) = (
        voice(&f, dir.path(), "erzaehler", true).await,
        voice(&f, dir.path(), "anna", true).await,
    );
    cast(&f, &doc, n, a).await;
    f.core
        .audiobook_render::<NoAsr>(f.project, &doc, &checked(), None)
        .await
        .unwrap();
    for s in ["s1", "s2", "s3", "s4"] {
        f.core
            .audiobook_approve(f.project, s, 1, &nifelheim_core::Actor::human("t"))
            .await
            .unwrap();
    }
    // Without encoders the outputs list is empty, so two exports are byte-identical.
    let wav_only = |name: &str| ExportRequest {
        name: name.to_owned(),
        mp3: false,
        m4b: false,
        ..ExportRequest::default()
    };
    let rep = f
        .core
        .audiobook_export(f.project, &doc, wav_only("one"))
        .await
        .unwrap();
    f.core
        .audiobook_export(f.project, &doc, wav_only("two"))
        .await
        .unwrap();
    let root = f.core.open_project(f.project).await.unwrap().root;
    let path = root.join("exports/one/timemap.json");
    let bytes = std::fs::read(&path).unwrap();
    assert_eq!(
        bytes,
        std::fs::read(root.join("exports/two/timemap.json")).unwrap()
    );
    assert!(rep.files.iter().any(|x| x.kind == "timemap"));

    let map = nifelheim_audiobook::Timemap::from_json(&bytes).unwrap();
    assert!(map.check().is_empty(), "{:?}", map.check());
    // Frames and hash agree with the master decoded in memory.
    let master =
        nifelheim_audio::decode_wav(&std::fs::read(root.join("exports/one/master.wav")).unwrap())
            .unwrap();
    assert_eq!(map.master.frames, master.frames());
    assert_eq!(map.master.pcm_sha256, master.pcm_sha256());
    assert_eq!((map.master.sample_rate, map.master.channels), (48_000, 1));
    // The peak envelope is the one of the master: right length, same values as in memory.
    let peaks = map.peaks.as_ref().expect("export writes peaks");
    assert_eq!((peaks.window_ms, peaks.sample_rate), (50, 48_000));
    assert_eq!(peaks.values, nifelheim_audio::peak_envelope(&master));
    assert_eq!(
        peaks.values.len() as u64,
        nifelheim_audio::peak_window_count(master.frames(), 48_000)
    );
    // The chapters are those of the report (milliseconds) and adjacent.
    assert_eq!(map.chapters.len(), 2);
    for (c, r) in map.chapters.iter().zip(&rep.chapters) {
        assert_eq!(
            (c.id.as_str(), c.start_ms, c.end_ms),
            (r.chapter.as_str(), r.start_ms, r.end_ms)
        );
    }
    assert_eq!(map.chapters[1].start_frame, map.chapters[0].end_frame);
    assert_eq!(map.chapters[1].end_frame, map.master.frames);
    // Four speech items in plot order, the 400 ms pause after s1 is 9600 frames, the gap after
    // chapter 1 is 1500 ms = 36 000 frames; nothing follows chapter 2.
    use nifelheim_audiobook::{Item, SilenceKind};
    let speech: Vec<&str> = map
        .items
        .iter()
        .filter_map(|i| match i {
            Item::Speech { id, .. } => Some(id.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(speech, ["s1", "s2", "s3", "s4"]);
    let silences: Vec<_> = map
        .items
        .iter()
        .filter_map(|i| match i {
            Item::Silence {
                reason,
                after,
                start_frame,
                end_frame,
                ..
            } => Some((*reason, after.clone(), end_frame - start_frame)),
            _ => None,
        })
        .collect();
    assert_eq!(
        silences,
        [
            (SilenceKind::Pause, Some("s1".to_owned()), 19_200),
            (SilenceKind::ChapterGap, None, 72_000),
        ]
    );

    // The check agrees; a changed master or a changed map is found.
    let ok = f
        .core
        .audiobook_timemap_verify(f.project, "one")
        .await
        .unwrap();
    assert!(ok.findings.is_empty(), "{:?}", ok.findings);
    assert_eq!((ok.chapters, ok.items), (2, 6));
    // A changed envelope value is found (`peaks_differ`), the rest of the map still agrees.
    let one_path = root.join("exports/one/timemap.json");
    let original = std::fs::read_to_string(&one_path).unwrap();
    let mut tampered = map.clone();
    let p = tampered.peaks.as_mut().unwrap();
    p.values[0] = if p.values[0] >= 128 {
        p.values[0] - 40
    } else {
        p.values[0] + 40
    };
    std::fs::write(&one_path, tampered.to_canonical_json()).unwrap();
    let bad = f
        .core
        .audiobook_timemap_verify(f.project, "one")
        .await
        .unwrap();
    assert_eq!(
        bad.findings.iter().map(|x| x.code).collect::<Vec<_>>(),
        ["peaks_differ"]
    );
    std::fs::write(&one_path, original).unwrap();
    let mut broken = std::fs::read(root.join("exports/two/master.wav")).unwrap();
    let last = broken.len() - 2;
    broken[last] ^= 0x40;
    std::fs::write(root.join("exports/two/master.wav"), &broken).unwrap();
    let bad = f
        .core
        .audiobook_timemap_verify(f.project, "two")
        .await
        .unwrap();
    assert_eq!(
        bad.findings.iter().map(|x| x.code).collect::<Vec<_>>(),
        ["master_hash_differs"]
    );
    let start = silences_start(&map);
    let text = String::from_utf8(bytes).unwrap().replacen(
        &format!("\"startFrame\": {start}"),
        &format!("\"startFrame\": {}", start + 1),
        1,
    );
    std::fs::write(&path, text).unwrap();
    let bad = f
        .core
        .audiobook_timemap_verify(f.project, "one")
        .await
        .unwrap();
    assert!(!bad.findings.is_empty());
    assert!(
        f.core
            .audiobook_timemap_verify(f.project, "../x")
            .await
            .is_err()
    );
}

/// Stage 2 of ADR 0018 on synthetic audio: M4A and M4B carry chapter marks, the delay of each
/// encoded file is measured and the map checks it again, and two exports of the same input give
/// the same map and the same master (PCM hash). Needs ffmpeg and ffprobe.
#[tokio::test]
async fn encoded_outputs_are_measured_carry_chapters_and_export_reproducibly() {
    let have = |tool: &str| {
        std::process::Command::new(tool)
            .arg("-version")
            .output()
            .is_ok_and(|o| o.status.success())
    };
    if !have("ffmpeg") || !have("ffprobe") {
        eprintln!("skipped: ffmpeg/ffprobe not installed");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let f = open(dir.path(), None).await;
    let doc = book("Der dritte Satz kommt nun.");
    let (n, a) = (
        voice(&f, dir.path(), "erzaehler", true).await,
        voice(&f, dir.path(), "anna", true).await,
    );
    cast(&f, &doc, n, a).await;
    f.core
        .audiobook_render::<NoAsr>(f.project, &doc, &checked(), None)
        .await
        .unwrap();
    for s in ["s1", "s2", "s3", "s4"] {
        f.core
            .audiobook_approve(f.project, s, 1, &nifelheim_core::Actor::human("t"))
            .await
            .unwrap();
    }
    let request = |name: &str| ExportRequest {
        name: name.to_owned(),
        mp3: false,
        m4b: true,
        m4a: true,
        flac: true,
        ..ExportRequest::default()
    };
    let rep = f
        .core
        .audiobook_export(f.project, &doc, request("one"))
        .await
        .unwrap();
    f.core
        .audiobook_export(f.project, &doc, request("two"))
        .await
        .unwrap();
    let root = f.core.open_project(f.project).await.unwrap().root;
    let read = |name: &str| {
        nifelheim_audiobook::Timemap::from_json(
            &std::fs::read(root.join(format!("exports/{name}/timemap.json"))).unwrap(),
        )
        .unwrap()
    };
    let map = read("one");
    assert_eq!(map.outputs.len(), 3);
    for o in &map.outputs {
        assert!(o.encoder.bitexact, "{}", o.file);
        assert_eq!(o.encoder.delay_source, "measured", "{}", o.file);
        eprintln!(
            "{}: rate {} delay {:?}",
            o.file, o.sample_rate, o.encoder.delay_frames
        );
    }
    let delay = |kind: &str| {
        map.outputs
            .iter()
            .find(|o| o.kind == kind)
            .unwrap()
            .encoder
            .delay_frames
    };
    assert_eq!(delay("flac"), Some(0));
    assert!(delay("m4a").is_some_and(|d| d > 0));
    assert!(delay("m4b").is_some_and(|d| d > 0));

    // Chapter marks in M4A and M4B agree with the report.
    for file in ["book.m4a", "book.m4b"] {
        let out = std::process::Command::new("ffprobe")
            .args(["-v", "error", "-print_format", "json", "-show_chapters"])
            .arg(root.join("exports/one").join(file))
            .output()
            .unwrap();
        let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        let marks = v["chapters"].as_array().unwrap();
        assert_eq!(marks.len(), rep.chapters.len(), "{file}");
        for (m, c) in marks.iter().zip(&rep.chapters) {
            let start =
                (m["start_time"].as_str().unwrap().parse::<f64>().unwrap() * 1000.0).round() as u64;
            assert_eq!(start, c.start_ms, "{file}");
            assert_eq!(m["tags"]["title"], c.title.as_str(), "{file}");
        }
    }

    // Reproducible: same map bytes (so same master hash and same output hashes) twice.
    let (one, two) = (read("one"), read("two"));
    assert_eq!(one.master.pcm_sha256, two.master.pcm_sha256);
    assert_eq!(
        std::fs::read(root.join("exports/one/timemap.json")).unwrap(),
        std::fs::read(root.join("exports/two/timemap.json")).unwrap()
    );

    // The check measures again and agrees; a wrong delay in the map is found.
    let ok = f
        .core
        .audiobook_timemap_verify(f.project, "one")
        .await
        .unwrap();
    assert!(ok.findings.is_empty(), "{:?}", ok.findings);
    let path = root.join("exports/one/timemap.json");
    let text = std::fs::read_to_string(&path).unwrap();
    let d = delay("m4a").unwrap();
    std::fs::write(
        &path,
        text.replacen(
            &format!("\"delayFrames\": {d}"),
            &format!("\"delayFrames\": {}", d + 1),
            1,
        ),
    )
    .unwrap();
    let bad = f
        .core
        .audiobook_timemap_verify(f.project, "one")
        .await
        .unwrap();
    assert_eq!(
        bad.findings.iter().map(|x| x.code).collect::<Vec<_>>(),
        ["output_delay_differs"]
    );
}

fn silences_start(map: &nifelheim_audiobook::Timemap) -> u64 {
    map.items
        .iter()
        .find_map(|i| match i {
            nifelheim_audiobook::Item::Silence { start_frame, .. } => Some(*start_frame),
            _ => None,
        })
        .unwrap()
}

/// The audiobook render hands each segment's voice (reference audio and transcript) to the engine.
#[tokio::test]
async fn the_render_carries_the_cast_voice_reference_to_the_engine() {
    let dir = tempfile::tempdir().unwrap();
    let f = open(dir.path(), None).await;
    let doc = book("Der dritte Satz kommt nun.");
    let (n, a) = (
        voice(&f, dir.path(), "erzaehler", true).await,
        voice(&f, dir.path(), "anna", true).await,
    );
    let narrator = f.core.get_voice(n).await.unwrap();
    f.core
        .set_voice_transcript(
            n,
            narrator.references[0].id,
            Some("Referenztext Erzaehler".into()),
            TranscriptSource::Manual,
        )
        .await
        .unwrap();
    cast(&f, &doc, n, a).await;
    f.core
        .audiobook_render::<NoAsr>(f.project, &doc, &checked(), None)
        .await
        .unwrap();

    let requests = f.requests.lock().unwrap().clone();
    assert_eq!(requests.len(), 4);
    let anna = f.core.get_voice(a).await.unwrap();
    let narrator_rel = format!("voices/{n}/{}", narrator.references[0].file.as_str());
    let anna_rel = format!("voices/{a}/{}", anna.references[0].file.as_str());
    let (mut with_narrator, mut with_anna) = (0, 0);
    for r in &requests {
        assert_eq!(r.voice_design_prompt, None);
        let path = r.reference_audio_path.as_ref().unwrap().as_str();
        assert!(dir.path().join(path).is_file());
        if path == narrator_rel {
            with_narrator += 1;
            assert_eq!(r.reference_text.as_deref(), Some("Referenztext Erzaehler"));
        } else {
            assert_eq!(path, anna_rel);
            with_anna += 1;
        }
    }
    assert!(with_narrator > 0 && with_anna > 0);
}

/// A book whose narrator speaks in a work-specific style that extends `base`, and whose second
/// role uses a custom style that extends nothing.
fn styled_book(base: &str, intensity: &str) -> Document {
    parse(&format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<book xmlns="urn:opennarration:onml:1" version="1.0" lang="de-DE">
  <meta><title>Probebuch</title><author>Test Autor</author></meta>
  <roles><role id="narrator" name="Erzaehler"/><role id="anna" name="Anna"/></roles>
  <styles><style id="my-narrator" extends="{base}"/><style id="my-plain"/></styles>
  <body>
    <chapter id="c1" title="Eins">
      <say id="s1" role="narrator" style="my-narrator" {intensity}>Der erste Satz des Buchs.</say>
      <say id="s2" role="anna" style="my-plain">Und der zweite Satz.</say>
      <say id="s3" role="narrator">Ein dritter Satz folgt.</say>
    </chapter>
  </body>
</book>"#
    ))
    .unwrap()
}

/// A model with an inline style cue is given the standard style a work's style extends and the
/// intensity; a style without a standard base and a model without the capability get none.
#[tokio::test]
async fn the_render_hands_the_resolved_standard_style_to_a_style_prompt_model_only() {
    let with = tempfile::tempdir().unwrap();
    let f = open_with(with.path(), None, true).await;
    let doc = styled_book("whispered", r#"intensity="0.8""#);
    let (n, a) = (
        voice(&f, with.path(), "erzaehler", true).await,
        voice(&f, with.path(), "anna", true).await,
    );
    cast(&f, &doc, n, a).await;
    f.core
        .audiobook_render::<NoAsr>(f.project, &doc, &checked(), None)
        .await
        .unwrap();
    let cues: Vec<(String, Option<String>, Option<f64>)> = f
        .requests
        .lock()
        .unwrap()
        .iter()
        .map(|r| (r.text.clone(), r.style.clone(), r.style_intensity))
        .collect();
    let of = |text: &str| cues.iter().find(|c| c.0.starts_with(text)).unwrap();
    // The work's own name never reaches the model: its standard base does.
    assert_eq!(of("Der erste").1.as_deref(), Some("whispered"));
    assert_eq!(of("Der erste").2, Some(0.8));
    // No standard base: no cue. An unstyled segment gets the style the role resolves to.
    assert_eq!(of("Und der zweite").1, None);
    assert_eq!(of("Und der zweite").2, None);
    assert_eq!(of("Ein dritter").1.as_deref(), Some("narrative"));

    let without = tempfile::tempdir().unwrap();
    let g = open(without.path(), None).await;
    let doc = styled_book("friendly", "");
    let (n, a) = (
        voice(&g, without.path(), "erzaehler", true).await,
        voice(&g, without.path(), "anna", true).await,
    );
    cast(&g, &doc, n, a).await;
    g.core
        .audiobook_render::<NoAsr>(g.project, &doc, &checked(), None)
        .await
        .unwrap();
    let requests = g.requests.lock().unwrap().clone();
    assert_eq!(requests.len(), 3);
    assert!(
        requests
            .iter()
            .all(|r| r.style.is_none() && r.style_intensity.is_none())
    );
}

#[tokio::test]
async fn the_export_override_is_logged_and_the_gate_blocks_otherwise() {
    let dir = tempfile::tempdir().unwrap();
    let f = open(dir.path(), None).await;
    let doc = book("Der dritte Satz kommt nun.");
    let (n, a) = (
        voice(&f, dir.path(), "erzaehler", true).await,
        voice(&f, dir.path(), "anna", true).await,
    );
    cast(&f, &doc, n, a).await;
    // Rendered without the quality check: everything is unchecked.
    f.core
        .audiobook_render::<NoAsr>(f.project, &doc, &RenderRequest::default(), None)
        .await
        .unwrap();
    let e = f
        .core
        .audiobook_export(f.project, &doc, export_request())
        .await
        .unwrap_err();
    assert_eq!(e.code(), "export_blocked");
    assert!(matches!(&e, CoreError::ExportBlocked(b) if b.len() == 4));
    let req = ExportRequest {
        override_reason: Some("Probeabzug".into()),
        ..export_request()
    };
    let rep = f.core.audiobook_export(f.project, &doc, req).await.unwrap();
    assert_eq!(rep.overridden.len(), 4);
    let st = f
        .core
        .audiobook_status(f.project, &doc, MontageOptions::default())
        .await
        .unwrap();
    assert_eq!(st.overrides, 1);
    // The report on disk names the override.
    let root = f.core.open_project(f.project).await.unwrap().root;
    let json = std::fs::read_to_string(root.join("exports/export/export-report.json")).unwrap();
    assert!(json.contains("Probeabzug") && json.contains("unchecked"));
    assert!(
        !json.contains("dritte Satz"),
        "no manuscript text in the report"
    );
}

#[tokio::test]
async fn a_locked_voice_blocks_the_render_before_the_engine_is_called() {
    let dir = tempfile::tempdir().unwrap();
    let f = open(dir.path(), None).await;
    let doc = book("Der dritte Satz kommt nun.");
    let (n, locked) = (
        voice(&f, dir.path(), "erzaehler", true).await,
        voice(&f, dir.path(), "gesperrt", false).await,
    );
    cast(&f, &doc, n, locked).await;
    let out = f
        .core
        .audiobook_render::<NoAsr>(f.project, &doc, &checked(), None)
        .await
        .unwrap();
    assert!(out.report.is_none());
    assert!(
        out.plan
            .findings
            .iter()
            .any(|e| e.code.as_str() == "voice_blocked")
    );
    assert_eq!(f.calls.load(Ordering::SeqCst), 0);
    let e = f
        .core
        .audiobook_export(f.project, &doc, export_request())
        .await
        .unwrap_err();
    assert_eq!(e.code(), "plan_findings");
}

/// VTEST-06: the process dies in a multi-chapter render; a new core on the same data
/// directory continues and renders only what is missing.
#[tokio::test]
async fn a_new_core_resumes_a_render_that_stopped_midway() {
    let dir = tempfile::tempdir().unwrap();
    let doc = book("Der dritte Satz kommt nun.");
    let project;
    {
        let f = open(dir.path(), None).await;
        project = f.project;
        let (n, a) = (
            voice(&f, dir.path(), "erzaehler", true).await,
            voice(&f, dir.path(), "anna", true).await,
        );
        cast(&f, &doc, n, a).await;
        f.fail_on.store(3, Ordering::SeqCst);
        let r = f
            .core
            .audiobook_render::<NoAsr>(f.project, &doc, &checked(), None)
            .await
            .unwrap()
            .report
            .unwrap();
        assert_eq!(
            r.failed,
            Some(("s3".to_owned(), "injected_failure".to_owned()))
        );
        assert_eq!(r.rendered.len(), 2);
    }
    let f = open(dir.path(), Some(project)).await;
    let r = f
        .core
        .audiobook_render::<NoAsr>(project, &doc, &checked(), None)
        .await
        .unwrap()
        .report
        .unwrap();
    assert_eq!((r.reused.len(), r.rendered.len()), (2, 2));
    assert_eq!(f.calls.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn a_dictionary_rule_renders_again_only_the_segments_it_changes() {
    let dir = tempfile::tempdir().unwrap();
    let f = open(dir.path(), None).await;
    let doc = book("Der dritte Satz kommt nun.");
    let (n, a) = (
        voice(&f, dir.path(), "erzaehler", true).await,
        voice(&f, dir.path(), "anna", true).await,
    );
    cast(&f, &doc, n, a).await;
    f.core
        .audiobook_render::<NoAsr>(f.project, &doc, &checked(), None)
        .await
        .unwrap();
    f.core
        .add_pronunciation(
            nifelheim_core::pronunciation::DictionaryScope::Project(f.project),
            nifelheim_core::pronunciation::NewRule {
                search: "vierter".into(),
                replacement: "fierter".into(),
                whole_word: true,
                case_sensitive: true,
                priority: 0,
            },
        )
        .await
        .unwrap();
    let r = f
        .core
        .audiobook_render::<NoAsr>(f.project, &doc, &checked(), None)
        .await
        .unwrap()
        .report
        .unwrap();
    assert_eq!(
        r.rendered
            .iter()
            .map(|r| r.segment.as_str())
            .collect::<Vec<_>>(),
        vec!["s4"]
    );
    assert!(f.texts.lock().unwrap().last().unwrap().contains("fierter"));
}

/// The ASR check: a transcriber that returns the target text passes, one that drops words
/// fails and ends in review; a failing transcriber never passes silently.
#[tokio::test]
async fn the_asr_check_flags_omissions_and_a_broken_transcriber_never_passes() {
    let dir = tempfile::tempdir().unwrap();
    let f = open(dir.path(), None).await;
    let doc = book("Der dritte Satz kommt nun.");
    let (n, a) = (
        voice(&f, dir.path(), "erzaehler", true).await,
        voice(&f, dir.path(), "anna", true).await,
    );
    cast(&f, &doc, n, a).await;
    let asr = FakeTranscriber::new()
        .with("s1.wav", "Der erste Satz des Buchs.")
        .with("s2.wav", "Und Satz.") // omission
        .with("s3.wav", "Der dritte Satz kommt nun.")
        .with("s4.wav", "Ein vierter Satz folgt hier.");
    let r = f
        .core
        .audiobook_render(f.project, &doc, &checked(), Some(&asr))
        .await
        .unwrap()
        .report
        .unwrap();
    assert_eq!(r.review, vec!["s2"]);
    let st = f
        .core
        .audiobook_status(f.project, &doc, MontageOptions::default())
        .await
        .unwrap();
    let s2 = st.segments.iter().find(|s| s.segment == "s2").unwrap();
    assert!(
        s2.findings.contains(&"omission".to_owned()),
        "{:?}",
        s2.findings
    );
    // The faulty part blocks, and so does every part that is not released yet.
    assert_eq!(
        st.blockers
            .iter()
            .filter(|b| b.code.as_str() != "not_approved")
            .count(),
        1
    );
    // Retry limit: two attempts for the failing one, one for the others.
    assert_eq!(f.calls.load(Ordering::SeqCst), 5);

    let broken = FakeTranscriber::new().failing("out_of_memory");
    let dir2 = tempfile::tempdir().unwrap();
    let f2 = open(dir2.path(), None).await;
    let (n, a) = (
        voice(&f2, dir2.path(), "erzaehler", true).await,
        voice(&f2, dir2.path(), "anna", true).await,
    );
    cast(&f2, &doc, n, a).await;
    let r = f2
        .core
        .audiobook_render(f2.project, &doc, &checked(), Some(&broken))
        .await
        .unwrap()
        .report
        .unwrap();
    assert_eq!(r.review.len(), 4);
    let st = f2
        .core
        .audiobook_status(f2.project, &doc, MontageOptions::default())
        .await
        .unwrap();
    assert!(
        st.segments
            .iter()
            .all(|s| s.findings.contains(&"asr_failed".to_owned()))
    );
}

/// VOI-02: the transcript of a voice reference from the ASR, marked as such, never replacing
/// a transcript written by hand unless asked.
#[tokio::test]
async fn a_voice_reference_gets_an_asr_transcript() {
    let dir = tempfile::tempdir().unwrap();
    let f = open(dir.path(), None).await;
    let (v, r) = {
        let (v, r) = f
            .core
            .import_voice("ref", VoiceKind::Clone, &tone_wav(dir.path(), "ref.wav"))
            .await
            .unwrap();
        (v.id, r)
    };
    let asr = FakeTranscriber::new()
        .with("ref.wav", "")
        .with_default("Das ist die Referenz.");
    // The stored reference file has a generated name; the fake answers by default.
    let voice = f
        .core
        .transcribe_voice_reference(v, r, &asr, Some("de"), false)
        .await
        .unwrap();
    let reference = voice.reference(r).unwrap();
    assert_eq!(
        reference.transcript.as_deref(),
        Some("Das ist die Referenz.")
    );
    assert_eq!(reference.transcript_source, Some(TranscriptSource::Asr));
    let again = f
        .core
        .transcribe_voice_reference(v, r, &asr, Some("de"), false)
        .await;
    assert!(matches!(
        again,
        Err(CoreError::InvalidInput("transcript exists"))
    ));
    assert!(
        f.core
            .transcribe_voice_reference(v, r, &asr, Some("de"), true)
            .await
            .is_ok()
    );
    // A recognizer that finds no speech leaves the profile alone.
    let silent = FakeTranscriber::new().with_default("");
    let e = f
        .core
        .transcribe_voice_reference(v, r, &silent, None, true)
        .await
        .unwrap_err();
    assert!(matches!(e, CoreError::InvalidInput("empty transcript")));
}

// ---- export tags, output folder, role sample ------------------------------------------

/// A rendered and fully released book.
async fn released(dir: &Path) -> (Fx, Document) {
    let f = open(dir, None).await;
    let doc = book("Der dritte Satz kommt nun.");
    let (n, a) = (
        voice(&f, dir, "erzaehler", true).await,
        voice(&f, dir, "anna", true).await,
    );
    cast(&f, &doc, n, a).await;
    f.core
        .audiobook_render::<NoAsr>(f.project, &doc, &checked(), None)
        .await
        .unwrap();
    for s in ["s1", "s2", "s3", "s4"] {
        f.core
            .audiobook_approve(f.project, s, 1, &nifelheim_core::Actor::human("t"))
            .await
            .unwrap();
    }
    (f, doc)
}

fn ffprobe_tags(path: &Path) -> Option<serde_json::Value> {
    let out = std::process::Command::new("ffprobe")
        .args(["-v", "error", "-print_format", "json", "-show_format"])
        .arg(path)
        .output()
        .ok()
        .filter(|o| o.status.success())?;
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).ok()?;
    Some(v["format"]["tags"].clone())
}

fn tree(root: &Path) -> Vec<(String, u64)> {
    fn walk(dir: &Path, root: &Path, out: &mut Vec<(String, u64)>) {
        for e in std::fs::read_dir(dir).unwrap() {
            let e = e.unwrap();
            let p = e.path();
            if p.is_dir() {
                walk(&p, root, out);
            } else {
                out.push((
                    p.strip_prefix(root).unwrap().display().to_string(),
                    e.metadata().unwrap().len(),
                ));
            }
        }
    }
    let mut out = Vec::new();
    walk(root, root, &mut out);
    out.sort();
    out
}

#[tokio::test]
async fn export_tags_carry_title_series_narrator_language_and_the_disclosure() {
    let dir = tempfile::tempdir().unwrap();
    let (f, doc) = released(dir.path()).await;
    let req = |name: &str| ExportRequest {
        name: name.to_owned(),
        mp3: false,
        m4b: nifelheim_audio::encoder_available(),
        title: Some("Anderer Titel".into()),
        series: Some("Die Reihe".into()),
        series_index: Some(2),
        narrator: Some("Test Sprecher\nFAKE=1".into()),
        language: Some("de-DE".into()),
        actor: nifelheim_core::Actor::human("t"),
        ..ExportRequest::default()
    };
    let rep = f
        .core
        .audiobook_export(f.project, &doc, req("tags"))
        .await
        .unwrap();
    assert!(rep.ai_disclosure);
    let root = f.core.open_project(f.project).await.unwrap().root;
    let map = std::fs::read_to_string(root.join("exports/tags/timemap.json")).unwrap();
    assert!(map.contains("\"aiDisclosure\": \"KI-generierte Sprecherstimme\""));
    let report = std::fs::read_to_string(root.join("exports/tags/export-report.json")).unwrap();
    assert!(report.contains("\"ai_disclosure\": true"));
    assert!(!report.contains("out_dir"));
    if let Some(t) = ffprobe_tags(&root.join("exports/tags/book.m4b")) {
        assert_eq!(t["title"], "Anderer Titel");
        assert_eq!(t["grouping"], "Die Reihe #2");
        assert_eq!(t["composer"], "Test Sprecher FAKE=1");
        assert_eq!(t["comment"], "KI-generierte Sprecherstimme");
        assert_eq!(t["artist"], "Test Autor");
    }

    // A person may switch the disclosure off; the default actor (an agent) never.
    let off = ExportRequest {
        ai_disclosure: false,
        ..req("off")
    };
    let rep = f
        .core
        .audiobook_export(f.project, &doc, off.clone())
        .await
        .unwrap();
    assert!(!rep.ai_disclosure);
    let map = std::fs::read_to_string(root.join("exports/off/timemap.json")).unwrap();
    assert!(!map.contains("aiDisclosure"));
    if let Some(t) = ffprobe_tags(&root.join("exports/off/book.m4b")) {
        assert!(t.get("comment").is_none());
    }
    for actor in [
        nifelheim_core::Actor::default(),
        nifelheim_core::Actor::agent("mcp"),
    ] {
        let e = f
            .core
            .audiobook_export(
                f.project,
                &doc,
                ExportRequest {
                    actor,
                    name: "agent".into(),
                    ..off.clone()
                },
            )
            .await
            .unwrap_err();
        assert_eq!(e.code(), "ai_disclosure_requires_human");
    }
    assert!(!root.join("exports/agent").exists());

    // Bad values are refused before anything is written.
    for bad in [
        ExportRequest {
            language: Some("not a tag".into()),
            ..req("bad")
        },
        ExportRequest {
            language: Some("de-".into()),
            ..req("bad")
        },
        ExportRequest {
            series: None,
            series_index: Some(1),
            ..req("bad")
        },
        ExportRequest {
            series_index: Some(0),
            ..req("bad")
        },
        ExportRequest {
            title: Some("x".repeat(2_000)),
            ..req("bad")
        },
    ] {
        let e = f.core.audiobook_export(f.project, &doc, bad).await;
        assert_eq!(e.unwrap_err().code(), "invalid_input");
    }
    assert!(!root.join("exports/bad").exists());
}

#[test]
fn bcp47_tags_are_checked_structurally() {
    use nifelheim_core::audiobook::is_bcp47;
    for ok in [
        "de",
        "de-DE",
        "en-US",
        "zh-Hant-TW",
        "es-419",
        "de-1996",
        "sr-Latn-RS",
        "en-x-test",
        "x-private",
    ] {
        assert!(is_bcp47(ok), "{ok}");
    }
    for bad in [
        "",
        "d",
        "deutsch",
        "de_DE",
        "de-",
        "-de",
        "de--DE",
        "de-D",
        "de DE",
        "de-\u{e4}",
        "de-x",
    ] {
        assert!(!is_bcp47(bad), "{bad:?}");
    }
}

#[tokio::test]
async fn an_output_folder_gets_safe_named_files_and_a_verifiable_timemap() {
    let dir = tempfile::tempdir().unwrap();
    let (f, doc) = released(dir.path()).await;
    let out = tempfile::tempdir().unwrap();
    let tools = nifelheim_audio::encoder_available();
    let req = ExportRequest {
        name: "Mein Büchlein: Teil 1".into(),
        mp3: tools,
        m4b: tools,
        m4a: tools,
        flac: tools,
        out_dir: Some(out.path().to_path_buf()),
        ..ExportRequest::default()
    };
    let rep = f
        .core
        .audiobook_export(f.project, &doc, req.clone())
        .await
        .unwrap();
    let real = std::fs::canonicalize(out.path()).unwrap();
    assert_eq!(rep.out_dir.as_deref(), Some(real.as_path()));
    let stem = "Mein Buechlein_ Teil 1";
    assert_eq!(
        nifelheim_core::audiobook::safe_export_stem("Mein Büchlein: Teil 1").as_deref(),
        Some(stem)
    );
    let names: Vec<String> = std::fs::read_dir(out.path())
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    assert!(names.contains(&format!("{stem}.wav")), "{names:?}");
    assert!(names.contains(&format!("{stem}.timemap.json")));
    assert!(names.contains(&format!("{stem}.report.json")));
    // Nothing is left behind, nothing went into the project.
    assert!(!names.iter().any(|n| n.starts_with('.')), "{names:?}");
    let root = f.core.open_project(f.project).await.unwrap().root;
    assert!(!root.join("exports").exists());
    // Paths are relative to the folder, the map names its outputs relative to itself.
    assert!(rep.files.iter().all(|f| !f.path.starts_with('/')));
    assert!(rep.files.iter().any(|f| f.path == format!("{stem}.wav")));
    let map = std::fs::read_to_string(out.path().join(format!("{stem}.timemap.json"))).unwrap();
    assert!(!map.contains(real.to_str().unwrap()));
    let check = f
        .core
        .audiobook_timemap_verify_in(out.path(), "Mein Büchlein: Teil 1")
        .await
        .unwrap();
    assert!(check.findings.is_empty(), "{:?}", check.findings);
    if tools {
        assert!(map.contains(&format!("\"file\": \"{stem}.m4b\"")));
        assert!(out.path().join(format!("{stem}.chapters")).is_dir());
    }
    // A damaged master is found.
    let master = out.path().join(format!("{stem}.wav"));
    let mut bytes = std::fs::read(&master).unwrap();
    let mid = bytes.len() / 2;
    bytes[mid] ^= 0x55;
    std::fs::write(&master, &bytes).unwrap();
    let check = f
        .core
        .audiobook_timemap_verify_in(out.path(), "Mein Büchlein: Teil 1")
        .await
        .unwrap();
    assert!(!check.findings.is_empty());

    // Existing files are not replaced without permission, and nothing is touched then.
    let before = tree(out.path());
    let e = f
        .core
        .audiobook_export(f.project, &doc, req.clone())
        .await
        .unwrap_err();
    assert_eq!(e.code(), "output_exists");
    assert!(
        matches!(&e, CoreError::OutputExists { files } if files.contains(&format!("{stem}.wav")))
    );
    assert_eq!(tree(out.path()), before);
    f.core
        .audiobook_export(
            f.project,
            &doc,
            ExportRequest {
                replace_existing: true,
                ..req
            },
        )
        .await
        .unwrap();
    let check = f
        .core
        .audiobook_timemap_verify_in(out.path(), "Mein Büchlein: Teil 1")
        .await
        .unwrap();
    assert!(check.findings.is_empty(), "{:?}", check.findings);
}

#[tokio::test]
async fn an_unusable_output_folder_is_refused_before_any_work() {
    let dir = tempfile::tempdir().unwrap();
    let (f, doc) = released(dir.path()).await;
    let calls = f.calls.load(Ordering::SeqCst);
    let scratch = tempfile::tempdir().unwrap();
    let file = scratch.path().join("file.txt");
    std::fs::write(&file, b"x").unwrap();
    let mut cases: Vec<(PathBuf, &str)> = vec![
        (PathBuf::from("relative/dir"), "output_dir_not_absolute"),
        (scratch.path().join("gone"), "output_dir_missing"),
        (file, "output_dir_not_a_directory"),
        (PathBuf::from("/usr"), "output_dir_system_folder"),
        (PathBuf::from("/"), "output_dir_system_folder"),
        (PathBuf::from("/usr/lib/.."), "output_dir_system_folder"),
    ];
    #[cfg(unix)]
    {
        // A symlink to a system folder is resolved first.
        let link = scratch.path().join("link");
        std::os::unix::fs::symlink("/usr", &link).unwrap();
        cases.push((link, "output_dir_system_folder"));
        use std::os::unix::fs::PermissionsExt as _;
        let ro = scratch.path().join("ro");
        std::fs::create_dir(&ro).unwrap();
        std::fs::set_permissions(&ro, std::fs::Permissions::from_mode(0o555)).unwrap();
        // Root can write anywhere: only expect the error where the mode is enforced.
        if std::fs::File::create(ro.join("probe")).is_err() {
            cases.push((ro, "output_dir_not_writable"));
        }
    }
    for (path, code) in cases {
        let e = f
            .core
            .audiobook_export(
                f.project,
                &doc,
                ExportRequest {
                    out_dir: Some(path.clone()),
                    mp3: false,
                    m4b: false,
                    ..ExportRequest::default()
                },
            )
            .await
            .unwrap_err();
        assert_eq!(e.code(), code, "{path:?}");
    }
    assert_eq!(f.calls.load(Ordering::SeqCst), calls);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let _ = std::fs::set_permissions(
            scratch.path().join("ro"),
            std::fs::Permissions::from_mode(0o755),
        );
    }
    // A name that leaves nothing usable is refused.
    let out = tempfile::tempdir().unwrap();
    let e = f
        .core
        .audiobook_export(
            f.project,
            &doc,
            ExportRequest {
                name: "..".into(),
                out_dir: Some(out.path().to_path_buf()),
                ..ExportRequest::default()
            },
        )
        .await
        .unwrap_err();
    assert!(
        matches!(e.code().as_str(), "invalid_input" | "domain_error"),
        "{}",
        e.code()
    );
}

#[tokio::test]
async fn a_role_sample_speaks_one_role_and_writes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let f = open(dir.path(), None).await;
    let doc = book("Der dritte Satz kommt nun.");
    let (n, a) = (
        voice(&f, dir.path(), "erzaehler", true).await,
        voice(&f, dir.path(), "anna", true).await,
    );
    cast(&f, &doc, n, a).await;
    let root = f.core.open_project(f.project).await.unwrap().root;
    let before = (tree(&root), f.core.jobs(None).await.unwrap().len());

    let audio = f
        .core
        .audiobook_role_sample(f.project, &doc, "anna", Some("  Ein Probesatz.  "))
        .await
        .unwrap();
    assert!(audio.frames() > 0);
    assert_eq!(f.calls.load(Ordering::SeqCst), 1);
    assert_eq!(f.texts.lock().unwrap().as_slice(), ["Ein Probesatz."]);
    let req = f.requests.lock().unwrap()[0].clone();
    assert_eq!(req.voice, Some(a));
    assert!(
        req.reference_audio_path.is_some(),
        "the clone reference is carried"
    );

    // The default sentence follows the document's language.
    f.core
        .audiobook_role_sample(f.project, &doc, "narrator", None)
        .await
        .unwrap();
    assert!(f.texts.lock().unwrap()[1].starts_with("Guten Tag"));
    assert_eq!(f.requests.lock().unwrap()[1].voice, Some(n));

    // No segment, no job, nothing in the project, no staging left.
    assert_eq!(
        (tree(&root), f.core.jobs(None).await.unwrap().len()),
        before
    );
    let status = f
        .core
        .audiobook_status(f.project, &doc, MontageOptions::default())
        .await
        .unwrap();
    assert!(status.segments.iter().all(|s| s.versions == 0));

    // Refusals happen before the engine is asked.
    let calls = f.calls.load(Ordering::SeqCst);
    for (role, text, code) in [
        ("anna", Some(""), "invalid_input"),
        ("anna", Some("   "), "invalid_input"),
        ("anna", Some("x\u{0}y"), "invalid_input"),
        ("nobody", None, "not_found"),
        ("", None, "invalid_input"),
    ] {
        let e = f
            .core
            .audiobook_role_sample(f.project, &doc, role, text)
            .await
            .unwrap_err();
        assert_eq!(e.code(), code, "{role} {text:?}");
    }
    let long = "a".repeat(501);
    let e = f
        .core
        .audiobook_role_sample(f.project, &doc, "anna", Some(&long))
        .await
        .unwrap_err();
    assert_eq!(e.code(), "invalid_input");
    let max = "a".repeat(500);
    f.core
        .audiobook_role_sample(f.project, &doc, "anna", Some(&max))
        .await
        .unwrap();
    assert_eq!(f.calls.load(Ordering::SeqCst), calls + 1);
}

#[tokio::test]
async fn a_role_sample_keeps_the_rights_check_of_the_render() {
    let dir = tempfile::tempdir().unwrap();
    let f = open(dir.path(), None).await;
    let doc = book("Der dritte Satz kommt nun.");
    let (n, locked) = (
        voice(&f, dir.path(), "erzaehler", true).await,
        voice(&f, dir.path(), "gesperrt", false).await,
    );
    cast(&f, &doc, n, locked).await;
    let e = f
        .core
        .audiobook_role_sample(f.project, &doc, "anna", None)
        .await
        .unwrap_err();
    assert!(e.code().starts_with("voice_blocked_"), "{}", e.code());
    assert_eq!(f.calls.load(Ordering::SeqCst), 0);
    // The other role is not held back by it.
    f.core
        .audiobook_role_sample(f.project, &doc, "narrator", None)
        .await
        .unwrap();
}

#[tokio::test]
async fn peaks_of_rendered_segments_are_read_only_and_follow_the_selection() {
    let dir = tempfile::tempdir().unwrap();
    let (f, doc) = released(dir.path()).await;
    let before = tree(dir.path());

    let one = f
        .core
        .audiobook_segment_peaks(f.project, &doc, "s1", None)
        .await
        .unwrap();
    assert_eq!(one.window_ms, 50);
    assert_eq!(one.values.len() as u64, one.duration_ms.div_ceil(50));
    assert!(one.values.iter().any(|v| *v > 0));

    let all = f
        .core
        .audiobook_peaks_overview(f.project, &doc)
        .await
        .unwrap();
    assert_eq!(
        all.iter().map(|e| e.segment.as_str()).collect::<Vec<_>>(),
        ["s1", "s2", "s3", "s4"]
    );
    assert!(
        all.iter()
            .all(|e| e.versions.len() == 1 && e.peaks.is_some())
    );
    assert_eq!(all[0].peaks.as_ref(), Some(&one));

    assert!(matches!(
        f.core
            .audiobook_segment_peaks(f.project, &doc, "s1", Some(7))
            .await,
        Err(CoreError::NotFound("version"))
    ));
    assert!(matches!(
        f.core
            .audiobook_segment_peaks(f.project, &doc, "unknown", None)
            .await,
        Err(CoreError::NotFound("segment"))
    ));
    assert_eq!(before, tree(dir.path()), "nothing was written");
}

#[tokio::test]
async fn anomalies_are_read_only_and_follow_the_plan_order() {
    let dir = tempfile::tempdir().unwrap();
    let (f, doc) = released(dir.path()).await;
    let before = tree(dir.path());
    let params = nifelheim_core::audiobook::AnomalyParams::default();
    let a = f
        .core
        .audiobook_anomalies(f.project, &doc, params.clone())
        .await
        .unwrap();
    let order = ["s1", "s2", "s3", "s4"];
    let pos = |x: &nifelheim_core::audiobook::Anomaly| {
        x.segment
            .as_deref()
            .and_then(|s| order.iter().position(|o| *o == s))
            .unwrap_or(usize::MAX)
    };
    assert!(a.windows(2).all(|w| pos(&w[0]) <= pos(&w[1])), "{a:?}");
    assert!(
        a.iter()
            .all(|x| x.version == Some(1) || x.segment.is_none())
    );
    // A threshold of zero dB turns every level difference into a finding: still read only.
    let strict = nifelheim_core::audiobook::AnomalyParams {
        level_jump_db: 0.0,
        ..params
    };
    f.core
        .audiobook_anomalies(f.project, &doc, strict)
        .await
        .unwrap();
    assert_eq!(before, tree(dir.path()), "nothing was written");
}

// ---- Book check (ADR 0028) -------------------------------------------------------------

/// A rendered, approved book whose project profile lets short synthetic chapters count.
async fn checked_book(dir: &Path) -> (Fx, Document) {
    let f = open(dir, None).await;
    let doc = book("Der dritte Satz kommt nun.");
    let (n, a) = (
        voice(&f, dir, "erzaehler", true).await,
        voice(&f, dir, "anna", true).await,
    );
    cast(&f, &doc, n, a).await;
    f.core
        .audiobook_render::<NoAsr>(f.project, &doc, &checked(), None)
        .await
        .unwrap();
    for s in ["s1", "s2", "s3", "s4"] {
        f.core
            .audiobook_approve(f.project, s, 1, &nifelheim_core::Actor::human("t"))
            .await
            .unwrap();
    }
    (f, doc)
}

async fn project_root(f: &Fx) -> PathBuf {
    f.core.open_project(f.project).await.unwrap().root
}

/// Chapters of a second count; the synthetic tones have no pause of 700 ms.
const SHORT_SCOPES: &str = r#"{"measure":{"min_scope_seconds":0.5}}"#;

fn check_request() -> nifelheim_core::audiobook::CheckRequest {
    nifelheim_core::audiobook::CheckRequest::default()
}

#[tokio::test]
async fn the_book_check_reports_findings_and_blocks_the_export_until_a_person_releases() {
    let dir = tempfile::tempdir().unwrap();
    let (f, doc) = checked_book(dir.path()).await;
    // With the shipped profile the chapters are too short for statistics: nothing blocks.
    let rep = f
        .core
        .audiobook_check::<NoAsr>(f.project, &doc, &check_request(), None)
        .await
        .unwrap();
    assert!(
        rep.passed && rep.scopes.iter().all(|s| !s.evaluated),
        "{rep:?}"
    );
    assert_eq!(rep.transcript.status, "not_requested");
    assert_eq!(rep.profile.genre, nifelheim_quality::Genre::Drama);
    f.core
        .audiobook_export(f.project, &doc, export_request())
        .await
        .unwrap();

    std::fs::write(
        project_root(&f).await.join("check-profile.json"),
        SHORT_SCOPES,
    )
    .unwrap();
    let rep = f
        .core
        .audiobook_check::<NoAsr>(f.project, &doc, &check_request(), None)
        .await
        .unwrap();
    assert!(rep.scopes.iter().all(|s| s.evaluated), "{:?}", rep.scopes);
    assert!(rep.profile.sources.contains(&"project"));
    let a01 = rep
        .findings
        .iter()
        .find(|x| x.rule == "A-01" && x.scope == "chapter:c1")
        .unwrap_or_else(|| panic!("{:?}", rep.findings));
    assert_eq!(a01.severity, nifelheim_quality::CheckSeverity::Error);
    assert!(!rep.passed && rep.blocking >= 1);
    // The report carries ids and numbers, never the text of the book.
    let json = serde_json::to_string(&rep).unwrap();
    assert!(!json.contains("Satz"));
    assert!(rep.skipped.iter().any(|s| s.rules.contains(&"E-01".into())));

    // The export refuses and names the findings.
    let e = f
        .core
        .audiobook_export(f.project, &doc, export_request())
        .await
        .unwrap_err();
    assert_eq!(e.code(), "check_blocked");
    let CoreError::CheckBlocked(keys) = &e else {
        panic!("{e:?}")
    };
    assert!(keys.contains(&"A-01@chapter:c1".to_owned()));

    // An agent cannot release; a person can; the release is for this state of the book only.
    let release = |actor: nifelheim_core::Actor, key: String, montage: MontageOptions| {
        let (core, project, doc) = (&f.core, f.project, doc.clone());
        async move {
            core.audiobook_check_release(project, &doc, montage, &key, "Probe", &actor)
                .await
        }
    };
    let agent = release(
        nifelheim_core::Actor::agent("mcp"),
        "A-01@chapter:c1".into(),
        MontageOptions::default(),
    )
    .await
    .unwrap_err();
    assert_eq!(agent.code(), "release_requires_human");
    let bad_key = release(
        nifelheim_core::Actor::human("t"),
        "nonsense".into(),
        MontageOptions::default(),
    )
    .await
    .unwrap_err();
    assert_eq!(bad_key.code(), "invalid_input");
    let other_state = MontageOptions {
        chapter_gap_ms: 7_777,
    };
    for key in keys {
        release(nifelheim_core::Actor::human("t"), key.clone(), other_state)
            .await
            .unwrap();
    }
    assert_eq!(
        f.core
            .audiobook_export(f.project, &doc, export_request())
            .await
            .unwrap_err()
            .code(),
        "check_blocked",
        "a release of another state does not count"
    );
    for key in keys {
        release(
            nifelheim_core::Actor::human("t"),
            key.clone(),
            MontageOptions::default(),
        )
        .await
        .unwrap();
    }
    let rep = f
        .core
        .audiobook_check::<NoAsr>(f.project, &doc, &check_request(), None)
        .await
        .unwrap();
    assert!(
        rep.passed && rep.findings.iter().any(|x| x.released),
        "{rep:?}"
    );
    f.core
        .audiobook_export(f.project, &doc, export_request())
        .await
        .unwrap();
    let releases = f.core.audiobook_check_releases(f.project).await.unwrap();
    assert!(releases.len() >= keys.len() && releases.iter().all(|r| r.by == "human:t"));
}

#[tokio::test]
async fn warnings_do_not_block_and_the_override_reason_covers_check_errors() {
    let dir = tempfile::tempdir().unwrap();
    let (f, doc) = checked_book(dir.path()).await;
    let root = project_root(&f).await;
    // A-01 only warns here; the other rules never block.
    std::fs::write(
        root.join("check-profile.json"),
        r#"{"measure":{"min_scope_seconds":0.5},"rules":{"A-01":{"error":0.0,"warn":4.0}}}"#,
    )
    .unwrap();
    let rep = f
        .core
        .audiobook_check::<NoAsr>(f.project, &doc, &check_request(), None)
        .await
        .unwrap();
    assert!(rep.passed, "{:?}", rep.findings);
    assert!(rep.findings.iter().any(|x| x.rule == "A-01"));
    f.core
        .audiobook_export(f.project, &doc, export_request())
        .await
        .unwrap();

    // Errors again, now covered by the override reason, which is logged with them.
    std::fs::write(root.join("check-profile.json"), SHORT_SCOPES).unwrap();
    let req = ExportRequest {
        override_reason: Some("Probeabzug".into()),
        name: "override".into(),
        ..export_request()
    };
    let rep = f.core.audiobook_export(f.project, &doc, req).await.unwrap();
    assert!(
        rep.overridden_checks
            .contains(&"A-01@chapter:c1".to_owned())
    );
    assert_eq!(rep.override_reason.as_deref(), Some("Probeabzug"));
}

#[tokio::test]
async fn a_profile_overlay_and_a_bad_profile_file() {
    let dir = tempfile::tempdir().unwrap();
    let (f, doc) = checked_book(dir.path()).await;
    let mut req = check_request();
    req.overlays = vec![
        SHORT_SCOPES.into(),
        r#"{"rules":{"A-01":{"enabled":false}}}"#.into(),
    ];
    let rep = f
        .core
        .audiobook_check::<NoAsr>(f.project, &doc, &req, None)
        .await
        .unwrap();
    assert!(rep.passed && !rep.findings.iter().any(|x| x.rule == "A-01"));
    assert_eq!(rep.profile.sources, ["default", "file", "file"]);
    // The genre of the request wins over the casting.
    req.genre = Some(nifelheim_quality::Genre::Reading);
    let rep = f
        .core
        .audiobook_check::<NoAsr>(f.project, &doc, &req, None)
        .await
        .unwrap();
    assert_eq!(rep.profile.genre, nifelheim_quality::Genre::Reading);
    // An unusable project profile is an error, not a silent default.
    std::fs::write(
        project_root(&f).await.join("check-profile.json"),
        r#"{"rules":{"Z-99":{"source":"guess"}}}"#,
    )
    .unwrap();
    let e = f
        .core
        .audiobook_check::<NoAsr>(f.project, &doc, &check_request(), None)
        .await
        .unwrap_err();
    assert_eq!(e.code(), "profile_unknown_rule");
    assert_eq!(
        f.core
            .audiobook_export(f.project, &doc, export_request())
            .await
            .unwrap_err()
            .code(),
        "profile_unknown_rule"
    );
}

#[tokio::test]
async fn the_transcript_comparison_of_finished_chapters_and_its_absence() {
    let dir = tempfile::tempdir().unwrap();
    let (f, doc) = checked_book(dir.path()).await;
    // Without a recognizer the part is skipped with the reason, never passed.
    let mut req = check_request();
    req.asr_unavailable = Some("no whisper.cpp model installed".into());
    let rep = f
        .core
        .audiobook_check::<NoAsr>(f.project, &doc, &req, None)
        .await
        .unwrap();
    assert_eq!(rep.transcript.status, "skipped");
    assert!(rep.skipped.iter().any(|s| s.rules.contains(&"Q-01".into())));

    // With one: s1 is heard right (with a digit-free text), s2 loses words, s3 is not recognized.
    let fake = NoAsr::new()
        .with("s1.wav", "Der erste Satz des Buchs.")
        .with("s2.wav", "Satz.")
        .with("s4.wav", "Ein vierter Satz folgt hier.");
    let rep = f
        .core
        .audiobook_check(f.project, &doc, &check_request(), Some(&fake))
        .await
        .unwrap();
    assert_eq!(rep.transcript.status, "done");
    assert_eq!((rep.transcript.checked, rep.transcript.failed), (3, 1));
    let q: Vec<_> = rep
        .findings
        .iter()
        .filter(|x| x.rule.starts_with("Q-"))
        .map(|x| x.key())
        .collect();
    assert!(q.contains(&"Q-01@segment:s2".to_owned()), "{q:?}");
    assert!(
        !q.iter()
            .any(|k| k.ends_with("segment:s1") || k.ends_with("segment:s4"))
    );
    assert!(!rep.passed);
    assert!(
        rep.skipped
            .iter()
            .any(|s| s.reason == "asr_failed" && s.scope.as_deref() == Some("segment:s3"))
    );
}
