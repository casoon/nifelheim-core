//! Montage of chapters from speech assets and silence (`AUD-01`, `VTEST-04`).
//!
//! Silence is exact PCM zero. Its length in frames is a pure function of milliseconds and
//! sample rate ([`silence_frames`]); speech assets are trimmed by a fixed [`TrimPolicy`]
//! before they are joined. A chapter therefore has exactly
//! `sum(trimmed speech frames) + sum(silence frames)` frames, and a changed pause changes
//! only its own silence.

use crate::{AudioBuffer, AudioError, Samples};

/// Frames of `ms` milliseconds at `rate`, rounded half up. `silence_frames(500, 24_000)` is
/// 12 000; at rates where `ms * rate` is not a multiple of 1000 the rounding is fixed here.
pub fn silence_frames(ms: u64, rate: u32) -> u64 {
    (ms * u64::from(rate) + 500) / 1000
}

/// How speech assets are trimmed before they are joined: leading and trailing samples whose
/// absolute value stays below `threshold_dbfs` are removed, except `keep_head_ms` and
/// `keep_tail_ms` of them. A buffer that is entirely below the threshold is not trimmed.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TrimPolicy {
    pub threshold_dbfs: f32,
    pub keep_head_ms: u32,
    pub keep_tail_ms: u32,
}

impl Default for TrimPolicy {
    fn default() -> Self {
        Self {
            threshold_dbfs: -60.0,
            keep_head_ms: 20,
            keep_tail_ms: 40,
        }
    }
}

impl TrimPolicy {
    /// Speech assets are joined untouched.
    pub const NONE: Self = Self {
        threshold_dbfs: f32::NEG_INFINITY,
        keep_head_ms: 0,
        keep_tail_ms: 0,
    };
}

/// What `trim` removed, in frames.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Trimmed {
    pub head: u64,
    pub tail: u64,
}

pub(crate) fn to_f32(samples: &Samples) -> Vec<f32> {
    match samples {
        Samples::Pcm16(v) => v.iter().map(|s| f32::from(*s) / 32768.0).collect(),
        Samples::Float32(v) => v.clone(),
    }
}

fn level(samples: &Samples, i: usize) -> f32 {
    match samples {
        Samples::Pcm16(v) => f32::from(v[i]).abs() / 32768.0,
        Samples::Float32(v) => v[i].abs(),
    }
}

/// Frame range `[start, end)` of `buffer` that remains after trimming, and the amounts cut.
pub fn trim_range(buffer: &AudioBuffer, policy: &TrimPolicy) -> (u64, u64, Trimmed) {
    let ch = usize::from(buffer.channels.max(1));
    let frames = buffer.frames() as usize;
    let floor = 10f32.powf(policy.threshold_dbfs / 20.0);
    let loud = |f: usize| (0..ch).any(|c| level(&buffer.samples, f * ch + c) >= floor);
    let (Some(first), Some(last)) = (
        (0..frames).find(|f| loud(*f)),
        (0..frames).rev().find(|f| loud(*f)),
    ) else {
        return (0, frames as u64, Trimmed { head: 0, tail: 0 });
    };
    let head_keep = silence_frames(u64::from(policy.keep_head_ms), buffer.sample_rate) as usize;
    let tail_keep = silence_frames(u64::from(policy.keep_tail_ms), buffer.sample_rate) as usize;
    let start = first.saturating_sub(head_keep);
    let end = (last + 1 + tail_keep).min(frames);
    (
        start as u64,
        end as u64,
        Trimmed {
            head: start as u64,
            tail: (frames - end) as u64,
        },
    )
}

/// One piece of a chapter.
#[derive(Debug, Clone, Copy)]
pub enum Part<'a> {
    /// A speech asset; trimmed by the policy when joined.
    Speech(&'a AudioBuffer),
    /// Exact PCM silence of this many frames.
    Silence(u64),
}

/// A chapter: its audio and the frame at which each part starts.
#[derive(Debug, Clone, PartialEq)]
pub struct Chapter {
    pub audio: AudioBuffer,
    /// Start frame of every part, in order (for chapter marks and diagnostics).
    pub part_starts: Vec<u64>,
}

