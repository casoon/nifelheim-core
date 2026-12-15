//! Medienprüfung über `ffprobe`.

use std::{path::Path, process::Command};

use crate::{Error, Result};

#[derive(Debug, Clone, PartialEq)]
pub struct Probe {
    pub codec: String,
    pub sample_rate: u32,
    pub channels: u32,
    pub duration_s: f64,
}

pub fn ffprobe() -> Result<&'static str> {
    [
        "/opt/homebrew/bin/ffprobe",
        "/usr/local/bin/ffprobe",
        "ffprobe",
    ]
    .into_iter()
    .find(|p| Command::new(p).arg("-version").output().is_ok())
    .ok_or(Error::Missing("ffprobe"))
}

pub fn probe(path: &Path) -> Result<Probe> {
    let out = Command::new(ffprobe()?)
        .args(["-v", "error", "-select_streams", "a:0", "-show_entries"])
        .arg("stream=codec_name,sample_rate,channels:format=duration")
        .args(["-of", "default=nw=1"])
        .arg(path)
        .output()?;
    if !out.status.success() {
        return Err(Error::Command(format!("ffprobe: {}", path.display())));
    }
    parse(&String::from_utf8_lossy(&out.stdout))
}

pub fn parse(text: &str) -> Result<Probe> {
    let get = |key: &str| {
        text.lines()
            .find_map(|l| l.strip_prefix(key).and_then(|v| v.strip_prefix('=')))
            .ok_or_else(|| Error::Parse(format!("{key} fehlt")))
    };
    let num = |key: &str| -> Result<f64> {
        get(key)?
            .trim()
            .parse()
            .map_err(|_| Error::Parse(key.into()))
    };
    Ok(Probe {
        codec: get("codec_name")?.trim().to_owned(),
        sample_rate: num("sample_rate")? as u32,
        channels: num("channels")? as u32,
        duration_s: num("duration")?,
    })
}

#[derive(Debug, Clone)]
pub struct Expect {
    pub duration_s: f64,
    /// Codec-Padding (MP3/AAC) verschiebt die Dauer leicht.
    pub tolerance_s: f64,
    pub channels: u32,
    pub sample_rate: Option<u32>,
}

/// Leere Liste = bestanden; sonst je Abweichung eine Zeile.
pub fn check(p: &Probe, e: &Expect) -> Vec<String> {
    let mut bad = Vec::new();
    if (p.duration_s - e.duration_s).abs() > e.tolerance_s {
        bad.push(format!(
            "Dauer {:.3} s statt {:.3} s (±{} s)",
            p.duration_s, e.duration_s, e.tolerance_s
        ));
    }
    if p.channels != e.channels {
        bad.push(format!("{} Kanäle statt {}", p.channels, e.channels));
    }
    if let Some(rate) = e.sample_rate
        && p.sample_rate != rate
    {
        bad.push(format!("{} Hz statt {rate} Hz", p.sample_rate));
    }
    bad
}

#[cfg(test)]
mod tests {
    use super::*;

    const OUT: &str = "codec_name=mp3\nsample_rate=48000\nchannels=1\nduration=5.120333\n";

    #[test]
    fn parses_ffprobe_output() {
        let p = parse(OUT).unwrap();
        assert_eq!(
            (p.codec.as_str(), p.sample_rate, p.channels),
            ("mp3", 48000, 1)
        );
        assert!((p.duration_s - 5.120333).abs() < 1e-9);
        assert!(parse("codec_name=mp3\n").is_err());
    }

    #[test]
    fn check_applies_tolerance() {
        let p = parse(OUT).unwrap();
        let e = Expect {
            duration_s: 5.12,
            tolerance_s: 0.1,
            channels: 1,
            sample_rate: Some(48000),
        };
        assert!(check(&p, &e).is_empty());
        let e = Expect {
            duration_s: 6.0,
            channels: 2,
            sample_rate: Some(24000),
            ..e
        };
        assert_eq!(check(&p, &e).len(), 3);
    }

    #[test]
    fn probes_a_real_wav() {
        if ffprobe().is_err() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.wav");
        let spec = (1u16, 24_000u32);
        let mut bytes = Vec::new();
        let data = vec![0u8; 24_000 * 2];
        bytes.extend(b"RIFF");
        bytes.extend((36 + data.len() as u32).to_le_bytes());
        bytes.extend(b"WAVEfmt ");
        bytes.extend(16u32.to_le_bytes());
        bytes.extend(1u16.to_le_bytes());
        bytes.extend(spec.0.to_le_bytes());
        bytes.extend(spec.1.to_le_bytes());
        bytes.extend((spec.1 * 2).to_le_bytes());
        bytes.extend(2u16.to_le_bytes());
        bytes.extend(16u16.to_le_bytes());
        bytes.extend(b"data");
        bytes.extend((data.len() as u32).to_le_bytes());
        bytes.extend(data);
        std::fs::write(&path, bytes).unwrap();
        let p = probe(&path).unwrap();
        assert_eq!((p.channels, p.sample_rate), (1, 24_000));
        assert!((p.duration_s - 1.0).abs() < 0.01);
    }
}
