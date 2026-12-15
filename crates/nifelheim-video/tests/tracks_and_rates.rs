//! Loudness of the speaker track, several language tracks in one MP4 and the measured speech
//! rate. Synthetic video and fake synthesizer only; the rates are those
//! of the fake (50 ms per character), nothing is a statement about a real model.

mod support;

use std::{collections::BTreeMap, path::Path, process::Command};

use nifelheim_audio::{LoudnessTarget, decode_wav, measure_loudness};
use nifelheim_video::*;
use support::*;

const SHORT: &str = "\
[00:00.000 - 00:03.000 | Erzähler | s1] Hallo und willkommen.

[00:03.000 - 00:06.000 | Erzähler | s2] Das war es schon.
";

async fn voiced(
    dir: &Path,
    with_audio: bool,
) -> (VideoProject, std::path::PathBuf, std::path::PathBuf) {
    let video = dir.join(if with_audio { "v.mp4" } else { "silent.mp4" });
    make_video(&video, 8, with_audio, H264);
    let info = probe(&video).unwrap();
    let mut p = project_from_script(
        MediaMeta::from_info(&info, Some(file_sha256(&video).unwrap())),
        "de",
        SHORT,
        "Erzähler",
    )
    .unwrap();
    let work = dir.join("work");
    automatic(&mut p, &work, "de", None, &FakeSynth::new(50))
        .await
        .unwrap();
    (p, video, work)
}

/// Decodes the first audio stream of a file to a mono WAV with ffmpeg and measures it with the
/// EBU R128 meter of the audio crate.
fn measured_lufs(file: &Path, stream: u32, dir: &Path) -> f64 {
    let wav = dir.join(format!("decoded{stream}.wav"));
    let ok = Command::new("ffmpeg")
        .args(["-nostdin", "-loglevel", "error", "-y", "-i"])
        .arg(file)
        .args(["-map", &format!("0:a:{stream}"), "-ac", "1", "-ar", "24000"])
        .arg(&wav)
        .status()
        .unwrap()
        .success();
    assert!(ok);
    let buf = decode_wav(&std::fs::read(wav).unwrap()).unwrap();
    measure_loudness(&buf).unwrap().integrated_lufs.unwrap()
}

#[test]
fn the_rate_is_measured_from_takes_and_is_not_preset() {
    // The pure measurement: characters over speech time.
    let r = measure_rate(
        &[
            RateSample {
                chars: 100,
                speech_ms: 4000,
            },
            RateSample {
                chars: 50,
                speech_ms: 1000,
            },
        ],
        "synthetic",
    )
    .unwrap();
    assert_eq!((r.chars, r.speech_ms, r.takes), (150, 5000, 2));
    assert!((r.chars_per_second - 30.0).abs() < 1e-9);
    assert_eq!(r.source, "synthetic");
    assert!(measure_rate(&[], "x").is_none());
    assert!(
        measure_rate(
            &[RateSample {
                chars: 0,
                speech_ms: 10
            }],
            "x"
        )
        .is_none()
    );
    assert!(
        measure_rate(
            &[RateSample {
                chars: 10,
                speech_ms: 0
            }],
            "x"
        )
        .is_none()
    );
    // A project has no measured rate until one is adopted.
    assert!(project().settings.speech_rates.is_empty());
}

