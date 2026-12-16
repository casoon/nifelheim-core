//! Measurements over speech audio: pauses, phrases, syllable rate, phrase loudness, pitch and
//! syllable rhythm. Pure numerics on 16 kHz mono; no model.
//!
//! The pause, phrase, syllable and loudness measurements follow the speaking-profile script the
//! thresholds were measured with (16 kHz, 10 ms frames, silence 35 dB below the 95th percentile of
//! the frame level). The pitch measurement follows the role comparison of the Fernflure test
//! (32 ms frames, autocorrelation). Values are comparable only with the same method (ADR 0028).

use std::f64::consts::PI;

use nifelheim_audio::{AudioBuffer, AudioError, Samples, resample};

pub const SAMPLE_RATE: usize = 16_000;
const HOP: usize = SAMPLE_RATE / 100;

/// `buffer` as 16 kHz mono float.
pub(crate) fn to_mono_16k(buffer: &AudioBuffer) -> Result<Vec<f32>, AudioError> {
    let r = resample(buffer, SAMPLE_RATE as u32)?;
    let Samples::Float32(v) = r.samples else {
        return Err(AudioError::Invalid("resampler returned no float"));
    };
    let ch = usize::from(r.channels.max(1));
    if ch == 1 {
        return Ok(v);
    }
    Ok(v.chunks_exact(ch)
        .map(|f| f.iter().sum::<f32>() / ch as f32)
        .collect())
}

/// Percentile with linear interpolation (the numpy default).
pub(crate) fn percentile(values: &[f64], q: f64) -> Option<f64> {
    if values.is_empty() {
        return None;
    }
    let mut v = values.to_vec();
    v.sort_by(f64::total_cmp);
    let pos = (v.len() - 1) as f64 * q / 100.0;
    let (lo, hi) = (pos.floor() as usize, pos.ceil() as usize);
    Some(v[lo] + (v[hi] - v[lo]) * (pos - lo as f64))
}

/// Standard deviation over mean (population), `None` for fewer than two values or mean <= 0.
pub(crate) fn variation(values: &[f64]) -> Option<f64> {
    if values.len() < 2 {
        return None;
    }
    let mean = values.iter().sum::<f64>() / values.len() as f64;
    if mean <= 0.0 {
        return None;
    }
    let var = values.iter().map(|v| (v - mean).powi(2)).sum::<f64>() / values.len() as f64;
    Some(var.sqrt() / mean)
}

/// Runs of `true` as half-open ranges.
fn runs(mask: &[bool]) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut start = None;
    for (i, m) in mask.iter().enumerate() {
        match (m, start) {
            (true, None) => start = Some(i),
            (false, Some(s)) => {
                out.push((s, i));
                start = None;
            }
            _ => {}
        }
    }
    if let Some(s) = start {
        out.push((s, mask.len()));
    }
    out
}

/// Moving average of `k` values, centered like numpy's `convolve(.., mode="same")`
/// (zero outside the signal).
fn smooth(v: &[f64], k: usize) -> Vec<f64> {
    let mut pre = vec![0.0; v.len() + 1];
    for (i, x) in v.iter().enumerate() {
        pre[i + 1] = pre[i] + x;
    }
    let off = (k - 1) / 2;
    (0..v.len())
        .map(|i| {
            let hi = (i + off).min(v.len() - 1);
            let lo = (i + off).saturating_sub(k - 1);
            (pre[hi + 1] - pre[lo]) / k as f64
        })
        .collect()
}

/// Pauses, phrases, syllable rate and phrase loudness of one stretch of audio.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Prosody {
    pub minutes: f64,
    /// Lengths of all pauses of at least 80 ms, in ms.
    pub pauses_ms: Vec<f64>,
    /// Syllables per second of each phrase.
    pub rates: Vec<f64>,
    /// Level of each phrase in dB (mean energy).
    pub phrase_db: Vec<f64>,
}

