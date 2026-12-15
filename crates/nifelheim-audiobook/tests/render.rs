//! Render plan, versions, release states, resume after a crash and the export gate.
//! Synthetic book and synthetic audio; no engine, no model.

use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
    sync::Mutex,
};

use nifelheim_audio::{AudioBuffer, Samples, TrimPolicy, silence_frames};
use nifelheim_audiobook::{
    BlockerCode, Casting, Checker, Mode, MontageOptions, ReleaseState, RenderInput, RenderPlan,
    RunOptions, SegmentStore, SoundPlan, SpeechNode, Synth, SynthError, Target, VoiceFlavor,
    VoiceStatus, assemble_chapter, book_format, build_render_plan, diff_plans, export_blockers,
    measure_groups, resampled_segments, run, status,
};
use nifelheim_domain::{DirectionSupport, ModelRef, ModelVariant, VoiceId};
use nifelheim_onml::{Document, parse};
use nifelheim_quality::{AsrLimits, QualityReport, RetryPolicy, SignalLimits};

const RATE: u32 = 24_000;

/// Five chapters, two roles, four sentences each; the pause after `s1` is a parameter.
fn book(pause_ms: u32, s7_text: &str) -> String {
    let mut out = String::from(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<book xmlns="urn:opennarration:onml:1" version="1.0" lang="de-DE">
  <meta><title>Probebuch</title></meta>
  <roles><role id="narrator" name="Erzaehler"/><role id="anna" name="Anna"/></roles>
  <body>"#,
    );
    let mut n = 0;
    for c in 1..=5 {
        out.push_str(&format!(
            "<chapter id=\"c{c}\" title=\"Kapitel {c}\"><heading id=\"h{c}\" speak=\"true\">Kapitel {c}</heading>"
        ));
        for _ in 0..4 {
            n += 1;
            let role = if n % 2 == 0 { "anna" } else { "narrator" };
            let text = if n == 7 {
                s7_text.to_owned()
            } else {
                format!("Das ist der Satz Nummer {n} des Probebuchs.")
            };
            out.push_str(&format!("<say id=\"s{n}\" role=\"{role}\">{text}</say>"));
            if n == 1 {
                out.push_str(&format!("<pause ms=\"{pause_ms}\"/>"));
            }
        }
        out.push_str("</chapter>");
    }
    out.push_str("</body></book>");
    out
}

struct Fx {
    doc: Document,
    casting: Casting,
    voices: BTreeMap<VoiceId, VoiceStatus>,
    support: DirectionSupport,
}

fn fx(xml: &str) -> Fx {
    let (n, a) = (VoiceId::from_uuid(uuid(1)), VoiceId::from_uuid(uuid(2)));
    let mut casting = Casting::new();
    casting.set_mode(Mode::Ensemble);
    casting.set_model(Some(
        ModelRef::new("org/model", ModelVariant::Base, "rev1").unwrap(),
    ));
    casting.set_manual(&Target::Role("narrator".into()), n);
    casting.set_manual(&Target::Role("anna".into()), a);
    let status = |r: &str| VoiceStatus {
        flavor: VoiceFlavor::Clone,
        blocked: None,
        revision: r.into(),
    };
    Fx {
        doc: parse(xml).unwrap(),
        casting,
        voices: BTreeMap::from([(n, status("n1")), (a, status("a1"))]),
        support: DirectionSupport {
            voice_cloning: true,
            voice_design: false,
            style_prompt: false,
            intensity: false,
            rate: false,
            pitch: false,
            gain: false,
            pause: true,
        },
    }
}

fn uuid(n: u128) -> uuid::Uuid {
    uuid::Uuid::from_u128(n)
}

fn plan_with(fx: &Fx, normalize: &dyn Fn(&str) -> String, gap: u32) -> RenderPlan {
    build_render_plan(&RenderInput {
        doc: &fx.doc,
        casting: &fx.casting,
        voices: &fx.voices,
        supports: &BTreeMap::from([(
            nifelheim_audiobook::model_key(fx.casting.model.as_ref().unwrap()),
            fx.support,
        )]),
        normalize,
        manifest_revisions: &BTreeMap::from([(
            nifelheim_audiobook::model_key(fx.casting.model.as_ref().unwrap()),
            "m1".to_owned(),
        )]),
        montage: MontageOptions {
            chapter_gap_ms: gap,
        },
    })
}

fn plan(fx: &Fx) -> RenderPlan {
    plan_with(fx, &|t| t.to_owned(), 1500)
}

