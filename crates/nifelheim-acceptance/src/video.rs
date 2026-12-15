//! Szenario VID-05 (Paket 10): synthetisches Video und Skript werden ohne Netzwerk importiert,
//! mit der Mock-Engine vertont, bei Überlänge angepasst und exportiert; das MP4 prüft `ffprobe`
//! unabhängig vom Werkzeug (Dauer, Tonspur, Untertitelspur). Kein echtes Modell, kein
//! Hörurteil: Das Szenario belegt die Kette und die Dateistruktur, nicht den Klang.

use std::{ffi::OsStr, path::Path, process::Command};

use crate::{Error, Result, media, offline};

const SKRIPT: &str = "[00:00.000 - 00:03.000 | Sprecher | s1] Guten Tag, dies ist ein erfundener Satz.\n\n\
[00:03.000 - 00:05.500 | Sprecher | s2] Ein zweiter Satz mit Pause. [Pause: 1000ms] Und weiter.\n\n\
[00:06.000 - 00:09.000 | Sprecher | s3] Das war es schon.\n";

fn ffmpeg_ok() -> bool {
    Command::new("ffmpeg").arg("-version").output().is_ok()
}

/// Prüft ein Medium als JSON und liefert (Dauer in s, Anzahl Video-, Ton-, Untertitelspuren).
fn streams(path: &Path) -> Result<(f64, [usize; 3])> {
    let out = Command::new(media::ffprobe()?)
        .args([
            "-v",
            "error",
            "-show_format",
            "-show_streams",
            "-of",
            "json",
        ])
        .arg(path)
        .output()?;
    if !out.status.success() {
        return Err(Error::Command("ffprobe".into()));
    }
    let v: serde_json::Value =
        serde_json::from_slice(&out.stdout).map_err(|e| Error::Parse(e.to_string()))?;
    let duration = v["format"]["duration"]
        .as_str()
        .and_then(|d| d.parse().ok())
        .ok_or_else(|| Error::Parse("duration fehlt".into()))?;
    let count = |kind: &str| {
        v["streams"]
            .as_array()
            .map_or(0, |s| s.iter().filter(|x| x["codec_type"] == kind).count())
    };
    Ok((
        duration,
        [count("video"), count("audio"), count("subtitle")],
    ))
}

/// Läuft unter gesperrtem Netzwerk; ohne `ffmpeg` oder `ffprobe` ist das Ergebnis „übersprungen“
/// (Fehler `Missing`), nicht „bestanden“.
pub fn run(cli: &Path) -> Result<()> {
    if !ffmpeg_ok() {
        return Err(Error::Missing("ffmpeg"));
    }
    media::ffprobe()?;
    offline::self_test()?;
    let dir = tempfile::tempdir()?;
    let video = dir.path().join("test.mp4");
    let made = Command::new("ffmpeg")
        .args(["-nostdin", "-loglevel", "error", "-y", "-f", "lavfi", "-i"])
        .arg("testsrc=duration=10:size=160x120:rate=25")
        .args(["-f", "lavfi", "-i", "sine=frequency=330:duration=10"])
        .args([
            "-c:v",
            "libx264",
            "-pix_fmt",
            "yuv420p",
            "-c:a",
            "aac",
            "-shortest",
        ])
        .arg(&video)
        .status()?;
    if !made.success() {
        return Err(Error::Command("ffmpeg (Testvideo)".into()));
    }
    let script = dir.path().join("skript.md");
    std::fs::write(&script, SKRIPT)?;
    let (data, proj) = (dir.path().join("data"), dir.path().join("projekt"));
    let step = |args: Vec<&OsStr>, expect: i32| -> Result<()> {
        let out = offline::command(cli, args)?
            .env("NIFELHEIM_DATA_DIR", &data)
            .output()?;
        match out.status.code() {
            Some(c) if c == expect => Ok(()),
            c => Err(Error::Command(format!("Exit {c:?} statt {expect}"))),
        }
    };
    let s = |x: &'static str| OsStr::new(x);
    step(
        vec![
            s("video"),
            s("import"),
            proj.as_os_str(),
            s("--video"),
            video.as_os_str(),
            s("--script"),
            script.as_os_str(),
            s("--speaker"),
            s("Sprecher"),
        ],
        0,
    )?;
    // Die Überlänge von s2 muss auffallen (Exit 3), nicht durchgehen.
    step(vec![s("video"), s("conflicts"), proj.as_os_str()], 3)?;
    // Automatik vertont mit der Mock-Engine und sammelt die Überlänge (Exit 3 = offene Prüfliste).
    step(
        vec![
            s("video"),
            s("auto"),
            proj.as_os_str(),
            s("--track"),
            s("de"),
            s("--model"),
            s("voxcpm2-8bit"),
            s("--engine"),
            s("mock"),
        ],
        3,
    )?;
    // Der Export bleibt bis zur Anpassung gesperrt.
    let mp4 = dir.path().join("fertig.mp4");
    let export_args = |extra: Vec<&'static str>| -> Vec<std::ffi::OsString> {
        let mut a: Vec<std::ffi::OsString> = ["video", "export"].map(Into::into).into();
        a.push(proj.clone().into());
        a.extend(["--track", "de", "--video"].map(std::ffi::OsString::from));
        a.push(video.clone().into());
        a.push("--mp4".into());
        a.push(mp4.clone().into());
        a.extend(extra.into_iter().map(std::ffi::OsString::from));
        a
    };
    let blocked = offline::command(cli, export_args(vec![]))?
        .env("NIFELHEIM_DATA_DIR", &data)
        .output()?;
    if blocked.status.code() != Some(3) || mp4.exists() {
        return Err(Error::Command(
            "Export trotz Überlänge nicht gesperrt".into(),
        ));
    }
    step(
        vec![
            s("video"),
            s("retime"),
            proj.as_os_str(),
            s("--track"),
            s("de"),
            s("--segment"),
            s("s2"),
            s("--apply"),
        ],
        0,
    )?;
    let ok = offline::command(cli, export_args(vec![]))?
        .env("NIFELHEIM_DATA_DIR", &data)
        .output()?;
    if ok.status.code() != Some(0) {
        return Err(Error::Command(format!(
            "Export Exit {:?}",
            ok.status.code()
        )));
    }
    let (duration, [v, a, sub]) = streams(&mp4)?;
    let mut bad = Vec::new();
    if (duration - 10.0).abs() > 0.2 {
        bad.push(format!("Dauer {duration:.3} s statt 10 s"));
    }
    if [v, a, sub] != [1, 1, 1] {
        bad.push(format!(
            "Spuren Video/Ton/Untertitel {v}/{a}/{sub} statt 1/1/1"
        ));
    }
    if bad.is_empty() {
        Ok(())
    } else {
        Err(Error::Command(bad.join("; ")))
    }
}
