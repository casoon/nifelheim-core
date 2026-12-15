#![allow(dead_code)]

use std::{path::Path, process::Command};

use nifelheim_video::{MediaMeta, VideoProject, project_from_script};

pub fn have(tool: &str) -> bool {
    Command::new(tool)
        .arg("-version")
        .output()
        .is_ok_and(|o| o.status.success())
}

pub fn media(duration_ms: u64, audio_streams: u32) -> MediaMeta {
    MediaMeta {
        duration_ms,
        frame_rate: None,
        audio_streams,
        copy_to_mp4: true,
        sha256: None,
    }
}

/// Three scenes of 50 ms per character with the FakeSynth(50): s1 1050 ms in 3 s, s2 too long
/// (2400 ms speech and a 1000 ms pause in 2.5 s), s3 fits.
pub const SCRIPT: &str = "\
[00:00.000 - 00:03.000 | Erzähler | s1] Hallo und willkommen.

[00:03.000 - 00:05.500 | Erzähler | s2] Zweiter Satz mit einer Pause. [Pause: 1000ms] Und weiter geht es.

[00:06.000 - 00:09.000 | Erzähler | s3] Das war es schon.
";

pub fn project() -> VideoProject {
    project_from_script(media(10_000, 0), "de", SCRIPT, "Erzähler").unwrap()
}

/// A synthetic test video made by ffmpeg; never checked in.
pub fn make_video(path: &Path, seconds: u32, audio: bool, vcodec: &[&str]) {
    let mut c = Command::new("ffmpeg");
    c.args(["-nostdin", "-loglevel", "error", "-y", "-f", "lavfi", "-i"])
        .arg(format!("testsrc=duration={seconds}:size=160x120:rate=25"));
    if audio {
        c.args(["-f", "lavfi", "-i"])
            .arg(format!("sine=frequency=440:duration={seconds}"));
    }
    c.args(vcodec);
    if audio {
        c.args([
            "-c:a",
            if path.extension().is_some_and(|e| e == "webm") {
                "libopus"
            } else {
                "aac"
            },
            "-shortest",
        ]);
    }
    let out = c.arg(path).output().expect("ffmpeg");
    assert!(
        out.status.success(),
        "ffmpeg: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

pub const H264: &[&str] = &["-c:v", "libx264", "-pix_fmt", "yuv420p"];