pub(crate) fn analyse(x: &[f32]) -> Option<Prosody> {
    let n = x.len() / HOP;
    if n < 100 {
        return None;
    }
    let energy: Vec<f64> = (0..n)
        .map(|i| {
            x[i * HOP..(i + 1) * HOP]
                .iter()
                .map(|s| f64::from(*s).powi(2))
                .sum::<f64>()
                / HOP as f64
        })
        .collect();
    let db: Vec<f64> = energy.iter().map(|e| 10.0 * (e + 1e-12).log10()).collect();
    let thr = percentile(&db, 95.0)? - 35.0;
    let sil: Vec<bool> = db.iter().map(|d| *d < thr).collect();
    let sil_runs = runs(&sil);
    let pauses_ms = sil_runs
        .iter()
        .filter(|(a, b)| b - a >= 8)
        .map(|(a, b)| ((b - a) * 10) as f64)
        .collect();
    let mut speech: Vec<bool> = sil.iter().map(|s| !s).collect();
    for (a, b) in &sil_runs {
        if b - a < 20 {
            speech[*a..*b].iter_mut().for_each(|s| *s = true);
        }
    }
    let phrases: Vec<(usize, usize)> = runs(&speech)
        .into_iter()
        .filter(|(a, b)| b - a >= 20)
        .collect();

    // Syllable nuclei: peaks of the 2 to 8 Hz level envelope, at least 3 dB prominent.
    let mut peaks: Vec<usize> = Vec::new();
    if n >= 25 {
        let env: Vec<f64> = db.iter().map(|d| d.max(thr - 10.0)).collect();
        let (fast, slow) = (smooth(&env, 6), smooth(&env, 25));
        let band: Vec<f64> = fast.iter().zip(&slow).map(|(a, b)| a - b).collect();
        for i in 1..n - 1 {
            if band[i] > band[i - 1] && band[i] >= band[i + 1] && !sil[i] {
                let (lo, hi) = (i.saturating_sub(25), (i + 26).min(n));
                let left = band[lo..i].iter().copied().fold(f64::INFINITY, f64::min);
                let right = if i + 1 < hi {
                    band[i + 1..hi]
                        .iter()
                        .copied()
                        .fold(f64::INFINITY, f64::min)
                } else {
                    band[i]
                };
                if band[i] - left.max(right) >= 3.0 {
                    match peaks.last_mut() {
                        Some(last) if i - *last < 8 => {
                            if band[i] > band[*last] {
                                *last = i;
                            }
                        }
                        _ => peaks.push(i),
                    }
                }
            }
        }
    }
    let mut rates = Vec::new();
    let mut phrase_db = Vec::new();
    for (a, b) in &phrases {
        let count = peaks.iter().filter(|p| **p >= *a && **p < *b).count();
        rates.push(count as f64 / ((b - a) as f64 / 100.0));
        let mean = energy[*a..*b].iter().sum::<f64>() / (b - a) as f64;
        phrase_db.push(10.0 * (mean + 1e-12).log10());
    }
    Some(Prosody {
        minutes: x.len() as f64 / SAMPLE_RATE as f64 / 60.0,
        pauses_ms,
        rates,
        phrase_db,
    })
}

/// Voiced pitch values in Hz of one segment (role comparison method): 32 ms Hamming frames every
/// 10 ms, the louder 60 % of the frames, every second one, lag of the autocorrelation maximum
/// between 65 and 400 Hz, voiced if it reaches half the zero-lag value.
pub(crate) fn pitch_hz(x: &[f32]) -> Vec<f64> {
    const N: usize = 512;
    if x.len() <= N {
        return Vec::new();
    }
    let window: Vec<f64> = (0..N)
        .map(|k| 0.54 - 0.46 * (2.0 * PI * k as f64 / (N - 1) as f64).cos())
        .collect();
    let count = (x.len() - N).div_ceil(HOP);
    let frames: Vec<Vec<f64>> = (0..count)
        .map(|i| {
            x[i * HOP..i * HOP + N]
                .iter()
                .zip(&window)
                .map(|(s, w)| f64::from(*s) * w)
                .collect()
        })
        .collect();
    let rms: Vec<f64> = frames
        .iter()
        .map(|f| (f.iter().map(|v| v * v).sum::<f64>() / N as f64).sqrt())
        .collect();
    let Some(cut) = percentile(&rms, 40.0) else {
        return Vec::new();
    };
    let (lo, hi) = (SAMPLE_RATE / 400, SAMPLE_RATE / 65);
    frames
        .iter()
        .zip(&rms)
        .filter(|(_, e)| **e > cut)
        .map(|(f, _)| f)
        .step_by(2)
        .filter_map(|f| {
            let zero: f64 = f.iter().map(|v| v * v).sum();
            let mut best = (lo, f64::NEG_INFINITY);
            for lag in lo..hi {
                let ac: f64 = f[..N - lag].iter().zip(&f[lag..]).map(|(a, b)| a * b).sum();
                if ac > best.1 {
                    best = (lag, ac);
                }
            }
            (best.1 > 0.5 * zero).then(|| SAMPLE_RATE as f64 / best.0 as f64)
        })
        .collect()
}

/// Semitone range between the 10th and 90th percentile of `hz` around its median.
pub(crate) fn melody_range(hz: &[f64]) -> Option<f64> {
    let median = percentile(hz, 50.0)?;
    let st: Vec<f64> = hz.iter().map(|f| 12.0 * (f / median).log2()).collect();
    Some(percentile(&st, 90.0)? - percentile(&st, 10.0)?)
}

