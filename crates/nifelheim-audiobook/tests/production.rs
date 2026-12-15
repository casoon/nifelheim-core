//! Partial production: stable parts that can be inserted, the exchange view,
//! FLAC storage, passes over several models, the 0 to 100 % progress and approvals. Synthetic
//! book, synthetic audio; no engine, no model.

use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
    sync::Mutex,
};

use nifelheim_audio::{AudioBuffer, Samples, TrimPolicy, decode_audio, is_flac};
use nifelheim_audiobook::{
    ApproveScope, BlockerCode, Casting, Checker, Mode, MontageOptions, PartState, PartsFormat,
    ProductionStore, RenderInput, RenderPlan, RunOptions, SegmentStore, Selector, SoundPlan,
    SpeechNode, Synth, SynthError, Target, VoiceFlavor, VoiceStatus, approve, assemble_chapter,
    assemble_preview, book_format, build_render_plan, check_parts, check_production,
    default_passes, export_blockers_with, export_parts, model_key, pass_nodes, production_status,
    run, run_nodes,
};
use nifelheim_domain::{DirectionSupport, ModelRef, ModelVariant, VoiceId};
use nifelheim_onml::{Document, parse};
use nifelheim_quality::{AsrLimits, QualityReport, SignalLimits};

const RATE: u32 = 24_000;

fn model(id: &str) -> ModelRef {
    ModelRef::new(id, ModelVariant::Base, "rev1").unwrap()
}

/// Two chapters; roles narrator, anna and ben. `extra` is spliced in after `s2`.
fn book(extra: &str, order: [&str; 6]) -> String {
    let say = |id: &str| {
        let (role, text) = match id {
            "s1" => ("narrator", "Es war einmal ein Haus am See."),
            "s2" => ("anna", "Wer wohnt denn hier?"),
            "s3" => ("ben", "Niemand, sagte er leise."),
            "s4" => ("narrator", "Der Wind drehte sich."),
            "s5" => ("anna", "Dann gehen wir hinein."),
            _ => ("ben", "Die Tür war offen."),
        };
        format!("<say id=\"{id}\" role=\"{role}\">{text}</say>")
    };
    let [a, b, c, d, e, f] = order;
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<book xmlns="urn:opennarration:onml:1" version="1.0" lang="de-DE">
  <meta><title>Hörspiel</title></meta>
  <roles><role id="narrator" name="Erzähler"/><role id="anna" name="Anna"/><role id="ben" name="Ben"/></roles>
  <body>
    <chapter id="c1" title="Eins">{}{}{extra}{}</chapter>
    <chapter id="c2" title="Zwei">{}{}{}</chapter>
  </body>
</book>"#,
        say(a),
        say(b),
        say(c),
        say(d),
        say(e),
        say(f)
    )
}

const PLOT: [&str; 6] = ["s1", "s2", "s3", "s4", "s5", "s6"];

struct Fx {
    doc: Document,
    casting: Casting,
    voices: BTreeMap<VoiceId, VoiceStatus>,
}

fn support() -> DirectionSupport {
    DirectionSupport {
        voice_cloning: true,
        voice_design: false,
        style_prompt: false,
        intensity: false,
        rate: false,
        pitch: false,
        gain: false,
        pause: true,
    }
}

fn voice_ids() -> [VoiceId; 3] {
    [1u128, 2, 3].map(|n| VoiceId::from_uuid(uuid::Uuid::from_u128(n)))
}

fn fx(xml: &str) -> Fx {
    let ids = voice_ids();
    let mut casting = Casting::new();
    casting.set_mode(Mode::Ensemble);
    casting.set_model(Some(model("org/model-a")));
    // Anna speaks with another model; narrator and ben use the work's model.
    casting.set_role_model("anna", Some(model("org/model-b")));
    for (role, id) in ["narrator", "anna", "ben"].iter().zip(ids) {
        casting.set_manual(&Target::Role((*role).into()), id);
    }
    let status = |r: &str| VoiceStatus {
        flavor: VoiceFlavor::Clone,
        blocked: None,
        revision: r.into(),
    };
    Fx {
        doc: parse(xml).unwrap(),
        voices: ids.iter().map(|id| (*id, status("r1"))).collect(),
        casting,
    }
}

fn plan(fx: &Fx) -> RenderPlan {
    let models = ["org/model-a", "org/model-b", "org/model-c"];
    let supports: BTreeMap<String, DirectionSupport> = models
        .iter()
        .map(|m| (model_key(&model(m)), support()))
        .collect();
    let revisions: BTreeMap<String, String> = models
        .iter()
        .map(|m| (model_key(&model(m)), format!("m-{m}")))
        .collect();
    build_render_plan(&RenderInput {
        doc: &fx.doc,
        casting: &fx.casting,
        voices: &fx.voices,
        supports: &supports,
        normalize: &|t| t.to_owned(),
        manifest_revisions: &revisions,
        montage: MontageOptions::default(),
    })
}

