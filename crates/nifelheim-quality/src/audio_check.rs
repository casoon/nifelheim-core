//! Audio checks after rendering (`A-01` to `A-06`, `B-01` to `B-03`, `R-01` to `R-03`): chapters
//! are fed one at a time, so a book never has to be in memory twice. `E-01`/`E-02` are not
//! implemented (ADR 0028) and reported as skipped.

use std::collections::BTreeMap;

use nifelheim_audio::{AudioBuffer, AudioError, LoudnessMeter, LoudnessTarget, plan_gain};
use serde::{Deserialize, Serialize};

use crate::{
    check::{CheckFinding, Skipped, round},
    profile::{CheckProfile, CheckSeverity, Rule, judge_below},
    prosody::{self, SAMPLE_RATE, melody_range, percentile, variation},
};

/// A stretch of a chapter that one role speaks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Span {
    pub role: String,
    pub segment: String,
    /// First frame in the chapter audio (at its own sample rate).
    pub start_frame: u64,
    /// One past the last frame.
    pub end_frame: u64,
    /// Words of the spoken text (the count only).
    pub words: u32,
}

/// Measured values of one chapter (or file).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ScopeMeasure {
    pub scope: String,
    pub seconds: f64,
    /// Whether the statistics were evaluated; a scope under the minimum length is not.
    pub evaluated: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub long_pauses_per_min: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mid_pauses_per_min: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pause_variation: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub very_long_pause_share: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tempo_variation: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub syllables_per_s: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub loudness_range_lu: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub level_spread_db: Option<f64>,
}

/// Measured values of one role over the whole book.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RoleMeasure {
    pub role: String,
    pub seconds: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub words_per_minute: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub melody_semitones: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rhythm_npvi: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub syllable_contrast_db: Option<f64>,
}

/// Loudness of the book as the check judged it.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct BookMeasure {
    pub integrated_lufs: Option<f64>,
    pub true_peak_dbtp: Option<f64>,
    /// What the values are after the planned master gain (`mastered`), or as they are.
    pub mastered: bool,
    pub result_lufs: Option<f64>,
    pub result_true_peak_dbtp: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AudioReport {
    pub scopes: Vec<ScopeMeasure>,
    pub roles: Vec<RoleMeasure>,
    pub book: Option<BookMeasure>,
    pub findings: Vec<CheckFinding>,
    pub skipped: Vec<Skipped>,
}

#[derive(Default)]
struct RoleAcc {
    seconds: f64,
    words: u64,
    pitch: Vec<f64>,
    npvi: Vec<f64>,
    contrast: Vec<f64>,
}

/// The audio checks of one book, fed chapter by chapter.
pub struct AudioCheck<'p> {
    profile: &'p CheckProfile,
    target: LoudnessTarget,
    mastered: bool,
    meter: Option<LoudnessMeter>,
    scopes: Vec<ScopeMeasure>,
    roles: BTreeMap<String, RoleAcc>,
    findings: Vec<CheckFinding>,
    skipped: Vec<Skipped>,
}

fn nearest(value: f64, lo: f64, hi: f64) -> f64 {
    if value < lo { lo } else { hi }
}

impl<'p> AudioCheck<'p> {
    /// `target` is the loudness the master is judged against. With `mastered` the check judges the
    /// book as it will be after the master gain for `target` (export); without, as it is (a file).
    pub fn new(profile: &'p CheckProfile, target: LoudnessTarget, mastered: bool) -> Self {
        Self {
            profile,
            target,
            mastered,
            meter: None,
            scopes: Vec::new(),
            roles: BTreeMap::new(),
            findings: Vec::new(),
            skipped: Vec::new(),
        }
    }

    /// The loudness target the profile's `B-03` names.
    pub fn profile_target(profile: &CheckProfile) -> LoudnessTarget {
        let rule = profile.rule("B-03");
        let p = |k: &str, d: f64| rule.map_or(d, |r| r.param(k));
        LoudnessTarget {
            integrated_lufs: p("target_lufs", -18.9),
            true_peak_ceiling_dbtp: p("true_peak_dbtp", -1.0),
            tolerance_lu: p("tolerance_lu", 0.5),
        }
    }