#[tokio::test]
async fn a_measured_rate_per_model_replaces_the_general_setting_in_the_estimate() {
    let dir = tempfile::tempdir().unwrap();
    let p = project();
    // No takes: nothing to measure.
    assert_eq!(
        measure_rates(&p, "de").unwrap_err().code(),
        codes::SPEECH_MISSING
    );
    // Two models for two speakers; the fake voices both at 50 ms per character.
    let script = "\
[00:00.000 - 00:03.000 | Anna | a1] Hallo und willkommen.

[00:03.000 - 00:06.000 | Bert | b1] Das war es schon.
";
    let mut p2 = project_from_script(media(10_000, 0), "de", script, "Anna").unwrap();
    for (who, model) in [("Anna", "model-a"), ("Bert", "model-b")] {
        p2.set_profile(
            "de",
            who,
            SpeakerProfile {
                voice: None,
                model: Some(model.into()),
            },
        )
        .unwrap();
    }
    let work = dir.path().join("w");
    render_takes(&mut p2, &work, "de", &FakeSynth::new(50))
        .await
        .unwrap();
    let rates = measure_rates(&p2, "de").unwrap();
    assert_eq!(rates.len(), 2);
    let a = &rates[&Some("model-a".to_owned())];
    assert!((a.chars_per_second - 20.0).abs() < 1e-6, "{a:?}");
    assert_eq!((a.chars, a.speech_ms, a.takes), (21, 1050, 1));
    assert_eq!(a.source, "rendered takes");

    // Before adoption the estimate of an unvoiced segment uses the setting (14 cps)...
    p2.add_track(
        "en",
        "de",
        &BTreeMap::from([
            (
                "a1".to_owned(),
                "Hello and welcome here, friends.".to_owned(),
            ),
            ("b1".to_owned(), "That is all.".to_owned()),
        ]),
        BTreeMap::from([
            (
                "Anna".to_owned(),
                SpeakerProfile {
                    voice: None,
                    model: Some("model-a".into()),
                },
            ),
            (
                "Bert".to_owned(),
                SpeakerProfile {
                    voice: None,
                    model: Some("model-b".into()),
                },
            ),
        ]),
    )
    .unwrap();
    let need = |p: &VideoProject, id: &str| {
        let t = p.track("en").unwrap();
        need_in(t.segment(id).unwrap(), t, &p.settings).speech_ms
    };
    let general = need(&p2, "a1");
    assert_eq!(general, 32 * 1000 / 14);
    // ...and after it the one of the speaker's model, with the source kept in the settings.
    p2.adopt_rate("model-a", a.clone()).unwrap();
    assert_eq!(need(&p2, "a1"), 32 * 1000 / 20);
    assert_eq!(
        need(&p2, "b1"),
        12 * 1000 / 14,
        "another model keeps the setting"
    );
    assert_eq!(p2.settings.speech_rates["model-a"].source, "rendered takes");
    // It survives a save.
    let saved = VideoProject::parse(&p2.to_json()).unwrap();
    assert_eq!(saved.settings, p2.settings);
    // Nonsense is refused and changes nothing.
    let before = p2.settings.clone();
    let mut bad = a.clone();
    bad.chars_per_second = 0.0;
    assert!(p2.adopt_rate("model-a", bad).is_err());
    assert!(p2.adopt_rate("", a.clone()).is_err());
    assert_eq!(p2.settings, before);
}

