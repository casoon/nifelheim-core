//! Peak envelope of a master (ADR 0018, `peaks` of the time map): the highest absolute sample
//! (all channels) per 50 ms window, linear on 0..=255 (255 is full scale 1.0, rounded to an
//! integer, no dB). Deterministic: the same samples give the same bytes.

use std::path::Path;

use hound::{SampleFormat, WavReader};

use crate::{AudioBuffer, AudioError, Samples};

/// Window length of the envelope in milliseconds.
pub const PEAK_WINDOW_MS: u32 = 50;

/// Number of windows of `frames` frames at `rate`: `ceil(duration / 50 ms)`, computed exactly.
pub fn peak_window_count(frames: u64, rate: u32) -> u64 {
    // window = floor(frame * 1000 / (rate * 50)) = floor(frame * 20 / rate)
    let per = u128::from(rate.max(1));
    u64::try_from((u128::from(frames) * 20).div_ceil(per)).unwrap_or(u64::MAX)
}

/// Linear 0..=255 from a peak (1.0 = full scale), rounded half away from zero.
fn quantize(peak: f64) -> u8 {
    (peak.clamp(0.0, 1.0) * 255.0).round() as u8
}

/// Streaming peak meter: feed interleaved samples in any chunking.
struct Meter {
    rate: u128,
    channels: u64,
    window: u64,
    /// First frame of the next window: `ceil((window + 1) * rate / 20)`.
    next_start: u64,
    frame: u64,
    channel: u64,
    peak: f64,
    any: bool,
    values: Vec<u8>,
}

impl Meter {
    fn new(rate: u32, channels: u16) -> Self {
        let mut m = Self {
            rate: u128::from(rate.max(1)),
            channels: u64::from(channels.max(1)),
            window: 0,
            next_start: 0,
            frame: 0,
            channel: 0,
            peak: 0.0,
            any: false,
            values: Vec::new(),
        };
        m.next_start = m.start_of(1);
        m
    }

    fn start_of(&self, window: u64) -> u64 {
        u64::try_from((u128::from(window) * self.rate).div_ceil(20)).unwrap_or(u64::MAX)
    }

    fn push(&mut self, magnitude: f64) {
        while self.frame >= self.next_start {
            self.values.push(quantize(self.peak));
            self.peak = 0.0;
            self.window += 1;
            self.next_start = self.start_of(self.window + 1);
        }
        self.any = true;
        // NaN never wins.
        if magnitude > self.peak {
            self.peak = magnitude;
        }
        self.channel += 1;
        if self.channel == self.channels {
            self.channel = 0;
            self.frame += 1;
        }
    }

    fn finish(mut self) -> Vec<u8> {
        if self.any {
            self.values.push(quantize(self.peak));
        }
        self.values
    }
}

/// The envelope of a whole buffer.
pub fn peak_envelope(buffer: &AudioBuffer) -> Vec<u8> {
    let mut m = Meter::new(buffer.sample_rate, buffer.channels);
    match &buffer.samples {
        Samples::Pcm16(v) => v
            .iter()
            .for_each(|s| m.push(f64::from(i32::from(*s).unsigned_abs()) / 32768.0)),
        Samples::Float32(v) => v.iter().for_each(|s| m.push(f64::from(s.abs()))),
    }
    m.finish()
}