    /// Measures one chapter. `spans` are the stretches the roles speak (may be empty).
    pub fn add_scope(
        &mut self,
        scope: &str,
        audio: &AudioBuffer,
        spans: &[Span],
    ) -> Result<(), AudioError> {
        let x = prosody::to_mono_16k(audio)?;
        let seconds = x.len() as f64 / SAMPLE_RATE as f64;
        if self.meter.is_none() {
            self.meter = Some(LoudnessMeter::new(audio.sample_rate, audio.channels)?);
        }
        if let Some(m) = self.meter.as_mut() {
            m.add(audio)?;
        }
        let evaluated = seconds >= self.profile.measure.min_scope_seconds;
        let mut m = ScopeMeasure {
            scope: scope.to_owned(),
            seconds: round(seconds),
            evaluated,
            long_pauses_per_min: None,
            mid_pauses_per_min: None,
            pause_variation: None,
            very_long_pause_share: None,
            tempo_variation: None,
            syllables_per_s: None,
            loudness_range_lu: None,
            level_spread_db: None,
        };
        if evaluated {
            self.evaluate(scope, audio, &x, &mut m)?;
        } else {
            self.skipped.push(Skipped::new(
                &[
                    "A-01", "A-02", "A-03", "A-04", "A-05", "A-06", "B-01", "B-02",
                ],
                Some(scope),
                "scope_too_short",
            ));
        }
        self.scopes.push(m);
        self.add_roles(audio, &x, spans);
        Ok(())
    }

    fn push(&mut self, id: &str, rule: &Rule, sev: CheckSeverity, scope: &str, v: f64, l: f64) {
        self.findings
            .push(CheckFinding::new(id, rule, sev, format!("chapter:{scope}")).measured(v, l));
    }

    fn evaluate(
        &mut self,
        scope: &str,
        audio: &AudioBuffer,
        x: &[f32],
        m: &mut ScopeMeasure,
    ) -> Result<(), AudioError> {
        let profile = self.profile;
        let Some(p) = prosody::analyse(x) else {
            self.skipped
                .push(Skipped::new(&["A-01"], Some(scope), "no_speech"));
            return Ok(());
        };
        let count_from = |min: f64| p.pauses_ms.iter().filter(|d| **d >= min).count();
        let per_min = |min: f64| count_from(min) as f64 / p.minutes;
        let judged = |this: &mut Self, id: &str, value: f64| {
            if let Some(rule) = profile.rule(id)
                && let Some((sev, limit)) = judge_below(rule, value)
            {
                this.push(id, rule, sev, scope, value, limit);
            }
        };
        if let Some(r) = profile.rule("A-01") {
            let v = per_min(r.param("min_pause_ms"));
            m.long_pauses_per_min = Some(round(v));
            judged(self, "A-01", v);
        }
        if let Some(r) = profile.rule("A-02") {
            let v = per_min(r.param("min_pause_ms"));
            m.mid_pauses_per_min = Some(round(v));
            judged(self, "A-02", v);
        }
        if let Some(r) = profile.rule("A-03") {
            let long: Vec<f64> = p
                .pauses_ms
                .iter()
                .copied()
                .filter(|d| *d >= r.param("min_pause_ms"))
                .collect();
            match variation(&long) {
                Some(v) => {
                    m.pause_variation = Some(round(v));
                    judged(self, "A-03", v);
                }
                None => self
                    .skipped
                    .push(Skipped::new(&["A-03"], Some(scope), "too_few_pauses")),
            }
        }
        if let Some(r) = profile.rule("A-04") {
            if p.pauses_ms.is_empty() {
                self.skipped
                    .push(Skipped::new(&["A-04"], Some(scope), "too_few_pauses"));
            } else {
                let v = count_from(r.param("min_pause_ms")) as f64 / p.pauses_ms.len() as f64;
                m.very_long_pause_share = Some(round(v));
                judged(self, "A-04", v);
            }
        }
        if profile.rule("A-05").is_some() {
            match variation(&p.rates) {
                Some(v) => {
                    m.tempo_variation = Some(round(v));
                    judged(self, "A-05", v);
                }
                None => self
                    .skipped
                    .push(Skipped::new(&["A-05"], Some(scope), "too_few_phrases")),
            }
        }
        let median_rate = percentile(&p.rates, 50.0);
        m.syllables_per_s = median_rate.map(round);
        if let (Some(r), Some(rate)) = (profile.rule("A-06"), median_rate) {
            let (lo, hi) = (
                r.param("min") * (1.0 - r.param("margin")),
                r.param("max") * (1.0 + r.param("margin")),
            );
            if rate < lo || rate > hi {
                let sev = r.severity.unwrap_or(CheckSeverity::Warning);
                self.push("A-06", r, sev, scope, rate, nearest(rate, lo, hi));
            }
        }
        let loudness = {
            let mut meter = LoudnessMeter::new(audio.sample_rate, audio.channels)?;
            meter.add(audio)?;
            meter.finish()
        };
        if profile.rule("B-01").is_some() {
            match loudness.range_lu {
                Some(v) => {
                    m.loudness_range_lu = Some(round(v));
                    judged(self, "B-01", v);
                }
                None => {
                    self.skipped
                        .push(Skipped::new(&["B-01"], Some(scope), "no_loudness_range"))
                }
            }
        }
        if profile.rule("B-02").is_some() {
            let mut sorted = p.phrase_db.clone();
            sorted.sort_by(f64::total_cmp);
            if sorted.is_empty() {
                self.skipped
                    .push(Skipped::new(&["B-02"], Some(scope), "too_few_phrases"));
            } else {
                let k = (sorted.len() / 10).max(1);
                let mean = |s: &[f64]| s.iter().sum::<f64>() / s.len() as f64;
                let spread = mean(&sorted[sorted.len() - k..]) - mean(&sorted[..k]);
                m.level_spread_db = Some(round(spread));
                judged(self, "B-02", spread);
            }
        }
        Ok(())
    }