/// Speech-like audio whose length follows the text: 40 ms per character, 30 ms of digital
/// silence at both ends so the trim policy has something to do.
fn voice(text: &str, amp: f32) -> AudioBuffer {
    let body = text.chars().count() * RATE as usize / 25;
    let pad = RATE as usize * 30 / 1000;
    let mut v = vec![0.0f32; pad];
    v.extend((0..body).map(|i| {
        let t = i as f32 / RATE as f32;
        let gate = if (t * 4.0).fract() < 0.85 { 1.0 } else { 0.0 };
        amp * gate * (2.0 * std::f32::consts::PI * 180.0 * t).sin()
    }));
    v.extend(vec![0.0f32; pad]);
    AudioBuffer {
        sample_rate: RATE,
        channels: 1,
        samples: Samples::Pcm16(v.iter().map(|s| (s * 32767.0) as i16).collect()),
    }
}

#[derive(Default)]
struct FakeSynth {
    calls: Mutex<Vec<String>>,
    /// Segment whose first `bad` attempts are silent audio.
    bad: Mutex<BTreeMap<String, u32>>,
    /// Segment at which synthesis fails for good.
    fail_at: Mutex<Option<String>>,
    /// Segment at which synthesis never returns (a hung or killed run).
    hang_at: Mutex<Option<String>>,
    reached_hang: tokio::sync::Notify,
    /// Segments delivered at 48 kHz instead of the book's 24 kHz.
    hi_rate: Mutex<BTreeSet<String>>,
    /// Amplitude per role instead of the standard 0.4.
    role_amp: Mutex<BTreeMap<String, f32>>,
}

impl FakeSynth {
    fn calls(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }
    fn count(&self, seg: &str) -> usize {
        self.calls().iter().filter(|c| *c == seg).count()
    }
    fn make_bad(&self, seg: &str, times: u32) {
        self.bad.lock().unwrap().insert(seg.into(), times);
    }
}

impl Synth for FakeSynth {
    async fn synthesize(&self, node: &SpeechNode) -> Result<AudioBuffer, SynthError> {
        self.calls.lock().unwrap().push(node.segment.clone());
        if self.hang_at.lock().unwrap().as_deref() == Some(&node.segment) {
            self.reached_hang.notify_one();
            std::future::pending::<()>().await;
        }
        if self.fail_at.lock().unwrap().as_deref() == Some(&node.segment) {
            return Err(SynthError {
                code: "worker_crashed".into(),
                retryable: false,
            });
        }
        let mut bad = self.bad.lock().unwrap();
        if let Some(left) = bad.get_mut(&node.segment)
            && *left > 0
        {
            *left -= 1;
            return Ok(AudioBuffer {
                sample_rate: RATE,
                channels: 1,
                samples: Samples::Pcm16(vec![0; RATE as usize * 3]),
            });
        }
        let amp = self
            .role_amp
            .lock()
            .unwrap()
            .get(&node.role)
            .copied()
            .unwrap_or(0.4);
        let audio = voice(&node.speech_text, amp);
        if self.hi_rate.lock().unwrap().contains(&node.segment) {
            return Ok(nifelheim_audio::resample(&audio, 48_000).unwrap());
        }
        Ok(audio)
    }
}

struct SignalChecker;

impl Checker for SignalChecker {
    async fn check(&self, node: &SpeechNode, audio: &AudioBuffer) -> QualityReport {
        QualityReport::assess(
            &node.segment,
            audio,
            Some(node.speech_text.chars().count()),
            &node.speech_text,
            None,
            &SignalLimits::default(),
            &AsrLimits::default(),
        )
    }
}

fn never() -> impl Fn() -> bool + Send + Sync {
    || false
}

async fn render(
    plan: &RenderPlan,
    store: &mut SegmentStore,
    synth: &FakeSynth,
    o: &RunOptions,
) -> nifelheim_audiobook::RunReport {
    run(plan, store, synth, &SignalChecker, o, &never())
        .await
        .unwrap()
}

fn checked() -> RunOptions {
    RunOptions {
        quality_check: true,
        ..RunOptions::default()
    }
}

fn asset_hashes(store: &SegmentStore) -> BTreeMap<String, String> {
    store
        .segments()
        .filter_map(|(id, r)| Some((id.clone(), r.selected_version()?.sha256.clone())))
        .collect()
}

