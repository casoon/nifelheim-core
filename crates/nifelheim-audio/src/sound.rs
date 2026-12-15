//! Per-role sound settings and peak limiting for the montage (ADR 0027), pure Rust.
//!
//! Filters are RBJ Audio EQ Cookbook biquads in `f64` (Direct Form I, state starting at zero),
//! the limiter is a look-ahead peak limiter with exponential release. Both are pure functions
//! of their input: the same buffer and settings give the same samples bit by bit. Only the
//! tempo change needs FFmpeg (through [`crate::time_stretch`]).

use serde::{Deserialize, Serialize};

use crate::{AudioBuffer, AudioError, Samples, montage::to_f32, time_stretch};

const HIGH_PASS_RANGE: (f64, f64) = (40.0, 150.0);
const LOW_SHELF_RANGE: (f64, f64) = (-10.0, 0.0);
const MUD_RANGE: (f64, f64) = (-8.0, 0.0);
const AIR_RANGE: (f64, f64) = (0.0, 8.0);
const TEMPO_RANGE: (f64, f64) = (0.85, 1.25);

const LOW_SHELF_HZ: f64 = 220.0;
const MUD_HZ: f64 = 500.0;
const AIR_HZ: f64 = 3200.0;
const SHELF_Q: f64 = 0.7;
const MUD_Q: f64 = 1.2;

/// Filters above this share of the sample rate are skipped.
const MAX_FREQ_SHARE: f64 = 0.45;

const LOOK_AHEAD_MS: f64 = 5.0;
const RELEASE_MS: f64 = 80.0;
/// Remaining gain reduction below which the release snaps back to unity gain.
const RELEASE_SNAP: f64 = 1e-7;
/// A frame counts as limited below this gain (−0.01 dB); the inaudible end of the release
/// is not counted.
const LIMITED_BELOW: f64 = 0.998_85;

/// Per-role sound settings applied at assembly (ADR 0027). Every field is optional; an absent
/// field means no processing.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RoleSound {
    /// 40 to 150 Hz, 2nd-order Butterworth high-pass.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub high_pass_hz: Option<f64>,
    /// -10 to 0 dB, low shelf at 220 Hz (Q 0.7).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub low_shelf_db: Option<f64>,
    /// -8 to 0 dB, peaking cut at 500 Hz (Q 1.2).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mud_db: Option<f64>,
    /// 0 to 8 dB, high shelf at 3.2 kHz (Q 0.7).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub air_db: Option<f64>,
    /// 0.85 to 1.25, speed without pitch change.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tempo: Option<f64>,
}

fn in_range(v: f64, (lo, hi): (f64, f64)) -> bool {
    (lo..=hi).contains(&v)
}

fn check(v: Option<f64>, range: (f64, f64), name: &'static str) -> Result<(), AudioError> {
    match v {
        Some(v) if !in_range(v, range) => Err(AudioError::Invalid(name)),
        _ => Ok(()),
    }
}

impl RoleSound {
    /// No field set, or every set field is neutral (0 dB, tempo 1.0).
    pub fn is_neutral(&self) -> bool {
        self.high_pass_hz.is_none_or(|v| v == 0.0)
            && self.low_shelf_db.is_none_or(|v| v == 0.0)
            && self.mud_db.is_none_or(|v| v == 0.0)
            && self.air_db.is_none_or(|v| v == 0.0)
            && self.tempo.is_none_or(|v| v == 1.0)
    }

    /// Rejects NaN, infinite and out-of-range values; the error names the field.
    pub fn validate(&self) -> Result<(), AudioError> {
        if self.high_pass_hz != Some(0.0) {
            check(self.high_pass_hz, HIGH_PASS_RANGE, "highPassHz")?;
        }
        check(self.low_shelf_db, LOW_SHELF_RANGE, "lowShelfDb")?;
        check(self.mud_db, MUD_RANGE, "mudDb")?;
        check(self.air_db, AIR_RANGE, "airDb")?;
        check(self.tempo, TEMPO_RANGE, "tempo")
    }

    /// Field-wise merge: a field set in `over` replaces the field of `self`.
    pub fn merged(&self, over: &RoleSound) -> RoleSound {
        RoleSound {
            high_pass_hz: over.high_pass_hz.or(self.high_pass_hz),
            low_shelf_db: over.low_shelf_db.or(self.low_shelf_db),
            mud_db: over.mud_db.or(self.mud_db),
            air_db: over.air_db.or(self.air_db),
            tempo: over.tempo.or(self.tempo),
        }
    }
}

