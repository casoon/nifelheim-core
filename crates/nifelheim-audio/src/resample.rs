//! Sample-rate conversion for the montage: windowed-sinc (Kaiser) low-pass, pure Rust.
//!
//! The conversion is a pure function of the input: the same buffer and rates give the same
//! samples bit by bit (sequential `f64` arithmetic, no threads, no randomness). It is used
//! in memory only; stored assets are never changed.

use crate::{AudioBuffer, AudioError, Samples, montage::to_f32};

/// Zero crossings of the low-pass kernel on each side of its centre (at the cutoff).
const ZERO_CROSSINGS: f64 = 64.0;
/// Kaiser window shape; about 90 dB of stop-band attenuation.
const KAISER_BETA: f64 = 9.0;
/// Cutoff as a share of the lower Nyquist frequency (keeps the transition band below it).
const CUTOFF_SHARE: f64 = 0.96;

fn bessel_i0(x: f64) -> f64 {
    let mut sum = 1.0;
    let mut term = 1.0;
    let q = x * x / 4.0;
    for k in 1..200 {
        term *= q / (f64::from(k) * f64::from(k));
        sum += term;
        if term < sum * 1e-17 {
            break;
        }
    }
    sum
}

fn gcd(a: u64, b: u64) -> u64 {
    if b == 0 { a } else { gcd(b, a % b) }
}

fn sinc(x: f64) -> f64 {
    if x.abs() < 1e-12 {
        1.0
    } else {
        let p = std::f64::consts::PI * x;
        p.sin() / p
    }
}

