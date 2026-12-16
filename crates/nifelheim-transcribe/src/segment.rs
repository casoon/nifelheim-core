//! Cutting long audio at pauses before recognition. whisper.cpp works in 30-second windows
//! and on long input can skip whole sentences at a window change; cutting at pauses into
//! pieces shorter than a window avoids that.
//!
//! Pauses come from the system `ffmpeg` (`silencedetect`), the pieces are cut with it as
//! mono 16 kHz WAV. No shell is involved, errors carry codes only.

use std::{path::Path, process::Stdio};

use nifelheim_domain::ErrorClass;
use tokio::process::Command;

use crate::{TranscribeError, codes};

/// Level below which audio counts as a pause.
const SILENCE_NOISE: &str = "-35dB";
/// Shortest pause that may be cut at, in seconds.
const SILENCE_MIN_S: &str = "0.3";

/// Pauses as `(start_ms, end_ms)` and the duration of the input, both from ffmpeg's
/// `silencedetect` log. A pause still open at the end lasts until the end. `None` if the log
/// has no duration.
pub fn parse_silencedetect(log: &str) -> Option<(Vec<(u64, u64)>, u64)> {
    let duration = log.lines().find_map(|l| {
        let t = l.trim().strip_prefix("Duration: ")?;
        clock_ms(t.split(',').next()?)
    })?;
    let mut pauses = Vec::new();
    let mut open = None;
    for line in log.lines() {
        if let Some(v) = after(line, "silence_start: ") {
            open = Some(v);
        } else if let Some(v) = after(line, "silence_end: ")
            && let Some(s) = open.take()
        {
            pauses.push((s, v.max(s)));
        }
    }
    if let Some(s) = open {
        pauses.push((s, duration.max(s)));
    }
    Some((pauses, duration))
}

fn after(line: &str, key: &str) -> Option<u64> {
    let rest = &line[line.find(key)? + key.len()..];
    seconds_ms(rest.split_whitespace().next()?)
}

fn seconds_ms(s: &str) -> Option<u64> {
    let v: f64 = s.parse().ok()?;
    // Rounded milliseconds of a finite, non-negative ffmpeg time stamp.
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    (v.is_finite() && v >= 0.0).then(|| (v * 1000.0).round() as u64)
}

/// `HH:MM:SS.ff` in milliseconds.
fn clock_ms(s: &str) -> Option<u64> {
    let mut parts = s.trim().splitn(3, ':');
    let h: u64 = parts.next()?.parse().ok()?;
    let m: u64 = parts.next()?.parse().ok()?;
    Some((h * 60 + m) * 60_000 + seconds_ms(parts.next()?)?)
}

/// Pieces `(start_ms, end_ms)` covering `0..duration_ms`, none longer than `max_ms`. Each cut
/// lies in the middle of the last pause that keeps the piece short enough; without such a
/// pause the piece is cut hard at `max_ms`.
pub fn plan_pieces(pauses: &[(u64, u64)], duration_ms: u64, max_ms: u64) -> Vec<(u64, u64)> {
    let mut pieces = Vec::new();
    let mut start = 0;
    while duration_ms - start > max_ms {
        let limit = start + max_ms;
        let cut = pauses
            .iter()
            .map(|&(s, e)| s + (e - s) / 2)
            .rfind(|&mid| mid > start && mid <= limit)
            .unwrap_or(limit);
        pieces.push((start, cut));
        start = cut;
    }
    pieces.push((start, duration_ms));
    pieces
}

fn ffmpeg_error(e: &std::io::Error) -> TranscribeError {
    match e.kind() {
        std::io::ErrorKind::NotFound => {
            TranscribeError::new(ErrorClass::InvalidInput, codes::FFMPEG_MISSING)
        }
        _ => TranscribeError::worker(codes::SEGMENT_FAILED),
    }
}