/// The envelope of a WAV file (mono/stereo, PCM 16 bit or 32 bit float), read in a stream.
pub fn peak_envelope_wav(path: &Path) -> Result<Vec<u8>, AudioError> {
    let mut reader = WavReader::open(path)?;
    let spec = reader.spec();
    if !(1..=2).contains(&spec.channels) {
        return Err(AudioError::Unsupported);
    }
    let mut m = Meter::new(spec.sample_rate, spec.channels);
    match (spec.sample_format, spec.bits_per_sample) {
        (SampleFormat::Int, 16) => {
            for s in reader.samples::<i16>() {
                m.push(f64::from(i32::from(s?).unsigned_abs()) / 32768.0);
            }
        }
        (SampleFormat::Float, 32) => {
            for s in reader.samples::<f32>() {
                m.push(f64::from(s?.abs()));
            }
        }
        _ => return Err(AudioError::Unsupported),
    }
    Ok(m.finish())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::encode_wav;

    fn sine(rate: u32, secs: f64, amp: f64) -> Vec<i16> {
        (0..(f64::from(rate) * secs) as usize)
            .map(|i| {
                let t = i as f64 / f64::from(rate);
                (amp * 32767.0 * (2.0 * std::f64::consts::PI * 440.0 * t).sin()).round() as i16
            })
            .collect()
    }

    fn pcm(rate: u32, channels: u16, v: Vec<i16>) -> AudioBuffer {
        AudioBuffer {
            sample_rate: rate,
            channels,
            samples: Samples::Pcm16(v),
        }
    }

    #[test]
    fn a_sine_of_known_amplitude_gives_the_expected_value() {
        // 0.2 * 255 = 51; 0.5 * 255 = 127.5 -> 128
        let env = peak_envelope(&pcm(24_000, 1, sine(24_000, 0.5, 0.2)));
        assert_eq!(env.len(), 10);
        assert!(env.iter().all(|v| *v == 51), "{env:?}");
        let env = peak_envelope(&pcm(24_000, 1, sine(24_000, 0.5, 0.5)));
        assert!(env.iter().all(|v| (127..=128).contains(v)), "{env:?}");
    }

    #[test]
    fn silence_is_zero_and_clipping_is_full_scale() {
        assert_eq!(peak_envelope(&pcm(24_000, 1, vec![0; 2400])), vec![0, 0]);
        let clipped = peak_envelope(&pcm(24_000, 1, vec![i16::MIN; 1200]));
        assert_eq!(clipped, vec![255]);
        let float = AudioBuffer {
            sample_rate: 24_000,
            channels: 1,
            samples: Samples::Float32(vec![1.7, 0.0]),
        };
        assert_eq!(peak_envelope(&float), vec![255]);
    }

    #[test]
    fn the_last_window_may_be_short_and_the_count_is_ceil_of_the_duration() {
        // 1201 frames at 24 kHz: 1200 per window -> 2 windows, the second has one frame.
        let mut v = vec![0i16; 1201];
        v[1200] = i16::MAX;
        assert_eq!(peak_envelope(&pcm(24_000, 1, v)), vec![0, 255]);
        assert!(peak_envelope(&pcm(24_000, 1, vec![])).is_empty());
        assert_eq!(peak_window_count(0, 24_000), 0);
        assert_eq!(peak_window_count(1200, 24_000), 1);
        assert_eq!(peak_window_count(1201, 24_000), 2);
        // A rate where 50 ms is not a whole number of frames (22 050 Hz: 1102.5).
        let env = peak_envelope(&pcm(22_050, 1, vec![100; 22_050]));
        assert_eq!(env.len() as u64, peak_window_count(22_050, 22_050));
        assert_eq!(env.len(), 20);
    }

    #[test]
    fn all_channels_count_and_a_wav_file_equals_its_buffer() {
        // Left quiet, right loud in the second window.
        let mut v = vec![0i16; 2 * 2400];
        v[2 * 1500 + 1] = 16_384;
        let b = pcm(24_000, 2, v);
        assert_eq!(peak_envelope(&b), vec![0, 128]);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.wav");
        std::fs::write(&path, encode_wav(&b).unwrap()).unwrap();
        assert_eq!(peak_envelope_wav(&path).unwrap(), peak_envelope(&b));
    }

    #[test]
    fn the_same_input_gives_the_same_bytes() {
        let b = pcm(24_000, 1, sine(24_000, 1.234, 0.7));
        assert_eq!(peak_envelope(&b), peak_envelope(&b.clone()));
    }
}