#[test]
fn the_plan_is_deterministic_and_carries_everything_per_speech_node() {
    let f = fx(&book(500, "Der siebte Satz."));
    let (a, b) = (plan(&f), plan(&f));
    assert_eq!(a, b);
    assert_eq!(
        serde_json::to_vec(&a).unwrap(),
        serde_json::to_vec(&b).unwrap()
    );
    assert!(a.ready());
    assert_eq!(a.chapters.len(), 5);
    assert_eq!(a.speech_nodes().count(), 25); // 5 headings + 20 sentences
    let s1 = a.speech_nodes().find(|n| n.segment == "s1").unwrap();
    assert_eq!(
        (
            s1.role.as_str(),
            s1.chapter.as_str(),
            s1.voice_revision.as_str(),
            s1.model_revision.as_str()
        ),
        ("narrator", "c1", "n1", "org/model@rev1")
    );
    assert_eq!(s1.original_text, s1.speech_text);
    assert_eq!(s1.style.style, "narrative");
    assert_eq!(s1.fingerprint.speech.len(), 64);
    // Dependency graph: acyclic, silence after its speech, marker before.
    let order = a.order().unwrap();
    assert_eq!(order.len(), a.nodes.len());
    let pos = |id: &str| order.iter().position(|n| n.id == id).unwrap();
    assert!(pos("speech:s1") < pos("silence:s1:after"));
    assert!(pos("speech:h1") < pos("marker:c1"));
    // Chapter structure: marker first, gaps between chapters but not after the last.
    assert!(a.chapters[0].nodes[0].starts_with("marker:"));
    assert!(a.node("silence:c1:gap").is_some() && a.node("silence:c5:gap").is_none());
    // A serialized plan reads back equal (apart from the casting findings that stay out).
    let back: RenderPlan = serde_json::from_slice(&serde_json::to_vec(&a).unwrap()).unwrap();
    assert_eq!(back, a);
}

#[test]
fn text_voice_dictionary_and_model_changes_invalidate_only_what_they_touch() {
    let base = fx(&book(500, "Der siebte Satz."));
    let p0 = plan(&base);

    let edited = fx(&book(500, "Der siebte Satz, geaendert."));
    let d = diff_plans(&p0, &plan(&edited));
    assert_eq!(d.speech, vec!["s7"]);
    assert!(d.added.is_empty() && d.removed.is_empty());

    // A dictionary rule changes the spoken text of exactly the segments it matches.
    let d = diff_plans(
        &p0,
        &plan_with(&base, &|t| t.replace("siebte", "sieb-te"), 1500),
    );
    assert_eq!(d.speech, vec!["s7"]);

    let mut revoiced = fx(&book(500, "Der siebte Satz."));
    revoiced
        .voices
        .values_mut()
        .find(|v| v.revision == "a1")
        .unwrap()
        .revision = "a2".into();
    let d = diff_plans(&p0, &plan(&revoiced));
    assert_eq!(d.speech.len(), 10); // the ten sentences of anna (headings are narrator)

    let mut other_model = fx(&book(500, "Der siebte Satz."));
    other_model.casting.set_model(Some(
        ModelRef::new("org/model", ModelVariant::Base, "rev2").unwrap(),
    ));
    assert_eq!(diff_plans(&p0, &plan(&other_model)).speech.len(), 25);
}

