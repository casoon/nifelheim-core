mod support;

use std::{collections::BTreeMap, path::PathBuf};

use nifelheim_transcribe::{FakeTranscriber, LanguageChoice, transcribe_doc};
use nifelheim_video::*;
use support::*;

#[test]
fn a_silent_video_and_a_script_in_three_forms_give_the_same_segments() {
    let md = project();
    let srt = "1\n00:00:00,000 --> 00:00:03,000\nHallo und willkommen.\n\n2\n00:00:03,000 --> 00:00:05,500\nZweiter\n\n3\n00:00:06,000 --> 00:00:09,000\nDas war es schon.\n";
    let vtt = "WEBVTT\n\n00:00.000 --> 00:03.000\nHallo und willkommen.\n\n00:03.000 --> 00:05.500\nZweiter\n\n00:06.000 --> 00:09.000\nDas war es schon.\n";
    for script in [srt, vtt] {
        let p = project_from_script(media(10_000, 0), "de", script, "Erzähler").unwrap();
        let (a, b) = (md.track("de").unwrap(), p.track("de").unwrap());
        let marks = |t: &Track| {
            t.segments
                .iter()
                .map(|s| (s.start_ms, s.target_end_ms))
                .collect::<Vec<_>>()
        };
        assert_eq!(marks(a), marks(b));
        assert_eq!(b.segments[0].speaker, "Erzähler");
    }
    assert!(md.validate().is_empty());
}

#[tokio::test]
async fn a_video_with_sound_comes_in_through_the_transcription() {
    let asr = FakeTranscriber::new().with_default("Das ist der gesprochene Ton.");
    let (doc, _) = transcribe_doc(
        &asr,
        PathBuf::from("original.wav"),
        8_000,
        &LanguageChoice::Fixed("de".into()),
    )
    .await
    .unwrap();
    let p = project_from_transcript(media(8_000, 1), &doc, "Sprecher").unwrap();
    let t = p.track("de").unwrap();
    assert_eq!(t.segments.len(), 1);
    assert_eq!(t.segments[0].id, "c001");
    assert_eq!(
        (t.segments[0].start_ms, t.segments[0].target_end_ms),
        (0, 1_000)
    );
    assert_eq!(t.segments[0].speaker, "Sprecher");
    assert_eq!(asr.calls(), 1);
}

