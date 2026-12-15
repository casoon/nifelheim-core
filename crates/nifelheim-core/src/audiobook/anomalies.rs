//! Anomalies with a time position, read from the peak envelopes of the selected segment
//! versions (ADR 0025). A pure function on envelopes and plan order: no audio, no writing, no
//! storing. The thresholds are provisional defaults (see [`AnomalyParams`]); the findings are
//! hints for listening, not a verdict on naturalness.

use nifelheim_audio::PEAK_WINDOW_MS;
use nifelheim_audiobook::NodeKind;
use nifelheim_audiobook::SilenceReason;
use nifelheim_domain::ProjectId;
use nifelheim_onml::Document;
use serde::Serialize;

use super::peaks::overview;
use super::{Core, CoreError, Engine, MontageOptions};

const WINDOW: u64 = PEAK_WINDOW_MS as u64;

/// Thresholds. The defaults are provisional. See ADR 0025 for the prologue and the 16-envelope
/// measurement series. Every value can be changed per call.
/// Envelope values are linear 0..=255 (255 is full scale).
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AnomalyParams {
    /// A window at or below this value counts as silent (3 is about -38.6 dBFS).
    pub silence_peak: u8,
    /// `level_jump`: deviation of the segment level (median of the non-silent windows) from the
    /// median level of up to two neighbours on each side, in dB; more than half of those
    /// neighbours must deviate by this much, too.
    pub level_jump_db: f64,
    /// `level_jump` needs at least this many non-silent windows in a segment.
    pub level_min_windows: u32,
    /// `dropout`: inner silent run of at least this length (ms) with an abrupt cut on both
    /// sides (see `dropout_edge`).
    pub dropout_ms: u32,
    /// Abrupt cut: the windows right before and right after the run are at least this loud.
    /// Natural pauses fade out before the run.
    pub dropout_edge: u8,
    /// `dropout`: an inner silent run of at least this length (ms) counts without a cut.
    pub dropout_long_ms: u32,
    /// `leading_trailing_silence`: silence at the start or end of a segment longer than this (ms).
    pub edge_silence_ms: u32,
    /// `clipping`: windows at or above this value.
    pub clip_peak: u8,
    /// `clipping`: runs of at least this many windows are `warn`, shorter ones `info`.
    pub clip_warn_windows: u32,
    /// `flat_dynamics` (heuristic): coefficient of variation of the non-silent windows below this.
    pub flat_cv: f64,
    /// `flat_dynamics` needs at least this many non-silent windows.
    pub flat_min_windows: u32,
    /// `pause_uniformity` (heuristic): coefficient of variation of the pauses of a chapter below this.
    pub pause_cv: f64,
    /// `pause_uniformity` needs at least this many pauses in the chapter.
    pub pause_min_count: u32,
}

impl Default for AnomalyParams {
    fn default() -> Self {
        Self {
            silence_peak: 3,
            level_jump_db: 6.0,
            level_min_windows: 4,
            dropout_ms: 300,
            dropout_edge: 60,
            dropout_long_ms: 1_200,
            edge_silence_ms: 400,
            clip_peak: 255,
            clip_warn_windows: 2,
            flat_cv: 0.25,
            flat_min_windows: 20,
            pause_cv: 0.05,
            pause_min_count: 6,
        }
    }
}

/// Kind of an anomaly. The order is the tie order in the output.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AnomalyKind {
    LevelJump,
    Dropout,
    LeadingTrailingSilence,
    Clipping,
    FlatDynamics,
    PauseUniformity,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    Info,
    Warn,
}

/// One finding. Positions are milliseconds from the start of the segment version
/// (window index times 50 ms); chapter findings carry no position. `code` is a stable text
/// code for the interface to translate, never prose.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Anomaly {
    pub kind: AnomalyKind,
    pub code: &'static str,
    pub severity: Severity,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub segment: Option<String>,
    pub chapter: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub start_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub end_ms: Option<u64>,
    /// The measured value, in `unit`.
    pub value: f64,
    /// The threshold that was applied, in `unit`.
    pub threshold: f64,
    /// `db`, `ms`, `peak`, `windows` or `ratio`.
    pub unit: &'static str,
    /// Only a hint from a heuristic, not a defect.
    pub heuristic: bool,
}