/// Syllable rhythm of one segment: normalized pairwise variability index of the intervals
/// between syllable nuclei, and the spread of their levels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Rhythm {
    pub npvi: f64,
    pub contrast_db: f64,
}

pub(crate) fn rhythm(x: &[f32]) -> Option<Rhythm> {
    const N: usize = 400;
    const BINS: std::ops::Range<usize> = 8..63; // 320 to 2480 Hz at 40 Hz resolution
    if x.len() <= N + HOP {
        return None;
    }
    let window: Vec<f64> = (0..N)
        .map(|k| 0.5 - 0.5 * (2.0 * PI * k as f64 / (N - 1) as f64).cos())
        .collect();
    let table = |f: fn(f64) -> f64| -> Vec<Vec<f64>> {
        BINS.map(|b| {
            (0..N)
                .map(|k| window[k] * f(2.0 * PI * (b * k) as f64 / N as f64))
                .collect()
        })
        .collect()
    };
    let (cos, sin) = (table(f64::cos), table(|a| -a.sin()));
    let count = (x.len() - N).div_ceil(HOP);
    let raw: Vec<f64> = (0..count)
        .map(|i| {
            let f = &x[i * HOP..i * HOP + N];
            let power: f64 = cos
                .iter()
                .zip(&sin)
                .map(|(c, s)| {
                    let re: f64 = f.iter().zip(c).map(|(v, w)| f64::from(*v) * w).sum();
                    let im: f64 = f.iter().zip(s).map(|(v, w)| f64::from(*v) * w).sum();
                    re * re + im * im
                })
                .sum();
            power.sqrt()
        })
        .collect();
    let db: Vec<f64> = smooth(&raw, 5)
        .iter()
        .map(|e| 20.0 * (e + 1e-9).log10())
        .collect();
    let floor = percentile(&db, 95.0)? - 25.0;
    let mut peaks: Vec<usize> = Vec::new();
    for i in 4..db.len().saturating_sub(5) {
        let top = db[i - 4..i + 5]
            .iter()
            .copied()
            .fold(f64::NEG_INFINITY, f64::max);
        if db[i] > floor && db[i] == top {
            let left = db[i.saturating_sub(12)..i]
                .iter()
                .copied()
                .fold(f64::INFINITY, f64::min);
            let right = db[i + 1..(i + 13).min(db.len())]
                .iter()
                .copied()
                .fold(f64::INFINITY, f64::min);
            if db[i] - left.max(right) >= 3.0 && peaks.last().is_none_or(|l| i - l >= 8) {
                peaks.push(i);
            }
        }
    }
    if peaks.len() < 8 {
        return None;
    }
    let ioi: Vec<f64> = peaks
        .windows(2)
        .map(|w| (w[1] - w[0]) as f64 * 0.01)
        .filter(|d| *d < 0.45)
        .collect();
    if ioi.len() < 6 {
        return None;
    }
    let npvi = 100.0
        * ioi
            .windows(2)
            .map(|w| (w[0] - w[1]).abs() / ((w[0] + w[1]) / 2.0))
            .sum::<f64>()
        / (ioi.len() - 1) as f64;
    let amps: Vec<f64> = peaks.iter().map(|p| db[*p]).collect();
    Some(Rhythm {
        npvi,
        contrast_db: percentile(&amps, 90.0)? - percentile(&amps, 10.0)?,
    })
}

#[cfg(test)]
pub(crate) mod synth {
    //! Synthetic speech-like signals with known pauses and levels.
    use std::f64::consts::PI;

    /// A burst of a 200 Hz tone with a 6 Hz syllable modulation, `ms` long.
    pub fn voiced(ms: usize, amp: f64) -> Vec<f32> {
        voiced_at(ms, amp, 6.0)
    }

    /// As [`voiced`] with `hz` syllables per second.
    pub fn voiced_at(ms: usize, amp: f64, hz: f64) -> Vec<f32> {
        (0..ms * 16)
            .map(|i| {
                let t = i as f64 / 16_000.0;
                let syllable = 0.5 - 0.5 * (2.0 * PI * hz * t).cos();
                let tone = (2.0 * PI * 200.0 * t).sin() + 0.5 * (2.0 * PI * 600.0 * t).sin();
                (amp * (0.15 + 0.85 * syllable) * tone / 1.5) as f32
            })
            .collect()
    }

    pub fn silence(ms: usize) -> Vec<f32> {
        vec![0.0; ms * 16]
    }

