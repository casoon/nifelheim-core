//! Signal checks (`QA-03`): level, peak, clipping, silence and duration of one rendered
//! segment against configurable limits.

use nifelheim_audio::{AudioBuffer, Samples};
use serde::{Deserialize, Serialize};

use crate::report::{Finding, FindingCode};

/// Frame length of the level analysis.
const FRAME_MS: u64 = 20;

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SignalLimits {
    /// A sample at or above this absolute value (full scale = 1.0) is clipped.
    pub clip_level: f32,
    /// Consecutive clipped samples that make a clipped run.
    pub clip_run_min: u32,
    /// Clipped runs tolerated before the segment fails.
    pub clip_runs_max: u32,
    /// Sample peak above this (dBFS) is too hot.
    pub peak_max_dbfs: f32,
    /// Sample peak below this (dBFS) is too quiet.
    pub peak_min_dbfs: f32,
    /// RMS of the active (non-silent) frames below this (dBFS) is too quiet.
    pub rms_min_dbfs: f32,
    /// RMS of the active frames above this (dBFS) is too loud.
    pub rms_max_dbfs: f32,
    /// A frame below this RMS (dBFS) is silent.
    pub silence_dbfs: f32,
    /// Less active material than this share of the frames counts as silent audio.
    pub min_active_ratio: f32,
    /// Silence at the start or end of the segment longer than this (ms) is reported.
    pub max_edge_silence_ms: u64,
    /// Silence inside the segment longer than this (ms) is reported.
    pub max_inner_silence_ms: u64,
    pub min_duration_ms: u64,
    pub max_duration_ms: u64,
    /// Characters of target text per second below which the audio is too long for its text.
    pub min_chars_per_second: f64,
    /// Characters per second above which the audio is too short for its text.
    pub max_chars_per_second: f64,
}

impl Default for SignalLimits {
    fn default() -> Self {
        Self {
            clip_level: 0.999,
            clip_run_min: 3,
            clip_runs_max: 0,
            peak_max_dbfs: -0.1,
            peak_min_dbfs: -40.0,
            rms_min_dbfs: -45.0,
            rms_max_dbfs: -6.0,
            silence_dbfs: -50.0,
            min_active_ratio: 0.1,
            max_edge_silence_ms: 1_500,
            max_inner_silence_ms: 2_500,
            min_duration_ms: 150,
            max_duration_ms: 600_000,
            min_chars_per_second: 3.0,
            max_chars_per_second: 40.0,
        }
    }
}

/// What the analysis measured. `None` for levels of digital silence.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SignalMeasure {
    pub duration_ms: u64,
    pub sample_rate: u32,
    pub channels: u16,
    pub peak_dbfs: Option<f64>,
    /// RMS over the active frames.
    pub rms_dbfs: Option<f64>,
    pub clipped_runs: u32,
    pub active_ratio: f64,
    pub leading_silence_ms: u64,
    pub trailing_silence_ms: u64,
    pub longest_inner_silence_ms: u64,
    /// Start of the longest inner silence (ms).
    pub longest_inner_silence_at_ms: u64,
}

fn dbfs(linear: f64) -> f64 {
    20.0 * linear.max(1e-12).log10()
}

/// Stored figures are rounded (0.01 dB, 0.0001 ratio): stable in reports and in JSON.
fn round(v: f64, places: i32) -> f64 {
    let f = 10f64.powi(places);
    (v * f).round() / f
}

fn sample(samples: &Samples, i: usize) -> f32 {
    match samples {
        Samples::Pcm16(v) => f32::from(v[i]) / 32768.0,
        Samples::Float32(v) => v[i],
    }
}

/// Measures `buffer`. Deterministic; reads every sample once.
pub fn measure(buffer: &AudioBuffer, limits: &SignalLimits) -> SignalMeasure {
    let ch = usize::from(buffer.channels.max(1));
    let frames = buffer.frames() as usize;
    let rate = u64::from(buffer.sample_rate.max(1));
    let frame_len = ((rate * FRAME_MS / 1000) as usize).max(1);

    let (mut peak, mut run, mut runs) = (0f32, 0u32, 0u32);
    let mut energy: Vec<f64> = Vec::with_capacity(frames / frame_len + 1);
    let (mut sum, mut n) = (0f64, 0usize);
    for f in 0..frames {
        let mut mono = 0f32;
        let mut clipped = false;
        for c in 0..ch {
            let s = sample(&buffer.samples, f * ch + c);
            peak = peak.max(s.abs());
            clipped |= s.abs() >= limits.clip_level;
            mono += s;
        }
        if clipped {
            run += 1;
            if run == limits.clip_run_min.max(1) {
                runs += 1;
            }
        } else {
            run = 0;
        }
        let mono = f64::from(mono / ch as f32);
        sum += mono * mono;
        n += 1;
        if n == frame_len {
            energy.push(sum / n as f64);
            sum = 0.0;
            n = 0;
        }
    }
    if n > frame_len / 2 {
        energy.push(sum / n as f64);
    }

    let silent: Vec<bool> = energy
        .iter()
        .map(|e| dbfs(e.sqrt()) < f64::from(limits.silence_dbfs))
        .collect();
    let active: Vec<f64> = energy
        .iter()
        .zip(&silent)
        .filter(|(_, s)| !**s)
        .map(|(e, _)| *e)
        .collect();
    let active_ratio = if silent.is_empty() {
        0.0
    } else {
        active.len() as f64 / silent.len() as f64
    };
    let rms_dbfs = (!active.is_empty())
        .then(|| dbfs((active.iter().sum::<f64>() / active.len() as f64).sqrt()));

    let first = silent.iter().position(|s| !*s);
    let last = silent.iter().rposition(|s| !*s);
    let ms = |frames: usize| frames as u64 * FRAME_MS;
    let (lead, trail, inner, inner_at) = match (first, last) {
        (Some(a), Some(b)) => {
            let (mut best, mut best_at, mut cur, mut cur_at) = (0usize, 0usize, 0usize, 0usize);
            for (i, s) in silent.iter().enumerate().take(b + 1).skip(a) {
                if *s {
                    if cur == 0 {
                        cur_at = i;
                    }
                    cur += 1;
                    if cur > best {
                        best = cur;
                        best_at = cur_at;
                    }
                } else {
                    cur = 0;
                }
            }
            (ms(a), ms(silent.len() - 1 - b), ms(best), ms(best_at))
        }
        _ => (ms(silent.len()), 0, 0, 0),
    };
    SignalMeasure {
        duration_ms: frames as u64 * 1000 / rate,
        sample_rate: buffer.sample_rate,
        channels: buffer.channels,
        peak_dbfs: (peak > 0.0).then(|| round(dbfs(f64::from(peak)), 2)),
        rms_dbfs: rms_dbfs.map(|v| round(v, 2)),
        clipped_runs: runs,
        active_ratio: round(active_ratio, 4),
        leading_silence_ms: lead,
        trailing_silence_ms: trail,
        longest_inner_silence_ms: inner,
        longest_inner_silence_at_ms: inner_at,
    }
}