/// One segment of the book as the detection sees it, in plan order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SegmentInput {
    pub segment: String,
    pub chapter: String,
    /// Selected version; none if the segment was not rendered.
    pub version: Option<u32>,
    /// Envelope of the selected version.
    pub peaks: Option<Vec<u8>>,
    /// Length of the pause after the segment, from the plan.
    pub pause_after_ms: Option<u32>,
}

fn median(v: &mut [f64]) -> f64 {
    v.sort_by(f64::total_cmp);
    let n = v.len();
    if n % 2 == 1 {
        v[n / 2]
    } else {
        (v[n / 2 - 1] + v[n / 2]) / 2.0
    }
}

fn cv(v: &[f64]) -> Option<f64> {
    let n = v.len() as f64;
    let mean = v.iter().sum::<f64>() / n;
    if v.is_empty() || mean <= 0.0 {
        return None;
    }
    Some((v.iter().map(|x| (x - mean).powi(2)).sum::<f64>() / n).sqrt() / mean)
}

/// A run `[start, end)` of windows.
fn runs(peaks: &[u8], hit: impl Fn(u8) -> bool) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut start = None;
    for (i, v) in peaks.iter().enumerate() {
        match (hit(*v), start) {
            (true, None) => start = Some(i),
            (false, Some(s)) => {
                out.push((s, i));
                start = None;
            }
            _ => {}
        }
    }
    if let Some(s) = start {
        out.push((s, peaks.len()));
    }
    out
}

/// What the detection measures of one segment (also used to document the reference values).
#[derive(Debug, Clone, PartialEq)]
pub struct SegmentStats {
    /// Median of the non-silent windows; none if there are fewer than `level_min_windows`.
    pub median_peak: Option<f64>,
    /// Coefficient of variation of the non-silent windows.
    pub cv: Option<f64>,
    pub non_silent_windows: usize,
    pub leading_silence_ms: u64,
    pub trailing_silence_ms: u64,
    /// Longest silent run inside the speech (not at the edge).
    pub longest_inner_silence_ms: u64,
}

pub fn segment_stats(peaks: &[u8], p: &AnomalyParams) -> SegmentStats {
    let mut active: Vec<f64> = peaks
        .iter()
        .filter(|v| **v > p.silence_peak)
        .map(|v| f64::from(*v))
        .collect();
    let n = active.len();
    let c = cv(&active);
    let med = (!active.is_empty()).then(|| median(&mut active));
    let silent = runs(peaks, |v| v <= p.silence_peak);
    let len = |a: usize, b: usize| (b - a) as u64 * WINDOW;
    let lead = silent
        .first()
        .filter(|r| r.0 == 0)
        .map_or(0, |r| len(r.0, r.1));
    let trail = silent
        .last()
        .filter(|r| r.1 == peaks.len() && r.0 > 0)
        .map_or(0, |r| len(r.0, r.1));
    let inner = silent
        .iter()
        .filter(|r| r.0 > 0 && r.1 < peaks.len())
        .map(|r| len(r.0, r.1))
        .max()
        .unwrap_or(0);
    SegmentStats {
        median_peak: med.filter(|_| n >= p.level_min_windows as usize),
        cv: c,
        non_silent_windows: n,
        leading_silence_ms: lead,
        trailing_silence_ms: trail,
        longest_inner_silence_ms: inner,
    }
}

