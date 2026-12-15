//! Quality analysis of reference recordings for voice cloning (VOI-04).
//!
//! Pure signal statistics on an [`AudioBuffer`]: silence share, clipping, noise floor, level,
//! duration and sample rate. The thresholds are plain heuristics for a first warning, not
//! measured quality criteria; they are public so adapters can show them. Warnings never block
//! an import. Output carries codes and numbers only, never audio (NFR-08).

use crate::{AudioBuffer, Samples};

/// Analysis window in milliseconds.
pub const FRAME_MS: u32 = 20;
/// Frames quieter than this (dBFS RMS) count as silence.
pub const SILENCE_DBFS: f32 = -50.0;
/// A sample at or above this absolute value (full scale = 1.0) counts as clipped.
pub const CLIP_LEVEL: f32 = 0.999;
/// Share of clipped samples from which the recording counts as overdriven.
pub const CLIP_RATIO_WARN: f32 = 0.001;
/// More silence than this share of all frames triggers `mostly_silent`.
pub const SILENCE_RATIO_WARN: f32 = 0.6;
/// A noise floor (10th percentile of the frame levels) above this triggers `noisy`.
pub const NOISE_FLOOR_WARN_DBFS: f32 = -40.0;
/// Peak below this triggers `low_level`.
pub const LOW_PEAK_DBFS: f32 = -30.0;
/// Shorter reference audio triggers `too_short` (milliseconds).
pub const MIN_DURATION_MS: u64 = 3_000;
/// Longer reference audio triggers `too_long` (milliseconds).
pub const MAX_DURATION_MS: u64 = 300_000;
/// Lower sample rates trigger `low_sample_rate`.
pub const MIN_SAMPLE_RATE: u32 = 16_000;

/// Stable warning code with a plain-language message.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum QualityWarning {
    /// The recording contains no signal at all.
    Silent,
    /// Most of the recording is silence.
    MostlySilent,
    /// The signal hits full scale: the recording is overdriven.
    Clipping,
    /// The background noise is high compared to full scale.
    Noisy,
    /// The recording is very quiet.
    LowLevel,
    TooShort,
    TooLong,
    LowSampleRate,
}

impl QualityWarning {
    /// Machine-readable code.
    pub fn code(self) -> &'static str {
        match self {
            Self::Silent => "silent",
            Self::MostlySilent => "mostly_silent",
            Self::Clipping => "clipping",
            Self::Noisy => "noisy",
            Self::LowLevel => "low_level",
            Self::TooShort => "too_short",
            Self::TooLong => "too_long",
            Self::LowSampleRate => "low_sample_rate",
        }
    }

    /// Understandable explanation for users.
    pub fn message(self) -> &'static str {
        match self {
            Self::Silent => "The recording is silent. Record again or choose another file.",
            Self::MostlySilent => {
                "Most of the recording is silence. Trim pauses or record closer to the microphone."
            }
            Self::Clipping => {
                "The recording is overdriven (clipping). Lower the input level and record again."
            }
            Self::Noisy => {
                "Strong background noise. Record in a quieter room; the clone will copy the noise."
            }
            Self::LowLevel => "The recording is very quiet. Raise the input level.",
            Self::TooShort => "The recording is short. A few seconds of clean speech are needed.",
            Self::TooLong => "The recording is very long. Use a clean excerpt of a few minutes.",
            Self::LowSampleRate => "The sample rate is low; the voice will sound dull.",
        }
    }
}

/// Measured values and warnings of one reference recording.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ReferenceQuality {
    pub duration_ms: u64,
    pub sample_rate: u32,
    pub channels: u16,
    /// Share of silent frames (0..=1).
    pub silence_ratio: f32,
    /// Share of clipped samples (0..=1).
    pub clipping_ratio: f32,
    /// Largest absolute sample in dBFS (`None` for digital silence).
    pub peak_dbfs: Option<f32>,
    /// 10th percentile of the frame levels in dBFS (`None` for digital silence).
    pub noise_floor_dbfs: Option<f32>,
    /// 90th percentile minus noise floor in dB (`None` for digital silence).
    pub snr_db: Option<f32>,
    pub warnings: Vec<QualityWarning>,
}

fn dbfs(linear: f64) -> f32 {
    (20.0 * linear.max(1e-12).log10()) as f32
}

fn sample_at(samples: &Samples, i: usize) -> f32 {
    match samples {
        Samples::Pcm16(v) => f32::from(v[i]) / 32768.0,
        Samples::Float32(v) => v[i],
    }
}

