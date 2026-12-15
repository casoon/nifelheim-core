//! Faulty fixtures (omission, repetition, clipping, silence) must be reported reliably, a
//! clean one must pass (`AT-04`, `VTEST-06`). Synthetic audio and texts only.

use nifelheim_audio::{AudioBuffer, Samples};
use nifelheim_quality::{AsrLimits, FindingCode, QualityReport, Severity, SignalLimits};

const RATE: u32 = 24_000;
const TEXT: &str = "Der alte Mann ging langsam durch den dunklen Wald und sang leise.";

/// Speech-like: a harmonic tone gated at syllable rate (about 4 Hz), so there are short
/// natural gaps but no long silence.
fn speech(seconds: f32, amp: f32) -> Vec<f32> {
    (0..(RATE as f32 * seconds) as usize)
        .map(|i| {
            let t = i as f32 / RATE as f32;
            let gate = if (t * 4.0).fract() < 0.8 { 1.0 } else { 0.0 };
            let tone = (2.0 * std::f32::consts::PI * 140.0 * t).sin()
                + 0.5 * (2.0 * std::f32::consts::PI * 280.0 * t).sin();
            amp * gate * tone / 1.5
        })
        .collect()
}

fn buffer(samples: Vec<f32>) -> AudioBuffer {
    AudioBuffer {
        sample_rate: RATE,
        channels: 1,
        samples: Samples::Float32(samples),
    }
}

fn assess(samples: Vec<f32>, transcript: Option<&str>) -> QualityReport {
    QualityReport::assess(
        "s1",
        &buffer(samples),
        Some(TEXT.chars().count()),
        TEXT,
        transcript,
        &SignalLimits::default(),
        &AsrLimits::default(),
    )
}

fn codes(r: &QualityReport) -> Vec<FindingCode> {
    r.findings.iter().map(|f| f.code).collect()
}

#[test]
fn clean_segment_passes() {
    let r = assess(speech(4.5, 0.5), Some(TEXT));
    assert!(r.passed(), "{:?}", r.findings);
    assert!(r.asr_checked);
    assert_eq!(r.metrics.wer, Some(0.0));
}

#[test]
fn omission_is_reported_with_its_position() {
    let r = assess(speech(4.5, 0.5), Some("Der alte Mann ging und sang leise."));
    assert!(!r.passed());
    let f = r
        .findings
        .iter()
        .find(|f| f.code == FindingCode::Omission)
        .unwrap();
    assert_eq!((f.at, f.len), (Some(4), Some(5)));
    assert_eq!(f.severity, Severity::Error);
}

#[test]
fn repetition_is_reported() {
    let r = assess(
        speech(4.5, 0.5),
        Some("Der alte Mann ging langsam durch den dunklen Wald und sang leise und sang leise."),
    );
    assert!(!r.passed());
    assert!(codes(&r).contains(&FindingCode::Repetition));
    assert!(!codes(&r).contains(&FindingCode::Omission));
}

#[test]
fn clipping_is_reported() {
    let clipped: Vec<f32> = speech(4.5, 2.0)
        .into_iter()
        .map(|s| s.clamp(-1.0, 1.0))
        .collect();
    let r = assess(clipped, None);
    assert!(!r.passed());
    assert!(codes(&r).contains(&FindingCode::Clipping));
    assert!(r.metrics.signal.clipped_runs > 0);
}

#[test]
fn digital_silence_is_reported() {
    let r = assess(vec![0.0; RATE as usize * 4], None);
    assert!(!r.passed());
    assert_eq!(codes(&r), vec![FindingCode::Silent]);
}

#[test]
fn long_gap_and_trailing_silence_are_reported_with_positions() {
    let mut s = speech(1.5, 0.5);
    s.extend(vec![0.0; RATE as usize * 3]); // 3 s gap inside
    s.extend(speech(1.5, 0.5));
    s.extend(vec![0.0; RATE as usize * 2]); // 2 s trailing
    let r = assess(s, None);
    let gap = r
        .findings
        .iter()
        .find(|f| f.code == FindingCode::LongSilence)
        .unwrap();
    assert!(gap.at.unwrap().abs_diff(1500) <= 100, "{gap:?}");
    assert!(gap.len.unwrap().abs_diff(3000) <= 100);
    assert!(codes(&r).contains(&FindingCode::EdgeSilence));
}

#[test]
fn levels_are_held_against_limits() {
    let quiet = assess(speech(4.5, 0.01), None);
    assert!(
        codes(&quiet).contains(&FindingCode::PeakTooLow)
            || codes(&quiet).contains(&FindingCode::LevelLow)
    );
    let hot = assess(speech(4.5, 1.0), None);
    assert!(
        codes(&hot).contains(&FindingCode::LevelHigh)
            || codes(&hot).contains(&FindingCode::PeakTooHigh)
    );
}

#[test]
fn duration_is_checked_against_the_text() {
    // 65 characters in 0.4 s: truncated; in 60 s: stuck or padded.
    let short = assess(speech(0.4, 0.5), None);
    assert!(codes(&short).contains(&FindingCode::DurationTooShort));
    let long = assess(speech(60.0, 0.5), None);
    assert!(codes(&long).contains(&FindingCode::DurationTooLong));
}

#[test]
fn limits_are_configurable() {
    let loose = SignalLimits {
        max_edge_silence_ms: 10_000,
        ..SignalLimits::default()
    };
    let mut s = speech(2.0, 0.5);
    s.extend(vec![0.0; RATE as usize * 2]);
    let strict = assess(s.clone(), None);
    assert!(codes(&strict).contains(&FindingCode::EdgeSilence));
    let r = QualityReport::assess(
        "s1",
        &buffer(s),
        None,
        TEXT,
        None,
        &loose,
        &AsrLimits::default(),
    );
    assert!(!codes(&r).contains(&FindingCode::EdgeSilence));
}

#[test]
fn reports_round_trip_through_json_without_text() {
    let r = assess(speech(4.5, 0.5), Some("Der alte Mann ging und sang leise."));
    let json = serde_json::to_string(&r).unwrap();
    assert!(!json.contains("Mann") && !json.contains("alte"));
    let back: QualityReport = serde_json::from_str(&json).unwrap();
    assert_eq!(back, r);
}