/// The anomalies of `segments` (plan order): per segment sorted by start and kind, the
/// chapter findings after the last segment of their chapter.
pub fn detect(segments: &[SegmentInput], p: &AnomalyParams) -> Vec<Anomaly> {
    let stats: Vec<Option<SegmentStats>> = segments
        .iter()
        .map(|s| s.peaks.as_deref().map(|k| segment_stats(k, p)))
        .collect();
    let levels: Vec<Option<f64>> = stats
        .iter()
        .map(|s| s.as_ref().and_then(|s| s.median_peak))
        .collect();
    let mut out = Vec::new();
    for (i, s) in segments.iter().enumerate() {
        let Some(peaks) = s.peaks.as_deref() else {
            continue;
        };
        let st = stats[i].as_ref().expect("stats exist with peaks");
        let mut mine = Vec::new();
        let mk =
            |kind, code, severity, a: usize, b: usize, value, threshold, unit, heuristic| Anomaly {
                kind,
                code,
                severity,
                segment: Some(s.segment.clone()),
                chapter: s.chapter.clone(),
                version: s.version,
                start_ms: Some(a as u64 * WINDOW),
                end_ms: Some(b as u64 * WINDOW),
                value,
                threshold,
                unit,
                heuristic,
            };
        let ms = |a: usize, b: usize| (b - a) as f64 * WINDOW as f64;

        if st.non_silent_windows == 0 && !peaks.is_empty() {
            mine.push(mk(
                AnomalyKind::Dropout,
                "segment_silent",
                Severity::Warn,
                0,
                peaks.len(),
                f64::from(*peaks.iter().max().expect("non-empty peaks")),
                f64::from(p.silence_peak),
                "peak",
                false,
            ));
        } else {
            // Level jump against the median level of the neighbours.
            if let Some(level) = levels[i] {
                let lo = i.saturating_sub(2);
                let hi = (i + 3).min(segments.len());
                let mut nb: Vec<f64> = (lo..hi)
                    .filter(|j| *j != i)
                    .filter_map(|j| levels[j])
                    .collect();
                if nb.len() >= 2 {
                    let db = 20.0 * (level / median(&mut nb)).log10();
                    // More than half of the neighbours must differ by the limit as well, so
                    // the neighbours of a real jump are not blamed for it.
                    let beyond = nb
                        .iter()
                        .filter(|n| {
                            let d = 20.0 * (level / **n).log10();
                            d.abs() >= p.level_jump_db && d.signum() == db.signum()
                        })
                        .count();
                    if db.abs() >= p.level_jump_db && beyond * 2 > nb.len() {
                        mine.push(mk(
                            AnomalyKind::LevelJump,
                            if db > 0.0 {
                                "level_jump_louder"
                            } else {
                                "level_jump_quieter"
                            },
                            Severity::Warn,
                            0,
                            peaks.len(),
                            db,
                            p.level_jump_db,
                            "db",
                            false,
                        ));
                    }
                }
            }
            // Dropouts inside the speech.
            for (a, b) in runs(peaks, |v| v <= p.silence_peak) {
                if a == 0 || b == peaks.len() {
                    continue;
                }
                let len = ms(a, b);
                let abrupt = len >= f64::from(p.dropout_ms)
                    && peaks[a - 1] >= p.dropout_edge
                    && peaks[b] >= p.dropout_edge;
                if abrupt {
                    mine.push(mk(
                        AnomalyKind::Dropout,
                        "dropout_abrupt",
                        Severity::Warn,
                        a,
                        b,
                        len,
                        f64::from(p.dropout_ms),
                        "ms",
                        false,
                    ));
                } else if len >= f64::from(p.dropout_long_ms) {
                    mine.push(mk(
                        AnomalyKind::Dropout,
                        "dropout_long",
                        Severity::Warn,
                        a,
                        b,
                        len,
                        f64::from(p.dropout_long_ms),
                        "ms",
                        false,
                    ));
                }
            }
            // Silence at the edges.
            let edge = f64::from(p.edge_silence_ms);
            if st.leading_silence_ms as f64 > edge {
                let b = (st.leading_silence_ms / WINDOW) as usize;
                mine.push(mk(
                    AnomalyKind::LeadingTrailingSilence,
                    "edge_silence_leading",
                    Severity::Warn,
                    0,
                    b,
                    st.leading_silence_ms as f64,
                    edge,
                    "ms",
                    false,
                ));
            }
            if st.trailing_silence_ms as f64 > edge {
                let a = peaks.len() - (st.trailing_silence_ms / WINDOW) as usize;
                mine.push(mk(
                    AnomalyKind::LeadingTrailingSilence,
                    "edge_silence_trailing",
                    Severity::Warn,
                    a,
                    peaks.len(),
                    st.trailing_silence_ms as f64,
                    edge,
                    "ms",
                    false,
                ));
            }
            // Flat dynamics (heuristic).
            if st.non_silent_windows >= p.flat_min_windows as usize
                && let Some(c) = st.cv
                && c < p.flat_cv
            {
                mine.push(mk(
                    AnomalyKind::FlatDynamics,
                    "flat_dynamics",
                    Severity::Info,
                    0,
                    peaks.len(),
                    c,
                    p.flat_cv,
                    "ratio",
                    true,
                ));
            }
        }
        // Clipping.
        for (a, b) in runs(peaks, |v| v >= p.clip_peak) {
            let n = (b - a) as u32;
            mine.push(mk(
                AnomalyKind::Clipping,
                "clipping",
                if n >= p.clip_warn_windows {
                    Severity::Warn
                } else {
                    Severity::Info
                },
                a,
                b,
                f64::from(n),
                f64::from(p.clip_warn_windows),
                "windows",
                false,
            ));
        }
        mine.sort_by_key(|a| (a.start_ms, a.kind));
        out.extend(mine);

        // Chapter level, after its last segment: uniform pauses.
        if segments.get(i + 1).is_none_or(|n| n.chapter != s.chapter) {
            let pauses: Vec<f64> = segments
                .iter()
                .filter(|x| x.chapter == s.chapter)
                .filter_map(|x| x.pause_after_ms.map(f64::from))
                .collect();
            if pauses.len() >= p.pause_min_count as usize
                && let Some(c) = cv(&pauses)
                && c < p.pause_cv
            {
                out.push(Anomaly {
                    kind: AnomalyKind::PauseUniformity,
                    code: "pause_uniformity",
                    severity: Severity::Info,
                    segment: None,
                    chapter: s.chapter.clone(),
                    version: None,
                    start_ms: None,
                    end_ms: None,
                    value: c,
                    threshold: p.pause_cv,
                    unit: "ratio",
                    heuristic: true,
                });
            }
        }
    }
    out
}