    fn add_roles(&mut self, audio: &AudioBuffer, x: &[f32], spans: &[Span]) {
        let want_pitch = self.profile.rule("R-01").is_some();
        let want_rhythm = self.profile.rule("R-02").is_some();
        let rate = u64::from(audio.sample_rate);
        for s in spans {
            let to16 = |f: u64| (f * SAMPLE_RATE as u64 / rate) as usize;
            let (a, b) = (
                to16(s.start_frame).min(x.len()),
                to16(s.end_frame).min(x.len()),
            );
            let acc = self.roles.entry(s.role.clone()).or_default();
            acc.seconds += (s.end_frame - s.start_frame) as f64 / rate as f64;
            acc.words += u64::from(s.words);
            if a >= b {
                continue;
            }
            if want_pitch {
                acc.pitch.extend(prosody::pitch_hz(&x[a..b]));
            }
            if want_rhythm && let Some(r) = prosody::rhythm(&x[a..b]) {
                acc.npvi.push(r.npvi);
                acc.contrast.push(r.contrast_db);
            }
        }
    }

    /// Judges the book as a whole and returns everything measured.
    pub fn finish(mut self) -> AudioReport {
        let profile = self.profile;
        let mut roles = Vec::new();
        let mut rhythm: Vec<(String, f64, f64)> = Vec::new();
        for (role, acc) in std::mem::take(&mut self.roles) {
            let scope = format!("role:{role}");
            let mut m = RoleMeasure {
                role: role.clone(),
                seconds: round(acc.seconds),
                words_per_minute: None,
                melody_semitones: None,
                rhythm_npvi: None,
                syllable_contrast_db: None,
            };
            if let Some(r) = profile.rule("R-01") {
                match melody_range(&acc.pitch)
                    .filter(|_| acc.pitch.len() as f64 >= r.param("min_voiced_frames"))
                {
                    Some(v) => {
                        m.melody_semitones = Some(round(v));
                        if let Some((sev, limit)) = judge_below(r, v) {
                            self.findings
                                .push(CheckFinding::new("R-01", r, sev, &scope).measured(v, limit));
                        }
                    }
                    None => self.skipped.push(Skipped::new(
                        &["R-01"],
                        Some(&scope),
                        "too_little_speech",
                    )),
                }
            }
            if let Some(r) = profile.rule("R-03") {
                if acc.words > 0 && acc.seconds >= r.param("min_seconds") {
                    let wpm = acc.words as f64 / (acc.seconds / 60.0);
                    m.words_per_minute = Some(round(wpm));
                    let (lo, hi) = (r.param("min_wpm"), r.param("max_wpm"));
                    if wpm < lo || wpm > hi {
                        let sev = r.severity.unwrap_or(CheckSeverity::Warning);
                        self.findings.push(
                            CheckFinding::new("R-03", r, sev, &scope)
                                .measured(wpm, nearest(wpm, lo, hi)),
                        );
                    }
                } else {
                    let why = if acc.words == 0 {
                        "no_text"
                    } else {
                        "too_little_speech"
                    };
                    self.skipped
                        .push(Skipped::new(&["R-03"], Some(&scope), why));
                }
            }
            if let Some(r) = profile.rule("R-02")
                && acc.npvi.len() as f64 >= r.param("min_segments")
            {
                let (n, c) = (percentile(&acc.npvi, 50.0), percentile(&acc.contrast, 50.0));
                if let (Some(n), Some(c)) = (n, c) {
                    m.rhythm_npvi = Some(round(n));
                    m.syllable_contrast_db = Some(round(c));
                    rhythm.push((role.clone(), n, c));
                }
            }
            roles.push(m);
        }
        if let Some(r) = profile.rule("R-02") {
            if (rhythm.len() as f64) < r.param("min_roles") {
                self.skipped
                    .push(Skipped::new(&["R-02"], None, "needs_several_roles"));
            } else {
                let low = rhythm.iter().min_by(|a, b| a.1.total_cmp(&b.1));
                let high = rhythm.iter().max_by(|a, b| a.2.total_cmp(&b.2));
                if let (Some(low), Some(high)) = (low, high)
                    && low.0 == high.0
                {
                    let next = rhythm
                        .iter()
                        .filter(|x| x.0 != low.0)
                        .map(|x| x.1)
                        .fold(f64::INFINITY, f64::min);
                    let sev = r.severity.unwrap_or(CheckSeverity::Hint);
                    self.findings.push(
                        CheckFinding::new("R-02", r, sev, format!("role:{}", low.0))
                            .measured(low.1, next),
                    );
                }
            }
        }
        let book = self.judge_book();
        self.skipped
            .push(Skipped::new(&["E-01", "E-02"], None, "not_implemented"));
        AudioReport {
            scopes: self.scopes,
            roles,
            book,
            findings: self.findings,
            skipped: self.skipped,
        }
    }

