//! M4B with chapter marks and cover, MP3 per chapter, FLAC, and the loudness measurement
//! checked against an independent implementation (ffmpeg's `ebur128` filter). Skipped with a
//! message where ffmpeg/ffprobe are missing. Synthetic audio only; nothing here was listened to.

use std::{path::Path, process::Command};

use nifelheim_audio::{
    AudioBuffer, BookMeta, ChapterMark, ChapterTrack, ExportProfile, Samples, encode_wav,
    encoder_available, export_audio, export_chapter_mp3, export_flac_tagged, export_from_wav,
    export_m4a_chaptered, export_m4b, measure_encoded, measure_loudness,
};
use serde_json::Value;

fn tools() -> bool {
    let ok = encoder_available()
        && Command::new("ffprobe")
            .arg("-version")
            .output()
            .is_ok_and(|o| o.status.success());
    if !ok {
        eprintln!("skipped: ffmpeg/ffprobe not installed");
    }
    ok
}

const RATE: u32 = 24_000;

fn tone(seconds: f32, amp: f32, hz: f32) -> AudioBuffer {
    AudioBuffer {
        sample_rate: RATE,
        channels: 1,
        samples: Samples::Pcm16(
            (0..(RATE as f32 * seconds) as usize)
                .map(|i| {
                    ((2.0 * std::f32::consts::PI * hz * i as f32 / RATE as f32).sin()
                        * amp
                        * 32767.0) as i16
                })
                .collect(),
        ),
    }
}

fn probe(path: &Path) -> Value {
    let out = Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-print_format",
            "json",
            "-show_chapters",
            "-show_format",
            "-show_streams",
        ])
        .arg(path)
        .output()
        .unwrap();
    assert!(out.status.success());
    serde_json::from_slice(&out.stdout).unwrap()
}

fn png(path: &Path) {
    // 1x1 PNG.
    const PNG: &[u8] = &[
        0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44,
        0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1F,
        0x15, 0xC4, 0x89, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9C, 0x63, 0xF8,
        0xCF, 0xC0, 0xF0, 0x1F, 0x00, 0x05, 0x00, 0x01, 0xFF, 0x89, 0x99, 0x3D, 0x1D, 0x00, 0x00,
        0x00, 0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
    ];
    std::fs::write(path, PNG).unwrap();
}

#[test]
fn m4b_has_chapter_marks_title_and_cover() {
    if !tools() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let wav = dir.path().join("master.wav");
    std::fs::write(&wav, encode_wav(&tone(6.0, 0.3, 220.0)).unwrap()).unwrap();
    let cover = dir.path().join("cover.png");
    png(&cover);
    let marks = [
        ChapterMark {
            title: "Kapitel 1: Anfang".into(),
            start_ms: 0,
            end_ms: 2_500,
        },
        ChapterMark {
            title: "Kapitel 2 = Mitte; Ende".into(),
            start_ms: 2_500,
            end_ms: 6_000,
        },
    ];
    let meta = BookMeta {
        title: "Probebuch".into(),
        author: Some("Test Autor".into()),
        cover: Some(cover),
        ..BookMeta::default()
    };
    let target = dir.path().join("book.m4b");
    export_m4b(&wav, &meta, &marks, RATE, &target).unwrap();

    let p = probe(&target);
    let chapters = p["chapters"].as_array().unwrap();
    assert_eq!(chapters.len(), 2);
    let ms = |c: &Value, k: &str| {
        (c[k].as_str().unwrap().parse::<f64>().unwrap() * 1000.0).round() as u64
    };
    assert_eq!(
        (
            ms(&chapters[0], "start_time"),
            ms(&chapters[1], "start_time")
        ),
        (0, 2_500)
    );
    assert_eq!(chapters[1]["tags"]["title"], "Kapitel 2 = Mitte; Ende");
    assert_eq!(p["format"]["tags"]["title"], "Probebuch");
    let streams = p["streams"].as_array().unwrap();
    assert!(
        streams
            .iter()
            .any(|s| s["codec_type"] == "audio" && s["codec_name"] == "aac")
    );
    assert!(
        streams
            .iter()
            .any(|s| s["codec_type"] == "video" && s["disposition"]["attached_pic"] == 1)
    );
    let dur: f64 = p["format"]["duration"].as_str().unwrap().parse().unwrap();
    assert!((dur - 6.0).abs() < 0.2, "{dur}");
}