/// Normalized biquad coefficients (a0 = 1).
#[derive(Debug, Clone, Copy)]
struct Biquad {
    b0: f64,
    b1: f64,
    b2: f64,
    a1: f64,
    a2: f64,
}

impl Biquad {
    fn normalized(b: [f64; 3], a: [f64; 3]) -> Self {
        Self {
            b0: b[0] / a[0],
            b1: b[1] / a[0],
            b2: b[2] / a[0],
            a1: a[1] / a[0],
            a2: a[2] / a[0],
        }
    }

    fn high_pass(rate: f64, hz: f64) -> Self {
        let w0 = std::f64::consts::TAU * hz / rate;
        let (sin, cos) = w0.sin_cos();
        let alpha = sin / std::f64::consts::SQRT_2;
        let b0 = (1.0 + cos) / 2.0;
        Self::normalized(
            [b0, -(1.0 + cos), b0],
            [1.0 + alpha, -2.0 * cos, 1.0 - alpha],
        )
    }

    fn peaking(rate: f64, hz: f64, db: f64, q: f64) -> Self {
        let a = 10f64.powf(db / 40.0);
        let w0 = std::f64::consts::TAU * hz / rate;
        let (sin, cos) = w0.sin_cos();
        let alpha = sin / (2.0 * q);
        Self::normalized(
            [1.0 + alpha * a, -2.0 * cos, 1.0 - alpha * a],
            [1.0 + alpha / a, -2.0 * cos, 1.0 - alpha / a],
        )
    }

    fn low_shelf(rate: f64, hz: f64, db: f64, q: f64) -> Self {
        let a = 10f64.powf(db / 40.0);
        let w0 = std::f64::consts::TAU * hz / rate;
        let (sin, cos) = w0.sin_cos();
        let t = 2.0 * a.sqrt() * (sin / (2.0 * q));
        Self::normalized(
            [
                a * ((a + 1.0) - (a - 1.0) * cos + t),
                2.0 * a * ((a - 1.0) - (a + 1.0) * cos),
                a * ((a + 1.0) - (a - 1.0) * cos - t),
            ],
            [
                (a + 1.0) + (a - 1.0) * cos + t,
                -2.0 * ((a - 1.0) + (a + 1.0) * cos),
                (a + 1.0) + (a - 1.0) * cos - t,
            ],
        )
    }

    fn high_shelf(rate: f64, hz: f64, db: f64, q: f64) -> Self {
        let a = 10f64.powf(db / 40.0);
        let w0 = std::f64::consts::TAU * hz / rate;
        let (sin, cos) = w0.sin_cos();
        let t = 2.0 * a.sqrt() * (sin / (2.0 * q));
        Self::normalized(
            [
                a * ((a + 1.0) + (a - 1.0) * cos + t),
                -2.0 * a * ((a - 1.0) + (a + 1.0) * cos),
                a * ((a + 1.0) + (a - 1.0) * cos - t),
            ],
            [
                (a + 1.0) - (a - 1.0) * cos + t,
                2.0 * ((a - 1.0) - (a + 1.0) * cos),
                (a + 1.0) - (a - 1.0) * cos - t,
            ],
        )
    }

    /// Runs the filter over one channel of interleaved data (Direct Form I, zero state).
    fn run(&self, data: &mut [f64], channel: usize, channels: usize) {
        let (mut x1, mut x2, mut y1, mut y2) = (0.0, 0.0, 0.0, 0.0);
        for s in data.iter_mut().skip(channel).step_by(channels) {
            let x0 = *s;
            let y0 = self.b0 * x0 + self.b1 * x1 + self.b2 * x2 - self.a1 * y1 - self.a2 * y2;
            x2 = x1;
            x1 = x0;
            y2 = y1;
            y1 = y0;
            *s = y0;
        }
    }
}

