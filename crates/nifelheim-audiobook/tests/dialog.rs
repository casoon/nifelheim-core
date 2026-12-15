//! Dialog production: a script with three roles and explicit pauses is rendered
//! through the audiobook machinery; a profile change of one role renders only its lines; a
//! volume or pause change renders nothing; the Markdown form keeps roles, order and pauses; the
//! per-role tracks share the time base of the mix. Synthetic audio, no engine, no model.

use std::{collections::BTreeMap, sync::Mutex};

use nifelheim_audio::{AudioBuffer, Samples, TrimPolicy, silence_frames};
use nifelheim_audiobook::{
    Casting, Checker, Mode, MontageOptions, RenderInput, RenderPlan, RunOptions, SegmentStore,
    SpeechNode, Synth, SynthError, Target, VoiceFlavor, VoiceStatus, build_render_plan, dialog::*,
    diff_plans, run,
};
use nifelheim_domain::{DirectionSupport, ModelRef, ModelVariant, VoiceId};
use nifelheim_onml::standard_styles;
use nifelheim_quality::{AsrLimits, QualityReport, SignalLimits};
use proptest::prelude::*;

const RATE: u32 = 24_000;

fn uuid(n: u128) -> uuid::Uuid {
    uuid::Uuid::from_u128(n)
}

fn script() -> DialogScript {
    let mut s = DialogScript::new("Drei Stimmen", "de");
    s.push_line("anna", Some("friendly"), None, "Guten Morgen, Ben.");
    s.push_pause(1500);
    s.push_line(
        "ben",
        None,
        Some(-3.0),
        "Guten Morgen, Anna. Hast du Clara gesehen?",
    );
    s.push_line("clara", None, None, "Ich bin hier.");
    s.push_pause(400);
    s.push_line("anna", None, None, "Dann koennen wir anfangen.");
    s.push_line("ben", None, None, "Los geht es.");
    s
}

struct Fx {
    casting: Casting,
    voices: BTreeMap<VoiceId, VoiceStatus>,
    support: DirectionSupport,
    ids: [VoiceId; 3],
}

fn fx() -> Fx {
    let ids = [1, 2, 3].map(|n| VoiceId::from_uuid(uuid(n)));
    let mut casting = Casting::new();
    casting.set_mode(Mode::Ensemble);
    casting.set_model(Some(
        ModelRef::new("org/m", ModelVariant::Base, "rev1").unwrap(),
    ));
    for (role, id) in ["anna", "ben", "clara"].iter().zip(ids) {
        casting.set_manual(&Target::Role((*role).into()), id);
    }
    let status = |r: &str| VoiceStatus {
        flavor: VoiceFlavor::Clone,
        blocked: None,
        revision: r.into(),
    };
    Fx {
        voices: ids.iter().map(|id| (*id, status("r1"))).collect(),
        casting,
        support: DirectionSupport {
            voice_cloning: true,
            voice_design: false,
            style_prompt: true,
            intensity: false,
            rate: false,
            pitch: false,
            gain: false,
            pause: true,
        },
        ids,
    }
}

fn plan(fx: &Fx, s: &DialogScript) -> RenderPlan {
    build_render_plan(&RenderInput {
        doc: &s.to_document(),
        casting: &fx.casting,
        voices: &fx.voices,
        supports: &BTreeMap::from([(
            nifelheim_audiobook::model_key(fx.casting.model.as_ref().unwrap()),
            fx.support,
        )]),
        normalize: &|t| t.to_owned(),
        manifest_revisions: &BTreeMap::from([(
            nifelheim_audiobook::model_key(fx.casting.model.as_ref().unwrap()),
            "m1".to_owned(),
        )]),
        montage: MontageOptions::default(),
    })
}

/// Speech-like audio whose length follows the text, with a different pitch per voice.
fn voice(text: &str, hz: f32) -> AudioBuffer {
    let n = text.chars().count() * RATE as usize / 25;
    AudioBuffer {
        sample_rate: RATE,
        channels: 1,
        samples: Samples::Pcm16(
            (0..n)
                .map(|i| {
                    let t = i as f32 / RATE as f32;
                    (0.4 * (2.0 * std::f32::consts::PI * hz * t).sin() * 32767.0) as i16
                })
                .collect(),
        ),
    }
}