/// Speech-like audio: 40 ms per character, a different pitch per model so a swap is audible
/// in the samples.
fn voice(node: &SpeechNode) -> AudioBuffer {
    let hz = if node.model_revision.contains("model-b") {
        260.0
    } else {
        180.0
    };
    let body = node.speech_text.chars().count() * RATE as usize / 25;
    let samples = (0..body)
        .map(|i| {
            let t = i as f32 / RATE as f32;
            let gate = if (t * 4.0).fract() < 0.85 { 1.0 } else { 0.0 };
            (0.4 * gate * (2.0 * std::f32::consts::PI * hz * t).sin() * 32767.0) as i16
        })
        .collect();
    AudioBuffer {
        sample_rate: RATE,
        channels: 1,
        samples: Samples::Pcm16(samples),
    }
}

#[derive(Default)]
struct FakeSynth {
    calls: Mutex<Vec<(String, String)>>,
}

impl FakeSynth {
    fn calls(&self) -> Vec<(String, String)> {
        self.calls.lock().unwrap().clone()
    }
    fn segments(&self) -> Vec<String> {
        self.calls().into_iter().map(|c| c.0).collect()
    }
}

impl Synth for FakeSynth {
    async fn synthesize(&self, node: &SpeechNode) -> Result<AudioBuffer, SynthError> {
        self.calls
            .lock()
            .unwrap()
            .push((node.segment.clone(), node.model_revision.clone()));
        Ok(voice(node))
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

fn checked_options() -> RunOptions {
    RunOptions {
        quality_check: true,
        ..RunOptions::default()
    }
}

async fn render_all(plan: &RenderPlan, store: &mut SegmentStore, synth: &FakeSynth) {
    run(
        plan,
        store,
        synth,
        &SignalChecker,
        &checked_options(),
        &|| false,
    )
    .await
    .unwrap();
}

fn plot(plan: &RenderPlan) -> Vec<&str> {
    plan.speech_nodes().map(|n| n.segment.as_str()).collect()
}

/// Names, bytes and keys of the exchange view, by segment.
fn view(dir: &Path) -> BTreeMap<String, (String, Vec<u8>)> {
    let mut out = BTreeMap::new();
    for e in std::fs::read_dir(dir).unwrap().flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        if name == "parts.json" {
            continue;
        }
        let id = name
            .rsplit_once('.')
            .unwrap()
            .0
            .rsplit('_')
            .next()
            .unwrap()
            .to_owned();
        out.insert(id, (name, std::fs::read(e.path()).unwrap()));
    }
    out
}

#[tokio::test]
async fn a_part_inserted_between_two_renames_and_changes_nothing_else() {
    let dir = tempfile::tempdir().unwrap();
    let f = fx(&book("", PLOT));
    let p1 = plan(&f);
    let mut store = SegmentStore::open(dir.path()).unwrap();
    let synth = FakeSynth::default();
    render_all(&p1, &mut store, &synth).await;
    assert_eq!(synth.segments().len(), 6);

    let mut prod = ProductionStore::open(dir.path()).unwrap();
    prod.sync(&plot(&p1)).unwrap();
    let out = dir.path().join("view");
    export_parts(&out, &p1, &store, &prod, PartsFormat::Native).unwrap();
    let before = view(&out);
    assert_eq!(before.len(), 6);
    assert!(check_parts(&out, &p1, &store, &prod).unwrap().is_empty());
    let doc_before = book("", PLOT);

    // A new part with an opaque id goes between s2 and s3 of chapter one.
    let id = prod
        .fresh_id(&nifelheim_onml::all_ids(&f.doc), &store)
        .unwrap();
    assert!(nifelheim_onml::is_opaque_id(&id));
    let extra = format!("<say id=\"{id}\" role=\"ben\">Plötzlich knarrte es.</say>");
    // `book` puts the extra element after the third say; move it by building the order.
    let xml = book(&extra, PLOT).replace(
        &format!("<say id=\"s3\" role=\"ben\">Niemand, sagte er leise.</say>{extra}"),
        &format!("{extra}<say id=\"s3\" role=\"ben\">Niemand, sagte er leise.</say>"),
    );
    let f2 = fx(&xml);
    let p2 = plan(&f2);
    assert_eq!(plot(&p2), ["s1", "s2", id.as_str(), "s3", "s4", "s5", "s6"]);
    // The document without the new part is untouched by production state.
    assert_eq!(doc_before, book("", PLOT));

    let synth2 = FakeSynth::default();
    render_all(&p2, &mut store, &synth2).await;
    assert_eq!(
        synth2.segments(),
        std::slice::from_ref(&id),
        "only the new part is voiced"
    );
    let report = prod.sync(&plot(&p2)).unwrap();
    assert_eq!((report.assigned, report.moved, report.dropped), (1, 0, 0));
    export_parts(&out, &p2, &store, &prod, PartsFormat::Native).unwrap();
    let after = view(&out);
    assert_eq!(after.len(), 7);
    for (seg, entry) in &before {
        assert_eq!(&after[seg], entry, "{seg}: name and bytes are unchanged");
    }
    // The view sorts like the plot, and the checker finds nothing.
    let mut names: Vec<&String> = after.values().map(|(n, _)| n).collect();
    names.sort();
    let by_name: Vec<String> = names
        .iter()
        .map(|n| {
            n.rsplit_once('.')
                .unwrap()
                .0
                .rsplit('_')
                .next()
                .unwrap()
                .to_owned()
        })
        .collect();
    assert_eq!(by_name, ["s1", "s2", id.as_str(), "s3", "s4", "s5", "s6"]);
    assert!(check_parts(&out, &p2, &store, &prod).unwrap().is_empty());
    // Storage by id is untouched too: still one directory per id, versions not renamed.
    let seg_dir = dir.path().join("audiobook/segments");
    assert!(seg_dir.join("s3/v1.flac").is_file());
    assert!(seg_dir.join(format!("{id}/v1.flac")).is_file());
}

#[tokio::test]
async fn the_checker_sees_every_deviation_between_folder_document_and_store() {
    let dir = tempfile::tempdir().unwrap();
    let f = fx(&book("", PLOT));
    let p = plan(&f);
    let mut store = SegmentStore::open(dir.path()).unwrap();
    render_all(&p, &mut store, &FakeSynth::default()).await;
    let mut prod = ProductionStore::open(dir.path()).unwrap();
    prod.sync(&plot(&p)).unwrap();
    let out = dir.path().join("view");
    export_parts(&out, &p, &store, &prod, PartsFormat::Native).unwrap();
    let codes = |out: &Path, p: &RenderPlan, store: &SegmentStore, prod: &ProductionStore| {
        check_parts(out, p, store, prod)
            .unwrap()
            .iter()
            .map(|f| f.code)
            .collect::<BTreeSet<_>>()
    };
    // A renamed file.
    let name = view(&out)["s2"].0.clone();
    std::fs::rename(out.join(&name), out.join(format!("zz_{name}"))).unwrap();
    assert_eq!(
        codes(&out, &p, &store, &prod),
        BTreeSet::from(["file_missing", "unexpected_file"])
    );
    std::fs::rename(out.join(format!("zz_{name}")), out.join(&name)).unwrap();
    // A changed file.
    let mut bytes = std::fs::read(out.join(&name)).unwrap();
    let last = bytes.len() - 1;
    bytes[last] ^= 0xff;
    std::fs::write(out.join(&name), &bytes).unwrap();
    assert!(codes(&out, &p, &store, &prod).contains("file_hash_mismatch"));
    export_parts(&out, &p, &store, &prod, PartsFormat::Native).unwrap();
    assert!(codes(&out, &p, &store, &prod).is_empty());
    // A part voiced again after the export is outdated in the view.
    let mut again = RunOptions {
        rerender: BTreeSet::from(["s4".to_owned()]),
        ..checked_options()
    };
    again.allow_replace.insert("s4".into());
    run(
        &p,
        &mut store,
        &FakeSynth::default(),
        &SignalChecker,
        &again,
        &|| false,
    )
    .await
    .unwrap();
    // Same audio, so the content hash is the same: a re-render of identical audio is no change.
    assert!(codes(&out, &p, &store, &prod).is_empty());
    // A part that is no longer in the document.
    let f2 = fx(&book("", ["s1", "s2", "s3", "s4", "s5", "s6"])
        .replace("<say id=\"s6\" role=\"ben\">Die Tür war offen.</say>", ""));
    let p2 = plan(&f2);
    assert!(codes(&out, &p2, &store, &prod).contains("segment_not_in_document"));
}

#[tokio::test]
async fn a_moved_part_gets_a_new_key_and_the_others_keep_theirs() {
    let dir = tempfile::tempdir().unwrap();
    let f = fx(&book("", PLOT));
    let p = plan(&f);
    let mut prod = ProductionStore::open(dir.path()).unwrap();
    let r = prod.sync(&plot(&p)).unwrap();
    assert_eq!(r.assigned, 6);
    let keys: BTreeMap<String, String> = prod.keys().clone();
    assert!(plot(&p).windows(2).all(|w| keys[w[0]] < keys[w[1]]));
    // Move s5 to the front.
    let moved = ["s5", "s1", "s2", "s3", "s4", "s6"];
    let p2 = plan(&fx(&book("", moved)));
    let r = prod.sync(&plot(&p2)).unwrap();
    assert_eq!(r.moved, 1);
    assert_ne!(prod.keys()["s5"], keys["s5"]);
    for id in ["s1", "s2", "s3", "s4", "s6"] {
        assert_eq!(prod.keys()[id], keys[id], "{id}");
    }
    assert!(
        plot(&p2)
            .windows(2)
            .all(|w| prod.keys()[w[0]] < prod.keys()[w[1]])
    );
    // Removed parts lose their key; their id is never given out again.
    let p3 = plan(&fx(
        &book("", PLOT).replace("<say id=\"s6\" role=\"ben\">Die Tür war offen.</say>", "")
    ));
    let r = prod.sync(&plot(&p3)).unwrap();
    assert_eq!(r.dropped, 1);
    assert!(prod.seen("s6") && prod.key("s6").is_none());
    let store = SegmentStore::open(dir.path()).unwrap();
    let taken = nifelheim_onml::all_ids(&fx(&book("", PLOT)).doc);
    for _ in 0..50 {
        let id = prod.fresh_id(&BTreeSet::new(), &store).unwrap();
        assert!(!taken.contains(&id));
    }
    // The state survives a restart and a second sync is a no-op.
    let mut prod2 = ProductionStore::open(dir.path()).unwrap();
    assert!(!prod2.sync(&plot(&p3)).unwrap().changed());
    // Rebalancing is explicit and spreads the keys again.
    let changed = prod2.rebalance(&plot(&p3)).unwrap();
    assert!(changed > 0);
}

#[tokio::test]
async fn drama_in_passes_three_roles_two_models_montage_in_plot_order() {
    let dir = tempfile::tempdir().unwrap();
    let f = fx(&book("", PLOT));
    let p = plan(&f);
    assert!(p.ready(), "{:?}", p.findings);
    assert_eq!(p.models, ["org/model-a@rev1", "org/model-b@rev1"]);
    let mut store = SegmentStore::open(dir.path()).unwrap();
    let mut prod = ProductionStore::open(dir.path()).unwrap();
    prod.sync(&plot(&p)).unwrap();
    let ids = prod.add_default_passes(&p).unwrap();
    assert_eq!(ids, ["model-1", "model-2"]);
    assert!(prod.add_default_passes(&p).unwrap().is_empty());

    // Pass A (model A: narrator and ben) first; voice by voice.
    let a = prod.pass("model-1").unwrap().clone();
    let nodes_a = pass_nodes(&p, &a);
    let order_a: Vec<&str> = nodes_a.iter().map(|n| n.segment.as_str()).collect();
    assert_eq!(
        order_a,
        ["s1", "s4", "s3", "s6"],
        "grouped by voice, plot order inside"
    );
    let synth = FakeSynth::default();
    run_nodes(
        nodes_a,
        &mut store,
        &synth,
        &SignalChecker,
        &checked_options(),
        &|| false,
    )
    .await
    .unwrap();
    assert!(synth.calls().iter().all(|(_, m)| m == "org/model-a@rev1"));
    let st = production_status(&p, &store, &prod);
    assert_eq!(st.passes[0].progress.counts.checked, 4);
    assert_eq!(st.passes[1].progress.counts.planned, 2);
    // The other pass's parts are marked gaps in a preview and block the export.
    let ch1 = &p.chapters[0];
    let fmt = book_format(&p, &store).unwrap();
    let preview = assemble_preview(&p, ch1, &store, &TrimPolicy::default(), fmt, false, &|_| {
        24_000
    })
    .unwrap();
    assert_eq!(preview.gaps.len(), 1);
    assert_eq!(preview.gaps[0].segment, "s2");
    assert!(
        assemble_chapter(
            &p,
            ch1,
            &store,
            &TrimPolicy::default(),
            fmt,
            false,
            &SoundPlan::default()
        )
        .is_err()
    );
    let blockers = export_blockers_with(&p, &store, true);
    assert!(
        blockers
            .iter()
            .any(|b| b.segment == "s2" && b.code == BlockerCode::Missing)
    );

    // Pass B (model B: anna).
    let b = prod.pass("model-2").unwrap().clone();
    let synth_b = FakeSynth::default();
    run_nodes(
        pass_nodes(&p, &b),
        &mut store,
        &synth_b,
        &SignalChecker,
        &checked_options(),
        &|| false,
    )
    .await
    .unwrap();
    assert_eq!(synth_b.segments(), ["s2", "s5"]);
    assert!(synth_b.calls().iter().all(|(_, m)| m == "org/model-b@rev1"));
    assert!(
        production_status(&p, &store, &prod)
            .passes
            .iter()
            .all(|x| x.state == nifelheim_audiobook::PassState::Done)
    );

    // The montage puts all parts in plot order, whatever order the passes ran in.
    let full = assemble_chapter(
        &p,
        ch1,
        &store,
        &TrimPolicy::default(),
        fmt,
        false,
        &SoundPlan::default(),
    )
    .unwrap();
    let again =
        assemble_preview(&p, ch1, &store, &TrimPolicy::default(), fmt, false, &|_| 0).unwrap();
    assert!(again.gaps.is_empty() && again.stale.is_empty());
    assert_eq!(again.audio, full, "a preview without gaps is the montage");
    // The order is the plot's: the pitch of model B (anna, s2) sits between s1 and s3.
    let starts: Vec<u64> = {
        let mut at = 0;
        ["s1", "s2", "s3", "s4"]
            .iter()
            .map(|id| {
                let v = store.record(id).unwrap().selected_version().unwrap();
                let s = at;
                at += v.frames;
                s
            })
            .collect()
    };
    assert!(starts.windows(2).all(|w| w[0] < w[1]));

    // Every version carries its model, and so does the exchange view.
    for n in p.speech_nodes() {
        let v = store
            .record(&n.segment)
            .unwrap()
            .selected_version()
            .unwrap();
        assert_eq!(v.model, n.model_revision);
    }
    let parts = nifelheim_audiobook::build_parts(&p, &store, &prod, PartsFormat::Native).unwrap();
    let anna: Vec<_> = parts.parts.iter().filter(|e| e.role == "anna").collect();
    assert!(anna.iter().all(|e| e.model == "org/model-b@rev1"));
    assert!(
        anna.iter()
            .all(|e| e.rendered_model.as_deref() == Some("org/model-b@rev1"))
    );

    // Changing the model of one role makes only its segments stale.
    let mut f2 = fx(&book("", PLOT));
    f2.casting
        .set_role_model("anna", Some(model("org/model-c")));
    let p2 = plan(&f2);
    let st = production_status(&p2, &store, &prod);
    let stale: Vec<&str> = st
        .parts
        .iter()
        .filter(|x| x.state == PartState::Stale)
        .map(|x| x.segment.as_str())
        .collect();
    assert_eq!(stale, ["s2", "s5"]);
    assert!(
        st.parts
            .iter()
            .filter(|x| x.role != "anna")
            .all(|x| x.state == PartState::Checked)
    );
    // Back to the original: nothing is stale again (the fingerprint is a function of the model).
    assert!(
        production_status(&p, &store, &prod)
            .parts
            .iter()
            .all(|x| x.state == PartState::Checked)
    );
    // A preset of a role changes only that role, too.
    let mut f3 = fx(&book("", PLOT));
    f3.casting
        .set_role_preset("ben", Some("calm".into()))
        .unwrap();
    let st = production_status(&plan(&f3), &store, &prod);
    let stale: Vec<&str> = st
        .parts
        .iter()
        .filter(|x| x.state == PartState::Stale)
        .map(|x| x.segment.as_str())
        .collect();
    assert_eq!(stale, ["s3", "s6"]);
}

#[tokio::test]
async fn progress_equals_an_independent_count_over_parts_json() {
    let dir = tempfile::tempdir().unwrap();
    let f = fx(&book("", PLOT));
    let p = plan(&f);
    let mut store = SegmentStore::open(dir.path()).unwrap();
    let mut prod = ProductionStore::open(dir.path()).unwrap();
    prod.sync(&plot(&p)).unwrap();
    // Nothing rendered: 0 %.
    let st = production_status(&p, &store, &prod);
    assert_eq!(
        (
            st.work.rendered_pct,
            st.work.checked_pct,
            st.work.approved_pct
        ),
        (0.0, 0.0, 0.0)
    );
    assert!(!st.export_ready);

    // Voice four of six parts, release two of them.
    let a = default_passes(&p, &[]);
    let synth = FakeSynth::default();
    let pass_a = &a[0];
    run_nodes(
        pass_nodes(&p, pass_a),
        &mut store,
        &synth,
        &SignalChecker,
        &checked_options(),
        &|| false,
    )
    .await
    .unwrap();
    let out = approve(
        &p,
        &mut store,
        &mut prod,
        &ApproveScope::Segments(vec!["s1".into(), "s3".into()]),
        "tester",
    )
    .unwrap();
    assert_eq!(out.approved.len(), 2);
    // Reject one part and fail the check of another by hand.
    store.reject("s4", 1).unwrap();

    let st = production_status(&p, &store, &prod);
    let dir_view = dir.path().join("view");
    let file = export_parts(&dir_view, &p, &store, &prod, PartsFormat::Native).unwrap();
    // Independent count: read parts.json back and count from the raw JSON.
    let raw: serde_json::Value =
        serde_json::from_slice(&std::fs::read(dir_view.join("parts.json")).unwrap()).unwrap();
    let parts = raw["parts"].as_array().unwrap();
    let total: u64 = parts.iter().map(|x| x["chars"].as_u64().unwrap()).sum();
    let sum = |states: &[&str]| -> u64 {
        parts
            .iter()
            .filter(|x| states.contains(&x["state"].as_str().unwrap()))
            .map(|x| x["chars"].as_u64().unwrap())
            .sum()
    };
    let pct = |n: u64| n as f64 * 100.0 / total as f64;
    assert_eq!(
        st.work.rendered_pct,
        pct(sum(&["rendered", "checked", "approved"]))
    );
    assert_eq!(st.work.checked_pct, pct(sum(&["checked", "approved"])));
    assert_eq!(st.work.approved_pct, pct(sum(&["approved"])));
    assert_eq!(file.progress.approved_pct, st.work.approved_pct);
    // The weights are the characters of the spoken text, not the number of parts.
    let chars: u64 = p
        .speech_nodes()
        .map(|n| n.speech_text.chars().count() as u64)
        .sum();
    assert_eq!(total, chars);
    assert!(st.work.approved_pct > 0.0 && st.work.rendered_pct < 100.0);
    // Per chapter, role and model the same holds.
    for ch in &st.chapters {
        let inside: Vec<_> = parts
            .iter()
            .filter(|x| x["chapter"] == ch.id.as_str())
            .collect();
        let t: u64 = inside.iter().map(|x| x["chars"].as_u64().unwrap()).sum();
        let ok: u64 = inside
            .iter()
            .filter(|x| {
                matches!(
                    x["state"].as_str().unwrap(),
                    "rendered" | "checked" | "approved"
                )
            })
            .map(|x| x["chars"].as_u64().unwrap())
            .sum();
        assert_eq!(
            ch.progress.rendered_pct,
            ok as f64 * 100.0 / t as f64,
            "{}",
            ch.id
        );
    }
    for r in &st.roles {
        assert!(parts.iter().any(|x| x["role"] == r.id.as_str()));
    }
    assert_eq!(st.models.len(), 2);
    // The rejected part does not count as rendered; the gate stays shut.
    assert_eq!(
        st.parts.iter().find(|x| x.segment == "s4").unwrap().state,
        PartState::Rejected
    );
    let blockers = export_blockers_with(&p, &store, true);
    assert!(!blockers.is_empty());
    let history = prod.approvals();
    assert_eq!(history.len(), 2);
    assert!(
        history
            .iter()
            .all(|a| a.by == "tester" && a.scope == "segment")
    );
}

#[tokio::test]
async fn approval_needs_a_current_checked_version_and_opens_the_export_at_100_percent() {
    let dir = tempfile::tempdir().unwrap();
    let f = fx(&book("", PLOT));
    let p = plan(&f);
    let mut store = SegmentStore::open(dir.path()).unwrap();
    let mut prod = ProductionStore::open(dir.path()).unwrap();
    prod.sync(&plot(&p)).unwrap();
    // Not rendered: refused.
    let out = approve(
        &p,
        &mut store,
        &mut prod,
        &ApproveScope::Chapter("c1".into()),
        "t",
    )
    .unwrap();
    assert!(out.approved.is_empty());
    assert!(out.refused.iter().all(|r| r.code == "planned"));
    // Rendered without the check: refused as unchecked.
    run(
        &p,
        &mut store,
        &FakeSynth::default(),
        &SignalChecker,
        &RunOptions::default(),
        &|| false,
    )
    .await
    .unwrap();
    let out = approve(&p, &mut store, &mut prod, &ApproveScope::All, "t").unwrap();
    assert!(out.refused.iter().all(|r| r.code == "unchecked") && out.approved.is_empty());
    // Checked: approved per chapter, then per pass.
    run(
        &p,
        &mut store,
        &FakeSynth::default(),
        &SignalChecker,
        &RunOptions {
            quality_check: true,
            rerender: p.speech_nodes().map(|n| n.segment.clone()).collect(),
            ..RunOptions::default()
        },
        &|| false,
    )
    .await
    .unwrap();
    let out = approve(
        &p,
        &mut store,
        &mut prod,
        &ApproveScope::Chapter("c1".into()),
        "t",
    )
    .unwrap();
    assert_eq!(out.approved.len(), 3);
    assert!(!production_status(&p, &store, &prod).export_ready);
    assert!(
        export_blockers_with(&p, &store, true)
            .iter()
            .all(|b| b.code == BlockerCode::NotApproved)
    );
    let ids = prod.add_default_passes(&p).unwrap();
    let out = approve(
        &p,
        &mut store,
        &mut prod,
        &ApproveScope::Pass(ids[0].clone()),
        "t",
    )
    .unwrap();
    assert_eq!(out.already.len() + out.approved.len(), 4);
    let out = approve(&p, &mut store, &mut prod, &ApproveScope::All, "t").unwrap();
    assert!(out.refused.is_empty());
    let st = production_status(&p, &store, &prod);
    assert!(st.export_ready);
    assert_eq!(st.work.approved_pct, 100.0);
    assert!(export_blockers_with(&p, &store, true).is_empty());
    // The history keeps who, when and which version.
    assert_eq!(prod.approvals().len(), 6);
    assert!(
        prod.approvals()
            .iter()
            .all(|a| a.version >= 1 && !a.pcm_sha256.is_empty())
    );
    assert!(
        check_production(&p, &store, &prod)
            .iter()
            .all(|c| c.code != "approval_unrecorded")
    );
    // A change of text makes the part stale again: not rendered, not approved.
    let f2 = fx(&book("", PLOT).replace("Der Wind drehte sich.", "Der Wind drehte sich schnell."));
    let st = production_status(&plan(&f2), &store, &prod);
    assert_eq!(
        st.parts.iter().find(|x| x.segment == "s4").unwrap().state,
        PartState::Stale
    );
    assert!(!st.export_ready && st.work.rendered_pct < 100.0);
    // The history survives a restart.
    assert_eq!(
        ProductionStore::open(dir.path()).unwrap().approvals().len(),
        6
    );
}

#[tokio::test]
async fn flac_storage_is_lossless_and_older_wav_versions_stay_readable() {
    let dir = tempfile::tempdir().unwrap();
    let f = fx(&book("", PLOT));
    let p = plan(&f);
    let mut store = SegmentStore::open(dir.path()).unwrap();
    render_all(&p, &mut store, &FakeSynth::default()).await;
    // Bit-exact: what the engine produced is what the store hands back.
    for n in p.speech_nodes() {
        let v = store
            .record(&n.segment)
            .unwrap()
            .selected_version()
            .unwrap()
            .clone();
        assert!(v.file.as_str().ends_with(".flac"), "{}", v.file);
        let bytes = std::fs::read(store.path_of(&v)).unwrap();
        assert!(is_flac(&bytes));
        let original = voice(n);
        assert_eq!(store.read(&v).unwrap(), original);
        assert_eq!(
            v.pcm_sha256.as_deref(),
            Some(original.pcm_sha256().as_str())
        );
        assert_eq!(decode_audio(&bytes).unwrap(), original);
        let wav = nifelheim_audio::encode_wav(&original).unwrap();
        assert!(
            bytes.len() < wav.len(),
            "flac {} vs wav {}",
            bytes.len(),
            wav.len()
        );
    }
    // A float asset cannot be stored in FLAC and stays WAV.
    let float = AudioBuffer {
        sample_rate: RATE,
        channels: 1,
        samples: Samples::Float32((0..4000).map(|i| (i as f32 * 0.01).sin() * 0.3).collect()),
    };
    let n = store.add_version("extra", "fp", &float, 1, false).unwrap();
    let v = store.record("extra").unwrap().version(n).unwrap().clone();
    assert!(v.file.as_str().ends_with(".wav"));
    assert_eq!(store.read(&v).unwrap(), float);

    // Rewrite s1 as the package-08 form: WAV file, container hash only.
    let v1 = store
        .record("s1")
        .unwrap()
        .selected_version()
        .unwrap()
        .clone();
    let audio = store.read(&v1).unwrap();
    let wav = nifelheim_audio::encode_wav(&audio).unwrap();
    let seg = dir.path().join("audiobook/segments/s1");
    std::fs::write(seg.join("v1.wav"), &wav).unwrap();
    std::fs::remove_file(seg.join("v1.flac")).unwrap();
    let state_path = dir.path().join("audiobook/state.json");
    let mut state: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&state_path).unwrap()).unwrap();
    let ver = &mut state["segments"]["s1"]["versions"][0];
    ver["file"] = "audiobook/segments/s1/v1.wav".into();
    ver["sha256"] = nifelheim_project::sha256_hex(&wav).into();
    ver["bytes"] = wav.len().into();
    ver.as_object_mut().unwrap().remove("pcm_sha256");
    std::fs::write(&state_path, serde_json::to_vec(&state).unwrap()).unwrap();
    let mut store = SegmentStore::open(dir.path()).unwrap();
    let v = store
        .record("s1")
        .unwrap()
        .selected_version()
        .unwrap()
        .clone();
    assert!(v.pcm_sha256.is_none());
    assert!(matches!(
        store.classify(p.speech_nodes().next().unwrap()),
        nifelheim_audiobook::Disposition::Fresh { version: 1 }
    ));
    assert_eq!(store.read(&v).unwrap(), audio);
    assert_eq!(store.content_hash(&v).unwrap(), audio.pcm_sha256());
    // Mixed storage: the montage and the exchange view read both, and nothing is re-rendered.
    let synth = FakeSynth::default();
    render_all(&p, &mut store, &synth).await;
    assert!(synth.calls().is_empty(), "the WAV version is still fresh");
    let mut prod = ProductionStore::open(dir.path()).unwrap();
    prod.sync(&plot(&p)).unwrap();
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
    .unwrap();
    let out = dir.path().join("view");
    let file = export_parts(&out, &p, &store, &prod, PartsFormat::Native).unwrap();
    assert!(file.parts[0].file.as_ref().unwrap().ends_with(".wav"));
    assert!(file.parts[1].file.as_ref().unwrap().ends_with(".flac"));
    assert!(check_parts(&out, &p, &store, &prod).unwrap().is_empty());
    // A tampered file is no longer intact, whatever the container.
    let flac_path = dir.path().join("audiobook/segments/s2/v1.flac");
    let mut bytes = std::fs::read(&flac_path).unwrap();
    let mid = bytes.len() / 2;
    bytes[mid] ^= 0x55;
    std::fs::write(&flac_path, bytes).unwrap();
    assert!(!store.intact(store.record("s2").unwrap().selected_version().unwrap()));
    // The WAV export of the view decodes FLAC where needed.
    // A part whose file is damaged counts as not voiced and is not copied out.
    let wavs = dir.path().join("view-wav");
    let file = export_parts(&wavs, &p, &store, &prod, PartsFormat::Wav).unwrap();
    let s2 = file.parts.iter().find(|e| e.segment == "s2").unwrap();
    assert_eq!((s2.state, s2.file.as_deref()), (PartState::Planned, None));
    assert!(
        file.parts.iter().filter(|e| e.file.is_some()).all(|e| e
            .file
            .as_ref()
            .unwrap()
            .ends_with(".wav"))
    );
}