/// VTEST-04: a pure pause change renews the montage and nothing is rendered again; the added
/// silence is exact PCM zeros of exactly the right number of frames.
#[tokio::test]
async fn a_pause_change_is_only_a_new_montage_with_sample_exact_silence() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = SegmentStore::open(dir.path()).unwrap();
    let synth = FakeSynth::default();
    let f500 = fx(&book(500, "Der siebte Satz."));
    let p500 = plan(&f500);
    let r = render(&p500, &mut store, &synth, &checked()).await;
    assert_eq!(r.rendered.len(), 25);
    assert_eq!(synth.calls().len(), 25);
    let before = asset_hashes(&store);

    let f800 = fx(&book(800, "Der siebte Satz."));
    let p800 = plan(&f800);
    let d = diff_plans(&p500, &p800);
    assert!(d.speech.is_empty() && d.added.is_empty() && d.removed.is_empty());
    assert_eq!(d.silence, vec!["silence:s1:after"]);
    assert!(d.montage_changed);
    assert_eq!(p500.speech_id, p800.speech_id);
    assert_ne!(p500.montage_id, p800.montage_id);

    // No synthesis for the new plan.
    let r = render(&p800, &mut store, &synth, &checked()).await;
    assert!(r.rendered.is_empty());
    assert_eq!(r.reused.len(), 25);
    assert_eq!(synth.calls().len(), 25);
    assert_eq!(asset_hashes(&store), before);

    // Montage: chapter 1 grows by exactly 300 ms worth of frames, all of them zero.
    let fmt = book_format(&p800, &store).unwrap();
    let policy = TrimPolicy::default();
    let c = |p: &RenderPlan| {
        assemble_chapter(
            p,
            &p.chapters[0],
            &store,
            &policy,
            fmt,
            false,
            &SoundPlan::default(),
        )
        .unwrap()
    };
    let (a, b) = (c(&p500), c(&p800));
    let extra = silence_frames(800, RATE) - silence_frames(500, RATE);
    assert_eq!(extra, 7_200);
    assert_eq!(b.frames(), a.frames() + extra);
    let (Samples::Float32(sa), Samples::Float32(sb)) = (&a.samples, &b.samples) else {
        panic!()
    };
    // Find the pause: after h1 (trimmed) and s1 (trimmed). Everything before it is identical,
    // everything after the inserted block is identical, the block itself is zero.
    let h1 = store
        .record("h1")
        .unwrap()
        .selected_version()
        .unwrap()
        .clone();
    let s1 = store
        .record("s1")
        .unwrap()
        .selected_version()
        .unwrap()
        .clone();
    let trimmed = |v: &nifelheim_audiobook::Version| {
        let buf = store.read(v).unwrap();
        let (s, e, _) = nifelheim_audio::trim_range(&buf, &policy);
        e - s
    };
    // The pause starts right after the trimmed h1 and s1.
    let pause_start = (trimmed(&h1) + trimmed(&s1)) as usize;
    assert_eq!(sa[..pause_start + 12_000], sb[..pause_start + 12_000]);
    assert!(
        sb[pause_start..pause_start + 19_200]
            .iter()
            .all(|s| *s == 0.0)
    );
    assert_eq!(sa[pause_start + 12_000..], sb[pause_start + 19_200..]);
}

#[test]
fn muted_headings_are_not_spoken_and_audible_directions_are() {
    let xml = book(500, "Der siebte Satz.").replace(
        "<say id=\"s1\"",
        "<direction id=\"d1\">Er geht.</direction><say id=\"s1\"",
    );
    let mut f = fx(&xml);
    assert!(plan(&f).speech_nodes().any(|n| n.segment == "h1"));
    assert!(plan(&f).speech_nodes().all(|n| n.segment != "d1"));
    let mut a = f.casting.audibility;
    a.set(
        nifelheim_audiobook::SourceClass::Headings,
        nifelheim_audiobook::Voicing::Muted,
    );
    a.set(
        nifelheim_audiobook::SourceClass::Directions,
        nifelheim_audiobook::Voicing::Audible,
    );
    f.casting.set_audibility(a);
    let p = plan(&f);
    assert!(p.speech_nodes().all(|n| !n.segment.starts_with('h')));
    let d = p.speech_nodes().find(|n| n.segment == "d1").unwrap();
    assert_eq!(
        (d.role.as_str(), d.original_text.as_str()),
        ("narrator", "Er geht.")
    );
}

/// AT-03 shape: one corrected sentence renders one segment; every other released asset keeps
/// its hash. A released segment is never replaced without permission.
#[tokio::test]
async fn a_corrected_sentence_renders_one_segment_and_released_assets_stay_untouched() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = SegmentStore::open(dir.path()).unwrap();
    let synth = FakeSynth::default();
    let p0 = plan(&fx(&book(500, "Der siebte Satz.")));
    render(&p0, &mut store, &synth, &checked()).await;
    for n in p0.speech_nodes() {
        let v = store.record(&n.segment).unwrap().selected.unwrap();
        store.approve(&n.segment, v).unwrap();
    }
    let hashes = asset_hashes(&store);
    let old_s7 = store
        .record("s7")
        .unwrap()
        .selected_version()
        .unwrap()
        .clone();

    let p1 = plan(&fx(&book(500, "Der korrigierte siebte Satz.")));
    // Without permission: held, nothing rendered, nothing changed.
    let r = render(&p1, &mut store, &synth, &checked()).await;
    assert_eq!(
        (r.rendered.len(), r.held.clone()),
        (0, vec!["s7".to_owned()])
    );
    assert_eq!(synth.calls().len(), 25);
    assert_eq!(asset_hashes(&store), hashes);
    let blockers = export_blockers(&p1, &store);
    assert_eq!(blockers.len(), 1);
    assert_eq!(
        (blockers[0].segment.as_str(), blockers[0].code),
        ("s7", BlockerCode::Stale)
    );

    // With permission: only s7 is rendered; the others keep their hash; the old version stays.
    let o = RunOptions {
        allow_replace: BTreeSet::from(["s7".to_owned()]),
        ..checked()
    };
    let r = render(&p1, &mut store, &synth, &o).await;
    assert_eq!(r.rendered.len(), 1);
    assert_eq!(synth.calls().len(), 26);
    let after = asset_hashes(&store);
    for (id, h) in &hashes {
        if id == "s7" {
            assert_ne!(after[id], *h);
        } else {
            assert_eq!(after[id], *h, "{id}");
        }
    }
    let rec = store.record("s7").unwrap();
    assert_eq!(rec.versions.len(), 2);
    assert_eq!(rec.version(1).unwrap(), &old_s7);
    assert_eq!(rec.version(1).unwrap().state, ReleaseState::Approved);
    assert_eq!(rec.selected, Some(2));
    // The old version is still selectable (it is released: only with permission).
    assert!(store.select("s7", 1, false).is_ok()); // selected v2 is not approved
    store.select("s7", 2, true).unwrap();
    // Selecting away from an approved version needs permission.
    store.approve("s7", 2).unwrap();
    assert_eq!(
        store.select("s7", 1, false),
        Err(nifelheim_audiobook::BookError::Approved)
    );
    store.select("s7", 1, true).unwrap();
}