#[test]
fn m4b_rejects_overlapping_marks_and_bad_covers() {
    let dir = tempfile::tempdir().unwrap();
    let wav = dir.path().join("m.wav");
    std::fs::write(&wav, b"x").unwrap();
    let overlap = [
        ChapterMark {
            title: "a".into(),
            start_ms: 0,
            end_ms: 2_000,
        },
        ChapterMark {
            title: "b".into(),
            start_ms: 1_000,
            end_ms: 3_000,
        },
    ];
    let e = export_m4b(
        &wav,
        &BookMeta::default(),
        &overlap,
        RATE,
        &dir.path().join("o.m4b"),
    );
    assert!(matches!(
        e,
        Err(nifelheim_audio::AudioError::Invalid("chapter marks"))
    ));
    let fake_cover = dir.path().join("c.png");
    std::fs::write(&fake_cover, b"GIF89a....").unwrap();
    let meta = BookMeta {
        cover: Some(fake_cover),
        ..BookMeta::default()
    };
    let e = export_m4b(&wav, &meta, &[], RATE, &dir.path().join("o.m4b"));
    assert!(matches!(
        e,
        Err(nifelheim_audio::AudioError::Invalid("cover"))
    ));
}

#[test]
fn chapter_mp3_and_flac() {
    if !tools() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let wav = dir.path().join("c1.wav");
    let buf = tone(2.0, 0.3, 220.0);
    std::fs::write(&wav, encode_wav(&buf).unwrap()).unwrap();
    let meta = BookMeta {
        title: "Probebuch".into(),
        author: Some("Test Autor".into()),
        cover: None,
        ..BookMeta::default()
    };
    let mp3 = dir.path().join("01.mp3");
    export_chapter_mp3(
        &wav,
        &meta,
        &ChapterTrack {
            title: "Eins".into(),
            number: 1,
            total: 5,
        },
        RATE,
        &mp3,
    )
    .unwrap();
    let p = probe(&mp3);
    assert_eq!(p["streams"][0]["codec_name"], "mp3");
    assert_eq!(p["format"]["tags"]["title"], "Eins");
    assert_eq!(p["format"]["tags"]["track"], "1/5");
    assert_eq!(p["format"]["tags"]["album"], "Probebuch");

    let flac = dir.path().join("c1.flac");
    export_audio(&buf, ExportProfile::Flac, &flac).unwrap();
    let p = probe(&flac);
    assert_eq!(p["streams"][0]["codec_name"], "flac");
    assert_eq!(p["streams"][0]["sample_rate"], "24000");
}

/// The measurement of this crate against ffmpeg's independent `ebur128` filter, on a
/// speech-like signal with gaps (so gating matters), mono at 24 kHz.
#[test]
fn loudness_agrees_with_ffmpeg_ebur128() {
    if !tools() {
        return;
    }
    let rate = RATE as usize;
    let samples: Vec<i16> = (0..rate * 12)
        .map(|i| {
            let t = i as f32 / RATE as f32;
            let gate = if (t * 2.0).fract() < 0.7 { 1.0 } else { 0.0 };
            let level = if (t as u32 / 4).is_multiple_of(2) {
                0.5
            } else {
                0.1
            };
            ((2.0 * std::f32::consts::PI * 300.0 * t).sin() * level * gate * 32767.0) as i16
        })
        .collect();
    let buf = AudioBuffer {
        sample_rate: RATE,
        channels: 1,
        samples: Samples::Pcm16(samples),
    };
    let ours = measure_loudness(&buf).unwrap().integrated_lufs.unwrap();
    let dir = tempfile::tempdir().unwrap();
    let wav = dir.path().join("s.wav");
    std::fs::write(&wav, encode_wav(&buf).unwrap()).unwrap();
    let out = Command::new("ffmpeg")
        .args(["-nostats", "-nostdin", "-i"])
        .arg(&wav)
        .args(["-af", "ebur128=peak=true", "-f", "null", "-"])
        .output()
        .unwrap();
    let log = String::from_utf8_lossy(&out.stderr);
    let summary = &log[log.rfind("Summary:").expect("summary")..];
    let line = summary
        .lines()
        .find(|l| l.trim_start().starts_with("I:"))
        .unwrap();
    let theirs: f64 = line.split_whitespace().nth(1).unwrap().parse().unwrap();
    assert!((ours - theirs).abs() < 0.2, "ours {ours}, ffmpeg {theirs}");
}