#[tokio::test]
async fn import_with_audio_extracts_the_sound_and_refuses_a_silent_video() {
    if !(have("ffmpeg") && have("ffprobe")) {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let loud = dir.path().join("loud.mp4");
    let silent = dir.path().join("silent.mp4");
    make_video(&loud, 2, true, H264);
    make_video(&silent, 2, false, H264);
    let asr = FakeTranscriber::new().with("original.wav", "Hallo aus dem Ton.");
    let work = dir.path().join("work");
    std::fs::create_dir_all(&work).unwrap();
    let info = probe(&loud).unwrap();
    let p = import_with_audio(
        &asr,
        &loud,
        MediaMeta::from_info(&info, None),
        &work,
        &LanguageChoice::Fixed("de".into()),
        "Sprecher",
    )
    .await
    .unwrap();
    assert_eq!(p.track("de").unwrap().segments.len(), 1);
    let info = probe(&silent).unwrap();
    let e = import_with_audio(
        &asr,
        &silent,
        MediaMeta::from_info(&info, None),
        &work,
        &LanguageChoice::Detect,
        "S",
    )
    .await
    .unwrap_err();
    assert_eq!(e.code(), codes::NO_AUDIO_STREAM);
}

#[tokio::test]
async fn an_external_engine_sends_nothing_without_a_matching_opt_in() {
    let mut p = project();
    let ext = FakeTranslator::new("cloud-x", EngineKind::External);
    // No consent: refused, the engine is not called, nothing went out.
    let e = translate_track(&mut p, "de", "en", &ext, None)
        .await
        .unwrap_err();
    assert_eq!(e.code(), codes::CONSENT_REQUIRED);
    assert_eq!((ext.calls(), ext.received_chars()), (0, 0));
    assert!(p.track("en").is_err());
    // The disclosure names engine, languages and the amount of text.
    let d = disclosure(&p, "de", "en", &ext).unwrap();
    assert!(d.external);
    assert_eq!((d.engine.as_str(), d.segments), ("cloud-x", 3));
    let chars: u64 = p
        .track("de")
        .unwrap()
        .segments
        .iter()
        .map(|s| s.text.chars().count() as u64)
        .sum();
    assert_eq!(d.characters, chars);
    // A consent for another engine, other languages or less text does not cover it.
    let other = FakeTranslator::new("cloud-y", EngineKind::External);
    let wrong_engine = Consent::confirm(&disclosure(&p, "de", "en", &other).unwrap());
    let wrong_target = Consent::confirm(&disclosure(&p, "de", "fr", &ext).unwrap());
    for c in [&wrong_engine, &wrong_target] {
        assert!(
            translate_track(&mut p, "de", "en", &ext, Some(c))
                .await
                .is_err()
        );
    }
    let consent = Consent::confirm(&d);
    // The text grows after the user confirmed: the consent no longer matches.
    p.set_text(
        "de",
        "s1",
        "Ein ganz anderer, viel längerer Text als vorher bestätigt.",
    )
    .unwrap();
    assert!(
        translate_track(&mut p, "de", "en", &ext, Some(&consent))
            .await
            .is_err()
    );
    assert_eq!(ext.calls(), 0);
    // With the matching consent it runs once and is recorded.
    let consent = Consent::confirm(&disclosure(&p, "de", "en", &ext).unwrap());
    translate_track(&mut p, "de", "en", &ext, Some(&consent))
        .await
        .unwrap();
    assert_eq!(ext.calls(), 1);
    assert!(ext.received_chars() as u64 > chars);
    let rec = p.translations.last().unwrap();
    assert!(rec.external && rec.track == "en" && rec.engine == "cloud-x");
    assert_eq!(p.track("en").unwrap().segments[0].scene_id, "s1");
    assert!(p.validate().is_empty());
}

#[tokio::test]
async fn a_local_engine_needs_no_consent() {
    let mut p = project();
    let local = FakeTranslator::new("local-table", EngineKind::Local);
    translate_track(&mut p, "de", "en", &local, None)
        .await
        .unwrap();
    assert!(!p.translations[0].external);
    assert_eq!(local.calls(), 1);
}

#[test]
fn the_manual_route_is_the_default_and_calls_no_engine() {
    let mut p = project();
    let texts: BTreeMap<_, _> = ["s1", "s2", "s3"]
        .iter()
        .map(|id| ((*id).to_owned(), format!("Text {id}")))
        .collect();
    p.add_track("en", "de", &texts, BTreeMap::new()).unwrap();
    assert!(p.translations.is_empty());
}

#[tokio::test]
async fn automatic_prepares_everything_and_collects_the_overlength() {
    let dir = tempfile::tempdir().unwrap();
    let mut p = project();
    let synth = FakeSynth::new(50);
    let report = automatic(&mut p, dir.path(), "de", None, &synth)
        .await
        .unwrap();
    assert_eq!(report.render.rendered.len(), 3);
    assert_eq!(report.review_items, 1);
    assert_eq!(p.review[0].id, "de/s2/overlong");
    // Subtitles are prepared (the overlong text still fits its window as a cue).
    assert_eq!(report.subtitle_cues, Some(3));
    assert!(dir.path().join("subtitles/de.srt").is_file());
    assert!(dir.path().join("subtitles/de.vtt").is_file());
    // Automatic does not retime: the conflict is only collected.
    assert!(
        p.track("de")
            .unwrap()
            .segments
            .iter()
            .all(|s| s.retime.is_none())
    );
    // A second run renders nothing again.
    let again = automatic(&mut p, dir.path(), "de", None, &synth)
        .await
        .unwrap();
    assert!(again.render.rendered.is_empty());
    assert_eq!(synth.calls(), 4);
}

#[tokio::test]
async fn edit_jumps_to_the_conflict_and_adjusts_one_place_and_the_state_survives_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    let mut p = project();
    let synth = FakeSynth::new(50);
    automatic(&mut p, dir.path(), "de", None, &synth)
        .await
        .unwrap();
    let fps = p.track("de").unwrap().fingerprints();
    let takes: Vec<_> = p
        .track("de")
        .unwrap()
        .segments
        .iter()
        .map(|s| s.take.clone())
        .collect();

    let target = p.open_review("de/s2/overlong").unwrap();
    assert_eq!(p.mode, Mode::Edit);
    assert_eq!(p.selection.as_ref().unwrap().segment, "s2");
    assert_eq!(target.proposal.as_ref().unwrap().pause_cut_ms, 800);
    p.apply_retime("de", "s2").unwrap();
    assert!(p.review.is_empty());
    p.save(dir.path()).unwrap();

    // Restart: a fresh load gives the same state.
    let mut q = VideoProject::load(dir.path()).unwrap();
    assert_eq!(q, p);
    assert_eq!(q.mode, Mode::Edit);
    assert_eq!(q.selection, p.selection);
    // Back to automatic: selection and revisions stay; the manual retiming is kept.
    q.switch_mode(Mode::Automatic);
    assert_eq!(q.selection, p.selection);
    let script = project_from_script(media(10_000, 0), "de", SCRIPT, "Erzähler").unwrap();
    let report = automatic(
        &mut q,
        dir.path(),
        "de",
        Some(script.track("de").unwrap().segments.clone()),
        &synth,
    )
    .await
    .unwrap();
    assert_eq!(report.script.as_ref().unwrap().proposed.len(), 0);
    assert!(
        q.track("de")
            .unwrap()
            .segment("s2")
            .unwrap()
            .retime
            .is_some()
    );
    assert!(q.review.is_empty());
    // Only s2 differs from the state before the edit; the others kept hash and take.
    let now = q.track("de").unwrap().fingerprints();
    assert_ne!(fps["s2"], now["s2"]);
    assert_eq!((&fps["s1"], &fps["s3"]), (&now["s1"], &now["s3"]));
    let t = q.track("de").unwrap();
    assert_eq!(
        (&t.segments[0].take, &t.segments[2].take),
        (&takes[0], &takes[2])
    );
}