/// VTEST-06: an interruption during a multi-chapter render loses no finished segment.
#[tokio::test]
async fn a_killed_run_resumes_without_losing_finished_segments() {
    let dir = tempfile::tempdir().unwrap();
    let p = std::sync::Arc::new(plan(&fx(&book(500, "Der siebte Satz."))));
    let synth = std::sync::Arc::new(FakeSynth::default());
    *synth.hang_at.lock().unwrap() = Some("s11".into());

    let (p2, s2, root) = (p.clone(), synth.clone(), dir.path().to_path_buf());
    let handle = tokio::spawn(async move {
        let mut store = SegmentStore::open(&root).unwrap();
        run(&p2, &mut store, &*s2, &SignalChecker, &checked(), &never()).await
    });
    synth.reached_hang.notified().await;
    handle.abort();
    let _ = handle.await;

    // State after the "crash": everything before s11 is stored, nothing of s11.
    let finished: Vec<String> = {
        let store = SegmentStore::open(dir.path()).unwrap();
        let ids: Vec<String> = store.segments().map(|(id, _)| id.clone()).collect();
        assert!(!ids.contains(&"s11".to_owned()));
        assert_eq!(
            ids.len(),
            p.speech_nodes().position(|n| n.segment == "s11").unwrap()
        );
        ids
    };
    // Leftovers of the interrupted write: a temp file and an unlisted partial asset.
    let seg_dir = dir.path().join("audiobook/segments/s11");
    std::fs::create_dir_all(&seg_dir).unwrap();
    std::fs::write(seg_dir.join("v1.wav"), b"RIFF partial").unwrap();
    std::fs::write(
        dir.path().join("audiobook/.state.json.x.nifelheim-tmp"),
        b"half",
    )
    .unwrap();
    let hashes_before: BTreeMap<String, String> = {
        let store = SegmentStore::open(dir.path()).unwrap();
        asset_hashes(&store)
    };

    // New process: a fresh synth renders only what is missing.
    let synth2 = FakeSynth::default();
    let mut store = SegmentStore::open(dir.path()).unwrap();
    assert!(
        !dir.path()
            .join("audiobook/.state.json.x.nifelheim-tmp")
            .exists()
    );
    let r = render(&p, &mut store, &synth2, &checked()).await;
    assert_eq!(r.reused.len(), finished.len());
    assert_eq!(r.rendered.len(), 25 - finished.len());
    assert!(synth2.calls().iter().all(|c| !finished.contains(c)));
    for (id, h) in &hashes_before {
        assert_eq!(&asset_hashes(&store)[id], h, "{id} changed");
    }
    assert!(export_blockers(&p, &store).is_empty());
}

