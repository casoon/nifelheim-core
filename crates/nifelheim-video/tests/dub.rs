//! Plain-text import, `underfilled` notices, delivery files and error details. Fakes only.

mod support;

use nifelheim_video::{
    AudioTargets, ExportTargets, FakeSynth, TextOptions, automatic, codes, export_with,
    parse_markdown, project_from_text, render_plan, render_plan_with, underfilled,
};
use support::{have, media, project};

const TEXT: &str = "Das ist der erste Satz. Und hier folgt der zweite, etwas längere Satz.";

#[tokio::test]
async fn underfilled_is_an_information_with_numbers_estimated_then_measured() {
    let (mut p, import) = project_from_text(
        media(40_000, 0),
        "de",
        TEXT,
        "Sprecher",
        &TextOptions::default(),
    )
    .unwrap();
    assert!(import.timing.heuristic);
    // Estimated before any speech: 14 chars per second against a 38 s window.
    let n = underfilled(&p, "de", 60).unwrap();
    assert_eq!(n[0].scope, nifelheim_video::NoticeScope::Video);
    assert_eq!(n[0].basis, nifelheim_video::Basis::Estimated);
    assert_eq!((n[0].window_ms, n[0].threshold_percent), (40_000, 60));
    assert!(n[0].fill_percent < 60 && n[0].speech_ms > 0);
    assert_eq!(n.len(), 3, "video plus two segments");
    // Measured once rendered (50 ms per character).
    automatic(
        &mut p,
        &std::env::temp_dir().join("nifelheim-dub-t1"),
        "de",
        None,
        &FakeSynth::new(50),
    )
    .await
    .unwrap();
    let n = underfilled(&p, "de", 60).unwrap();
    assert_eq!(n[0].basis, nifelheim_video::Basis::Measured);
    let spoken: u64 = TEXT.chars().filter(|c| *c != ' ').count() as u64;
    assert!(
        n[0].speech_ms >= spoken * 50 && n[0].speech_ms < 4_000,
        "{}",
        n[0].speech_ms
    );
    // The threshold is a parameter; nothing is below 0 %.
    assert!(underfilled(&p, "de", 0).unwrap().is_empty());
    // A notice never blocks and never changes the fingerprint.
    let a = render_plan(&p, "de").unwrap();
    let b = render_plan_with(&p, "de", 1).unwrap();
    assert!(!a.notices.is_empty() && b.notices.is_empty());
    assert_eq!(a.fingerprint, b.fingerprint);
    assert_eq!(a.blockers, b.blockers);
    let _ = std::fs::remove_dir_all(std::env::temp_dir().join("nifelheim-dub-t1"));
}

#[test]
fn a_script_without_time_marks_names_line_and_reason() {
    let e = parse_markdown("# Titel\n\nText ohne Marke\n").unwrap_err();
    assert_eq!(e.code(), codes::SCRIPT_INVALID);
    let d = e.detail().unwrap();
    assert_eq!(
        (d.line, d.reason.as_deref()),
        (Some(3), Some("no_time_mark"))
    );
    let e = parse_markdown("[00:01 - 00:02] a\n\n[00:99.000] Geheimtext").unwrap_err();
    assert_eq!(e.detail().unwrap().line, Some(3));
    assert!(!format!("{e} {e:?}").contains("Geheimtext"));
}