#[tokio::test]
async fn a_new_script_proposes_at_places_fixed_by_hand_and_needs_an_adoption() {
    let dir = tempfile::tempdir().unwrap();
    let mut p = project();
    let synth = FakeSynth::new(50);
    automatic(&mut p, dir.path(), "de", None, &synth)
        .await
        .unwrap();
    p.set_text("de", "s3", "Von Hand gesetzter Schluss.")
        .unwrap();
    // The next script changes s1 and s3.
    let md = SCRIPT
        .replace("Hallo und willkommen.", "Hallo zusammen.")
        .replace("Das war es schon.", "Schluss aus dem Skript.");
    let script = project_from_script(media(10_000, 0), "de", &md, "Erzähler").unwrap();
    let r = automatic(
        &mut p,
        dir.path(),
        "de",
        Some(script.track("de").unwrap().segments.clone()),
        &synth,
    )
    .await
    .unwrap();
    let rec = r.script.unwrap();
    assert_eq!(rec.updated, ["s1"]);
    assert_eq!(rec.proposed, ["s3"]);
    let t = p.track("de").unwrap();
    assert_eq!(t.segment("s1").unwrap().text, "Hallo zusammen.");
    // The place fixed by hand keeps its text; a restart keeps the proposal.
    assert_eq!(t.segment("s3").unwrap().text, "Von Hand gesetzter Schluss.");
    p.save(dir.path()).unwrap();
    let mut q = VideoProject::load(dir.path()).unwrap();
    assert_eq!(q.proposals.len(), 1);
    // Discarding leaves the active version; adopting takes the proposal.
    let mut discard = q.clone();
    discard.discard_proposal("de", "s3").unwrap();
    assert_eq!(
        discard.track("de").unwrap().segment("s3").unwrap().text,
        "Von Hand gesetzter Schluss."
    );
    assert!(discard.proposals.is_empty());
    q.adopt_proposal("de", "s3").unwrap();
    assert_eq!(
        q.track("de").unwrap().segment("s3").unwrap().text,
        "Schluss aus dem Skript."
    );
    assert!(q.proposals.is_empty());
}