#[tokio::test]
async fn a_failing_engine_stops_the_run_but_keeps_what_is_done_and_a_corrupt_asset_is_rendered_again()
 {
    let dir = tempfile::tempdir().unwrap();
    let p = plan(&fx(&book(500, "Der siebte Satz.")));
    let synth = FakeSynth::default();
    *synth.fail_at.lock().unwrap() = Some("s3".into());
    let mut store = SegmentStore::open(dir.path()).unwrap();
    let r = render(&p, &mut store, &synth, &checked()).await;
    assert_eq!(
        r.failed,
        Some(("s3".to_owned(), "worker_crashed".to_owned()))
    );
    assert!(!r.rendered.is_empty());
    let done = r.rendered.len();
    drop(store);

    // Flip a byte in a finished asset: it no longer matches its hash.
    let mut store = SegmentStore::open(dir.path()).unwrap();
    let v = store
        .record("h1")
        .unwrap()
        .selected_version()
        .unwrap()
        .clone();
    let path = store.path_of(&v);
    let mut bytes = std::fs::read(&path).unwrap();
    let last = bytes.len() - 1;
    bytes[last] ^= 0x55;
    std::fs::write(&path, bytes).unwrap();
    assert!(store.read(&v).is_err());

    let synth = FakeSynth::default();
    let r = render(&p, &mut store, &synth, &checked()).await;
    assert!(r.failed.is_none());
    assert_eq!(synth.count("h1"), 1); // the corrupt one
    assert_eq!(r.rendered.len(), 25 - done + 1);
    assert_eq!(store.record("h1").unwrap().versions.len(), 2);
}

/// QA-04: faulty output is rendered again within a strict limit, then handed to review.
#[tokio::test]
async fn retries_are_bounded_and_exhausted_segments_go_to_review() {
    let dir = tempfile::tempdir().unwrap();
    let p = plan(&fx(&book(500, "Der siebte Satz.")));
    let synth = FakeSynth::default();
    synth.make_bad("s2", 2); // two silent renders, then fine
    synth.make_bad("s3", 99); // never fine
    let mut store = SegmentStore::open(dir.path()).unwrap();
    let o = RunOptions {
        quality_check: true,
        retry: RetryPolicy { max_attempts: 3 },
        ..RunOptions::default()
    };
    let r = render(&p, &mut store, &synth, &o).await;
    assert_eq!(synth.count("s2"), 3);
    assert_eq!(synth.count("s3"), 3);
    assert_eq!(r.review, vec!["s3"]);
    let s2 = store.record("s2").unwrap();
    assert_eq!(s2.versions.len(), 3);
    assert_eq!(s2.selected_version().unwrap().state, ReleaseState::Checked);
    let s3 = store.record("s3").unwrap().selected_version().unwrap();
    assert_eq!(s3.state, ReleaseState::Failed);
    assert!(
        s3.quality
            .as_ref()
            .unwrap()
            .findings
            .iter()
            .any(|f| f.code == nifelheim_quality::FindingCode::Silent)
    );

    // The standard export is blocked by exactly the failed segment.
    let b = export_blockers(&p, &store);
    assert_eq!(b.len(), 1);
    assert_eq!(
        (b[0].segment.as_str(), b[0].code),
        ("s3", BlockerCode::Failed)
    );
    // A later run does not loop again over it ...
    let before = synth.calls().len();
    render(&p, &mut store, &synth, &o).await;
    assert_eq!(synth.calls().len(), before);
    // ... unless asked to.
    let o2 = RunOptions {
        retry_failed: true,
        ..o
    };
    synth.make_bad("s3", 0);
    render(&p, &mut store, &synth, &o2).await;
    assert_eq!(synth.count("s3"), 4);
    assert!(export_blockers(&p, &store).is_empty());
}

#[tokio::test]
async fn the_export_gate_names_unchecked_stale_missing_rejected_and_logs_overrides() {
    let dir = tempfile::tempdir().unwrap();
    let p = plan(&fx(&book(500, "Der siebte Satz.")));
    let mut store = SegmentStore::open(dir.path()).unwrap();
    // Nothing rendered: everything is missing.
    assert_eq!(export_blockers(&p, &store).len(), 25);
    assert!(
        export_blockers(&p, &store)
            .iter()
            .all(|b| b.code == BlockerCode::Missing)
    );

    let synth = FakeSynth::default();
    render(&p, &mut store, &synth, &RunOptions::default()).await; // no quality check
    assert!(
        export_blockers(&p, &store)
            .iter()
            .all(|b| b.code == BlockerCode::Unchecked)
    );

    // A person releases one and rejects another.
    store.approve("h1", 1).unwrap();
    store.reject("s2", 1).unwrap();
    let b = export_blockers(&p, &store);
    assert!(b.iter().all(|b| b.segment != "h1"));
    assert_eq!(
        b.iter().find(|b| b.segment == "s2").unwrap().code,
        BlockerCode::Rejected
    );
    let st = status(&p, &store);
    assert_eq!(
        st.iter().find(|s| s.segment == "h1").unwrap().state,
        Some(ReleaseState::Approved)
    );

    // Overrides are logged and survive a restart.
    store
        .log_override(
            "Probeexport",
            b.iter()
                .map(|b| (b.segment.clone(), b.code.as_str().to_owned()))
                .collect(),
        )
        .unwrap();
    drop(store);
    let store = SegmentStore::open(dir.path()).unwrap();
    assert_eq!(store.overrides().len(), 1);
    assert_eq!(store.overrides()[0].reason, "Probeexport");
    assert_eq!(store.overrides()[0].blockers.len(), 24);
}