#[test]
fn streaming_wav_writes_pieces_and_exact_silence_and_publishes_atomically() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("master.wav");
    let a = tone(0.1, 0.3, 220.0);
    let mut w = nifelheim_audio::StreamingWav::create(&target, RATE, 1, false).unwrap();
    w.write(&a).unwrap();
    w.write_silence(1234).unwrap();
    w.write(&a).unwrap();
    assert!(!target.exists(), "no file before finish");
    // A buffer of another format is refused.
    let wrong = AudioBuffer {
        sample_rate: 8000,
        ..tone(0.1, 0.3, 220.0)
    };
    assert!(w.write(&wrong).is_err());
    w.finish().unwrap();
    let back = nifelheim_audio::decode_wav(&std::fs::read(&target).unwrap()).unwrap();
    assert_eq!(back.frames(), 2 * a.frames() + 1234);
    let Samples::Pcm16(v) = &back.samples else {
        panic!()
    };
    let n = a.frames() as usize;
    assert!(v[n..n + 1234].iter().all(|s| *s == 0));
    // Dropping an unfinished writer leaves nothing behind.
    let other = dir.path().join("x.wav");
    drop(nifelheim_audio::StreamingWav::create(&other, RATE, 1, false).unwrap());
    assert!(!other.exists());
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
}

/// M4A gets the same chapter marks and tags as the M4B (ADR 0018, point 4), at 48 kHz.
#[test]
fn m4a_has_chapter_marks_and_tags() {
    if !tools() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let wav = dir.path().join("master.wav");
    std::fs::write(&wav, encode_wav(&tone(6.0, 0.3, 220.0)).unwrap()).unwrap();
    let marks = [
        ChapterMark {
            title: "Eins".into(),
            start_ms: 0,
            end_ms: 2_500,
        },
        ChapterMark {
            title: "Zwei".into(),
            start_ms: 2_500,
            end_ms: 6_000,
        },
    ];
    let meta = BookMeta {
        title: "Probebuch".into(),
        author: Some("Test Autor".into()),
        cover: None,
        ..BookMeta::default()
    };
    let target = dir.path().join("book.m4a");
    export_m4a_chaptered(&wav, &meta, &marks, &target).unwrap();
    let p = probe(&target);
    let chapters = p["chapters"].as_array().unwrap();
    assert_eq!(chapters.len(), 2);
    assert_eq!(chapters[1]["start_time"], "2.500000");
    assert_eq!(chapters[1]["tags"]["title"], "Zwei");
    assert_eq!(p["format"]["tags"]["title"], "Probebuch");
    assert_eq!(p["streams"][0]["codec_name"], "aac");
    assert_eq!(p["streams"][0]["sample_rate"], "48000");
}

/// The delay is measured on the file, on a synthetic tone: the decode with the edit list is
/// as long as the source, and the shift to the decode without it is the AAC priming. The
/// numbers are those of the installed ffmpeg; the test pins what must hold for any encoder
/// (exact length, a unique non-zero shift for AAC, none for FLAC).
#[test]
fn the_encoder_delay_is_measured_on_the_encoded_file() {
    if !tools() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let wav = dir.path().join("master.wav");
    std::fs::write(&wav, encode_wav(&tone(3.0, 0.3, 1000.0)).unwrap()).unwrap();
    let m4a = dir.path().join("a.m4a");
    export_from_wav(&wav, ExportProfile::M4a, RATE, &m4a).unwrap();
    let m = measure_encoded(&m4a, 48_000).unwrap();
    eprintln!("m4a: {m:?}");
    assert_eq!(m.frames, 3 * 48_000);
    let d = m.delay_frames.expect("delay measured");
    assert!((1..=4096).contains(&d), "{d}");

    let flac = dir.path().join("a.flac");
    export_from_wav(&wav, ExportProfile::Flac, RATE, &flac).unwrap();
    let m = measure_encoded(&flac, RATE).unwrap();
    assert_eq!((m.frames, m.delay_frames), (3 * u64::from(RATE), Some(0)));

    // A silent file has no stretch to match: not measured, never guessed.
    let quiet = dir.path().join("q.wav");
    std::fs::write(&quiet, encode_wav(&tone(2.0, 0.0, 1000.0)).unwrap()).unwrap();
    let q = dir.path().join("q.m4a");
    export_from_wav(&quiet, ExportProfile::M4a, RATE, &q).unwrap();
    assert_eq!(measure_encoded(&q, 48_000).unwrap().delay_frames, None);
}