#[test]
fn project_files_are_versioned_atomic_and_strict() {
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(
        VideoProject::load(dir.path()).unwrap_err().code(),
        codes::PROJECT_MISSING
    );
    let p = project();
    p.save(dir.path()).unwrap();
    assert_eq!(VideoProject::load(dir.path()).unwrap(), p);
    // No temp files remain.
    let names: Vec<_> = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(names, [std::ffi::OsString::from(PROJECT_FILE)]);
    let mut text = String::from_utf8(p.to_json()).unwrap();
    text = text.replace("\"version\": 1", "\"version\": 2");
    std::fs::write(VideoProject::path(dir.path()), &text).unwrap();
    assert_eq!(
        VideoProject::load(dir.path()).unwrap_err().code(),
        codes::PROJECT_TOO_NEW
    );
    std::fs::write(
        VideoProject::path(dir.path()),
        "{\"version\":1,\"bogus\":1}",
    )
    .unwrap();
    assert_eq!(
        VideoProject::load(dir.path()).unwrap_err().code(),
        codes::PROJECT_INVALID
    );
}

async fn export_fixture(
    dir: &std::path::Path,
    with_audio: bool,
) -> (VideoProject, PathBuf, PathBuf) {
    let video = dir.join(if with_audio { "v.mp4" } else { "silent.mp4" });
    make_video(&video, 10, with_audio, H264);
    let info = probe(&video).unwrap();
    let sha = file_sha256(&video).unwrap();
    let mut p = project_from_script(
        MediaMeta::from_info(&info, Some(sha)),
        "de",
        SCRIPT,
        "Erzähler",
    )
    .unwrap();
    let work = dir.join("work");
    automatic(&mut p, &work, "de", None, &FakeSynth::new(50))
        .await
        .unwrap();
    (p, video, work)
}