#[tokio::test]
async fn a_listening_rating_moves_the_release_state() {
    use nifelheim_quality::{ListeningRating, Verdict};
    let dir = tempfile::tempdir().unwrap();
    let p = plan(&fx(&book(500, "Der siebte Satz.")));
    let mut store = SegmentStore::open(dir.path()).unwrap();
    render(&p, &mut store, &FakeSynth::default(), &checked()).await;
    let rating = |verdict| ListeningRating {
        pronunciation: 4,
        naturalness: 3,
        voice_consistency: 5,
        verdict,
        note: Some("klingt gut".into()),
    };
    store.rate("s1", 1, rating(Verdict::Approve)).unwrap();
    assert_eq!(
        store
            .record("s1")
            .unwrap()
            .selected_version()
            .unwrap()
            .state,
        ReleaseState::Approved
    );
    store.rate("s2", 1, rating(Verdict::Rerender)).unwrap();
    assert_eq!(
        store
            .record("s2")
            .unwrap()
            .selected_version()
            .unwrap()
            .state,
        ReleaseState::Rejected
    );
    assert!(
        store
            .rate(
                "s3",
                1,
                ListeningRating {
                    pronunciation: 9,
                    ..rating(Verdict::Approve)
                }
            )
            .is_err()
    );
    assert_eq!(
        store
            .record("s1")
            .unwrap()
            .selected_version()
            .unwrap()
            .ratings
            .len(),
        1
    );
    drop(store);
    // A rejected segment is rendered again by the next run, a released one is not.
    let synth = FakeSynth::default();
    let mut store = SegmentStore::open(dir.path()).unwrap();
    render(&p, &mut store, &synth, &checked()).await;
    assert_eq!(synth.calls(), vec!["s2"]);
}

#[tokio::test]
async fn the_stop_signal_ends_a_run_at_a_segment_boundary() {
    let dir = tempfile::tempdir().unwrap();
    let p = plan(&fx(&book(500, "Der siebte Satz.")));
    let mut store = SegmentStore::open(dir.path()).unwrap();
    let synth = FakeSynth::default();
    let n = std::sync::atomic::AtomicUsize::new(0);
    let stop = || n.fetch_add(1, std::sync::atomic::Ordering::SeqCst) >= 3;
    let r = run(&p, &mut store, &synth, &SignalChecker, &checked(), &stop)
        .await
        .unwrap();
    assert!(r.interrupted);
    assert_eq!(r.rendered.len(), 3);
    assert!(Path::new(dir.path()).join("audiobook/state.json").is_file());
}

/// Role models moved the model into the per-role fingerprint. A casting without role models must
/// keep the fingerprints from before that change, or every stored version of an existing project
/// would turn stale. The values come from the code before role models were added.
#[test]
fn fingerprints_of_a_casting_without_role_models_are_unchanged() {
    let f = fx(&book(400, "Der siebte Satz."));
    let p = plan(&f);
    assert_eq!(
        p.speech_id,
        "0552247097eaa1e39c9c9a55c088432d8fbc46f9d4db697e8528fb61e7caeb3c"
    );
    assert_eq!(
        p.montage_id,
        "2144f3524eb66f5d58d7e2ef0af1a0f51bec30ce1318a600511643caafd49d04"
    );
    let first: Vec<_> = p
        .speech_nodes()
        .take(3)
        .map(|n| n.fingerprint.speech.as_str())
        .collect();
    assert_eq!(
        first,
        [
            "f60f8b5deca99337b9ef2a6fa7a4230bb0c568debc23c74e85f4e631797f8743",
            "27c66356747e666bb9c4b506d70dd0a02bfc7400f78b2709314ced3b9f46226c",
            "b79193367db76c17bf639184c6774011a6374ad46beb0d7fdcd84853381a818d",
        ]
    );
}