/// Same input, same command: the same bytes (with `-bitexact`), measured on this ffmpeg.
#[test]
fn encoding_twice_gives_the_same_bytes_with_bitexact() {
    if !tools() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let wav = dir.path().join("master.wav");
    std::fs::write(&wav, encode_wav(&tone(3.0, 0.3, 440.0)).unwrap()).unwrap();
    let meta = BookMeta {
        title: "Probebuch".into(),
        ..BookMeta::default()
    };
    let marks = [ChapterMark {
        title: "Eins".into(),
        start_ms: 0,
        end_ms: 3_000,
    }];
    let (a, b) = (dir.path().join("a.m4a"), dir.path().join("b.m4a"));
    export_m4a_chaptered(&wav, &meta, &marks, &a).unwrap();
    export_m4a_chaptered(&wav, &meta, &marks, &b).unwrap();
    assert_eq!(std::fs::read(&a).unwrap(), std::fs::read(&b).unwrap());
    let (c, d) = (dir.path().join("c.m4a"), dir.path().join("d.m4a"));
    export_from_wav(&wav, ExportProfile::M4a, RATE, &c).unwrap();
    export_from_wav(&wav, ExportProfile::M4a, RATE, &d).unwrap();
    assert_eq!(std::fs::read(&c).unwrap(), std::fs::read(&d).unwrap());
}

fn tagged() -> BookMeta {
    BookMeta {
        title: "Probebuch\u{202E}\nZweite=Zeile".into(),
        author: Some("Test Autor".into()),
        series: Some("Die Reihe".into()),
        series_index: Some(3),
        narrator: Some("Test\u{0}Sprecher\r\nFAKE=1".into()),
        language: Some("de-DE".into()),
        comment: Some("KI-generierte Sprecherstimme".into()),
        ..BookMeta::default()
    }
}

/// Every container carries its own tag names; injected control characters and line breaks
/// do not start a second tag.
#[test]
fn tags_follow_the_container_and_are_cleaned() {
    if !tools() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let wav = dir.path().join("m.wav");
    std::fs::write(&wav, encode_wav(&tone(2.0, 0.3, 220.0)).unwrap()).unwrap();
    let marks = [ChapterMark {
        title: "Eins".into(),
        start_ms: 0,
        end_ms: 2_000,
    }];
    let meta = tagged();

    let m4b = dir.path().join("b.m4b");
    export_m4b(&wav, &meta, &marks, RATE, &m4b).unwrap();
    let p = probe(&m4b);
    let t = &p["format"]["tags"];
    assert_eq!(t["title"], "Probebuch Zweite=Zeile");
    assert_eq!(t["album"], "Probebuch Zweite=Zeile");
    assert_eq!(t["artist"], "Test Autor");
    assert_eq!(t["composer"], "Test Sprecher FAKE=1");
    assert_eq!(t["grouping"], "Die Reihe #3");
    assert_eq!(t["comment"], "KI-generierte Sprecherstimme");
    assert!(t.get("FAKE").is_none());
    assert_eq!(p["streams"][0]["tags"]["language"], "deu");

    let mp3 = dir.path().join("c.mp3");
    export_chapter_mp3(
        &wav,
        &meta,
        &ChapterTrack {
            title: "Eins".into(),
            number: 1,
            total: 1,
        },
        RATE,
        &mp3,
    )
    .unwrap();
    let t = &probe(&mp3)["format"]["tags"];
    assert_eq!(t["series"], "Die Reihe");
    assert_eq!(t["series-part"], "3");
    assert_eq!(t["composer"], "Test Sprecher FAKE=1");
    assert_eq!(t["language"], "deu");
    assert_eq!(t["comment"], "KI-generierte Sprecherstimme");
    assert_eq!(t["album"], "Probebuch Zweite=Zeile");

    let flac = dir.path().join("d.flac");
    export_flac_tagged(&wav, &meta, RATE, &flac).unwrap();
    let t = &probe(&flac)["format"]["tags"];
    assert_eq!(
        t["TITLE"].as_str().or(t["title"].as_str()),
        Some("Probebuch Zweite=Zeile")
    );
    let get = |k: &str| {
        t[k.to_ascii_uppercase()]
            .as_str()
            .or(t[k].as_str())
            .map(str::to_owned)
    };
    assert_eq!(get("series").as_deref(), Some("Die Reihe"));
    assert_eq!(get("series-part").as_deref(), Some("3"));
    assert_eq!(get("language").as_deref(), Some("de-DE"));
    assert_eq!(
        get("comment").as_deref(),
        Some("KI-generierte Sprecherstimme")
    );
}

#[test]
fn tag_values_are_limited_and_stripped() {
    if !tools() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let wav = dir.path().join("m.wav");
    std::fs::write(&wav, encode_wav(&tone(1.0, 0.3, 220.0)).unwrap()).unwrap();
    let meta = BookMeta {
        title: "x".repeat(10_000),
        ..BookMeta::default()
    };
    let out = dir.path().join("b.m4a");
    export_m4a_chaptered(&wav, &meta, &[], &out).unwrap();
    let title = probe(&out)["format"]["tags"]["title"]
        .as_str()
        .unwrap()
        .chars()
        .count();
    assert_eq!(title, nifelheim_audio::MAX_TAG_CHARS);
}