/// Converts `buffer` to `target_rate` (same channels, 32-bit float result). The length in
/// seconds is kept (`round(frames * target / source)` frames); outside the signal the input
/// counts as silence. The low-pass sits below the lower of both Nyquist frequencies, so
/// down-sampling does not alias.
pub fn resample(buffer: &AudioBuffer, target_rate: u32) -> Result<AudioBuffer, AudioError> {
    buffer.validate()?;
    if target_rate == 0 {
        return Err(AudioError::Invalid("sample rate is zero"));
    }
    let channels = usize::from(buffer.channels);
    if buffer.sample_rate == target_rate {
        return Ok(AudioBuffer {
            sample_rate: target_rate,
            channels: buffer.channels,
            samples: Samples::Float32(to_f32(&buffer.samples)),
        });
    }
    let input = to_f32(&buffer.samples);
    let in_frames = input.len() / channels;
    // Exact rational ratio p/q input samples per output sample; output n sits at n*p/q.
    let (src, dst) = (u64::from(buffer.sample_rate), u64::from(target_rate));
    let g = gcd(src, dst);
    let (p, q) = (src / g, dst / g);
    let out_frames = ((in_frames as u64 * dst + src / 2) / src) as usize;
    // Cutoff relative to the input Nyquist frequency.
    let fc = (dst as f64 / src as f64).min(1.0) * CUTOFF_SHARE;
    let half = (ZERO_CROSSINGS / fc).ceil() as i64;
    let i0_beta = bessel_i0(KAISER_BETA);
    // One kernel per phase (q of them), taps for input offsets -half+1 ..= half from the
    // base index floor(n*p/q); each kernel has unity gain at DC.
    let width = (2 * half) as usize;
    let kernels: Vec<Vec<f64>> = (0..q)
        .map(|phase| {
            let frac = phase as f64 / q as f64;
            let mut taps: Vec<f64> = (0..width as i64)
                .map(|i| {
                    let x = (i - half + 1) as f64 - frac;
                    let r = x / half as f64;
                    let w = bessel_i0(KAISER_BETA * (1.0 - r * r).max(0.0).sqrt()) / i0_beta;
                    fc * sinc(fc * x) * w
                })
                .collect();
            let norm: f64 = taps.iter().sum();
            if norm.abs() > 1e-12 {
                taps.iter_mut().for_each(|h| *h /= norm);
            }
            taps
        })
        .collect();
    let mut out = vec![0.0f32; out_frames * channels];
    for n in 0..out_frames {
        let pos = n as u64 * p;
        let base = (pos / q) as i64;
        let taps = &kernels[(pos % q) as usize];
        let first = base - half + 1;
        for c in 0..channels {
            let mut acc = 0.0;
            for (i, h) in taps.iter().enumerate() {
                let k = first + i as i64;
                if k >= 0 && (k as usize) < in_frames {
                    acc += h * f64::from(input[k as usize * channels + c]);
                }
            }
            out[n * channels + c] = acc as f32;
        }
    }
    Ok(AudioBuffer {
        sample_rate: target_rate,
        channels: buffer.channels,
        samples: Samples::Float32(out),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine(rate: u32, hz: f64, seconds: f64) -> AudioBuffer {
        let n = (f64::from(rate) * seconds) as usize;
        AudioBuffer {
            sample_rate: rate,
            channels: 1,
            samples: Samples::Float32(
                (0..n)
                    .map(|i| {
                        (0.5 * (2.0 * std::f64::consts::PI * hz * i as f64 / f64::from(rate)).sin())
                            as f32
                    })
                    .collect(),
            ),
        }
    }

    /// RMS over the middle half (away from the edges).
    fn rms(b: &AudioBuffer) -> f64 {
        let v = to_f32(&b.samples);
        let mid = &v[v.len() / 4..v.len() * 3 / 4];
        (mid.iter().map(|s| f64::from(*s).powi(2)).sum::<f64>() / mid.len() as f64).sqrt()
    }

    fn db(a: f64, b: f64) -> f64 {
        20.0 * (a / b).log10()
    }

    #[test]
    fn passband_stays_within_a_tenth_of_a_db() {
        for hz in [200.0, 1000.0, 5000.0, 10_000.0] {
            let src = sine(48_000, hz, 1.0);
            let out = resample(&src, 24_000).unwrap();
            let d = db(rms(&out), rms(&src));
            assert!(d.abs() < 0.1, "{hz} Hz: {d} dB");
        }
    }

    #[test]
    fn tone_above_the_target_nyquist_is_removed() {
        for hz in [12_500.0, 13_000.0, 16_000.0, 20_000.0] {
            let src = sine(48_000, hz, 1.0);
            let out = resample(&src, 24_000).unwrap();
            let d = db(rms(&out), rms(&src));
            assert!(d < -60.0, "{hz} Hz: {d} dB");
        }
    }

    #[test]
    fn length_in_seconds_is_kept() {
        let src = sine(48_000, 440.0, 1.234);
        let out = resample(&src, 24_000).unwrap();
        assert_eq!(out.sample_rate, 24_000);
        assert_eq!(out.frames(), (src.frames() as f64 / 2.0).round() as u64);
        let up = resample(&sine(22_050, 440.0, 1.0), 24_000).unwrap();
        assert_eq!(up.frames(), 24_000);
    }

    #[test]
    fn silence_stays_silence_and_result_is_reproducible() {
        let silent = AudioBuffer {
            sample_rate: 48_000,
            channels: 1,
            samples: Samples::Pcm16(vec![0; 9_600]),
        };
        let out = resample(&silent, 24_000).unwrap();
        assert!(to_f32(&out.samples).iter().all(|s| *s == 0.0));
        let src = sine(48_000, 777.0, 0.5);
        assert_eq!(
            resample(&src, 24_000).unwrap(),
            resample(&src, 24_000).unwrap()
        );
    }

    #[test]
    fn impulse_does_not_ring_far_from_its_position() {
        let mut v = vec![0.0f32; 48_000];
        v[24_000] = 1.0;
        let src = AudioBuffer {
            sample_rate: 48_000,
            channels: 1,
            samples: Samples::Float32(v),
        };
        let out = resample(&src, 24_000).unwrap();
        let o = to_f32(&out.samples);
        let far = o
            .iter()
            .enumerate()
            .filter(|(i, _)| i.abs_diff(12_000) > 100);
        assert!(far.into_iter().all(|(_, s)| *s == 0.0));
    }

    #[test]
    fn same_rate_is_passed_through_and_channels_are_kept() {
        let s = AudioBuffer {
            sample_rate: 24_000,
            channels: 2,
            samples: Samples::Pcm16(vec![1, 2, 3, 4]),
        };
        let out = resample(&s, 24_000).unwrap();
        assert_eq!(out.channels, 2);
        assert_eq!(out.frames(), 2);
    }

    #[test]
    fn rational_ratios_to_44100_keep_passband_and_remove_alias() {
        for src_rate in [48_000u32, 24_000] {
            let nyq = 22_050.0;
            for hz in [200.0, 1000.0, 5000.0, 10_000.0] {
                let src = sine(src_rate, hz, 1.0);
                let out = resample(&src, 44_100).unwrap();
                let d = db(rms(&out), rms(&src));
                assert!(d.abs() < 0.1, "{src_rate}->44100 {hz} Hz: {d} dB");
                assert_eq!(out.frames(), 44_100);
            }
            if src_rate == 48_000 {
                // Above the target Nyquist frequency (22 050 Hz) only exists at 48 kHz.
                for hz in [nyq + 1450.0, 23_800.0] {
                    let src = sine(src_rate, hz, 1.0);
                    let d = db(rms(&resample(&src, 44_100).unwrap()), rms(&src));
                    assert!(d < -60.0, "{hz} Hz: {d} dB");
                }
            }
        }
    }

    #[test]
    fn upsampling_keeps_the_level() {
        for hz in [300.0, 3000.0, 9000.0] {
            let src = sine(24_000, hz, 1.0);
            let out = resample(&src, 48_000).unwrap();
            assert_eq!(out.frames(), 48_000);
            assert!(db(rms(&out), rms(&src)).abs() < 0.1, "{hz} Hz");
        }
    }
}