#[tokio::test]
async fn export_writes_mp4_wav_and_subtitles_that_pass_the_independent_checks() {
    if !(have("ffmpeg") && have("ffprobe")) {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let (mut p, video, work) = export_fixture(dir.path(), true).await;
    let out = dir.path().join("out");
    std::fs::create_dir_all(&out).unwrap();
    let targets = ExportTargets {
        mp4: Some(out.join("t.mp4")),
        wav: Some(out.join("t.wav")),
        srt: Some(out.join("t.srt")),
        vtt: Some(out.join("t.vtt")),
    };
    // The overlength blocks the export; nothing is written.
    let e = export(&p, &work, "de", Some(&video), &targets).unwrap_err();
    assert_eq!(e.code(), codes::PLAN_BLOCKED);
    assert_eq!(std::fs::read_dir(&out).unwrap().count(), 0);
    // Fix the one place, then export.
    p.apply_retime("de", "s2").unwrap();
    let report = export(&p, &work, "de", Some(&video), &targets).unwrap();
    assert_eq!(report.files.len(), 4);
    let v = report.verify.unwrap();
    assert!(v.problems.is_empty(), "{v:?}");
    assert_eq!(
        (v.audio_streams, v.subtitle_streams, v.subtitle_cues),
        (1, 1, 3)
    );
    assert!(v.duration_ms.abs_diff(10_000) <= 200);
    // The WAV has the length of the video and the subtitles read back inside it.
    let wav = nifelheim_audio::decode_wav(&std::fs::read(out.join("t.wav")).unwrap()).unwrap();
    assert_eq!(wav.frames() * 1000 / u64::from(wav.sample_rate), 10_000);
    let srt = nifelheim_transcribe::parse_srt(&std::fs::read_to_string(out.join("t.srt")).unwrap())
        .unwrap();
    let vtt = nifelheim_transcribe::parse_vtt(&std::fs::read_to_string(out.join("t.vtt")).unwrap())
        .unwrap();
    for cues in [&srt, &vtt] {
        assert!(nifelheim_transcribe::check_cues(cues, 10_000).is_empty());
        assert_eq!(cues.len(), 3);
    }
    // The plan fingerprint is the plan's; the same state exports the same speaker track.
    assert_eq!(
        report.plan_fingerprint,
        render_plan(&p, "de").unwrap().fingerprint
    );
    // Another video than the one the project was made for is refused.
    let other = dir.path().join("other.mp4");
    make_video(&other, 10, false, H264);
    assert_eq!(
        export(&p, &work, "de", Some(&other), &targets)
            .unwrap_err()
            .code(),
        codes::MEDIA_CHANGED
    );
}

#[tokio::test]
async fn a_silent_video_exports_with_the_speaker_track_alone() {
    if !(have("ffmpeg") && have("ffprobe")) {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let (mut p, video, work) = export_fixture(dir.path(), false).await;
    p.apply_retime("de", "s2").unwrap();
    let out = dir.path().join("silent-out.mp4");
    let r = export(
        &p,
        &work,
        "de",
        Some(&video),
        &ExportTargets {
            mp4: Some(out),
            ..ExportTargets::default()
        },
    )
    .unwrap();
    let v = r.verify.unwrap();
    assert!(v.problems.is_empty(), "{v:?}");
    assert_eq!(v.audio_streams, 1);
}

#[tokio::test]
async fn export_refuses_stale_speech_and_subtitles_past_the_end() {
    let dir = tempfile::tempdir().unwrap();
    let mut p = project();
    p.apply_retime("de", "s2").unwrap();
    let work = dir.path().join("w");
    let t = ExportTargets {
        srt: Some(dir.path().join("a.srt")),
        ..ExportTargets::default()
    };
    // Estimated retiming, no speech yet.
    assert_eq!(
        export(&p, &work, "de", None, &t).unwrap_err().code(),
        codes::PLAN_BLOCKED
    );
    automatic(&mut p, &work, "de", None, &FakeSynth::new(50))
        .await
        .unwrap();
    p.set_text("de", "s1", "Neuer Text.").unwrap();
    let plan = render_plan(&p, "de").unwrap();
    assert!(plan.blockers.iter().any(|b| b.code == "speech_stale"));
    assert_eq!(
        export(&p, &work, "de", None, &t).unwrap_err().code(),
        codes::PLAN_BLOCKED
    );
    assert!(!dir.path().join("a.srt").exists());
}

#[test]
fn a_project_with_the_old_original_sound_settings_still_loads() {
    let mut v: serde_json::Value = serde_json::from_slice(&project().to_json()).unwrap();
    v["settings"]["mix"] = serde_json::json!({
        "originalGainDb": -18.0,
        "speakerGainDb": -2.5,
        "originalAudioStream": 0
    });
    let p = VideoProject::parse(&serde_json::to_vec(&v).unwrap()).unwrap();
    assert_eq!(p.settings.mix.speaker_gain_db, -2.5);
    // The old fields are not written again.
    let again = String::from_utf8(p.to_json()).unwrap();
    assert!(!again.contains("originalGainDb") && !again.contains("originalAudioStream"));
    // The unknown fields elsewhere in the settings stay refused.
    v["settings"]["bogus"] = serde_json::json!(1);
    assert!(VideoProject::parse(&serde_json::to_vec(&v).unwrap()).is_err());
}
