//! Series atoms in M4A/M4B (ADR 0022): roundtrip with ffprobe and with the own reader, moov
//! at the front and at the end, cover, broken inputs, reproducibility. Synthetic audio only.

use std::{path::Path, process::Command};

use nifelheim_audio::{
    AudioBuffer, BookMeta, ChapterMark, Samples, SeriesRead, SeriesTags, add_series_tags,
    encode_wav, encoder_available, export_m4a_chaptered, export_m4b, read_series_tags,
};
use serde_json::Value;

const RATE: u32 = 24_000;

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

fn tone(seconds: f32) -> AudioBuffer {
    AudioBuffer {
        sample_rate: RATE,
        channels: 1,
        samples: Samples::Pcm16(
            (0..(RATE as f32 * seconds) as usize)
                .map(|i| {
                    ((2.0 * std::f32::consts::PI * 220.0 * i as f32 / RATE as f32).sin()
                        * 0.3
                        * 32767.0) as i16
                })
                .collect(),
        ),
    }
}

fn probe(path: &Path) -> Value {
    let out = Command::new("ffprobe")
        .args(["-v", "error", "-print_format", "json", "-show_chapters"])
        .args(["-show_format", "-show_streams"])
        .arg(path)
        .output()
        .unwrap();
    assert!(out.status.success(), "ffprobe failed");
    serde_json::from_slice(&out.stdout).unwrap()
}

/// Decodes to the end; any decoder error makes ffmpeg fail (`-xerror`).
fn decodes_cleanly(path: &Path) -> bool {
    Command::new("ffmpeg")
        .args(["-v", "error", "-xerror", "-i"])
        .arg(path)
        .args(["-f", "null", "-"])
        .output()
        .is_ok_and(|o| o.status.success() && o.stderr.is_empty())
}

fn png(path: &Path) {
    const PNG: &[u8] = &[
        0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44,
        0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1F,
        0x15, 0xC4, 0x89, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9C, 0x63, 0xF8,
        0xCF, 0xC0, 0xF0, 0x1F, 0x00, 0x05, 0x00, 0x01, 0xFF, 0x89, 0x99, 0x3D, 0x1D, 0x00, 0x00,
        0x00, 0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
    ];
    std::fs::write(path, PNG).unwrap();
}

fn marks() -> Vec<ChapterMark> {
    vec![
        ChapterMark {
            title: "Eins".into(),
            start_ms: 0,
            end_ms: 1_500,
        },
        ChapterMark {
            title: "Zwei".into(),
            start_ms: 1_500,
            end_ms: 3_000,
        },
    ]
}

fn meta(series: Option<&str>, index: Option<u32>, cover: Option<&Path>) -> BookMeta {
    BookMeta {
        title: "Probebuch".into(),
        author: Some("Autor".into()),
        series: series.map(str::to_owned),
        series_index: index,
        cover: cover.map(Path::to_path_buf),
        ..BookMeta::default()
    }
}

fn master(dir: &Path) -> std::path::PathBuf {
    let wav = dir.join("m.wav");
    std::fs::write(&wav, encode_wav(&tone(3.0)).unwrap()).unwrap();
    wav
}

fn tag<'a>(p: &'a Value, key: &str) -> Option<&'a str> {
    let t = p["format"]["tags"].as_object()?;
    t.iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(key))
        .and_then(|(_, v)| v.as_str())
}