impl<E: Engine + 'static> Core<E> {
    /// Anomalies with a time position in the selected versions of the book (document order):
    /// level jumps against the neighbours, dropouts, edge silence, clipping, flat dynamics
    /// and uniform pauses per chapter. Read only, nothing is stored. Segments without a
    /// rendered version are skipped. Thresholds: [`AnomalyParams`].
    pub async fn audiobook_anomalies(
        &self,
        project: ProjectId,
        doc: &Document,
        params: AnomalyParams,
    ) -> Result<Vec<Anomaly>, CoreError> {
        let plan = self
            .audiobook_plan(project, doc, MontageOptions::default())
            .await?;
        let mut order: Vec<(String, String, Option<u32>)> = Vec::new();
        for n in plan.speech_nodes() {
            let pause = plan.nodes.iter().find_map(|x| match &x.kind {
                NodeKind::Silence(s)
                    if s.reason == SilenceReason::Pause
                        && x.id == format!("silence:{}:after", n.segment) =>
                {
                    Some(s.ms)
                }
                _ => None,
            });
            order.push((n.segment.clone(), n.chapter.clone(), pause));
        }
        let ids: Vec<String> = order.iter().map(|o| o.0.clone()).collect();
        let entries = self
            .with_store(project, move |s| Ok(overview(s, &ids)))
            .await?;
        let inputs: Vec<SegmentInput> = order
            .into_iter()
            .zip(entries)
            .map(|((segment, chapter, pause_after_ms), e)| SegmentInput {
                segment,
                chapter,
                version: e.selected,
                peaks: e.peaks.map(|p| p.values),
                pause_after_ms,
            })
            .collect();
        Ok(detect(&inputs, &params))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seg(id: &str, chapter: &str, peaks: Vec<u8>, pause: Option<u32>) -> SegmentInput {
        SegmentInput {
            segment: id.into(),
            chapter: chapter.into(),
            version: Some(1),
            peaks: Some(peaks),
            pause_after_ms: pause,
        }
    }

    /// Speech-like, deterministic: 56 windows between 20 and 60 with a fade at both ends.
    fn speech(scale: f64) -> Vec<u8> {
        let mut v = vec![2.0, 10.0];
        v.extend((0..56).map(|i| 40.0 + 20.0 * (f64::from(i) * 0.9).sin()));
        v.extend([10.0, 2.0]);
        v.iter().map(|x| (x * scale) as u8).collect()
    }

    fn book(mut f: impl FnMut(usize, &mut Vec<u8>)) -> Vec<SegmentInput> {
        (0..5)
            .map(|i| {
                let mut p = speech(1.0);
                f(i, &mut p);
                seg(&format!("s{i}"), "c1", p, Some(800 + 50 * i as u32))
            })
            .collect()
    }

    fn kinds(a: &[Anomaly]) -> Vec<(&str, &str)> {
        a.iter()
            .map(|x| (x.segment.as_deref().unwrap_or("-"), x.code))
            .collect()
    }

    #[test]
    fn a_clean_book_has_no_findings() {
        assert!(detect(&book(|_, _| {}), &AnomalyParams::default()).is_empty());
    }

    #[test]
    fn a_louder_or_quieter_segment_is_a_level_jump() {
        let p = AnomalyParams::default();
        let loud = book(|i, v| {
            if i == 2 {
                *v = speech(3.2); // about +10 dB
            }
        });
        let r = detect(&loud, &p);
        assert_eq!(kinds(&r), [("s2", "level_jump_louder")]);
        assert!(r[0].value > 9.0 && r[0].value < 11.0, "{}", r[0].value);
        assert_eq!((r[0].threshold, r[0].unit), (6.0, "db"));
        assert_eq!(r[0].severity, Severity::Warn);
        let quiet = book(|i, v| {
            if i == 3 {
                *v = speech(0.3);
            }
        });
        assert_eq!(kinds(&detect(&quiet, &p)), [("s3", "level_jump_quieter")]);
        // Just below the limit: no finding.
        let mild = book(|i, v| {
            if i == 2 {
                *v = speech(1.9); // about +5.6 dB
            }
        });
        assert!(detect(&mild, &p).is_empty());
        // Too few neighbours to compare: a single segment is never a jump.
        assert!(detect(&[seg("a", "c", speech(3.0), None)], &p).is_empty());
    }

    #[test]
    fn a_hole_with_abrupt_edges_is_a_dropout_at_its_position() {
        let p = AnomalyParams::default();
        let r = detect(
            &book(|i, v| {
                if i == 1 {
                    v[20..28].fill(0); // 400 ms between loud windows
                    v[19] = 100;
                    v[28] = 100;
                }
            }),
            &p,
        );
        assert_eq!(kinds(&r), [("s1", "dropout_abrupt")]);
        assert_eq!((r[0].start_ms, r[0].end_ms), (Some(1_000), Some(1_400)));
        assert_eq!(r[0].value, 400.0);
        // The same hole with a natural fade before it is a pause, not a dropout.
        let fade = detect(
            &book(|i, v| {
                if i == 1 {
                    v[20..28].fill(0);
                    v[19] = 10;
                    v[28] = 100;
                }
            }),
            &p,
        );
        assert!(fade.is_empty());
        // Very long inner silence counts without an abrupt cut.
        let long = detect(
            &book(|i, v| {
                if i == 1 {
                    v[10..40].fill(0); // 1500 ms
                    v[9] = 5;
                }
            }),
            &p,
        );
        assert_eq!(kinds(&long), [("s1", "dropout_long")]);
        // Exactly at the limit counts (>=), one window less does not.
        let at = |n: usize| {
            detect(
                &book(|i, v| {
                    if i == 1 {
                        v[20..20 + n].fill(0);
                        v[19] = 100;
                        v[20 + n] = 100;
                    }
                }),
                &p,
            )
            .len()
        };
        assert_eq!((at(5), at(6)), (0, 1));
        // A silent segment is a dropout over its whole length.
        let silent = detect(
            &book(|i, v| {
                if i == 4 {
                    v.fill(0);
                    v[12] = 2;
                }
            }),
            &p,
        );
        assert_eq!(kinds(&silent), [("s4", "segment_silent")]);
        let finding = &silent[0];
        assert_eq!(finding.value, 2.0);
        assert_eq!(finding.threshold, f64::from(p.silence_peak));
        assert_eq!(finding.unit, "peak");
    }

    #[test]
    fn edge_silence_is_reported_at_start_and_end() {
        let p = AnomalyParams::default();
        let r = detect(
            &book(|i, v| {
                if i == 0 {
                    v[..10].fill(0); // 500 ms
                    let n = v.len();
                    v[n - 9..].fill(1); // 450 ms
                }
                if i == 2 {
                    v[..8].fill(0); // exactly 400 ms: not longer than the limit
                }
            }),
            &p,
        );
        assert_eq!(
            kinds(&r),
            [
                ("s0", "edge_silence_leading"),
                ("s0", "edge_silence_trailing")
            ]
        );
        assert_eq!((r[0].start_ms, r[0].end_ms), (Some(0), Some(500)));
        assert_eq!(r[1].end_ms, Some(3_000));
    }

    #[test]
    fn clipping_runs_are_located_and_graded() {
        let p = AnomalyParams::default();
        let r = detect(
            &book(|i, v| {
                if i == 2 {
                    v[30] = 255;
                    v[40..43].fill(255);
                }
            }),
            &p,
        );
        assert_eq!(kinds(&r), [("s2", "clipping"), ("s2", "clipping")]);
        assert_eq!(
            (r[0].severity, r[0].start_ms, r[0].value),
            (Severity::Info, Some(1_500), 1.0)
        );
        assert_eq!(
            (r[1].severity, r[1].start_ms, r[1].end_ms, r[1].value),
            (Severity::Warn, Some(2_000), Some(2_150), 3.0)
        );
        // 254 is not clipping.
        assert!(
            detect(
                &book(|i, v| if i == 2 {
                    v[30] = 254
                }),
                &p
            )
            .is_empty()
        );
    }

    #[test]
    fn flat_dynamics_is_only_a_marked_hint() {
        let p = AnomalyParams::default();
        let r = detect(
            &book(|i, v| {
                if i == 2 {
                    *v = vec![80; 60];
                }
            }),
            &p,
        );
        assert_eq!(kinds(&r), [("s2", "flat_dynamics")]);
        assert!(r[0].heuristic && r[0].severity == Severity::Info);
        // Too short to judge.
        assert!(
            detect(
                &book(|i, v| if i == 2 {
                    *v = vec![80; 10]
                }),
                &p
            )
            .is_empty()
        );
    }

    #[test]
    fn identical_pauses_of_a_chapter_are_a_hint_after_its_last_segment() {
        let p = AnomalyParams::default();
        let mut b: Vec<SegmentInput> = (0..6)
            .map(|i| seg(&format!("s{i}"), "c1", speech(1.0), Some(800)))
            .collect();
        b.push(seg("t0", "c2", speech(1.0), Some(800)));
        let r = detect(&b, &p);
        assert_eq!(kinds(&r), [("-", "pause_uniformity")]);
        assert_eq!((r[0].chapter.as_str(), r[0].start_ms), ("c1", None));
        assert!(r[0].heuristic);
        // Varying pauses, or too few of them: nothing.
        b[3].pause_after_ms = Some(1_000);
        assert!(detect(&b, &p).is_empty());
        assert!(detect(&b[..4], &p).is_empty());
    }

    #[test]
    fn output_follows_plan_order_then_position_and_skips_unrendered_segments() {
        let p = AnomalyParams::default();
        let mut b = book(|i, v| {
            if i == 1 || i == 3 {
                v[30] = 255;
                v[10] = 255;
                v[11] = 255;
            }
        });
        b[2].peaks = None;
        b[2].version = None;
        let r = detect(&b, &p);
        assert_eq!(
            r.iter()
                .map(|a| (a.segment.clone().unwrap(), a.start_ms.unwrap()))
                .collect::<Vec<_>>(),
            [
                ("s1".into(), 500),
                ("s1".into(), 1_500),
                ("s3".into(), 500),
                ("s3".into(), 1_500)
            ]
        );
    }

    #[test]
    fn thresholds_are_parameters() {
        let b = book(|i, v| {
            if i == 2 {
                *v = speech(1.9);
            }
        });
        let strict = AnomalyParams {
            level_jump_db: 4.0,
            ..AnomalyParams::default()
        };
        assert_eq!(kinds(&detect(&b, &strict)), [("s2", "level_jump_louder")]);
    }

    #[derive(serde::Deserialize)]
    struct Fixture {
        segments: Vec<FixtureSegment>,
    }
    #[derive(serde::Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct FixtureSegment {
        id: String,
        chapter: String,
        pause_after_ms: Option<u32>,
        peaks: Vec<u8>,
    }

    fn prolog() -> Vec<SegmentInput> {
        let f: Fixture =
            serde_json::from_str(include_str!("../../tests/fixtures/prolog-peaks.json")).unwrap();
        f.segments
            .into_iter()
            .map(|s| seg(&s.id, &s.chapter, s.peaks, s.pause_after_ms))
            .collect()
    }

    #[test]
    fn the_accepted_prologue_has_no_warnings_and_no_findings_at_all() {
        let r = detect(&prolog(), &AnomalyParams::default());
        assert!(r.iter().all(|a| a.severity != Severity::Warn), "{r:#?}");
        assert!(r.is_empty(), "{r:#?}");
    }

    #[test]
    fn synthetic_faults_in_the_prologue_are_found() {
        let p = AnomalyParams::default();
        let mut b = prolog();
        // s04 10 dB louder.
        for v in b[3].peaks.as_mut().unwrap() {
            *v = (f64::from(*v) * 3.16).min(250.0) as u8;
        }
        // s02: a 400 ms hole between loud windows, and one clipped run.
        let s2 = b[1].peaks.as_mut().unwrap();
        s2[60..68].fill(0);
        s2[59] = 120;
        s2[68] = 120;
        s2[100] = 255;
        s2[101] = 255;
        let r = detect(&b, &p);
        let k: Vec<_> = r
            .iter()
            .filter(|a| a.severity == Severity::Warn)
            .map(|a| (a.segment.as_deref().unwrap(), a.code))
            .collect();
        assert!(k.contains(&("s04", "level_jump_louder")), "{k:?}");
        assert!(k.contains(&("s02", "dropout_abrupt")), "{k:?}");
        assert!(k.contains(&("s02", "clipping")), "{k:?}");
    }

    /// Prints the reference table of ADR 0025: `cargo test -p nifelheim-core reference_table -- --ignored --nocapture`.
    #[test]
    #[ignore = "prints the measured table for the ADR"]
    fn reference_table() {
        let p = AnomalyParams::default();
        let b = prolog();
        let lv: Vec<Option<f64>> = b
            .iter()
            .map(|s| segment_stats(s.peaks.as_deref().unwrap(), &p).median_peak)
            .collect();
        for (i, s) in b.iter().enumerate() {
            let st = segment_stats(s.peaks.as_deref().unwrap(), &p);
            let lo = i.saturating_sub(2);
            let mut nb: Vec<f64> = (lo..(i + 3).min(b.len()))
                .filter(|j| *j != i)
                .filter_map(|j| lv[j])
                .collect();
            let db = 20.0 * (lv[i].unwrap() / median(&mut nb)).log10();
            println!(
                "{} windows={} median={:.1} dev_db={:+.2} cv={:.3} lead={} trail={} inner_max={}",
                s.segment,
                s.peaks.as_ref().unwrap().len(),
                st.median_peak.unwrap(),
                db,
                st.cv.unwrap(),
                st.leading_silence_ms,
                st.trailing_silence_ms,
                st.longest_inner_silence_ms
            );
        }
    }
}