    fn judge_book(&mut self) -> Option<BookMeasure> {
        let loud = self.meter.as_ref()?.finish();
        let rule = self.profile.rule("B-03");
        let (mut lufs, mut tp) = (loud.integrated_lufs, loud.true_peak_dbtp);
        if self.mastered
            && let Some(g) = plan_gain(&loud, &self.target)
        {
            lufs = lufs.map(|v| v + g.gain_db);
            tp = tp.map(|v| v + g.gain_db);
        }
        if let Some(r) = rule {
            let sev = r.severity.unwrap_or(CheckSeverity::Warning);
            let t = &self.target;
            if let Some(v) = lufs
                && (v - t.integrated_lufs).abs() > t.tolerance_lu
            {
                self.findings
                    .push(CheckFinding::new("B-03", r, sev, "book").measured(v, t.integrated_lufs));
            }
            if let Some(v) = tp
                && v > t.true_peak_ceiling_dbtp + 0.05
            {
                self.findings.push(
                    CheckFinding::new("B-03", r, sev, "book-peak")
                        .measured(v, t.true_peak_ceiling_dbtp),
                );
            }
        }
        Some(BookMeasure {
            integrated_lufs: loud.integrated_lufs.map(round),
            true_peak_dbtp: loud.true_peak_dbtp.map(round),
            mastered: self.mastered,
            result_lufs: lufs.map(round),
            result_true_peak_dbtp: tp.map(round),
        })
    }
}

