//! Audio from a video (`ASR-04`) with the system `ffmpeg`, and the duration of a WAV file.
//!
//! No shell is involved: the program gets its arguments as a list, and input and output are
//! made absolute so that a name starting with `-` cannot be taken for an option. Errors carry
//! codes only, never paths or tool output.

use std::{
    io::Read,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

use nifelheim_domain::ErrorClass;

use crate::{TranscribeError, codes};

/// Codes of this module in addition to [`codes`].
pub mod extract_codes {
    pub const VIDEO_MISSING: &str = "video_missing";
    pub const NO_AUDIO_STREAM: &str = "no_audio_stream";
    pub const EXTRACT_FAILED: &str = "extract_failed";
    pub const WAV_INVALID: &str = "wav_invalid";
}

/// Whether `ffmpeg` can be started.
pub fn ffmpeg_available() -> bool {
    Command::new("ffmpeg")
        .arg("-version")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

/// Duration in milliseconds of a PCM or float WAV file, read from the header only.
pub fn wav_duration_ms(path: &Path) -> Result<u64, TranscribeError> {
    let bad = || TranscribeError::new(ErrorClass::InvalidInput, extract_codes::WAV_INVALID);
    let mut f = std::fs::File::open(path)
        .map_err(|_| TranscribeError::new(ErrorClass::InvalidInput, codes::AUDIO_MISSING))?;
    let mut head = [0u8; 12];
    f.read_exact(&mut head).map_err(|_| bad())?;
    if &head[0..4] != b"RIFF" || &head[8..12] != b"WAVE" {
        return Err(bad());
    }
    let (mut rate, mut block, mut data) = (0u64, 0u64, None);
    loop {
        let mut ch = [0u8; 8];
        if f.read_exact(&mut ch).is_err() {
            break;
        }
        let size = u64::from(u32::from_le_bytes([ch[4], ch[5], ch[6], ch[7]]));
        match &ch[0..4] {
            b"fmt " => {
                let mut fmt = vec![0u8; usize::try_from(size.min(64)).map_err(|_| bad())?];
                f.read_exact(&mut fmt).map_err(|_| bad())?;
                if fmt.len() < 16 {
                    return Err(bad());
                }
                rate = u64::from(u32::from_le_bytes([fmt[4], fmt[5], fmt[6], fmt[7]]));
                block = u64::from(u16::from_le_bytes([fmt[12], fmt[13]]));
                let skip = size - fmt.len() as u64 + (size & 1);
                std::io::copy(&mut (&mut f).take(skip), &mut std::io::sink()).map_err(|_| bad())?;
            }
            b"data" => {
                data = Some(size);
                break;
            }
            _ => {
                std::io::copy(&mut (&mut f).take(size + (size & 1)), &mut std::io::sink())
                    .map_err(|_| bad())?;
            }
        }
    }
    match data {
        Some(bytes) if rate > 0 && block > 0 => Ok(bytes / block * 1000 / rate),
        _ => Err(bad()),
    }
}

/// Result of an extraction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Extracted {
    pub duration_ms: u64,
}

fn absolute(p: &Path) -> Result<PathBuf, TranscribeError> {
    std::path::absolute(p)
        .map_err(|_| TranscribeError::new(ErrorClass::InvalidInput, "invalid_path"))
}

/// Extracts the first audio stream of `video` as mono 16 kHz PCM WAV to `output` (the format
/// speech recognizers expect). The output appears only when ffmpeg finished: it is written
/// next to the target and renamed.
pub fn extract_audio(video: &Path, output: &Path) -> Result<Extracted, TranscribeError> {
    let (video, output) = (absolute(video)?, absolute(output)?);
    if !video.is_file() {
        return Err(TranscribeError::new(
            ErrorClass::InvalidInput,
            extract_codes::VIDEO_MISSING,
        ));
    }
    let dir = output
        .parent()
        .ok_or_else(|| TranscribeError::new(ErrorClass::InvalidInput, "invalid_path"))?;
    let staged = tempfile::Builder::new()
        .prefix(".extract-")
        .suffix(".wav")
        .tempfile_in(dir)
        .map_err(|_| {
            TranscribeError::new(ErrorClass::WorkerFailure, extract_codes::EXTRACT_FAILED)
        })?;
    let out = Command::new("ffmpeg")
        .args(["-nostdin", "-v", "error", "-y", "-i"])
        .arg(&video)
        .args([
            "-vn",
            "-map",
            "0:a:0",
            "-ac",
            "1",
            "-ar",
            "16000",
            "-c:a",
            "pcm_s16le",
            "-f",
            "wav",
        ])
        .arg(staged.path())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output()
        .map_err(|e| {
            let code = if e.kind() == std::io::ErrorKind::NotFound {
                codes::BINARY_MISSING
            } else {
                extract_codes::EXTRACT_FAILED
            };
            TranscribeError::new(ErrorClass::WorkerFailure, code)
        })?;
    if !out.status.success() {
        // ffmpeg words this "matches no streams"; only the code leaves this function.
        let no_audio = String::from_utf8_lossy(&out.stderr).contains("matches no streams");
        return Err(TranscribeError::new(
            ErrorClass::InvalidInput,
            if no_audio {
                extract_codes::NO_AUDIO_STREAM
            } else {
                extract_codes::EXTRACT_FAILED
            },
        ));
    }
    let duration_ms = wav_duration_ms(staged.path())?;
    staged.persist(&output).map_err(|_| {
        TranscribeError::new(ErrorClass::WorkerFailure, extract_codes::EXTRACT_FAILED)
    })?;
    Ok(Extracted { duration_ms })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wav(rate: u32, frames: u32, extra_chunk: bool) -> Vec<u8> {
        let mut b = Vec::new();
        let data = frames * 2;
        b.extend(b"RIFF");
        b.extend((36 + data + if extra_chunk { 12 } else { 0 }).to_le_bytes());
        b.extend(b"WAVEfmt ");
        b.extend(16u32.to_le_bytes());
        b.extend(1u16.to_le_bytes());
        b.extend(1u16.to_le_bytes());
        b.extend(rate.to_le_bytes());
        b.extend((rate * 2).to_le_bytes());
        b.extend(2u16.to_le_bytes());
        b.extend(16u16.to_le_bytes());
        if extra_chunk {
            b.extend(b"LIST");
            b.extend(4u32.to_le_bytes());
            b.extend(b"abcd");
        }
        b.extend(b"data");
        b.extend(data.to_le_bytes());
        b.extend(vec![0u8; data as usize]);
        b
    }

    #[test]
    fn wav_duration_comes_from_the_header() {
        let dir = tempfile::tempdir().unwrap();
        for (rate, frames, extra, want) in [
            (16_000, 32_000, false, 2_000),
            (24_000, 36_000, true, 1_500),
        ] {
            let p = dir.path().join("a.wav");
            std::fs::write(&p, wav(rate, frames, extra)).unwrap();
            assert_eq!(wav_duration_ms(&p).unwrap(), want);
        }
    }

    #[test]
    fn broken_or_missing_files_give_codes() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("x.wav");
        std::fs::write(&p, b"not a wav file at all").unwrap();
        assert_eq!(wav_duration_ms(&p).unwrap_err().code(), "wav_invalid");
        assert_eq!(
            wav_duration_ms(&dir.path().join("none.wav"))
                .unwrap_err()
                .code(),
            "audio_missing"
        );
        assert_eq!(
            extract_audio(&dir.path().join("none.mp4"), &dir.path().join("o.wav"))
                .unwrap_err()
                .code(),
            "video_missing"
        );
    }

    #[test]
    fn audio_is_extracted_from_a_synthetic_video_when_ffmpeg_exists() {
        if !ffmpeg_available() {
            eprintln!("ffmpeg not installed: skipped");
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let video = dir.path().join("clip.mp4");
        let made = Command::new("ffmpeg")
            .args([
                "-v",
                "error",
                "-y",
                "-f",
                "lavfi",
                "-i",
                "color=c=black:s=64x64:d=2:r=10",
            ])
            .args(["-f", "lavfi", "-i", "sine=frequency=440:duration=2"])
            .args(["-shortest", "-c:v", "mpeg4", "-c:a", "aac"])
            .arg(&video)
            .status()
            .unwrap();
        assert!(made.success());
        let out = dir.path().join("audio.wav");
        let got = extract_audio(&video, &out).unwrap();
        assert!(
            (1_900..=2_100).contains(&got.duration_ms),
            "{}",
            got.duration_ms
        );
        assert_eq!(wav_duration_ms(&out).unwrap(), got.duration_ms);

        // A video without an audio track is a code, not a crash.
        let silent = dir.path().join("silent.mp4");
        let made = Command::new("ffmpeg")
            .args([
                "-v",
                "error",
                "-y",
                "-f",
                "lavfi",
                "-i",
                "color=c=black:s=64x64:d=1:r=10",
            ])
            .args(["-c:v", "mpeg4"])
            .arg(&silent)
            .status()
            .unwrap();
        assert!(made.success());
        assert_eq!(
            extract_audio(&silent, &dir.path().join("none.wav"))
                .unwrap_err()
                .code(),
            "no_audio_stream"
        );
        assert!(!dir.path().join("none.wav").exists());
    }
}