/// Pauses and duration of `audio`.
pub async fn detect_pauses(audio: &Path) -> Result<(Vec<(u64, u64)>, u64), TranscribeError> {
    let out = Command::new("ffmpeg")
        .args(["-hide_banner", "-nostdin", "-i"])
        .arg(audio)
        .args([
            "-af",
            &format!("silencedetect=noise={SILENCE_NOISE}:d={SILENCE_MIN_S}"),
            "-f",
            "null",
            "-",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .output()
        .await
        .map_err(|e| ffmpeg_error(&e))?;
    if !out.status.success() {
        return Err(TranscribeError::worker(codes::SEGMENT_FAILED));
    }
    parse_silencedetect(&String::from_utf8_lossy(&out.stderr))
        .ok_or_else(|| TranscribeError::worker(codes::SEGMENT_FAILED))
}

/// Writes `start_ms..end_ms` of `audio` as mono 16 kHz WAV to `output`.
pub async fn cut_piece(
    audio: &Path,
    (start_ms, end_ms): (u64, u64),
    output: &Path,
) -> Result<(), TranscribeError> {
    let ms = |v: u64| format!("{}.{:03}", v / 1000, v % 1000);
    let status = Command::new("ffmpeg")
        .args(["-nostdin", "-v", "error", "-y", "-i"])
        .arg(audio)
        .args(["-ss", &ms(start_ms), "-to", &ms(end_ms)])
        .args(["-ac", "1", "-ar", "16000", "-c:a", "pcm_s16le"])
        .arg(output)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .status()
        .await
        .map_err(|e| ffmpeg_error(&e))?;
    if status.success() {
        Ok(())
    } else {
        Err(TranscribeError::worker(codes::SEGMENT_FAILED))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LOG: &str = "Input #0, wav, from 'x.wav':
  Duration: 00:00:32.56, bitrate: 384 kb/s
[Parsed_silencedetect_0 @ 0x1] silence_start: 4.628083
[Parsed_silencedetect_0 @ 0x1] silence_end: 5.186375 | silence_duration: 0.558292
[Parsed_silencedetect_0 @ 0x1] silence_start: 25.616667
[Parsed_silencedetect_0 @ 0x1] silence_end: 25.927333 | silence_duration: 0.310667
[Parsed_silencedetect_0 @ 0x1] silence_start: 32.1
";

    #[test]
    fn reads_pauses_and_duration_from_the_ffmpeg_log() {
        let (pauses, duration) = parse_silencedetect(LOG).unwrap();
        assert_eq!(duration, 32_560);
        assert_eq!(
            pauses,
            vec![(4_628, 5_186), (25_617, 25_927), (32_100, 32_560)]
        );
        assert!(parse_silencedetect("silence_start: 1.0").is_none());
    }

    #[test]
    fn cuts_in_the_last_pause_that_fits() {
        let pauses = [(4_628, 5_186), (13_829, 14_278), (25_617, 25_927)];
        assert_eq!(
            plan_pieces(&pauses, 32_560, 25_000),
            vec![(0, 14_053), (14_053, 32_560)]
        );
    }

    #[test]
    fn short_audio_stays_whole_and_no_pause_means_a_hard_cut() {
        assert_eq!(plan_pieces(&[], 20_000, 25_000), vec![(0, 20_000)]);
        assert_eq!(
            plan_pieces(&[], 60_000, 25_000),
            vec![(0, 25_000), (25_000, 50_000), (50_000, 60_000)]
        );
    }

    #[test]
    fn pieces_cover_the_input_without_gaps_and_stay_short() {
        let pauses: Vec<(u64, u64)> = (1..40).map(|i| (i * 7_300, i * 7_300 + 400)).collect();
        let pieces = plan_pieces(&pauses, 300_000, 25_000);
        assert_eq!(pieces.first().unwrap().0, 0);
        assert_eq!(pieces.last().unwrap().1, 300_000);
        assert!(pieces.windows(2).all(|w| w[0].1 == w[1].0));
        assert!(pieces.iter().all(|&(s, e)| e > s && e - s <= 25_000));
    }
}