/// The active filter chain in processing order for `sound` at `rate`.
fn filter_chain(sound: &RoleSound, rate: u32) -> Vec<Biquad> {
    let rate = f64::from(rate);
    let usable = |hz: f64| hz < MAX_FREQ_SHARE * rate;
    let mut chain = Vec::new();
    if let Some(hz) = sound.high_pass_hz.filter(|hz| *hz > 0.0 && usable(*hz)) {
        chain.push(Biquad::high_pass(rate, hz));
    }
    if let Some(db) = sound
        .low_shelf_db
        .filter(|db| *db != 0.0 && usable(LOW_SHELF_HZ))
    {
        chain.push(Biquad::low_shelf(rate, LOW_SHELF_HZ, db, SHELF_Q));
    }
    if let Some(db) = sound.mud_db.filter(|db| *db != 0.0 && usable(MUD_HZ)) {
        chain.push(Biquad::peaking(rate, MUD_HZ, db, MUD_Q));
    }
    if let Some(db) = sound.air_db.filter(|db| *db != 0.0 && usable(AIR_HZ)) {
        chain.push(Biquad::high_shelf(rate, AIR_HZ, db, SHELF_Q));
    }
    chain
}

/// Applies the tempo and then the filters (high-pass, low shelf, mud, air). The tempo runs
/// first, on the take as delivered, because FFmpeg stretches in 16 bit: a filter boost before
/// it could clip. Returns Float32 samples at the input rate and channels; neutral settings
/// return the input unchanged.
pub fn apply_sound(buffer: &AudioBuffer, sound: &RoleSound) -> Result<AudioBuffer, AudioError> {
    sound.validate()?;
    if sound.is_neutral() {
        return Ok(buffer.clone());
    }
    buffer.validate()?;
    let stretched;
    let buffer = match sound.tempo.filter(|t| *t != 1.0) {
        Some(tempo) => {
            stretched = time_stretch(buffer, (tempo * 1000.0).round() as u32)?;
            &stretched
        }
        None => buffer,
    };
    let chain = filter_chain(sound, buffer.sample_rate);
    let mut out = if chain.is_empty() {
        buffer.clone()
    } else {
        let channels = usize::from(buffer.channels);
        let mut data: Vec<f64> = to_f32(&buffer.samples).into_iter().map(f64::from).collect();
        for filter in &chain {
            for channel in 0..channels {
                filter.run(&mut data, channel, channels);
            }
        }
        AudioBuffer {
            sample_rate: buffer.sample_rate,
            channels: buffer.channels,
            samples: Samples::Float32(data.into_iter().map(|v| v as f32).collect()),
        }
    };
    if matches!(out.samples, Samples::Pcm16(_)) {
        out.samples = Samples::Float32(to_f32(&out.samples));
    }
    Ok(out)
}

/// Statistics of [`limit_peaks`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LimitStats {
    /// Frames where the limiter gain was below 1.
    pub limited_frames: u64,
}