/// Checks a measurement against the limits. `expected_chars` is the length of the target
/// text; without it the duration is only held against the absolute limits.
pub fn findings(
    m: &SignalMeasure,
    expected_chars: Option<usize>,
    l: &SignalLimits,
) -> Vec<Finding> {
    let mut out = Vec::new();
    if m.active_ratio < f64::from(l.min_active_ratio) {
        out.push(
            Finding::error(FindingCode::Silent)
                .value(m.active_ratio, f64::from(l.min_active_ratio)),
        );
    } else {
        if m.clipped_runs > l.clip_runs_max {
            out.push(
                Finding::error(FindingCode::Clipping)
                    .value(f64::from(m.clipped_runs), f64::from(l.clip_runs_max)),
            );
        }
        if let Some(p) = m.peak_dbfs {
            if p > f64::from(l.peak_max_dbfs) && m.clipped_runs <= l.clip_runs_max {
                out.push(
                    Finding::error(FindingCode::PeakTooHigh).value(p, f64::from(l.peak_max_dbfs)),
                );
            }
            if p < f64::from(l.peak_min_dbfs) {
                out.push(
                    Finding::error(FindingCode::PeakTooLow).value(p, f64::from(l.peak_min_dbfs)),
                );
            }
        }
        if let Some(r) = m.rms_dbfs {
            if r < f64::from(l.rms_min_dbfs) {
                out.push(Finding::error(FindingCode::LevelLow).value(r, f64::from(l.rms_min_dbfs)));
            }
            if r > f64::from(l.rms_max_dbfs) {
                out.push(
                    Finding::error(FindingCode::LevelHigh).value(r, f64::from(l.rms_max_dbfs)),
                );
            }
        }
        for (ms, at) in [
            (m.leading_silence_ms, 0),
            (
                m.trailing_silence_ms,
                m.duration_ms.saturating_sub(m.trailing_silence_ms),
            ),
        ] {
            if ms > l.max_edge_silence_ms {
                out.push(
                    Finding::error(FindingCode::EdgeSilence)
                        .value(ms as f64, l.max_edge_silence_ms as f64)
                        .span(at, ms),
                );
            }
        }
        if m.longest_inner_silence_ms > l.max_inner_silence_ms {
            out.push(
                Finding::error(FindingCode::LongSilence)
                    .value(
                        m.longest_inner_silence_ms as f64,
                        l.max_inner_silence_ms as f64,
                    )
                    .span(m.longest_inner_silence_at_ms, m.longest_inner_silence_ms),
            );
        }
    }
    if m.duration_ms < l.min_duration_ms {
        out.push(
            Finding::error(FindingCode::DurationTooShort)
                .value(m.duration_ms as f64, l.min_duration_ms as f64),
        );
    }
    if m.duration_ms > l.max_duration_ms {
        out.push(
            Finding::error(FindingCode::DurationTooLong)
                .value(m.duration_ms as f64, l.max_duration_ms as f64),
        );
    }
    if let Some(chars) = expected_chars.filter(|c| *c > 0 && m.duration_ms > 0) {
        let cps = chars as f64 / (m.duration_ms as f64 / 1000.0);
        if cps > l.max_chars_per_second {
            out.push(
                Finding::error(FindingCode::DurationTooShort).value(cps, l.max_chars_per_second),
            );
        } else if cps < l.min_chars_per_second {
            out.push(
                Finding::error(FindingCode::DurationTooLong).value(cps, l.min_chars_per_second),
            );
        }
    }
    out
}

/// Measures and checks in one step.
pub fn check_signal(
    buffer: &AudioBuffer,
    expected_chars: Option<usize>,
    limits: &SignalLimits,
) -> (SignalMeasure, Vec<Finding>) {
    let m = measure(buffer, limits);
    let f = findings(&m, expected_chars, limits);
    (m, f)
}