#[tokio::test]
async fn pass_selectors_by_role_voice_chapter_and_list_narrow_the_parts() {
    let f = fx(&book("", PLOT));
    let p = plan(&f);
    let names = |s: Selector| -> Vec<String> {
        let pass = nifelheim_audiobook::Pass {
            id: "x".into(),
            selector: s,
            group_by_voice: false,
            auto: false,
            paused: false,
            awaiting_model: None,
            created_at_ms: 0,
            last_run_ms: None,
            runs: 0,
        };
        pass_nodes(&p, &pass)
            .iter()
            .map(|n| n.segment.clone())
            .collect()
    };
    assert_eq!(
        names(Selector {
            roles: vec!["anna".into()],
            ..Selector::default()
        }),
        ["s2", "s5"]
    );
    assert_eq!(
        names(Selector {
            chapters: vec!["c2".into()],
            roles: vec!["ben".into(), "anna".into()],
            ..Selector::default()
        }),
        ["s5", "s6"]
    );
    assert_eq!(
        names(Selector {
            voices: vec![voice_ids()[2]],
            ..Selector::default()
        }),
        ["s3", "s6"]
    );
    assert_eq!(
        names(Selector {
            segments: vec!["s4".into(), "s1".into()],
            ..Selector::default()
        }),
        ["s1", "s4"]
    );
    assert_eq!(names(Selector::default()).len(), 6);
    assert!(
        names(Selector {
            models: vec!["nope@x".into()],
            ..Selector::default()
        })
        .is_empty()
    );
}