#[tokio::test]
async fn delivery_audio_is_as_long_as_the_video_at_the_asked_rate() {
    // The audio export (loudness, resampling) runs through ffmpeg.
    if !have("ffmpeg") {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let mut p = project();
    let work = dir.path().join("w");
    automatic(&mut p, &work, "de", None, &FakeSynth::new(50))
        .await
        .unwrap();
    p.apply_retime("de", "s2").unwrap();
    // Folders are made; no video is needed for audio files.
    let out = dir.path().join("deep/er/out");
    for (rate, frames) in [(None, 480_000u64), (Some(44_100), 441_000)] {
        let wav = out.join(format!("t{}.wav", rate.unwrap_or(0)));
        let timing = out.join("timing.json");
        let r = export_with(
            &p,
            &work,
            "de",
            None,
            &ExportTargets {
                wav: Some(wav.clone()),
                ..Default::default()
            },
            &AudioTargets {
                timing: Some(timing.clone()),
                sample_rate: rate,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(r.files.len(), 2);
        let buf = nifelheim_audio::decode_wav(&std::fs::read(&wav).unwrap()).unwrap();
        assert_eq!((buf.frames(), buf.channels), (frames, 1));
        let t: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&timing).unwrap()).unwrap();
        assert_eq!(
            (t["frames"].as_u64(), t["durationMs"].as_u64()),
            (Some(frames), Some(10_000))
        );
        assert_eq!(t["audioStartsAtMs"], 0);
        assert_eq!(t["segments"].as_array().unwrap().len(), 3);
        assert_eq!(t["segments"][0]["startMs"], 0);
        assert!(t["segments"][0]["takeMs"].as_u64().unwrap() > 0);
    }
    // A rate that is not offered is refused before anything is written.
    let e = export_with(
        &p,
        &work,
        "de",
        None,
        &ExportTargets {
            wav: Some(out.join("x.wav")),
            ..Default::default()
        },
        &AudioTargets {
            sample_rate: Some(22_050),
            ..Default::default()
        },
    )
    .unwrap_err();
    assert_eq!(e.code(), codes::SAMPLE_RATE_INVALID);
    assert!(!out.join("x.wav").exists());
    if have("ffmpeg") {
        let m4a = out.join("t.m4a");
        export_with(
            &p,
            &work,
            "de",
            None,
            &ExportTargets::default(),
            &AudioTargets {
                m4a: Some(m4a.clone()),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(m4a.metadata().unwrap().len() > 0);
    }
}

#[tokio::test]
async fn an_io_error_names_the_path() {
    let dir = tempfile::tempdir().unwrap();
    let mut p = project();
    let work = dir.path().join("w");
    automatic(&mut p, &work, "de", None, &FakeSynth::new(50))
        .await
        .unwrap();
    p.apply_retime("de", "s2").unwrap();
    let file = dir.path().join("file");
    std::fs::write(&file, "x").unwrap();
    let target = file.join("sub/out.wav");
    let e = export_with(
        &p,
        &work,
        "de",
        None,
        &ExportTargets {
            wav: Some(target),
            ..Default::default()
        },
        &AudioTargets::default(),
    )
    .unwrap_err();
    assert_eq!(e.code(), codes::IO_ERROR);
    let d = e.detail().unwrap();
    assert!(d.path.as_deref().unwrap().starts_with(&file));
    assert!(d.reason.is_some());
    assert!(
        !e.to_string().contains("file"),
        "the path is not in Display"
    );
}

/// After the speech is rendered the windows follow the measured takes: what is left over is
/// shared equally, an overlength is spread in proportion, nothing moves without takes.
#[tokio::test]
async fn fit_to_takes_lays_the_windows_out_by_the_measured_speech() {
    let work = tempfile::tempdir().unwrap();
    // Short first sentence, long second one: by characters the first gets little time.
    let text = "Kurz. Und hier folgt der zweite, deutlich längere Satz mit vielen Wörtern.";
    let (mut p, _) = project_from_text(
        media(20_000, 0),
        "de",
        text,
        "Sprecher",
        &TextOptions::default(),
    )
    .unwrap();
    assert_eq!(p.fit_to_takes("de").unwrap(), None, "no takes yet");
    automatic(&mut p, work.path(), "de", None, &FakeSynth::new(50))
        .await
        .unwrap();
    let fit = p.fit_to_takes("de").unwrap().unwrap();
    assert!(fit.fits());
    assert_eq!(fit.span_ms, 18_000);
    let rows = nifelheim_video::budget_rows(&p, "de").unwrap();
    assert_eq!(rows[0].start_ms, 1000);
    assert_eq!(rows[1].target_end_ms, 19_000);
    assert_eq!(rows[0].target_end_ms, rows[1].start_ms);
    let slack: Vec<u64> = rows.iter().map(|r| r.budget_ms - r.need_ms).collect();
    assert!(slack[0].abs_diff(slack[1]) <= 1, "{slack:?}");
    assert_eq!(fit.speech_ms, rows[0].need_ms + rows[1].need_ms);

    // Too little time: both windows are short by the same share, none takes it all.
    let (mut q, _) = project_from_text(
        media(5_000, 0),
        "de",
        text,
        "Sprecher",
        &TextOptions::default(),
    )
    .unwrap();
    let work2 = tempfile::tempdir().unwrap();
    automatic(&mut q, work2.path(), "de", None, &FakeSynth::new(50))
        .await
        .unwrap();
    let fit = q.fit_to_takes("de").unwrap().unwrap();
    assert!(!fit.fits());
    let rows = nifelheim_video::budget_rows(&q, "de").unwrap();
    assert_eq!((rows[0].start_ms, rows[1].target_end_ms), (1000, 4000));
    let share = |r: &nifelheim_video::BudgetRow| r.budget_ms * 1000 / r.need_ms;
    assert!(share(&rows[0]).abs_diff(share(&rows[1])) <= 2);
}