    /// `n` bursts of `burst_ms` separated by the gaps in `gaps_ms` (cycled).
    pub fn speech(n: usize, burst_ms: usize, gaps_ms: &[usize], amp: f64) -> Vec<f32> {
        let mut out = Vec::new();
        for i in 0..n {
            out.extend(voiced(burst_ms, amp));
            out.extend(silence(gaps_ms[i % gaps_ms.len()]));
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn percentile_interpolates_like_numpy() {
        let v = [1.0, 2.0, 3.0, 4.0];
        assert_eq!(percentile(&v, 50.0), Some(2.5));
        assert_eq!(percentile(&v, 0.0), Some(1.0));
        assert_eq!(percentile(&v, 100.0), Some(4.0));
        assert!((percentile(&v, 90.0).unwrap() - 3.7).abs() < 1e-12);
        assert_eq!(percentile(&[], 50.0), None);
    }

    #[test]
    fn smooth_is_centered_and_zero_padded() {
        assert_eq!(
            smooth(&[0.0, 0.0, 3.0, 0.0, 0.0], 3),
            vec![0.0, 1.0, 1.0, 1.0, 0.0]
        );
        // Even kernel: numpy puts the extra tap on the earlier side.
        let s = smooth(&[4.0, 0.0, 0.0, 0.0], 2);
        assert_eq!(s, vec![2.0, 2.0, 0.0, 0.0]);
    }

    #[test]
    fn pauses_are_counted_with_their_length() {
        // Eight bursts of 2 s, gaps 300, 800, 1200 ms cycled; the last gap is a trailing pause.
        let x = synth::speech(8, 2000, &[300, 800, 1200], 0.3);
        let p = analyse(&x).unwrap();
        let near = |ms: f64, want: f64| (ms - want).abs() <= 40.0;
        assert_eq!(p.pauses_ms.len(), 8);
        assert!(near(p.pauses_ms[0], 300.0), "{:?}", p.pauses_ms);
        assert!(near(p.pauses_ms[2], 1200.0), "{:?}", p.pauses_ms);
        let long = p.pauses_ms.iter().filter(|m| **m >= 700.0).count();
        assert_eq!(long, 5, "{:?}", p.pauses_ms);
        assert!(p.minutes > 0.3);
    }

    #[test]
    fn syllable_rate_follows_the_modulation() {
        let x = synth::speech(10, 2000, &[400], 0.3);
        let p = analyse(&x).unwrap();
        assert!(!p.rates.is_empty());
        for r in &p.rates {
            assert!((4.5..7.5).contains(r), "rate {r}");
        }
    }

    #[test]
    fn phrase_levels_show_the_level_difference() {
        let mut x = Vec::new();
        for amp in [0.4, 0.1, 0.4, 0.1, 0.4, 0.1] {
            x.extend(synth::voiced(2000, amp));
            x.extend(synth::silence(500));
        }
        let p = analyse(&x).unwrap();
        assert_eq!(p.phrase_db.len(), 6);
        let max = p.phrase_db.iter().copied().fold(f64::MIN, f64::max);
        let min = p.phrase_db.iter().copied().fold(f64::MAX, f64::min);
        assert!((max - min - 12.04).abs() < 0.5, "{}", max - min);
    }

    #[test]
    fn pitch_is_found_and_the_melody_range_is_measured() {
        // A steady 200 Hz tone has no melody; a tone that glides over an octave has 12 semitones
        // between its extremes, about 9.6 between the 10th and 90th percentile.
        let tone = |f0: f64, f1: f64| -> Vec<f32> {
            let n = 16_000 * 4;
            let mut phase = 0.0;
            (0..n)
                .map(|i| {
                    let f = f0 + (f1 - f0) * i as f64 / n as f64;
                    phase += 2.0 * PI * f / 16_000.0;
                    let t = i as f64 / 16_000.0;
                    (0.3 * (0.9 + 0.1 * (t * 3.0).sin()) * phase.sin()) as f32
                })
                .collect()
        };
        let steady = pitch_hz(&tone(200.0, 200.0));
        assert!(steady.len() > 100);
        assert!(melody_range(&steady).unwrap() < 0.8);
        let glide = pitch_hz(&tone(150.0, 300.0));
        let r = melody_range(&glide).unwrap();
        assert!((8.0..11.0).contains(&r), "{r}");
        assert!(pitch_hz(&synth::silence(2000)).is_empty());
    }

    #[test]
    fn rhythm_of_even_syllables_is_low() {
        let x = synth::speech(1, 6000, &[0], 0.3);
        let r = rhythm(&x).unwrap();
        assert!(r.npvi < 25.0, "{}", r.npvi);
        assert!(rhythm(&synth::silence(3000)).is_none());
    }
}