#[test]
fn m4b_and_m4a_carry_the_series_atoms() {
    if !tools() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let wav = master(dir.path());
    let cover = dir.path().join("c.png");
    png(&cover);
    for (with_cover, name) in [(false, "a"), (true, "b")] {
        let cover = with_cover.then_some(cover.as_path());
        let m = meta(Some("Die Reihe der Töchter & Söhne"), Some(3), cover);
        let b = dir.path().join(format!("{name}.m4b"));
        let a = dir.path().join(format!("{name}.m4a"));
        export_m4b(&wav, &m, &marks(), RATE, &b).unwrap();
        export_m4a_chaptered(&wav, &m, &marks(), &a).unwrap();
        for path in [&b, &a] {
            let want = SeriesRead {
                movement_name: Some("Die Reihe der Töchter & Söhne".into()),
                movement_index: Some(3),
                movement_count: None,
                series: Some("Die Reihe der Töchter & Söhne".into()),
                series_part: Some("3".into()),
            };
            assert_eq!(read_series_tags(path).unwrap(), want);
            let p = probe(path);
            // ffprobe names a free-form atom by its `name`; it shows no movement atoms.
            assert_eq!(tag(&p, "series"), Some("Die Reihe der Töchter & Söhne"));
            assert_eq!(tag(&p, "series-part"), Some("3"));
            assert_eq!(
                tag(&p, "grouping"),
                Some("Die Reihe der Töchter & Söhne #3")
            );
            assert_eq!(tag(&p, "title"), Some("Probebuch"));
            assert_eq!(p["chapters"].as_array().unwrap().len(), 2);
            assert_eq!(p["chapters"][1]["tags"]["title"], "Zwei");
            // Same streams as the export without a series (audio, chapter track, cover).
            let ext = path.extension().unwrap().to_string_lossy();
            let plain = dir.path().join(format!("plain-{name}.{ext}"));
            let m0 = meta(None, None, cover);
            if path.extension().is_some_and(|e| e == "m4b") {
                export_m4b(&wav, &m0, &marks(), RATE, &plain).unwrap();
            } else {
                export_m4a_chaptered(&wav, &m0, &marks(), &plain).unwrap();
            }
            assert_eq!(p["streams"], probe(&plain)["streams"]);
            assert!(decodes_cleanly(path));
        }
    }
}

#[test]
fn export_without_series_is_unchanged_and_index_alone_writes_nothing() {
    if !tools() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let wav = master(dir.path());
    let out = dir.path().join("a.m4b");
    export_m4b(&wav, &meta(None, Some(4), None), &marks(), RATE, &out).unwrap();
    assert_eq!(read_series_tags(&out).unwrap(), SeriesRead::default());
    let p = probe(&out);
    assert_eq!(tag(&p, "grouping"), None);
    assert_eq!(tag(&p, "series"), None);
}

#[test]
fn series_without_index_and_extreme_names() {
    if !tools() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let wav = master(dir.path());
    // Longest accepted name: 256 characters, here 4 bytes each (clamped by `clean`).
    for name in [
        "Ünïcödé — „Reihe“ 日本語 🙂",
        &"ß".repeat(300),
        "Ein \"Name\" = x; y",
    ] {
        let out = dir.path().join("a.m4a");
        export_m4a_chaptered(&wav, &meta(Some(name), None, None), &marks(), &out).unwrap();
        let read = read_series_tags(&out).unwrap();
        let expect: String = name.chars().take(256).collect();
        assert_eq!(read.movement_name.as_deref(), Some(expect.as_str()));
        assert_eq!(read.series.as_deref(), Some(expect.as_str()));
        assert_eq!(read.movement_index, None);
        assert_eq!(read.series_part, None);
        assert!(decodes_cleanly(&out));
    }
}

#[test]
fn export_is_reproducible_with_series_atoms() {
    if !tools() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let wav = master(dir.path());
    let cover = dir.path().join("c.png");
    png(&cover);
    let m = meta(Some("Reihe"), Some(1), Some(&cover));
    let (a, b) = (dir.path().join("a.m4b"), dir.path().join("b.m4b"));
    export_m4b(&wav, &m, &marks(), RATE, &a).unwrap();
    export_m4b(&wav, &m, &marks(), RATE, &b).unwrap();
    assert_eq!(std::fs::read(&a).unwrap(), std::fs::read(&b).unwrap());
}