/// Joins parts into one 32-bit float buffer. All speech parts must share rate and channels.
/// `rate` and `channels` fix the format of the silence; a chapter without speech is silence.
pub fn assemble(
    parts: &[Part<'_>],
    rate: u32,
    channels: u16,
    policy: &TrimPolicy,
) -> Result<Chapter, AudioError> {
    if rate == 0 || !(1..=2).contains(&channels) {
        return Err(AudioError::Invalid("montage format"));
    }
    let ch = usize::from(channels);
    let mut out: Vec<f32> = Vec::new();
    let mut starts = Vec::with_capacity(parts.len());
    for part in parts {
        starts.push((out.len() / ch) as u64);
        match part {
            Part::Silence(frames) => {
                let n = usize::try_from(*frames).map_err(|_| AudioError::Invalid("silence"))?;
                out.resize(out.len() + n * ch, 0.0);
            }
            Part::Speech(buffer) => {
                if buffer.sample_rate != rate || buffer.channels != channels {
                    return Err(AudioError::Invalid("speech asset format differs"));
                }
                let (start, end, _) = trim_range(buffer, policy);
                let all = to_f32(&buffer.samples);
                out.extend_from_slice(&all[start as usize * ch..end as usize * ch]);
            }
        }
    }
    Ok(Chapter {
        audio: AudioBuffer {
            sample_rate: rate,
            channels,
            samples: Samples::Float32(out),
        },
        part_starts: starts,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn buf(rate: u32, samples: Vec<i16>) -> AudioBuffer {
        AudioBuffer {
            sample_rate: rate,
            channels: 1,
            samples: Samples::Pcm16(samples),
        }
    }

    #[test]
    fn silence_length_is_exact_and_rounds_half_up() {
        assert_eq!(silence_frames(500, 24_000), 12_000);
        assert_eq!(silence_frames(1, 44_100), 44); // 44.1 -> 44
        assert_eq!(silence_frames(1, 22_050), 22); // 22.05 -> 22
        assert_eq!(silence_frames(5, 22_050), 110); // 110.25 -> 110
        assert_eq!(silence_frames(0, 24_000), 0);
    }

    #[test]
    fn trim_keeps_the_configured_margin() {
        let mut s = vec![0i16; 2400]; // 100 ms head at 24 kHz
        s.extend(vec![10_000; 1000]);
        s.extend(vec![0i16; 4800]); // 200 ms tail
        let b = buf(24_000, s);
        let p = TrimPolicy {
            threshold_dbfs: -60.0,
            keep_head_ms: 10,
            keep_tail_ms: 20,
        };
        let (start, end, t) = trim_range(&b, &p);
        assert_eq!(start, 2400 - 240);
        assert_eq!(end, 2400 + 1000 + 480);
        assert_eq!((t.head, t.tail), (2160, 4800 - 480));
    }

    #[test]
    fn an_all_quiet_buffer_is_not_trimmed() {
        let b = buf(24_000, vec![0; 1000]);
        let (s, e, t) = trim_range(&b, &TrimPolicy::default());
        assert_eq!((s, e, t.head, t.tail), (0, 1000, 0, 0));
    }

    #[test]
    fn assemble_counts_frames_exactly_and_silence_is_zero() {
        let a = buf(24_000, vec![5000; 100]);
        let b = buf(24_000, vec![-5000; 50]);
        let c = assemble(
            &[
                Part::Speech(&a),
                Part::Silence(silence_frames(500, 24_000)),
                Part::Speech(&b),
            ],
            24_000,
            1,
            &TrimPolicy::NONE,
        )
        .unwrap();
        assert_eq!(c.audio.frames(), 100 + 12_000 + 50);
        assert_eq!(c.part_starts, vec![0, 100, 12_100]);
        let Samples::Float32(v) = &c.audio.samples else {
            panic!()
        };
        assert!(v[100..12_100].iter().all(|s| *s == 0.0));
        assert!(v[..100].iter().all(|s| *s != 0.0));
    }

    #[test]
    fn mismatching_formats_are_rejected() {
        let a = buf(22_050, vec![1; 10]);
        assert!(assemble(&[Part::Speech(&a)], 24_000, 1, &TrimPolicy::NONE).is_err());
    }
}