#[tokio::test]
async fn the_speaker_track_is_brought_to_the_loudness_of_the_setting() {
    if !(have("ffmpeg") && have("ffprobe")) {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let (mut p, video, work) = voiced(dir.path(), false).await;
    let out = |n: &str| dir.path().join(n);
    let export_to = |p: &VideoProject, n: &str| {
        export(
            p,
            &work,
            "de",
            Some(&video),
            &ExportTargets {
                mp4: Some(out(&format!("{n}.mp4"))),
                wav: Some(out(&format!("{n}.wav"))),
                ..ExportTargets::default()
            },
        )
        .unwrap()
    };
    // Off by default: the report says nothing, the level is the rendered one.
    let plain = export_to(&p, "plain");
    assert!(plain.speaker_loudness.is_empty());
    let rendered =
        measure_loudness(&decode_wav(&std::fs::read(out("plain.wav")).unwrap()).unwrap())
            .unwrap()
            .integrated_lufs
            .unwrap();

    for target_lufs in [-30.0, -20.0] {
        p.set_speaker_loudness(Some(LoudnessTarget {
            integrated_lufs: target_lufs,
            true_peak_ceiling_dbtp: -1.0,
            tolerance_lu: 1.0,
        }))
        .unwrap();
        let n = format!("n{}", target_lufs.abs());
        let r = export_to(&p, &n);
        let l = &r.speaker_loudness[0];
        assert!(l.within_target, "{l:?}");
        assert!(!l.peak_limited);
        assert!((l.before_lufs.unwrap() - rendered).abs() < 0.1);
        assert!((l.after_lufs.unwrap() - target_lufs).abs() <= 1.0, "{l:?}");
        // The separate WAV is the normalised track; the MP4 carries it (AAC adds a little).
        let wav = decode_wav(&std::fs::read(out(&format!("{n}.wav"))).unwrap()).unwrap();
        let wav_lufs = measure_loudness(&wav).unwrap().integrated_lufs.unwrap();
        assert!((wav_lufs - target_lufs).abs() <= 1.0, "{wav_lufs}");
        let mp4_lufs = measured_lufs(&out(&format!("{n}.mp4")), 0, dir.path());
        assert!(
            (mp4_lufs - target_lufs).abs() <= 1.0,
            "{mp4_lufs} vs {target_lufs}"
        );
    }
    // A nonsensical target is refused.
    assert!(
        p.set_speaker_loudness(Some(LoudnessTarget {
            integrated_lufs: 5.0,
            true_peak_ceiling_dbtp: -1.0,
            tolerance_lu: 1.0,
        }))
        .is_err()
    );
    p.set_speaker_loudness(None).unwrap();
    assert!(p.settings.speaker_loudness.is_none());
}

#[tokio::test]
async fn one_mp4_carries_a_speaker_track_and_subtitles_per_language() {
    if !(have("ffmpeg") && have("ffprobe")) {
        return;
    }
    for with_audio in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let (mut p, video, work) = voiced(dir.path(), with_audio).await;
        p.add_track(
            "en",
            "de",
            &BTreeMap::from([
                ("s1".to_owned(), "Hello and welcome.".to_owned()),
                ("s2".to_owned(), "That was it.".to_owned()),
            ]),
            BTreeMap::new(),
        )
        .unwrap();
        // The new language has no speech yet: nothing is written.
        let out = dir.path().join("multi.mp4");
        let e = export_languages(
            &p,
            &work,
            &[("de", Some("Deutsch")), ("en", Some("English"))],
            &video,
            &out,
        )
        .unwrap_err();
        assert_eq!(e.code(), codes::PLAN_BLOCKED);
        assert!(!out.exists());
        render_takes(&mut p, &work, "en", &FakeSynth::new(40))
            .await
            .unwrap();
        p.set_speaker_loudness(Some(LoudnessTarget {
            integrated_lufs: -24.0,
            true_peak_ceiling_dbtp: -1.0,
            tolerance_lu: 1.0,
        }))
        .unwrap();
        let r = export_languages(
            &p,
            &work,
            &[("de", Some("Deutsch")), ("en", Some("English"))],
            &video,
            &out,
        )
        .unwrap();
        let v = r.verify.unwrap();
        assert!(v.problems.is_empty(), "{v:?}");
        assert_eq!((v.audio_streams, v.subtitle_streams), (2, 2));
        assert_eq!(
            v.audio_languages,
            [Some("deu".to_owned()), Some("eng".to_owned())]
        );
        // The loudness setting applies to every language.
        assert_eq!(r.speaker_loudness.len(), 2);
        assert!(r.speaker_loudness.iter().all(|l| l.within_target));
        // Independent check with ffprobe: tags, names, default track, subtitle languages.
        let probe = Command::new("ffprobe")
            .args(["-v", "error", "-show_streams", "-of", "json"])
            .arg(&out)
            .output()
            .unwrap();
        let j: serde_json::Value = serde_json::from_slice(&probe.stdout).unwrap();
        let of = |kind: &str| -> Vec<serde_json::Value> {
            j["streams"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|s| s["codec_type"] == kind)
                .cloned()
                .collect()
        };
        let audio = of("audio");
        assert_eq!(audio.len(), 2);
        assert_eq!(audio[0]["tags"]["language"], "deu");
        assert_eq!(audio[1]["tags"]["language"], "eng");
        assert_eq!(audio[0]["tags"]["handler_name"], "Deutsch");
        assert_eq!(audio[1]["tags"]["handler_name"], "English");
        assert_eq!(audio[0]["disposition"]["default"], 1);
        assert_eq!(audio[1]["disposition"]["default"], 0);
        let subs = of("subtitle");
        assert_eq!(subs[0]["tags"]["language"], "deu");
        assert_eq!(subs[1]["tags"]["language"], "eng");
        assert_eq!(of("video").len(), 1);
        // The original sound is dropped, so each track has the loudness of the setting.
        for i in 0..2 {
            let l = measured_lufs(&out, i, dir.path());
            assert!(
                (l + 24.0).abs() <= 1.0,
                "track {i}: {l} (video with audio: {with_audio})"
            );
        }
        // Two tracks of one language, or an unknown one, are refused.
        assert_eq!(
            export_languages(&p, &work, &[("de", None), ("de", None)], &video, &out)
                .unwrap_err()
                .code(),
            codes::PROJECT_INVALID
        );
        assert!(export_languages(&p, &work, &[("fr", None)], &video, &out).is_err());
    }
}
