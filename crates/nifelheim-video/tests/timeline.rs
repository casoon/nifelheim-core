mod support;

use std::collections::BTreeMap;

use nifelheim_video::*;
use support::*;

async fn rendered(dir: &std::path::Path) -> (VideoProject, FakeSynth) {
    let mut p = project();
    let synth = FakeSynth::new(50);
    render_takes(&mut p, dir, "de", &synth).await.unwrap();
    (p, synth)
}

#[test]
fn estimated_overlength_is_a_conflict_marked_as_estimate() {
    let p = project();
    let c = conflicts(&p, "de").unwrap();
    assert_eq!(c.len(), 1, "{c:?}");
    assert_eq!(c[0].segment, "s2");
    assert_eq!(c[0].kind, ConflictKind::Overlong);
    assert_eq!(c[0].basis, Basis::Estimated);
    assert!(c[0].over_ms > 0);
}

#[tokio::test]
async fn measured_overlength_comes_from_the_rendered_speech() {
    let dir = tempfile::tempdir().unwrap();
    let (mut p, _) = rendered(dir.path()).await;
    p.refresh_review();
    let c = conflicts(&p, "de").unwrap();
    assert_eq!(c.len(), 1);
    assert_eq!(c[0].basis, Basis::Measured);
    // 48 characters at 50 ms and a 1000 ms pause in a 2500 ms window.
    assert_eq!(
        (c[0].need_ms, c[0].budget_ms, c[0].over_ms),
        (3400, 2500, 900)
    );
    assert_eq!(p.review.len(), 1);
    assert!(!p.review[0].estimated);
    assert_eq!(p.review[0].id, "de/s2/overlong");
}

#[test]
fn windows_past_the_video_and_into_the_next_segment_are_conflicts() {
    let mut p = project();
    p.set_timing("de", "s1", 0, 3_200).unwrap();
    p.set_timing("de", "s3", 6_000, 12_000).unwrap();
    let kinds: Vec<_> = conflicts(&p, "de")
        .unwrap()
        .iter()
        .map(|c| (c.segment.clone(), c.kind))
        .collect();
    assert!(kinds.contains(&("s1".into(), ConflictKind::Overlap)));
    assert!(kinds.contains(&("s3".into(), ConflictKind::BeyondVideo)));
}

#[tokio::test]
async fn retiming_cuts_pauses_first_then_raises_the_tempo_and_can_be_undone() {
    let dir = tempfile::tempdir().unwrap();
    let (mut p, _) = rendered(dir.path()).await;
    let before = p.track("de").unwrap().fingerprints();
    let plan = p.propose_retime("de", "s2").unwrap().unwrap();
    // 3400 ms in 2500: 800 ms of pause give, the rest needs a faster tempo.
    assert_eq!(plan.pause_cut_ms, 800);
    assert_eq!(plan.tempo_permille, 1040);
    assert!(plan.resolves());
    assert_eq!(plan.basis, Basis::Measured);
    p.apply_retime("de", "s2").unwrap();
    assert!(conflicts(&p, "de").unwrap().is_empty());
    assert!(p.review.is_empty());
    let after = p.track("de").unwrap().fingerprints();
    assert_ne!(before["s2"], after["s2"]);
    assert_eq!(
        (before["s1"].clone(), before["s3"].clone()),
        (after["s1"].clone(), after["s3"].clone())
    );
    // Reversible: the conflict is back, the fingerprint is the old one, the take was untouched.
    p.undo_retime("de", "s2").unwrap();
    assert_eq!(p.track("de").unwrap().fingerprints(), before);
    assert_eq!(conflicts(&p, "de").unwrap().len(), 1);
    assert!(
        p.track("de")
            .unwrap()
            .segment("s2")
            .unwrap()
            .valid_take(p.track("de").unwrap())
            .is_some()
    );
    assert_eq!(
        p.undo_retime("de", "s2").unwrap_err().code(),
        codes::NO_RETIME
    );
}