/// Audio, duration and chapters survive the rewrite, for `moov` behind and in front of
/// `mdat` (with `+faststart` the chunk offsets must move).
#[test]
fn offsets_are_corrected_for_moov_in_front_and_behind() {
    if !tools() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let wav = master(dir.path());
    let cover = dir.path().join("c.png");
    png(&cover);
    for faststart in [false, true] {
        let plain = dir.path().join(format!("p{faststart}.m4b"));
        let mut cmd = Command::new("ffmpeg");
        cmd.args(["-v", "error", "-y", "-i"]).arg(&wav);
        cmd.args(["-i"]).arg(&cover);
        cmd.args(["-map", "0:a", "-map", "1:v", "-c:a", "aac", "-c:v", "copy"]);
        cmd.args(["-disposition:v:0", "attached_pic", "-metadata", "title=T"]);
        cmd.args(["-fflags", "+bitexact", "-flags:a", "+bitexact"]);
        if faststart {
            cmd.args(["-movflags", "+faststart"]);
        }
        cmd.args(["-f", "ipod"]).arg(&plain);
        assert!(cmd.output().unwrap().status.success());
        let before = std::fs::read(&plain).unwrap();
        let moov = before.windows(4).position(|w| w == b"moov").unwrap();
        let mdat = before.windows(4).position(|w| w == b"mdat").unwrap();
        assert_eq!(moov < mdat, faststart);
        let pcm = |p: &Path| {
            Command::new("ffmpeg")
                .args(["-v", "error", "-i"])
                .arg(p)
                .args(["-map", "0:a", "-f", "s16le", "-"])
                .output()
                .unwrap()
                .stdout
        };
        let want = pcm(&plain);
        let dur = probe(&plain)["format"]["duration"].clone();

        let tagged = dir.path().join(format!("t{faststart}.m4b"));
        std::fs::copy(&plain, &tagged).unwrap();
        let tags = SeriesTags {
            name: "Reihe",
            index: Some(7),
            count: Some(12),
        };
        add_series_tags(&tagged, &tags).unwrap();
        // Run twice: the atoms are replaced, not duplicated.
        add_series_tags(&tagged, &tags).unwrap();
        let read = read_series_tags(&tagged).unwrap();
        assert_eq!(read.movement_count, Some(12));
        assert_eq!(read.movement_index, Some(7));
        assert_eq!(read.series_part.as_deref(), Some("7"));
        assert!(std::fs::read(&tagged).unwrap().len() > before.len());
        assert!(decodes_cleanly(&tagged));
        assert_eq!(pcm(&tagged), want);
        assert_eq!(probe(&tagged)["format"]["duration"], dur);
        assert_eq!(probe(&tagged)["streams"].as_array().unwrap().len(), 2);
        assert_eq!(tag(&probe(&tagged), "title"), Some("T"));
        // No leftover staging files.
        assert!(
            std::fs::read_dir(dir.path()).unwrap().all(|e| !e
                .unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with(".tmp"))
        );
    }
}

#[test]
fn truncated_and_damaged_files_are_left_untouched() {
    if !tools() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let wav = master(dir.path());
    let good = dir.path().join("g.m4b");
    export_m4b(&wav, &meta(None, None, None), &marks(), RATE, &good).unwrap();
    let bytes = std::fs::read(&good).unwrap();
    let tags = SeriesTags {
        name: "Reihe",
        index: Some(1),
        count: None,
    };
    let mut cases: Vec<Vec<u8>> = vec![
        bytes[..bytes.len() - 1].to_vec(),
        bytes[..bytes.len() / 2].to_vec(),
        bytes[..20].to_vec(),
        vec![],
    ];
    // A size field in front of the file that points past the end.
    let mut huge = bytes.clone();
    huge[0..4].copy_from_slice(&u32::MAX.to_be_bytes());
    cases.push(huge);
    // A damaged stco table (count does not match the box size).
    let mut stco = bytes.clone();
    let at = stco.windows(4).position(|w| w == b"stco").unwrap();
    stco[at + 8..at + 12].copy_from_slice(&u32::MAX.to_be_bytes());
    cases.push(stco);
    // Trailing garbage after the last box.
    let mut tail = bytes.clone();
    tail.extend_from_slice(&[1, 2, 3]);
    cases.push(tail);
    for (i, case) in cases.iter().enumerate() {
        let p = dir.path().join(format!("bad{i}.m4b"));
        std::fs::write(&p, case).unwrap();
        // The stco case only fails once moov grows, which it does here.
        assert!(add_series_tags(&p, &tags).is_err(), "case {i} was accepted");
        assert_eq!(&std::fs::read(&p).unwrap(), case, "case {i} changed");
    }
}
