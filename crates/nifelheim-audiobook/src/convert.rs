//! Voice conversion workflows, the model-free part (ADR 0011): the two methods and
//! the notice before the replacement workflow (`VC-03`), placing new speech on the timeline of
//! the original with a timing report (`VC-04`), and the A/B pair with a loudness match.
//!
//! The replacement workflow *transcription + re-voicing* speaks the text again with the target
//! voice; it does not convert the recording. Timing and prosody can differ from the original,
//! and this module measures how much: per segment the start shift and the duration change, in
//! total the difference in length. Direct voice conversion (`VC-02`) is not built here: it waits
//! for a manual gate (ADR 0011).

use nifelheim_audio::{AudioBuffer, Samples, TrimPolicy, silence_frames, trim_range};
use serde::{Deserialize, Serialize};

use crate::error::BookError;

/// How a recording gets another voice.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Method {
    /// Transcription plus re-voicing: the text is spoken again with the target voice (`VC-03`).
    Redub,
    /// The recording itself is converted (`VC-02`). Not available until the gate is passed.
    Direct,
}

impl Method {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Redub => "redub",
            Self::Direct => "direct",
        }
    }
}

/// What the user must be told before the replacement workflow starts (`VC-03`).
pub const REDUB_NOTICE_CODE: &str = "timing_may_differ";
pub const REDUB_NOTICE: &str = "Transcription + re-voicing is a replacement workflow, not a conversion of the recording: the text is spoken again with the target voice. Timing, emphasis and prosody can differ from the original.";

/// Timing of one re-voiced segment against the original (`VC-04`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SegmentTiming {
    pub index: usize,
    pub source_start_ms: u64,
    pub source_end_ms: u64,
    /// Where the new speech starts in the output. Later than `source_start_ms` if the
    /// previous segment ran into it (nothing is overlapped).
    pub output_start_ms: u64,
    pub output_ms: u64,
    /// `output_start_ms - source_start_ms`: the shift.
    pub start_shift_ms: i64,
    /// `output_ms - (source_end_ms - source_start_ms)`: positive means longer than the original.
    pub duration_delta_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TimingReport {
    pub segments: Vec<SegmentTiming>,
    pub source_duration_ms: u64,
    pub output_duration_ms: u64,
    /// `output_duration_ms - source_duration_ms`.
    pub total_delta_ms: i64,
    pub max_abs_start_shift_ms: u64,
    pub max_abs_duration_delta_ms: u64,
    /// Segments that start later than in the original.
    pub shifted_segments: usize,
}

/// One segment of the original with its new speech.
pub struct Redubbed<'a> {
    pub start_ms: u64,
    pub end_ms: u64,
    pub audio: &'a AudioBuffer,
}

fn to_f32(s: &Samples) -> Vec<f32> {
    match s {
        Samples::Pcm16(v) => v.iter().map(|x| f32::from(*x) / 32768.0).collect(),
        Samples::Float32(v) => v.clone(),
    }
}

fn frames_to_ms(frames: u64, rate: u32) -> u64 {
    (frames * 1000 + u64::from(rate) / 2) / u64::from(rate)
}

/// Lays the new speech on the timeline of the original: segment `i` starts where the original
/// segment started, or right after the previous new segment if that one ran over. The output is
/// at least as long as the original. Returns the audio (32-bit float, the format of the new
/// speech) and the timing report.
pub fn place_on_timeline(
    source_duration_ms: u64,
    segments: &[Redubbed<'_>],
    policy: &TrimPolicy,
) -> Result<(AudioBuffer, TimingReport), BookError> {
    let first = segments.first().ok_or(BookError::Invalid("no segments"))?;
    let (rate, channels) = (first.audio.sample_rate, first.audio.channels);
    let ch = usize::from(channels);
    if rate == 0 || !(1..=2).contains(&channels) {
        return Err(BookError::Invalid("format"));
    }
    let mut out: Vec<f32> = vec![0.0; silence_frames(source_duration_ms, rate) as usize * ch];
    let mut timings = Vec::with_capacity(segments.len());
    let mut prev_end_ms = 0u64;
    let mut prev_source_start = 0u64;
    for (index, seg) in segments.iter().enumerate() {
        if seg.audio.sample_rate != rate || seg.audio.channels != channels {
            return Err(BookError::Invalid("speech asset format differs"));
        }
        if seg.end_ms <= seg.start_ms || seg.start_ms < prev_source_start {
            return Err(BookError::Invalid("segment times"));
        }
        prev_source_start = seg.start_ms;
        let (a, b, _) = trim_range(seg.audio, policy);
        let samples = to_f32(&seg.audio.samples);
        let slice = &samples[a as usize * ch..b as usize * ch];
        let start_ms = seg.start_ms.max(prev_end_ms);
        let start_frame = silence_frames(start_ms, rate) as usize;
        let end = (start_frame + (b - a) as usize) * ch;
        if out.len() < end {
            out.resize(end, 0.0);
        }
        out[start_frame * ch..end].copy_from_slice(slice);
        let output_ms = frames_to_ms(b - a, rate);
        prev_end_ms = start_ms + output_ms;
        timings.push(SegmentTiming {
            index,
            source_start_ms: seg.start_ms,
            source_end_ms: seg.end_ms,
            output_start_ms: start_ms,
            output_ms,
            start_shift_ms: start_ms as i64 - seg.start_ms as i64,
            duration_delta_ms: output_ms as i64 - (seg.end_ms - seg.start_ms) as i64,
        });
    }
    let output_duration_ms = frames_to_ms((out.len() / ch) as u64, rate);
    let report = TimingReport {
        source_duration_ms,
        output_duration_ms,
        total_delta_ms: output_duration_ms as i64 - source_duration_ms as i64,
        max_abs_start_shift_ms: timings
            .iter()
            .map(|t| t.start_shift_ms.unsigned_abs())
            .max()
            .unwrap_or(0),
        max_abs_duration_delta_ms: timings
            .iter()
            .map(|t| t.duration_delta_ms.unsigned_abs())
            .max()
            .unwrap_or(0),
        shifted_segments: timings.iter().filter(|t| t.start_shift_ms > 0).count(),
        segments: timings,
    };
    Ok((
        AudioBuffer {
            sample_rate: rate,
            channels,
            samples: Samples::Float32(out),
        },
        report,
    ))
}

/// Level of an A/B window and the basis it was computed on.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AbLevels {
    /// RMS level over the window in dBFS; `None` for digital silence.
    pub a_rms_dbfs: Option<f64>,
    pub b_rms_dbfs: Option<f64>,
    /// Gain for B that makes its window as loud as A's (0 if either is silent).
    pub gain_b_db: f64,
}