/// Applies `gain_db` and a look-ahead peak limiter so that no output sample exceeds
/// `ceiling_dbfs`. Look-ahead 5 ms (also the attack: the gain ramps down linearly over the
/// window before a peak), release 80 ms (exponential). The gain is linked across channels.
/// The output has the length of the input and no added latency; it is Float32.
///
/// The release snaps back to unity once the remaining reduction is below 1e-7, so quiet
/// material far from a peak gets exactly `gain_db`.
pub fn limit_peaks(
    buffer: &AudioBuffer,
    gain_db: f64,
    ceiling_dbfs: f64,
) -> (AudioBuffer, LimitStats) {
    let channels = usize::from(buffer.channels.max(1));
    let gain = 10f64.powf(gain_db / 20.0);
    let ceiling = 10f64.powf(ceiling_dbfs / 20.0);
    let mut data: Vec<f64> = to_f32(&buffer.samples)
        .into_iter()
        .map(|v| f64::from(v) * gain)
        .collect();
    let frames = data.len() / channels;
    let rate = f64::from(buffer.sample_rate);
    let look_ahead = ((LOOK_AHEAD_MS / 1000.0 * rate).round() as usize).max(1);
    let release = (-1.0 / (RELEASE_MS / 1000.0 * rate)).exp();

    // Highest gain allowed at each frame so that every peak in the look-ahead window is met:
    // before a peak at `k` the allowance falls linearly from 1 (at k - look_ahead) to the
    // gain the peak needs (at k).
    let mut allowed = vec![1.0f64; frames];
    for (k, frame) in data.chunks_exact(channels).enumerate() {
        let peak = frame.iter().fold(0.0f64, |m, v| m.max(v.abs()));
        if peak > ceiling {
            let need = ceiling / peak;
            let first = k.saturating_sub(look_ahead);
            for (n, slot) in allowed.iter_mut().enumerate().take(k + 1).skip(first) {
                let progress = (n + look_ahead - k) as f64 / look_ahead as f64;
                let limit = 1.0 - (1.0 - need) * progress;
                if limit < *slot {
                    *slot = limit;
                }
            }
        }
    }

    let mut stats = LimitStats::default();
    let mut applied = 1.0f64;
    for (frame, allowed) in data.chunks_exact_mut(channels).zip(&allowed) {
        let reduction = (1.0 - applied) * release;
        let released = if reduction < RELEASE_SNAP {
            1.0
        } else {
            1.0 - reduction
        };
        applied = released.min(*allowed);
        if applied < LIMITED_BELOW {
            stats.limited_frames += 1;
        }
        if applied < 1.0 {
            for v in frame {
                *v *= applied;
            }
        }
    }

    let limited = AudioBuffer {
        sample_rate: buffer.sample_rate,
        channels: buffer.channels,
        samples: Samples::Float32(data.into_iter().map(|v| v as f32).collect()),
    };
    (limited, stats)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::encoder_available;

    fn sine(rate: u32, hz: f64, amp: f64, seconds: f64) -> Vec<f32> {
        (0..(f64::from(rate) * seconds) as usize)
            .map(|i| (amp * (std::f64::consts::TAU * hz * i as f64 / f64::from(rate)).sin()) as f32)
            .collect()
    }

    fn mono(samples: Vec<f32>) -> AudioBuffer {
        AudioBuffer {
            sample_rate: 48_000,
            channels: 1,
            samples: Samples::Float32(samples),
        }
    }

    fn floats(b: &AudioBuffer) -> &[f32] {
        match &b.samples {
            Samples::Float32(v) => v,
            Samples::Pcm16(_) => panic!("expected float"),
        }
    }

    fn rms_second_half(v: &[f32]) -> f64 {
        let half = &v[v.len() / 2..];
        (half.iter().map(|s| f64::from(*s).powi(2)).sum::<f64>() / half.len() as f64).sqrt()
    }

    /// Gain in dB of `sound` on a steady sine of `hz`.
    fn response_db(sound: &RoleSound, hz: f64) -> f64 {
        let input = mono(sine(48_000, hz, 0.25, 1.0));
        let out = apply_sound(&input, sound).unwrap();
        20.0 * (rms_second_half(floats(&out)) / rms_second_half(floats(&input))).log10()
    }

    #[test]
    fn neutral_is_bit_identical() {
        let pcm = AudioBuffer {
            sample_rate: 24_000,
            channels: 2,
            samples: Samples::Pcm16(vec![0, 1, -1, i16::MAX, i16::MIN, 1234]),
        };
        let float = mono(sine(48_000, 300.0, 0.5, 0.1));
        let zeros = RoleSound {
            low_shelf_db: Some(0.0),
            mud_db: Some(0.0),
            air_db: Some(0.0),
            tempo: Some(1.0),
            ..RoleSound::default()
        };
        for sound in [RoleSound::default(), zeros] {
            assert!(sound.is_neutral());
            assert_eq!(apply_sound(&pcm, &sound).unwrap(), pcm);
            assert_eq!(apply_sound(&float, &sound).unwrap(), float);
        }
        assert!(
            !RoleSound {
                high_pass_hz: Some(80.0),
                ..RoleSound::default()
            }
            .is_neutral()
        );
    }

    #[test]
    fn validate_ranges_and_field_names() {
        type Set = fn(&mut RoleSound, f64);
        let fields: [(&str, Set, f64, f64); 5] = [
            ("highPassHz", |s, v| s.high_pass_hz = Some(v), 40.0, 150.0),
            ("lowShelfDb", |s, v| s.low_shelf_db = Some(v), -10.0, 0.0),
            ("mudDb", |s, v| s.mud_db = Some(v), -8.0, 0.0),
            ("airDb", |s, v| s.air_db = Some(v), 0.0, 8.0),
            ("tempo", |s, v| s.tempo = Some(v), 0.85, 1.25),
        ];
        for (name, set, lo, hi) in fields {
            for ok in [lo, hi] {
                let mut s = RoleSound::default();
                set(&mut s, ok);
                assert!(s.validate().is_ok(), "{name} {ok}");
            }
            for bad in [
                lo - 0.01,
                hi + 0.01,
                f64::NAN,
                f64::INFINITY,
                f64::NEG_INFINITY,
            ] {
                let mut s = RoleSound::default();
                set(&mut s, bad);
                assert!(
                    matches!(s.validate(), Err(AudioError::Invalid(n)) if n == name),
                    "{name} {bad}"
                );
            }
        }
        assert!(RoleSound::default().validate().is_ok());
    }

    #[test]
    fn merged_overrides_field_wise() {
        let base = RoleSound {
            high_pass_hz: Some(80.0),
            mud_db: Some(-3.0),
            tempo: Some(1.1),
            ..RoleSound::default()
        };
        let over = RoleSound {
            mud_db: Some(-5.0),
            air_db: Some(2.0),
            ..RoleSound::default()
        };
        assert_eq!(
            base.merged(&over),
            RoleSound {
                high_pass_hz: Some(80.0),
                low_shelf_db: None,
                mud_db: Some(-5.0),
                air_db: Some(2.0),
                tempo: Some(1.1),
            }
        );
        assert_eq!(base.merged(&RoleSound::default()), base);
    }

    #[test]
    fn serde_is_camel_case_and_strict() {
        assert_eq!(serde_json::to_string(&RoleSound::default()).unwrap(), "{}");
        let s = RoleSound {
            high_pass_hz: Some(80.0),
            low_shelf_db: Some(-4.0),
            mud_db: Some(-2.5),
            air_db: Some(3.0),
            tempo: Some(1.1),
        };
        let json = serde_json::to_string(&s).unwrap();
        assert!(json.contains("\"highPassHz\":80.0") && json.contains("\"lowShelfDb\""));
        assert_eq!(serde_json::from_str::<RoleSound>(&json).unwrap(), s);
        assert_eq!(
            serde_json::from_str::<RoleSound>("{}").unwrap(),
            RoleSound::default()
        );
        assert!(serde_json::from_str::<RoleSound>(r#"{"bass":1}"#).is_err());
    }

    #[test]
    fn high_pass_response() {
        let s = RoleSound {
            high_pass_hz: Some(100.0),
            ..RoleSound::default()
        };
        assert!((response_db(&s, 100.0) + 3.0).abs() < 0.5);
        assert!(response_db(&s, 1000.0).abs() < 0.5);
        assert!(response_db(&s, 25.0) <= -20.0);
    }

    #[test]
    fn low_shelf_response() {
        let s = RoleSound {
            low_shelf_db: Some(-6.0),
            ..RoleSound::default()
        };
        assert!((response_db(&s, 40.0) + 6.0).abs() < 1.0);
        assert!(response_db(&s, 3000.0).abs() < 0.5);
    }

    #[test]
    fn mud_response() {
        let s = RoleSound {
            mud_db: Some(-6.0),
            ..RoleSound::default()
        };
        assert!((response_db(&s, 500.0) + 6.0).abs() < 0.5);
        assert!(response_db(&s, 5000.0).abs() < 0.5);
        assert!(response_db(&s, 60.0).abs() < 1.0);
    }

    #[test]
    fn air_response() {
        let s = RoleSound {
            air_db: Some(6.0),
            ..RoleSound::default()
        };
        assert!((response_db(&s, 12_000.0) - 6.0).abs() < 1.0);
        assert!(response_db(&s, 200.0).abs() < 0.5);
    }

    #[test]
    fn stereo_channels_are_processed_identically() {
        let one = sine(48_000, 440.0, 0.3, 0.2);
        let stereo = AudioBuffer {
            sample_rate: 48_000,
            channels: 2,
            samples: Samples::Float32(one.iter().flat_map(|s| [*s, *s]).collect()),
        };
        let sound = RoleSound {
            high_pass_hz: Some(90.0),
            low_shelf_db: Some(-3.0),
            mud_db: Some(-2.0),
            air_db: Some(2.0),
            tempo: None,
        };
        let out = apply_sound(&stereo, &sound).unwrap();
        let v = floats(&out);
        assert_eq!(v.len(), one.len() * 2);
        assert!(v.chunks(2).all(|f| f[0] == f[1]));
        let reference = apply_sound(&mono(one), &sound).unwrap();
        assert!(v.chunks(2).zip(floats(&reference)).all(|(f, m)| f[0] == *m));
    }

    #[test]
    fn filters_are_deterministic() {
        let input = mono(sine(48_000, 700.0, 0.4, 0.3));
        let sound = RoleSound {
            high_pass_hz: Some(120.0),
            low_shelf_db: Some(-5.0),
            mud_db: Some(-4.0),
            air_db: Some(5.0),
            tempo: None,
        };
        assert_eq!(
            apply_sound(&input, &sound).unwrap(),
            apply_sound(&input, &sound).unwrap()
        );
    }

    #[test]
    fn out_of_range_sound_is_rejected_by_apply() {
        let input = mono(vec![0.0; 100]);
        let sound = RoleSound {
            air_db: Some(9.0),
            ..RoleSound::default()
        };
        assert!(matches!(
            apply_sound(&input, &sound),
            Err(AudioError::Invalid("airDb"))
        ));
    }

    #[test]
    fn tempo_changes_duration() {
        if !encoder_available() {
            return;
        }
        let input = mono(sine(48_000, 220.0, 0.3, 1.0));
        let sound = RoleSound {
            tempo: Some(1.25),
            ..RoleSound::default()
        };
        let out = apply_sound(&input, &sound).unwrap();
        let seconds = out.frames() as f64 / f64::from(out.sample_rate);
        assert!((seconds - 0.8).abs() < 0.016, "{seconds}");
        assert_eq!(out.sample_rate, 48_000);
    }

    fn lin(db: f64) -> f64 {
        10f64.powf(db / 20.0)
    }

    #[test]
    fn limiter_holds_ceiling_and_keeps_quiet_gain() {
        let rate = 48_000usize;
        let mut v = sine(48_000, 200.0, 0.1, 6.0);
        for (i, s) in v.iter_mut().enumerate().skip(rate).take(100) {
            *s = if i % 2 == 0 { 1.0 } else { -1.0 };
        }
        let input = mono(v.clone());
        let (out, stats) = limit_peaks(&input, 6.0, -1.5);
        let out = floats(&out);
        assert_eq!(out.len(), v.len());
        assert!(stats.limited_frames > 0);
        let ceiling = lin(-1.5) + 1e-6;
        assert!(out.iter().all(|s| f64::from(s.abs()) <= ceiling));
        // Far from the burst the gain is exactly +6 dB; the release snaps to unity after ~1.3 s.
        let g = lin(6.0);
        for i in (rate * 3)..v.len() {
            let want = f64::from(v[i]) * g;
            assert!(
                (f64::from(out[i]) - want).abs() <= 1e-6 * want.abs().max(1e-3),
                "frame {i}"
            );
        }
        // Material before the look-ahead window is untouched.
        for i in 0..(rate - 300) {
            assert_eq!(f64::from(out[i]), f64::from((f64::from(v[i]) * g) as f32));
        }
        assert_eq!(
            limit_peaks(&input, 6.0, -1.5).0,
            limit_peaks(&input, 6.0, -1.5).0
        );
    }

    #[test]
    fn limiter_without_peaks_is_plain_gain() {
        let v = sine(48_000, 200.0, 0.1, 0.5);
        let (out, stats) = limit_peaks(&mono(v.clone()), 6.0, -1.5);
        assert_eq!(stats.limited_frames, 0);
        let g = lin(6.0);
        let want: Vec<f32> = v.iter().map(|s| (f64::from(*s) * g) as f32).collect();
        assert_eq!(floats(&out), want.as_slice());
    }

    #[test]
    fn limiter_links_stereo_channels() {
        let mut data = vec![0.1f32; 4800 * 2];
        data[2400 * 2] = 1.0;
        let input = AudioBuffer {
            sample_rate: 48_000,
            channels: 2,
            samples: Samples::Float32(data),
        };
        let (out, stats) = limit_peaks(&input, 0.0, -6.0);
        let v = floats(&out);
        assert!(stats.limited_frames > 0);
        assert!(f64::from(v[2400 * 2]) <= lin(-6.0) + 1e-6);
        // The quiet channel is reduced by the same gain as the loud one in that frame.
        let ratio = f64::from(v[2400 * 2 + 1]) / 0.1;
        assert!((ratio - lin(-6.0)).abs() < 1e-6);
    }

    #[test]
    fn high_pass_zero_switches_it_off() {
        let off = RoleSound {
            high_pass_hz: Some(0.0),
            ..RoleSound::default()
        };
        assert!(off.validate().is_ok());
        assert!(off.is_neutral());
        let voice = RoleSound {
            high_pass_hz: Some(90.0),
            ..RoleSound::default()
        };
        assert!(voice.merged(&off).is_neutral());
        for bad in [10.0, 39.9] {
            let s = RoleSound {
                high_pass_hz: Some(bad),
                ..RoleSound::default()
            };
            assert!(s.validate().is_err());
        }
    }
}