fn percentile(sorted: &[f32], p: f32) -> f32 {
    let idx = ((sorted.len() - 1) as f32 * p).round() as usize;
    sorted[idx]
}

/// Analyses `buffer`. Deterministic; reads every sample once.
pub fn analyze_reference(buffer: &AudioBuffer) -> ReferenceQuality {
    let channels = usize::from(buffer.channels.max(1));
    let frames = buffer.frames() as usize;
    let duration_ms = if buffer.sample_rate == 0 {
        0
    } else {
        buffer.frames() * 1000 / u64::from(buffer.sample_rate)
    };

    let frame_len = ((u64::from(buffer.sample_rate) * u64::from(FRAME_MS) / 1000) as usize).max(1);
    let mut levels: Vec<f32> = Vec::new();
    let mut peak = 0f32;
    let mut clipped = 0usize;
    let mut sum_sq = 0f64;
    let mut in_frame = 0usize;
    for f in 0..frames {
        let mut mono = 0f32;
        for c in 0..channels {
            let s = sample_at(&buffer.samples, f * channels + c);
            peak = peak.max(s.abs());
            if s.abs() >= CLIP_LEVEL {
                clipped += 1;
            }
            mono += s;
        }
        let mono = f64::from(mono / channels as f32);
        sum_sq += mono * mono;
        in_frame += 1;
        if in_frame == frame_len {
            levels.push(dbfs((sum_sq / in_frame as f64).sqrt()));
            sum_sq = 0.0;
            in_frame = 0;
        }
    }
    if in_frame > frame_len / 2 {
        levels.push(dbfs((sum_sq / in_frame as f64).sqrt()));
    }

    let total_samples = (frames * channels).max(1);
    let clipping_ratio = clipped as f32 / total_samples as f32;
    let silence_ratio = if levels.is_empty() {
        1.0
    } else {
        levels.iter().filter(|l| **l < SILENCE_DBFS).count() as f32 / levels.len() as f32
    };
    let digital_silence = peak == 0.0 || levels.is_empty();
    let (peak_dbfs, noise_floor_dbfs, snr_db) = if digital_silence {
        (None, None, None)
    } else {
        let mut sorted = levels.clone();
        sorted.sort_by(f32::total_cmp);
        let floor = percentile(&sorted, 0.10);
        let high = percentile(&sorted, 0.90);
        (Some(dbfs(f64::from(peak))), Some(floor), Some(high - floor))
    };

    let mut warnings = Vec::new();
    if digital_silence || peak_dbfs.is_some_and(|p| p < -80.0) {
        warnings.push(QualityWarning::Silent);
    } else {
        if silence_ratio > SILENCE_RATIO_WARN {
            warnings.push(QualityWarning::MostlySilent);
        }
        if clipping_ratio >= CLIP_RATIO_WARN {
            warnings.push(QualityWarning::Clipping);
        }
        if noise_floor_dbfs.is_some_and(|n| n > NOISE_FLOOR_WARN_DBFS) {
            warnings.push(QualityWarning::Noisy);
        }
        if peak_dbfs.is_some_and(|p| p < LOW_PEAK_DBFS) {
            warnings.push(QualityWarning::LowLevel);
        }
    }
    if duration_ms < MIN_DURATION_MS {
        warnings.push(QualityWarning::TooShort);
    }
    if duration_ms > MAX_DURATION_MS {
        warnings.push(QualityWarning::TooLong);
    }
    if buffer.sample_rate < MIN_SAMPLE_RATE {
        warnings.push(QualityWarning::LowSampleRate);
    }
    warnings.sort();

    ReferenceQuality {
        duration_ms,
        sample_rate: buffer.sample_rate,
        channels: buffer.channels,
        silence_ratio,
        clipping_ratio,
        peak_dbfs,
        noise_floor_dbfs,
        snr_db,
        warnings,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATE: u32 = 24_000;

    /// Deterministic noise in -1..1 (xorshift).
    struct Noise(u64);
    impl Noise {
        fn next(&mut self) -> f32 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            (self.0 >> 11) as f32 / (1u64 << 52) as f32 * 2.0 - 1.0
        }
    }

    /// Synthetic "speech": 0.5 s tone bursts separated by 0.3 s gaps at `gap_level`.
    fn bursts(seconds: f32, amp: f32, gap_noise: f32, rate: u32) -> AudioBuffer {
        let n = (seconds * rate as f32) as usize;
        let mut noise = Noise(0x9E37_79B9_7F4A_7C15);
        let period = (0.8 * rate as f32) as usize;
        let burst = (0.5 * rate as f32) as usize;
        let v = (0..n)
            .map(|i| {
                let t = i as f32 / rate as f32;
                let tone = (2.0 * std::f32::consts::PI * 220.0 * t).sin() * amp;
                let s = if i % period < burst { tone } else { 0.0 };
                s + noise.next() * gap_noise
            })
            .collect();
        AudioBuffer {
            sample_rate: rate,
            channels: 1,
            samples: Samples::Float32(v),
        }
    }

    #[test]
    fn clean_speech_like_signal_has_no_warnings() {
        let q = analyze_reference(&bursts(8.0, 0.5, 0.0, RATE));
        assert!(q.warnings.is_empty(), "{:?}", q.warnings);
        assert!(q.silence_ratio > 0.2 && q.silence_ratio < 0.6);
        assert!(q.snr_db.unwrap() > 40.0);
        assert_eq!(q.duration_ms, 8000);
    }

    #[test]
    fn digital_silence_is_flagged() {
        let q = analyze_reference(&bursts(5.0, 0.0, 0.0, RATE));
        assert_eq!(q.warnings, vec![QualityWarning::Silent]);
        assert_eq!(q.peak_dbfs, None);
    }

    #[test]
    fn mostly_silence_is_flagged() {
        let mut b = bursts(10.0, 0.5, 0.0, RATE);
        if let Samples::Float32(v) = &mut b.samples {
            v[(RATE as usize)..].fill(0.0);
        }
        let q = analyze_reference(&b);
        assert!(q.warnings.contains(&QualityWarning::MostlySilent));
        assert!(!q.warnings.contains(&QualityWarning::Silent));
    }

    #[test]
    fn overdriven_signal_is_flagged_as_clipping() {
        let mut b = bursts(6.0, 0.5, 0.0, RATE);
        if let Samples::Float32(v) = &mut b.samples {
            v.iter_mut().for_each(|s| *s = (*s * 8.0).clamp(-1.0, 1.0));
        }
        let q = analyze_reference(&b);
        assert!(q.warnings.contains(&QualityWarning::Clipping));
        assert!(q.clipping_ratio > CLIP_RATIO_WARN);
    }

    #[test]
    fn noisy_gaps_raise_the_noise_floor() {
        let q = analyze_reference(&bursts(8.0, 0.5, 0.1, RATE));
        assert!(q.warnings.contains(&QualityWarning::Noisy), "{q:?}");
        assert!(q.noise_floor_dbfs.unwrap() > NOISE_FLOOR_WARN_DBFS);
    }

    #[test]
    fn quiet_short_low_rate_signal_collects_warnings() {
        let q = analyze_reference(&bursts(1.0, 0.01, 0.0, 8000));
        for w in [
            QualityWarning::LowLevel,
            QualityWarning::TooShort,
            QualityWarning::LowSampleRate,
        ] {
            assert!(q.warnings.contains(&w), "{w:?} missing in {:?}", q.warnings);
        }
    }

    #[test]
    fn long_recording_is_flagged() {
        let q = analyze_reference(&bursts(301.0, 0.5, 0.0, 8000 * 2));
        assert!(q.warnings.contains(&QualityWarning::TooLong));
    }

    #[test]
    fn pcm16_stereo_is_analysed_like_float() {
        let f = bursts(6.0, 0.5, 0.0, RATE);
        let Samples::Float32(v) = &f.samples else {
            unreachable!()
        };
        let pcm: Vec<i16> = v
            .iter()
            .flat_map(|s| {
                let x = (s * 32767.0) as i16;
                [x, x]
            })
            .collect();
        let q = analyze_reference(&AudioBuffer {
            sample_rate: RATE,
            channels: 2,
            samples: Samples::Pcm16(pcm),
        });
        assert!(q.warnings.is_empty(), "{:?}", q.warnings);
        assert_eq!(q.channels, 2);
    }

    #[test]
    fn codes_and_messages_are_defined() {
        for w in [
            QualityWarning::Silent,
            QualityWarning::MostlySilent,
            QualityWarning::Clipping,
            QualityWarning::Noisy,
            QualityWarning::LowLevel,
            QualityWarning::TooShort,
            QualityWarning::TooLong,
            QualityWarning::LowSampleRate,
        ] {
            assert!(!w.message().is_empty());
            assert_eq!(
                serde_json::to_string(&w).unwrap(),
                format!("\"{}\"", w.code())
            );
        }
    }
}