/// Longest correction applied to B, in dB; a larger difference is reported but not applied.
pub const MAX_MATCH_DB: f64 = 24.0;

pub struct AbPair {
    pub a: AudioBuffer,
    /// B with `levels.gain_b_db` applied.
    pub b: AudioBuffer,
    pub levels: AbLevels,
    pub at_ms: u64,
    /// Length of the shorter window.
    pub window_ms: u64,
}

fn window(buf: &AudioBuffer, at_ms: u64, window_ms: u64) -> AudioBuffer {
    let ch = usize::from(buf.channels.max(1));
    let total = buf.frames();
    let start = silence_frames(at_ms, buf.sample_rate).min(total);
    let end = (start + silence_frames(window_ms, buf.sample_rate)).min(total);
    let (a, b) = (start as usize * ch, end as usize * ch);
    AudioBuffer {
        sample_rate: buf.sample_rate,
        channels: buf.channels,
        samples: match &buf.samples {
            Samples::Pcm16(v) => Samples::Pcm16(v[a..b].to_vec()),
            Samples::Float32(v) => Samples::Float32(v[a..b].to_vec()),
        },
    }
}

fn rms_dbfs(buf: &AudioBuffer) -> Option<f64> {
    let s = to_f32(&buf.samples);
    if s.is_empty() {
        return None;
    }
    let mean = s.iter().map(|x| f64::from(*x).powi(2)).sum::<f64>() / s.len() as f64;
    (mean > 0.0).then(|| 10.0 * mean.log10())
}