/// A segment stored at another sample rate (another model) is converted in memory when the
/// chapter is assembled: same length in seconds, stored asset untouched, listed as resampled.
#[tokio::test]
async fn a_segment_with_another_sample_rate_is_resampled_in_the_montage() {
    let plain = {
        let dir = tempfile::tempdir().unwrap();
        let mut store = SegmentStore::open(dir.path()).unwrap();
        let p = plan(&fx(&book(500, "Der siebte Satz.")));
        render(&p, &mut store, &FakeSynth::default(), &checked()).await;
        let fmt = book_format(&p, &store).unwrap();
        assemble_chapter(
            &p,
            &p.chapters[0],
            &store,
            &TrimPolicy::default(),
            fmt,
            false,
            &SoundPlan::default(),
        )
        .unwrap()
        .frames()
    };
    let dir = tempfile::tempdir().unwrap();
    let mut store = SegmentStore::open(dir.path()).unwrap();
    let synth = FakeSynth::default();
    synth.hi_rate.lock().unwrap().insert("s2".into());
    let p = plan(&fx(&book(500, "Der siebte Satz.")));
    render(&p, &mut store, &synth, &checked()).await;
    let fmt = book_format(&p, &store).unwrap();
    assert_eq!(fmt, (RATE, 1));
    assert_eq!(
        store
            .record("s2")
            .unwrap()
            .selected_version()
            .unwrap()
            .sample_rate,
        48_000
    );
    assert_eq!(resampled_segments(&p, &store, fmt), vec!["s2".to_owned()]);
    let a = assemble_chapter(
        &p,
        &p.chapters[0],
        &store,
        &TrimPolicy::default(),
        fmt,
        false,
        &SoundPlan::default(),
    )
    .unwrap();
    assert_eq!(a.sample_rate, RATE);
    assert!(
        a.frames().abs_diff(plain) <= 2400,
        "{} vs {plain}",
        a.frames()
    );
}

/// Roles delivered at different levels end up equally loud: one gain per role over the whole
/// book, filters before the measurement, a peak limiter after the gain (ADR 0027).
#[tokio::test]
async fn roles_are_leveled_to_the_same_loudness_with_one_gain_each() {
    use nifelheim_audio::{RoleSound, measure_loudness};
    let dir = tempfile::tempdir().unwrap();
    let mut store = SegmentStore::open(dir.path()).unwrap();
    let synth = FakeSynth::default();
    synth.role_amp.lock().unwrap().insert("anna".into(), 0.08);
    let p = plan(&fx(&book(500, "Der siebte Satz.")));
    render(&p, &mut store, &synth, &checked()).await;
    let fmt = book_format(&p, &store).unwrap();
    let mut sound = SoundPlan::default();
    for role in ["narrator", "anna"] {
        sound.groups.insert(role.into(), role.into());
    }
    sound.roles.insert(
        "anna".into(),
        RoleSound {
            high_pass_hz: Some(80.0),
            ..RoleSound::default()
        },
    );
    let levels = measure_groups(&p, &store, fmt, &sound).unwrap();
    let narrator = levels["narrator"].integrated_lufs.unwrap();
    let anna = levels["anna"].integrated_lufs.unwrap();
    // 0.4 against 0.08 is about 14 dB.
    assert!((narrator - anna - 14.0).abs() < 1.0, "{narrator} {anna}");
    sound.ceiling_dbfs = -1.0;
    sound.gains = levels
        .iter()
        .map(|(g, l)| (g.clone(), -20.0 - l.integrated_lufs.unwrap()))
        .collect();
    // Each role's audio in the montage now measures the target.
    let only = |role: &str| {
        let mut one = sound.clone();
        one.gains.retain(|g, _| g == role);
        let other = if role == "anna" { "narrator" } else { "anna" };
        one.gains.insert(other.into(), -200.0);
        let audio = assemble_chapter(
            &p,
            &p.chapters[0],
            &store,
            &TrimPolicy::default(),
            fmt,
            false,
            &one,
        )
        .unwrap();
        measure_loudness(&audio).unwrap().integrated_lufs.unwrap()
    };
    for role in ["narrator", "anna"] {
        let l = only(role);
        assert!((l - -20.0).abs() < 0.6, "{role} {l}");
    }
    // Without gains nothing is leveled: the default plan is the plain montage.
    let plain = assemble_chapter(
        &p,
        &p.chapters[0],
        &store,
        &TrimPolicy::default(),
        fmt,
        false,
        &SoundPlan::default(),
    )
    .unwrap();
    let neutral = SoundPlan {
        groups: sound.groups.clone(),
        ..SoundPlan::default()
    };
    let same = assemble_chapter(
        &p,
        &p.chapters[0],
        &store,
        &TrimPolicy::default(),
        fmt,
        false,
        &neutral,
    )
    .unwrap();
    assert_eq!(plain, same);
}