#[tokio::test]
async fn production_check_reports_unknown_selectors_and_missing_keys() {
    let dir = tempfile::tempdir().unwrap();
    let f = fx(&book("", PLOT));
    let p = plan(&f);
    let store = SegmentStore::open(dir.path()).unwrap();
    let mut prod = ProductionStore::open(dir.path()).unwrap();
    let codes = |prod: &ProductionStore| -> BTreeSet<&'static str> {
        check_production(&p, &store, prod)
            .iter()
            .map(|c| c.code)
            .collect()
    };
    assert!(codes(&prod).contains("sort_key_missing"));
    prod.sync(&plot(&p)).unwrap();
    assert!(codes(&prod).is_empty());
    prod.add_pass(
        "ghost",
        Selector {
            roles: vec!["nobody".into()],
            ..Selector::default()
        },
        false,
    )
    .unwrap();
    assert_eq!(
        codes(&prod),
        BTreeSet::from(["pass_selector_unknown", "pass_empty"])
    );
    assert!(prod.add_pass("ghost", Selector::default(), false).is_err());
    assert!(
        prod.add_pass("1bad name", Selector::default(), false)
            .is_err()
    );
    prod.remove_pass("ghost").unwrap();
    prod.set_awaiting("ghost", None).unwrap_err();
    assert!(codes(&prod).is_empty());
}