#[tokio::test]
async fn retiming_stays_inside_the_configured_limits() {
    let dir = tempfile::tempdir().unwrap();
    let (mut p, _) = rendered(dir.path()).await;
    assert_eq!(
        p.set_retime("de", "s2", 1300, 0).unwrap_err().code(),
        codes::RETIME_LIMIT
    );
    assert_eq!(
        p.set_retime("de", "s2", 800, 0).unwrap_err().code(),
        codes::RETIME_LIMIT
    );
    assert_eq!(
        p.set_retime("de", "s2", 1000, 801).unwrap_err().code(),
        codes::RETIME_LIMIT
    );
    p.set_retime("de", "s2", 1150, 800).unwrap();
    // A segment that fits has nothing to propose.
    assert!(p.propose_retime("de", "s1").unwrap().is_none());
    assert_eq!(
        p.apply_retime("de", "s1").unwrap_err().code(),
        codes::NO_RETIME
    );
    // A tighter configuration refuses what the default allows.
    p.settings.limits.max_tempo_permille = 1100;
    assert_eq!(
        p.set_retime("de", "s2", 1150, 800).unwrap_err().code(),
        codes::RETIME_LIMIT
    );
}

#[tokio::test]
async fn a_text_change_keeps_the_time_marks_and_leaves_neighbours_alone() {
    let dir = tempfile::tempdir().unwrap();
    let (mut p, synth) = rendered(dir.path()).await;
    let fps = p.track("de").unwrap().fingerprints();
    let takes: Vec<_> = p
        .track("de")
        .unwrap()
        .segments
        .iter()
        .map(|s| s.take.clone())
        .collect();
    let calls = synth.calls();
    p.set_text("de", "s2", "Kurz.").unwrap();
    let t = p.track("de").unwrap();
    let s2 = t.segment("s2").unwrap();
    // VID-02: the marks stay.
    assert_eq!((s2.start_ms, s2.target_end_ms), (3_000, 5_500));
    assert!(s2.pinned && s2.revision == 1);
    // VID-03: the neighbours' fingerprints and takes are the old ones.
    let now = t.fingerprints();
    assert_ne!(fps["s2"], now["s2"]);
    assert_eq!((&fps["s1"], &fps["s3"]), (&now["s1"], &now["s3"]));
    assert_eq!(t.segments[0].take, takes[0]);
    assert_eq!(t.segments[2].take, takes[2]);
    // Only s2 needs new speech; the other two segments are not rendered again.
    let out = render_takes(&mut p, dir.path(), "de", &synth)
        .await
        .unwrap();
    assert_eq!(out.rendered, ["s2"]);
    assert_eq!(out.fresh, ["s1", "s3"]);
    assert_eq!(synth.calls(), calls + 1);
    let t = p.track("de").unwrap();
    assert_eq!(t.segments[0].take, takes[0]);
    assert_eq!(t.segments[2].take, takes[2]);
    assert!(conflicts(&p, "de").unwrap().is_empty());
}

#[test]
fn edits_are_refused_without_changing_anything() {
    let mut p = project();
    let before = p.clone();
    for r in [
        p.set_text("de", "s1", "   "),
        p.set_text("de", "s1", "[Pause: 500ms]"),
        p.set_text("de", "nope", "x"),
        p.set_timing("de", "s2", 5_000, 5_000),
        p.set_timing("de", "s2", 7_000, 8_000),
        p.set_speaker("de", "s1", "Unbekannt"),
    ] {
        assert!(r.is_err());
    }
    assert_eq!(p, before);
}

