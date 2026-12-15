//! Loudness measurement and gain (`AUD-03`). Measurement follows EBU R128 / ITU-R BS.1770
//! (integrated loudness with gating, loudness range, true peak) through the `ebur128` crate,
//! a port of libebur128. Normalization is a single linear gain: no limiter, no compression,
//! so the dynamics stay as produced. If the true-peak ceiling forbids the gain needed for
//! the target, the gain is reduced and the report says so.

use ebur128::{EbuR128, Mode};
use serde::{Deserialize, Serialize};

use crate::{AudioBuffer, AudioError, Samples, montage::to_f32};

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Loudness {
    /// Integrated loudness in LUFS; `None` for silence.
    pub integrated_lufs: Option<f64>,
    /// Loudness range in LU; `None` if it cannot be determined.
    pub range_lu: Option<f64>,
    /// Highest true peak over all channels in dBTP; `None` for digital silence.
    pub true_peak_dbtp: Option<f64>,
    /// Highest sample peak over all channels in dBFS.
    pub sample_peak_dbfs: Option<f64>,
}

/// Loudness target of a master. The defaults are conventional starting points for spoken
/// word, not a result of a listening test.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LoudnessTarget {
    pub integrated_lufs: f64,
    /// Highest true peak the master may have.
    pub true_peak_ceiling_dbtp: f64,
    /// Allowed distance of the result from the target.
    pub tolerance_lu: f64,
}

impl Default for LoudnessTarget {
    fn default() -> Self {
        Self {
            integrated_lufs: -18.0,
            true_peak_ceiling_dbtp: -1.0,
            tolerance_lu: 1.0,
        }
    }
}

fn db(linear: f64) -> Option<f64> {
    (linear > 0.0).then(|| 20.0 * linear.log10())
}

/// Measures across several buffers (chapters) as if they were one signal.
pub struct LoudnessMeter {
    inner: EbuR128,
    channels: u32,
}

impl LoudnessMeter {
    pub fn new(sample_rate: u32, channels: u16) -> Result<Self, AudioError> {
        let inner = EbuR128::new(
            u32::from(channels),
            sample_rate,
            Mode::I | Mode::LRA | Mode::TRUE_PEAK | Mode::SAMPLE_PEAK,
        )
        .map_err(|_| AudioError::Loudness)?;
        Ok(Self {
            inner,
            channels: u32::from(channels),
        })
    }

    pub fn add(&mut self, buffer: &AudioBuffer) -> Result<(), AudioError> {
        if u32::from(buffer.channels) != self.channels || buffer.sample_rate != self.inner.rate() {
            return Err(AudioError::Invalid("loudness format differs"));
        }
        let r = match &buffer.samples {
            Samples::Pcm16(v) => self.inner.add_frames_i16(v),
            Samples::Float32(v) => self.inner.add_frames_f32(v),
        };
        r.map_err(|_| AudioError::Loudness)
    }

    pub fn finish(&self) -> Loudness {
        let finite = |r: Result<f64, _>| r.ok().filter(|v| v.is_finite());
        let peak = |f: fn(&EbuR128, u32) -> Result<f64, ebur128::Error>| {
            (0..self.channels)
                .filter_map(|c| f(&self.inner, c).ok())
                .fold(0.0f64, f64::max)
        };
        Loudness {
            integrated_lufs: finite(self.inner.loudness_global()),
            range_lu: finite(self.inner.loudness_range()),
            true_peak_dbtp: db(peak(EbuR128::true_peak)),
            sample_peak_dbfs: db(peak(EbuR128::sample_peak)),
        }
    }
}

pub fn measure_loudness(buffer: &AudioBuffer) -> Result<Loudness, AudioError> {
    let mut m = LoudnessMeter::new(buffer.sample_rate, buffer.channels)?;
    m.add(buffer)?;
    Ok(m.finish())
}

/// The gain that brings `measured` to `target` without breaking the true-peak ceiling.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct GainPlan {
    pub gain_db: f64,
    /// The ceiling reduced the gain: the target loudness is not reached.
    pub peak_limited: bool,
}

/// `None` for silence (nothing to normalize).
pub fn plan_gain(measured: &Loudness, target: &LoudnessTarget) -> Option<GainPlan> {
    let integrated = measured.integrated_lufs?;
    let wanted = target.integrated_lufs - integrated;
    match measured.true_peak_dbtp {
        Some(tp) if tp + wanted > target.true_peak_ceiling_dbtp => Some(GainPlan {
            gain_db: target.true_peak_ceiling_dbtp - tp,
            peak_limited: true,
        }),
        _ => Some(GainPlan {
            gain_db: wanted,
            peak_limited: false,
        }),
    }
}

/// Sample format of a master.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MasterFormat {
    Pcm16,
    Float32,
}