/// The A/B pair at `at_ms` on the common timeline: the windows of original and result start at
/// the same time (synchronous), B is matched in loudness to A. The match is a calculation on
/// the RMS level of the two windows, not an R128 measurement (windows can be short).
pub fn ab_pair(
    source: &AudioBuffer,
    output: &AudioBuffer,
    at_ms: u64,
    window_ms: u64,
) -> Result<AbPair, BookError> {
    if window_ms == 0 {
        return Err(BookError::Invalid("window"));
    }
    let (a, mut b) = (
        window(source, at_ms, window_ms),
        window(output, at_ms, window_ms),
    );
    let (la, lb) = (rms_dbfs(&a), rms_dbfs(&b));
    let gain = match (la, lb) {
        (Some(x), Some(y)) if (x - y).abs() <= MAX_MATCH_DB => x - y,
        _ => 0.0,
    };
    let factor = 10f64.powf(gain / 20.0);
    b.samples = Samples::Float32(
        to_f32(&b.samples)
            .iter()
            .map(|s| (f64::from(*s) * factor) as f32)
            .collect(),
    );
    let shorter = frames_to_ms(
        a.frames().min(b.frames()),
        a.sample_rate.min(b.sample_rate).max(1),
    );
    Ok(AbPair {
        a,
        b,
        levels: AbLevels {
            a_rms_dbfs: la,
            b_rms_dbfs: lb,
            gain_b_db: gain,
        },
        at_ms,
        window_ms: shorter.min(window_ms),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATE: u32 = 24_000;

    fn tone(ms: u64, amp: f32) -> AudioBuffer {
        let n = (ms * u64::from(RATE) / 1000) as usize;
        AudioBuffer {
            sample_rate: RATE,
            channels: 1,
            samples: Samples::Float32(
                (0..n)
                    .map(|i| {
                        amp * (2.0 * std::f32::consts::PI * 200.0 * i as f32 / RATE as f32).sin()
                    })
                    .collect(),
            ),
        }
    }

    #[test]
    fn segments_keep_their_start_and_the_report_says_how_long_they_are() {
        let (a, b) = (tone(1_000, 0.5), tone(1_500, 0.5));
        let segs = [
            Redubbed {
                start_ms: 500,
                end_ms: 1_700,
                audio: &a,
            },
            Redubbed {
                start_ms: 3_000,
                end_ms: 4_000,
                audio: &b,
            },
        ];
        let (audio, r) = place_on_timeline(5_000, &segs, &TrimPolicy::NONE).unwrap();
        assert_eq!(audio.frames(), 5 * u64::from(RATE));
        assert_eq!(r.segments[0].start_shift_ms, 0);
        assert_eq!(r.segments[0].duration_delta_ms, -200);
        assert_eq!(r.segments[1].duration_delta_ms, 500);
        assert_eq!((r.total_delta_ms, r.shifted_segments), (0, 0));
        assert_eq!(r.max_abs_duration_delta_ms, 500);
        // Silence before the first segment is exact zeros.
        let Samples::Float32(v) = &audio.samples else {
            panic!()
        };
        assert!(v[..12_000].iter().all(|s| *s == 0.0));
        assert!(v[12_000].abs() < 1e-6 && v[12_100..12_200].iter().any(|s| *s != 0.0));
    }

    #[test]
    fn an_overrunning_segment_pushes_the_next_one_and_the_output_grows() {
        let (a, b) = (tone(2_000, 0.5), tone(1_000, 0.5));
        let segs = [
            Redubbed {
                start_ms: 0,
                end_ms: 1_000,
                audio: &a,
            },
            Redubbed {
                start_ms: 1_500,
                end_ms: 2_500,
                audio: &b,
            },
        ];
        let (audio, r) = place_on_timeline(2_500, &segs, &TrimPolicy::NONE).unwrap();
        assert_eq!(r.segments[1].output_start_ms, 2_000);
        assert_eq!(r.segments[1].start_shift_ms, 500);
        assert_eq!(r.shifted_segments, 1);
        assert_eq!(r.output_duration_ms, 3_000);
        assert_eq!(r.total_delta_ms, 500);
        assert_eq!(audio.frames(), 3 * u64::from(RATE));
    }

    #[test]
    fn bad_input_is_refused() {
        let a = tone(100, 0.5);
        assert!(place_on_timeline(1_000, &[], &TrimPolicy::NONE).is_err());
        let back = [
            Redubbed {
                start_ms: 500,
                end_ms: 600,
                audio: &a,
            },
            Redubbed {
                start_ms: 100,
                end_ms: 200,
                audio: &a,
            },
        ];
        assert!(place_on_timeline(1_000, &back, &TrimPolicy::NONE).is_err());
        let empty = [Redubbed {
            start_ms: 5,
            end_ms: 5,
            audio: &a,
        }];
        assert!(place_on_timeline(1_000, &empty, &TrimPolicy::NONE).is_err());
    }

    #[test]
    fn ab_windows_start_together_and_b_is_matched_to_a() {
        let (src, out) = (tone(4_000, 0.4), tone(4_000, 0.1));
        let p = ab_pair(&src, &out, 1_000, 500).unwrap();
        assert_eq!((p.a.frames(), p.b.frames()), (12_000, 12_000));
        // 0.4 vs 0.1 is 12.04 dB.
        assert!(
            (p.levels.gain_b_db - 12.04).abs() < 0.05,
            "{}",
            p.levels.gain_b_db
        );
        let after = rms_dbfs(&p.b).unwrap();
        assert!((after - p.levels.a_rms_dbfs.unwrap()).abs() < 0.01);
        // The original is not touched.
        assert_eq!(rms_dbfs(&p.a), p.levels.a_rms_dbfs);
    }

    #[test]
    fn silence_and_huge_differences_are_not_matched_and_windows_are_clipped() {
        let quiet = AudioBuffer {
            sample_rate: RATE,
            channels: 1,
            samples: Samples::Float32(vec![0.0; 24_000]),
        };
        let p = ab_pair(&tone(1_000, 0.4), &quiet, 0, 500).unwrap();
        assert_eq!((p.levels.gain_b_db, p.levels.b_rms_dbfs), (0.0, None));
        let tiny = tone(1_000, 0.0001);
        assert_eq!(
            ab_pair(&tone(1_000, 0.9), &tiny, 0, 500)
                .unwrap()
                .levels
                .gain_b_db,
            0.0
        );
        // A window that runs past the end is cut at the end of the shorter signal.
        let p = ab_pair(&tone(1_000, 0.4), &tone(800, 0.4), 600, 1_000).unwrap();
        assert_eq!(p.b.frames(), 4_800);
        assert_eq!(p.window_ms, 200);
        assert!(ab_pair(&tone(10, 0.4), &tone(10, 0.4), 0, 0).is_err());
    }
}