#[tokio::test]
async fn languages_share_scenes_but_keep_their_own_texts_and_speaker_profiles() {
    let dir = tempfile::tempdir().unwrap();
    let (mut p, synth) = rendered(dir.path()).await;
    let texts = BTreeMap::from([
        ("s1".to_owned(), "Hello and welcome.".to_owned()),
        ("s2".to_owned(), "Second sentence.".to_owned()),
        ("s3".to_owned(), "That is all.".to_owned()),
    ]);
    let profiles = BTreeMap::from([(
        "Erzähler".to_owned(),
        SpeakerProfile {
            voice: Some("en-narrator".into()),
            model: None,
        },
    )]);
    p.add_track("en", "de", &texts, profiles).unwrap();
    let (de, en) = (p.track("de").unwrap(), p.track("en").unwrap());
    let scenes = |t: &Track| {
        t.segments
            .iter()
            .map(|s| s.scene_id.clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(scenes(de), scenes(en));
    assert_ne!(de.segments[0].text, en.segments[0].text);
    assert_eq!(
        en.speakers["Erzähler"].voice.as_deref(),
        Some("en-narrator")
    );
    assert_eq!(de.speakers["Erzähler"].voice, None);
    assert!(p.validate().is_empty(), "{:?}", p.validate());
    // Rendering English leaves the German takes alone.
    let de_before: Vec<_> = de.segments.iter().map(|s| s.take.clone()).collect();
    let out = render_takes(&mut p, dir.path(), "en", &synth)
        .await
        .unwrap();
    assert_eq!(out.rendered.len(), 3);
    let de_after: Vec<_> = p
        .track("de")
        .unwrap()
        .segments
        .iter()
        .map(|s| s.take.clone())
        .collect();
    assert_eq!(de_before, de_after);
    // A new profile for English makes only English stale.
    let de_fps = p.track("de").unwrap().fingerprints();
    p.set_profile(
        "en",
        "Erzähler",
        SpeakerProfile {
            voice: Some("other".into()),
            model: None,
        },
    )
    .unwrap();
    assert_eq!(p.track("de").unwrap().fingerprints(), de_fps);
    let plan = render_plan(&p, "en").unwrap();
    assert!(plan.items.iter().all(|i| i.take == TakeState::Stale));
    let plan_de = render_plan(&p, "de").unwrap();
    assert!(plan_de.items.iter().all(|i| i.take == TakeState::Fresh));
    // Own timing per language: a long English text is a conflict of English only.
    p.set_text("en", "s1", &"Very long text ".repeat(10))
        .unwrap();
    assert!(
        conflicts(&p, "en")
            .unwrap()
            .iter()
            .any(|c| c.segment == "s1")
    );
    assert!(
        conflicts(&p, "de")
            .unwrap()
            .iter()
            .all(|c| c.segment != "s1")
    );
    // A track needs a text for every scene.
    let partial = BTreeMap::from([("s1".to_owned(), "x".to_owned())]);
    assert_eq!(
        p.add_track("fr", "de", &partial, BTreeMap::new())
            .unwrap_err()
            .code(),
        codes::SCRIPT_INVALID
    );
    assert_eq!(
        p.add_track("en", "de", &texts, BTreeMap::new())
            .unwrap_err()
            .code(),
        codes::TRACK_EXISTS
    );
}

#[tokio::test]
async fn a_late_result_for_an_old_text_never_replaces_the_current_take() {
    let dir = tempfile::tempdir().unwrap();
    let (mut p, _) = rendered(dir.path()).await;
    let old = p
        .track("de")
        .unwrap()
        .segment("s1")
        .unwrap()
        .take
        .clone()
        .unwrap();
    p.set_text("de", "s1", "Ganz neuer Text.").unwrap();
    assert_eq!(
        p.store_take("de", "s1", old).unwrap_err().code(),
        codes::STALE_RESULT
    );
    // The segment keeps its (now outdated) take only until rendered again; it is not "fresh".
    let t = p.track("de").unwrap();
    assert!(t.segment("s1").unwrap().valid_take(t).is_none());
}

#[tokio::test]
async fn assembling_needs_current_speech_and_places_it_on_the_time_base() {
    let dir = tempfile::tempdir().unwrap();
    let mut p = project();
    assert_eq!(
        assemble_speech(&p, dir.path(), "de").unwrap_err().code(),
        codes::SPEECH_MISSING
    );
    // Make the script fit so that no tempo change (ffmpeg) is needed.
    p.set_timing("de", "s3", 7_000, 9_500).unwrap();
    p.set_timing("de", "s2", 3_000, 6_500).unwrap();
    let synth = FakeSynth::new(50);
    render_takes(&mut p, dir.path(), "de", &synth)
        .await
        .unwrap();
    let a = assemble_speech(&p, dir.path(), "de").unwrap();
    assert_eq!(a.frames(), 10 * u64::from(a.sample_rate));
    let mono = to_mono_f32(&a);
    let loud = |from: usize, to: usize| mono[from * 24..to * 24].iter().any(|s| s.abs() > 0.05);
    assert!(
        loud(0, 1_000) && !loud(1_200, 2_900),
        "s1 sits at 0, then silence"
    );
    assert!(loud(3_000, 4_000));
    assert!(!loud(8_000, 10_000));
    // Pause cut shortens the track of one segment, others stay bit-identical.
    let before = assemble_speech(&p, dir.path(), "de").unwrap();
    p.set_retime("de", "s2", 1000, 400).unwrap();
    let after = assemble_speech(&p, dir.path(), "de").unwrap();
    let (b, a) = (to_mono_f32(&before), to_mono_f32(&after));
    assert!(b[..3_000 * 24] == a[..3_000 * 24], "s1 untouched");
    assert!(b[7_000 * 24..] == a[7_000 * 24..], "s3 untouched");
    assert!(b != a, "s2 changed");
}

#[tokio::test]
async fn tempo_changes_the_length_and_keeps_the_neighbours() {
    if !have("ffmpeg") {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let (mut p, _) = rendered(dir.path()).await;
    p.apply_retime("de", "s2").unwrap();
    let plan = render_plan(&p, "de").unwrap();
    assert!(plan.ready(), "{:?}", plan.blockers);
    let a = assemble_speech(&p, dir.path(), "de").unwrap();
    let mono = to_mono_f32(&a);
    // The speech of s2 ends at 3000 + 2600/1.04 = 5500 ms at the latest (+ filter padding).
    let loud_after =
        |from: usize, to: usize| mono[from * 24..to * 24].iter().any(|s| s.abs() > 0.05);
    assert!(loud_after(3_000, 5_000));
    assert!(!loud_after(5_700, 6_000));
}

#[test]
fn subtitles_follow_the_marks_and_end_inside_the_video() {
    let mut p = project();
    p.set_timing("de", "s2", 3_000, 5_900).unwrap();
    let subs = subtitle_files(&p, "de").unwrap();
    assert_eq!(subs.cues, 3);
    assert!(subs.srt.contains("00:00:03,000 --> 00:00:05,900"));
    assert!(subs.vtt.starts_with("WEBVTT"));
    // Pause markers are not subtitle text.
    assert!(!subs.srt.contains("[Pause") && !subs.srt.contains("1000ms"));
    // Beyond the video: refused with the finding's code.
    p.set_timing("de", "s3", 6_000, 12_000).unwrap();
    assert_eq!(
        subtitle_files(&p, "de").unwrap_err().code(),
        "beyond_source"
    );
    // Overlapping windows are refused, too.
    p.set_timing("de", "s3", 6_000, 9_000).unwrap();
    p.set_timing("de", "s2", 3_000, 6_500).unwrap();
    assert_eq!(subtitle_files(&p, "de").unwrap_err().code(), "overlap");
}

#[test]
fn the_plan_is_deterministic_and_lists_what_blocks_it() {
    let p = project();
    let a = render_plan(&p, "de").unwrap();
    let b = render_plan(&p, "de").unwrap();
    assert_eq!(a, b);
    assert!(!a.ready());
    let codes_of: Vec<_> = a.blockers.iter().map(|b| b.code.as_str()).collect();
    assert!(codes_of.contains(&"overlong") && codes_of.contains(&"speech_missing"));
    let mut q = p.clone();
    q.set_text("de", "s1", "Anderer Text.").unwrap();
    assert_ne!(render_plan(&q, "de").unwrap().fingerprint, a.fingerprint);
    let mut silent_not_copyable = p;
    silent_not_copyable.media.copy_to_mp4 = false;
    assert!(
        render_plan(&silent_not_copyable, "de")
            .unwrap()
            .blockers
            .iter()
            .any(|b| b.code == "video_codec_not_copyable")
    );
}

#[test]
fn debug_output_and_errors_carry_no_script_text() {
    let p = project();
    let shown = format!("{p:?} {:?}", p.track("de").unwrap().segments);
    assert!(!shown.contains("willkommen") && !shown.contains("Pause"));
    let e = project_from_script(media(1000, 0), "de", "Geheimer Text ohne Marke", "S").unwrap_err();
    assert!(!format!("{e} {e:?}").contains("Geheimer"));
}