#[cfg(test)]
mod tests {
    use nifelheim_audio::Samples;

    use super::*;
    use crate::{profile::Genre, prosody::synth};

    fn buffer(x: Vec<f32>) -> AudioBuffer {
        AudioBuffer {
            sample_rate: 16_000,
            channels: 1,
            samples: Samples::Float32(x),
        }
    }

    /// Short chapters count in tests.
    fn profile(genre: Genre) -> CheckProfile {
        CheckProfile::load(&[r#"{"measure":{"min_scope_seconds":10}}"#], genre).unwrap()
    }

    fn run(p: &CheckProfile, x: Vec<f32>, spans: &[Span]) -> AudioReport {
        let mut c = AudioCheck::new(p, AudioCheck::profile_target(p), false);
        c.add_scope("c1", &buffer(x), spans).unwrap();
        c.finish()
    }

    fn rules(r: &AudioReport) -> Vec<String> {
        r.findings
            .iter()
            .map(|f| format!("{}@{}", f.rule, f.scope))
            .collect()
    }

    /// A reading with long, differently long pauses, varied levels: nothing to report.
    fn lively() -> Vec<f32> {
        let mut x = Vec::new();
        let gaps = [300, 1400, 450, 800, 1100, 350, 900, 1700, 500, 750];
        let amps = [0.4, 0.15, 0.3, 0.1, 0.35, 0.12, 0.25, 0.4, 0.1, 0.3];
        for i in 0..20 {
            // Bursts differ in length so the syllable rate varies too.
            let hz = 4.5 + (i % 5) as f64 * 0.75;
            x.extend(synth::voiced_at(1500 + (i % 4) * 700, amps[i % 10], hz));
            x.extend(synth::silence(gaps[i % 10]));
        }
        x
    }

    #[test]
    fn a_lively_reading_has_no_findings_in_a_to_b_02() {
        let p = profile(Genre::Reading);
        let r = run(&p, lively(), &[]);
        let bad: Vec<_> = r.findings.iter().filter(|f| f.rule != "B-03").collect();
        assert!(bad.is_empty(), "{bad:?} {:?}", r.scopes);
        let s = &r.scopes[0];
        assert!(s.evaluated && s.long_pauses_per_min.unwrap() > 4.0);
    }

    #[test]
    fn a_flat_reading_without_pauses_is_an_error_at_a_01() {
        // Bursts with 250 ms gaps only: no pause of 700 ms.
        let x = synth::speech(30, 2200, &[250], 0.3);
        let r = run(&profile(Genre::Reading), x, &[]);
        let a01 = r.findings.iter().find(|f| f.rule == "A-01").unwrap();
        assert_eq!(a01.severity, CheckSeverity::Error);
        assert_eq!(a01.value, Some(0.0));
        assert_eq!(a01.limit, Some(2.0));
        assert!(a01.blocks());
        let all = rules(&r);
        for id in ["A-02", "A-03", "A-04", "B-01", "B-02"] {
            assert!(
                all.iter().any(|f| f.starts_with(id))
                    || r.skipped.iter().any(|s| s.rules.contains(&id.to_owned())),
                "{id} {all:?}"
            );
        }
    }

    #[test]
    fn the_pause_count_matches_the_synthetic_signal() {
        // 20 bursts, gaps alternate 800 and 400 ms: 10 long, 20 over 400 ms.
        let x = synth::speech(20, 2000, &[800, 400], 0.3);
        let secs = x.len() as f64 / 16_000.0;
        let r = run(&profile(Genre::Reading), x, &[]);
        let s = &r.scopes[0];
        let want_long = 10.0 / (secs / 60.0);
        let want_mid = 20.0 / (secs / 60.0);
        assert!(
            (s.long_pauses_per_min.unwrap() - want_long).abs() < 0.5,
            "{s:?}"
        );
        assert!(
            (s.mid_pauses_per_min.unwrap() - want_mid).abs() < 0.5,
            "{s:?}"
        );
        // Two lengths, 800 and 400 (+ edges): variation is about 0.33.
        assert!(s.pause_variation.unwrap() > 0.2);
    }

    #[test]
    fn a_short_scope_is_skipped_not_passed() {
        let p = CheckProfile::default_for(Genre::Reading);
        let r = run(&p, synth::speech(3, 2000, &[250], 0.3), &[]);
        assert!(!r.scopes[0].evaluated);
        assert!(r.findings.iter().all(|f| f.rule != "A-01"));
        assert!(
            r.skipped
                .iter()
                .any(|s| s.reason == "scope_too_short" && s.rules.contains(&"A-01".into()))
        );
    }

    #[test]
    fn genre_changes_the_limit_a_finding_is_held_against() {
        // One pause of 900 ms in 32 s: 1.85 per minute.
        let gaps = [&[250usize; 12][..], &[900]].concat();
        let x = synth::speech(26, 2200, &gaps, 0.3);
        let reading = run(&profile(Genre::Reading), x.clone(), &[]);
        let drama = run(&profile(Genre::Drama), x, &[]);
        let limit = |r: &AudioReport| {
            r.findings
                .iter()
                .find(|f| f.rule == "A-01")
                .map(|f| (f.limit, f.severity))
        };
        assert_eq!(limit(&reading), Some((Some(2.0), CheckSeverity::Error)));
        assert_eq!(limit(&drama), Some((Some(3.0), CheckSeverity::Warning)));
    }

    #[test]
    fn level_spread_and_range_are_measured() {
        let mut x = Vec::new();
        for amp in [0.4, 0.1, 0.4, 0.1, 0.4, 0.1, 0.4, 0.1] {
            x.extend(synth::voiced(2500, amp));
            x.extend(synth::silence(900));
        }
        let r = run(&profile(Genre::Reading), x, &[]);
        let s = &r.scopes[0];
        assert!((s.level_spread_db.unwrap() - 12.04).abs() < 0.6, "{s:?}");
        // The same level throughout: spread near 0 and a warning at B-02.
        let flat = run(
            &profile(Genre::Reading),
            synth::speech(10, 2500, &[900], 0.3),
            &[],
        );
        assert!(flat.scopes[0].level_spread_db.unwrap() < 1.0);
        assert!(rules(&flat).contains(&"B-02@chapter:c1".to_owned()));
    }

    #[test]
    fn syllable_rate_outside_the_range_is_a_warning() {
        let r = run(
            &profile(Genre::Reading),
            synth::speech(10, 2500, &[900], 0.3),
            &[],
        );
        // The synthetic syllables run at 6 per second: inside the range.
        let rate = r.scopes[0].syllables_per_s.unwrap();
        assert!((5.0..7.0).contains(&rate), "{rate}");
        assert!(!rules(&r).iter().any(|f| f.starts_with("A-06")));
        let strict = CheckProfile::load(
            &[r#"{"measure":{"min_scope_seconds":10},"rules":{"A-06":{"params":{"min":8.0,"max":9.0}}}}"#],
            Genre::Reading,
        )
        .unwrap();
        let r = run(&strict, synth::speech(10, 2500, &[900], 0.3), &[]);
        assert!(rules(&r).contains(&"A-06@chapter:c1".to_owned()));
    }

    #[test]
    fn book_loudness_is_judged_as_it_is_or_after_the_master_gain() {
        let p = profile(Genre::Reading);
        let x = synth::speech(10, 2500, &[900], 0.05);
        let as_is = run(&p, x.clone(), &[]);
        assert!(rules(&as_is).contains(&"B-03@book".to_owned()));
        let mut c = AudioCheck::new(&p, AudioCheck::profile_target(&p), true);
        c.add_scope("c1", &buffer(x), &[]).unwrap();
        let mastered = c.finish();
        assert!(
            !rules(&mastered).contains(&"B-03@book".to_owned()),
            "{:?}",
            mastered.book
        );
        let b = mastered.book.unwrap();
        assert!((b.result_lufs.unwrap() + 18.9).abs() < 0.1);
        assert!(b.mastered);
    }

    fn role_audio(roles: &[(&str, &[f32])]) -> (Vec<f32>, Vec<Span>) {
        let mut x = Vec::new();
        let mut spans = Vec::new();
        for (i, (role, seg)) in roles.iter().enumerate() {
            let start = x.len() as u64;
            x.extend_from_slice(seg);
            spans.push(Span {
                role: (*role).to_owned(),
                segment: format!("s{i}"),
                start_frame: start,
                end_frame: x.len() as u64,
                words: 5,
            });
            x.extend(synth::silence(600));
        }
        (x, spans)
    }

    fn glide(f0: f64, f1: f64, secs: usize) -> Vec<f32> {
        let n = 16_000 * secs;
        let mut phase = 0.0;
        (0..n)
            .map(|i| {
                let f = f0 + (f1 - f0) * i as f64 / n as f64;
                phase += 2.0 * std::f64::consts::PI * f / 16_000.0;
                (0.3 * (0.9 + 0.1 * (i as f64 / 5000.0).sin()) * phase.sin()) as f32
            })
            .collect()
    }

    #[test]
    fn melody_is_measured_per_role() {
        let flat = glide(200.0, 205.0, 3);
        let wide = glide(130.0, 300.0, 3);
        let (x, spans) = role_audio(&[
            ("monotone", &flat),
            ("lively", &wide),
            ("monotone", &flat),
            ("lively", &wide),
        ]);
        let r = run(&profile(Genre::Drama), x, &spans);
        let find = |role: &str| r.roles.iter().find(|m| m.role == role).unwrap();
        assert!(find("monotone").melody_semitones.unwrap() < 2.0);
        assert!(find("lively").melody_semitones.unwrap() > 9.0);
        assert!(rules(&r).contains(&"R-01@role:monotone".to_owned()));
        assert!(!rules(&r).contains(&"R-01@role:lively".to_owned()));
    }

    #[test]
    fn pace_is_judged_per_role_from_words_and_speaking_time() {
        // 10 words in 5 s speaking time = 120 WPM would pass; 5 words per 3 s span = 100 WPM.
        let seg = glide(200.0, 220.0, 3);
        let (x, spans) = role_audio(&[
            ("a", &seg),
            ("a", &seg),
            ("a", &seg),
            ("a", &seg),
            ("a", &seg),
            ("a", &seg),
            ("a", &seg),
            ("a", &seg),
            ("a", &seg),
            ("a", &seg),
            ("a", &seg),
        ]);
        let r = run(&profile(Genre::Drama), x, &spans);
        let m = &r.roles[0];
        assert!((m.words_per_minute.unwrap() - 100.0).abs() < 0.5, "{m:?}");
        let f = r.findings.iter().find(|f| f.rule == "R-03").unwrap();
        assert_eq!((f.value, f.limit), (Some(100.0), Some(120.0)));
    }

    #[test]
    fn a_role_with_too_little_speech_is_skipped() {
        let seg = glide(200.0, 220.0, 1);
        let (x, spans) = role_audio(&[("a", &seg)]);
        let r = run(&profile(Genre::Drama), x, &spans);
        assert!(
            r.skipped
                .iter()
                .any(|s| s.rules.contains(&"R-01".into()) && s.reason == "too_little_speech")
        );
        assert!(r.skipped.iter().any(|s| s.rules.contains(&"R-02".into())));
    }

    #[test]
    fn ensemble_voice_distance_is_reported_as_open() {
        let r = run(
            &profile(Genre::Drama),
            synth::speech(10, 2500, &[900], 0.3),
            &[],
        );
        assert!(
            r.skipped
                .iter()
                .any(|s| s.rules == ["E-01", "E-02"] && s.reason == "not_implemented")
        );
    }

    #[test]
    fn the_report_carries_no_text_only_ids_and_numbers() {
        let r = run(
            &profile(Genre::Reading),
            synth::speech(30, 2200, &[250], 0.3),
            &[],
        );
        let json = serde_json::to_string(&r).unwrap();
        assert!(json.contains("\"A-01\"") && json.contains("chapter:c1"));
    }
}