#[derive(Default)]
struct FakeSynth {
    calls: Mutex<Vec<String>>,
}

impl Synth for FakeSynth {
    async fn synthesize(&self, node: &SpeechNode) -> Result<AudioBuffer, SynthError> {
        self.calls.lock().unwrap().push(node.segment.clone());
        let hz = match node.role.as_str() {
            "anna" => 200.0,
            "ben" => 300.0,
            _ => 400.0,
        };
        Ok(voice(&node.speech_text, hz))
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

async fn render(plan: &RenderPlan, store: &mut SegmentStore, synth: &FakeSynth) -> Vec<String> {
    synth.calls.lock().unwrap().clear();
    let opts = RunOptions {
        quality_check: true,
        ..RunOptions::default()
    };
    run(plan, store, synth, &SignalChecker, &opts, &|| false)
        .await
        .unwrap();
    synth.calls.lock().unwrap().clone()
}

fn speech_ids(plan: &RenderPlan, role: &str) -> Vec<String> {
    plan.speech_nodes()
        .filter(|n| n.role == role)
        .map(|n| n.segment.clone())
        .collect()
}

#[tokio::test]
async fn three_roles_with_explicit_pauses_render_and_mix_with_exact_silence() {
    let (fx, s) = (fx(), script());
    assert!(s.validate().is_empty());
    let p = plan(&fx, &s);
    assert!(p.ready(), "{:?}", p.findings);
    assert_eq!(p.speech_nodes().count(), 5);

    let dir = tempfile::tempdir().unwrap();
    let mut store = SegmentStore::open(dir.path()).unwrap();
    let synth = FakeSynth::default();
    assert_eq!(render(&p, &mut store, &synth).await.len(), 5);
    assert!(nifelheim_audiobook::export_blockers(&p, &store).is_empty());

    let mix = mix_dialog(&p, &s, &store, &TrimPolicy::NONE, (RATE, 1)).unwrap();
    // Order of the placements is the order of the script.
    let order: Vec<&str> = mix.placements.iter().map(|p| p.segment.as_str()).collect();
    assert_eq!(order, ["d0001", "d0002", "d0003", "d0004", "d0005"]);
    // The 1500 ms pause after d0001 is exactly that many frames of zeros.
    let (a, b) = (&mix.placements[0], &mix.placements[1]);
    assert_eq!(
        b.start_frame - (a.start_frame + a.frames),
        silence_frames(1500, RATE)
    );
    let c = &mix.placements[2];
    let d = &mix.placements[3];
    assert_eq!(
        d.start_frame - (c.start_frame + c.frames),
        silence_frames(400, RATE)
    );
    let Samples::Float32(all) = &mix.audio.samples else {
        panic!()
    };
    let gap = &all[(a.start_frame + a.frames) as usize..b.start_frame as usize];
    assert!(gap.iter().all(|s| *s == 0.0));
    // The volume of d0002 (-3 dB) is in the mix: its peak is 0.4 * 10^(-3/20).
    let peak = all[b.start_frame as usize..(b.start_frame + b.frames) as usize]
        .iter()
        .fold(0f32, |m, s| m.max(s.abs()));
    assert!(
        (peak - 0.4 * 10f32.powf(-3.0 / 20.0)).abs() < 0.01,
        "{peak}"
    );
}

#[tokio::test]
async fn a_profile_change_of_one_role_renders_only_its_lines() {
    let (mut fx, s) = (fx(), script());
    let before = plan(&fx, &s);
    let dir = tempfile::tempdir().unwrap();
    let mut store = SegmentStore::open(dir.path()).unwrap();
    let synth = FakeSynth::default();
    render(&before, &mut store, &synth).await;

    // Ben's profile changes (new reference recording): revision bumps.
    fx.voices.get_mut(&fx.ids[1]).unwrap().revision = "r2".into();
    let after = plan(&fx, &s);
    let diff = diff_plans(&before, &after);
    assert_eq!(diff.speech, speech_ids(&after, "ben"));
    assert!(diff.added.is_empty() && diff.removed.is_empty());

    let calls = render(&after, &mut store, &synth).await;
    assert_eq!(
        calls,
        speech_ids(&after, "ben"),
        "only the segments of that role"
    );
    // Everybody else keeps the asset hash.
    for role in ["anna", "clara"] {
        for id in speech_ids(&after, role) {
            assert_eq!(store.record(&id).unwrap().versions.len(), 1, "{id}");
        }
    }

    // Rebinding the role to another profile has the same, exact effect.
    let other = VoiceId::from_uuid(uuid(9));
    fx.voices.insert(
        other,
        VoiceStatus {
            flavor: VoiceFlavor::Clone,
            blocked: None,
            revision: "o1".into(),
        },
    );
    fx.casting.set_manual(&Target::Role("clara".into()), other);
    let third = plan(&fx, &s);
    assert_eq!(
        diff_plans(&after, &third).speech,
        speech_ids(&third, "clara")
    );
    assert_eq!(
        render(&third, &mut store, &synth).await,
        speech_ids(&third, "clara")
    );
}

#[tokio::test]
async fn volume_and_pause_changes_renew_only_the_mix() {
    let (fx, s) = (fx(), script());
    let p = plan(&fx, &s);
    let dir = tempfile::tempdir().unwrap();
    let mut store = SegmentStore::open(dir.path()).unwrap();
    let synth = FakeSynth::default();
    render(&p, &mut store, &synth).await;
    let mix = mix_dialog(&p, &s, &store, &TrimPolicy::NONE, (RATE, 1)).unwrap();

    // Volume of one line.
    let mut louder = s.clone();
    let Item::Line(l) = &mut louder.items[5] else {
        panic!()
    };
    l.gain_db = Some(4.0);
    let p2 = plan(&fx, &louder);
    assert_eq!(p2.speech_id, p.speech_id, "the speech assets are the same");
    assert_eq!(p2.montage_id, p.montage_id);
    assert!(render(&p2, &mut store, &synth).await.is_empty());
    let mix2 = mix_dialog(&p2, &louder, &store, &TrimPolicy::NONE, (RATE, 1)).unwrap();
    assert_ne!(mix2.mix_id, mix.mix_id);
    assert_eq!(mix2.placements, mix.placements);
    assert_ne!(mix2.audio, mix.audio);

    // A pause.
    let mut longer = s.clone();
    longer.items[1] = Item::Pause { ms: 2500 };
    let p3 = plan(&fx, &longer);
    assert_eq!(p3.speech_id, p.speech_id);
    assert_ne!(p3.montage_id, p.montage_id);
    assert!(diff_plans(&p, &p3).speech.is_empty());
    assert!(render(&p3, &mut store, &synth).await.is_empty());
    let mix3 = mix_dialog(&p3, &longer, &store, &TrimPolicy::NONE, (RATE, 1)).unwrap();
    assert_eq!(
        mix3.audio.frames() - mix.audio.frames(),
        silence_frames(1000, RATE)
    );
}

#[tokio::test]
async fn role_tracks_share_length_and_offsets_and_add_up_to_the_mix() {
    let (fx, s) = (fx(), script());
    let p = plan(&fx, &s);
    let dir = tempfile::tempdir().unwrap();
    let mut store = SegmentStore::open(dir.path()).unwrap();
    render(&p, &mut store, &FakeSynth::default()).await;
    let mix = mix_dialog(&p, &s, &store, &TrimPolicy::default(), (RATE, 1)).unwrap();
    let tracks = role_tracks(&mix);
    assert_eq!(
        tracks.keys().map(String::as_str).collect::<Vec<_>>(),
        ["anna", "ben", "clara"]
    );

    let Samples::Float32(all) = &mix.audio.samples else {
        panic!()
    };
    let mut sum = vec![0f32; all.len()];
    for (role, t) in &tracks {
        assert_eq!(t.frames(), mix.audio.frames(), "{role}: same length");
        assert_eq!((t.sample_rate, t.channels), (RATE, 1));
        let Samples::Float32(v) = &t.samples else {
            panic!()
        };
        // Non-zero audio only inside this role's placements, at the offsets of the mix.
        for (i, x) in v.iter().enumerate() {
            let inside = mix.placements.iter().any(|pl| {
                pl.role == *role
                    && (pl.start_frame as usize..(pl.start_frame + pl.frames) as usize).contains(&i)
            });
            if !inside {
                assert_eq!(*x, 0.0, "{role} at {i}");
            }
            sum[i] += x;
        }
    }
    assert_eq!(&sum, all, "the tracks add up to the mix sample for sample");
}

#[test]
fn markdown_export_and_reimport_keep_roles_order_and_pauses() {
    let s = script();
    let back = from_markdown(&to_markdown(&s)).unwrap();
    assert_eq!(back, s);
    let pauses = |s: &DialogScript| -> Vec<(usize, u32)> {
        s.items
            .iter()
            .enumerate()
            .filter_map(|(i, it)| match it {
                Item::Pause { ms } => Some((i, *ms)),
                Item::Line(_) => None,
            })
            .collect()
    };
    assert_eq!(pauses(&back), vec![(1, 1500), (4, 400)]);
    assert_eq!(
        back.lines().map(|l| l.role.as_str()).collect::<Vec<_>>(),
        ["anna", "ben", "clara", "anna", "ben"]
    );
}

fn text() -> impl Strategy<Value = String> {
    // Brackets, backslashes, pipes, dashes and umlauts included on purpose.
    proptest::collection::vec(
        prop_oneof![
            "[A-Za-z0-9äöüß.,!?:;'\"()\\-]{1,8}",
            Just("[".to_owned()),
            Just("]".to_owned()),
            Just("\\".to_owned()),
            Just("|".to_owned()),
            Just("---".to_owned()),
            Just("[Pause: 5ms]".to_owned()),
            Just("-3 dB".to_owned()),
        ],
        1..8,
    )
    .prop_map(|w| w.join(" "))
}

fn item() -> impl Strategy<Value = Option<(String, Option<String>, Option<f64>, String)>> {
    let styles: Vec<String> = standard_styles().iter().map(|s| s.id.to_owned()).collect();
    prop_oneof![
        Just(None),
        (
            prop_oneof![Just("anna"), Just("ben"), Just("Clara_2"), Just("x-y")]
                .prop_map(str::to_owned),
            proptest::option::of(proptest::sample::select(styles)),
            proptest::option::of((-120i32..=60).prop_map(|g| f64::from(g) / 10.0)),
            text(),
        )
            .prop_map(Some)
    ]
}

proptest! {
    #[test]
    fn markdown_round_trip_is_lossless(
        items in proptest::collection::vec((item(), 0u32..=30_000), 1..30),
        title in "[A-Za-z][A-Za-z0-9 äö:.-]{0,20}[A-Za-z0-9]",
    ) {
        let mut s = DialogScript::new(&title, "de-DE");
        for (line, pause) in items {
            match line {
                Some((role, style, gain, text)) => { s.push_line(&role, style.as_deref(), gain, &text); }
                None => s.push_pause(pause),
            }
        }
        prop_assume!(s.lines().next().is_some());
        prop_assert!(s.validate().is_empty(), "{:?}", s.validate());
        let md = to_markdown(&s);
        let back = from_markdown(&md).unwrap();
        prop_assert_eq!(&back, &s);
        // Roles, order and pauses explicitly.
        prop_assert_eq!(back.roles(), s.roles());
        prop_assert_eq!(&back.items, &s.items);
        // Re-import over the old script keeps every id.
        prop_assert_eq!(merge_ids(&s, back), s.clone());
        // The text form is stable.
        prop_assert_eq!(to_markdown(&s), md);
    }
}