/// Applies `gain_db` and converts to `format` (PCM 16 bit: rounded and clamped).
pub fn apply_gain(buffer: &AudioBuffer, gain_db: f64, format: MasterFormat) -> AudioBuffer {
    let g = 10f64.powf(gain_db / 20.0);
    let src = to_f32(&buffer.samples);
    let samples = match format {
        MasterFormat::Float32 => {
            Samples::Float32(src.iter().map(|s| (f64::from(*s) * g) as f32).collect())
        }
        MasterFormat::Pcm16 => Samples::Pcm16(
            src.iter()
                .map(|s| {
                    (f64::from(*s) * g * 32768.0)
                        .round()
                        .clamp(-32768.0, 32767.0) as i16
                })
                .collect(),
        ),
    };
    AudioBuffer {
        sample_rate: buffer.sample_rate,
        channels: buffer.channels,
        samples,
    }
}

/// Measurement report of a master (`AUD-03`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MasterReport {
    pub target: LoudnessTarget,
    pub before: Loudness,
    pub after: Loudness,
    pub gain_db: f64,
    pub peak_limited: bool,
    /// The result lies within the tolerance of the target and below the true-peak ceiling.
    pub within_target: bool,
}

impl MasterReport {
    pub fn new(
        target: LoudnessTarget,
        before: Loudness,
        after: Loudness,
        gain_db: f64,
        peak_limited: bool,
    ) -> Self {
        // A quantized PCM master may overshoot the ceiling by rounding; allow 0.05 dB.
        let within_target = after
            .integrated_lufs
            .is_some_and(|l| (l - target.integrated_lufs).abs() <= target.tolerance_lu)
            && after
                .true_peak_dbtp
                .is_none_or(|p| p <= target.true_peak_ceiling_dbtp + 0.05);
        Self {
            target,
            before,
            after,
            gain_db,
            peak_limited,
            within_target,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine(amp: f32, seconds: f32) -> AudioBuffer {
        let rate = 48_000u32;
        AudioBuffer {
            sample_rate: rate,
            channels: 1,
            samples: Samples::Float32(
                (0..(rate as f32 * seconds) as usize)
                    .map(|i| {
                        amp * (2.0 * std::f32::consts::PI * 997.0 * i as f32 / rate as f32).sin()
                    })
                    .collect(),
            ),
        }
    }

    /// EBU Tech 3341 / BS.1770 calibration: a 997 Hz sine at -20 dBFS peak reads about
    /// -23.0 LUFS (mono, K-weighting 0 dB at 1 kHz, -3.01 dB for the sine's RMS).
    #[test]
    fn reference_sine_reads_the_known_loudness() {
        let l = measure_loudness(&sine(0.1, 20.0)).unwrap();
        let lufs = l.integrated_lufs.unwrap();
        assert!((lufs - (-23.0)).abs() < 0.15, "{lufs}");
        assert!((l.sample_peak_dbfs.unwrap() - (-20.0)).abs() < 0.05);
        assert!((l.true_peak_dbtp.unwrap() - (-20.0)).abs() < 0.2);
    }

    #[test]
    fn gain_reaches_the_target_or_stops_at_the_ceiling() {
        let before = measure_loudness(&sine(0.1, 20.0)).unwrap();
        let target = LoudnessTarget::default();
        let plan = plan_gain(&before, &target).unwrap();
        assert!(!plan.peak_limited);
        let out = apply_gain(&sine(0.1, 20.0), plan.gain_db, MasterFormat::Pcm16);
        let after = measure_loudness(&out).unwrap();
        assert!((after.integrated_lufs.unwrap() - (-18.0)).abs() < 0.1);
        assert!(MasterReport::new(target, before, after, plan.gain_db, false).within_target);

        let tight = LoudnessTarget {
            integrated_lufs: -10.0,
            true_peak_ceiling_dbtp: -10.0,
            tolerance_lu: 0.5,
        };
        let plan = plan_gain(&before, &tight).unwrap();
        assert!(plan.peak_limited);
        let out = apply_gain(&sine(0.1, 20.0), plan.gain_db, MasterFormat::Float32);
        let after = measure_loudness(&out).unwrap();
        assert!(after.true_peak_dbtp.unwrap() <= -9.9);
        assert!(!MasterReport::new(tight, before, after, plan.gain_db, true).within_target);
    }

    #[test]
    fn silence_has_no_loudness_and_no_gain() {
        let silent = AudioBuffer {
            sample_rate: 48_000,
            channels: 1,
            samples: Samples::Pcm16(vec![0; 48_000]),
        };
        let l = measure_loudness(&silent).unwrap();
        assert_eq!(l.integrated_lufs, None);
        assert_eq!(l.true_peak_dbtp, None);
        assert!(plan_gain(&l, &LoudnessTarget::default()).is_none());
    }

    #[test]
    fn chunked_measurement_equals_one_pass() {
        let whole = sine(0.2, 10.0);
        let Samples::Float32(v) = &whole.samples else {
            panic!()
        };
        let mid = 480_000 / 2;
        let part = |s: &[f32]| AudioBuffer {
            sample_rate: 48_000,
            channels: 1,
            samples: Samples::Float32(s.to_vec()),
        };
        let mut m = LoudnessMeter::new(48_000, 1).unwrap();
        m.add(&part(&v[..mid])).unwrap();
        m.add(&part(&v[mid..])).unwrap();
        let a = m.finish().integrated_lufs.unwrap();
        let b = measure_loudness(&whole).unwrap().integrated_lufs.unwrap();
        assert!((a - b).abs() < 1e-9);
    }
}
