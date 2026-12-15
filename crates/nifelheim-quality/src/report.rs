use serde::{Deserialize, Serialize};

use crate::{AsrComparison, AsrLimits, SignalLimits, SignalMeasure, signal};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    /// Blocks the standard export until the segment is re-rendered or released by hand.
    Error,
    /// Visible, does not block.
    Warning,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FindingCode {
    Omission,
    Repetition,
    TranscriptMismatch,
    Clipping,
    PeakTooHigh,
    PeakTooLow,
    LevelLow,
    LevelHigh,
    Silent,
    EdgeSilence,
    LongSilence,
    DurationTooShort,
    DurationTooLong,
    /// The ASR step was requested but failed: the text could not be compared.
    AsrFailed,
}

impl FindingCode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Omission => "omission",
            Self::Repetition => "repetition",
            Self::TranscriptMismatch => "transcript_mismatch",
            Self::Clipping => "clipping",
            Self::PeakTooHigh => "peak_too_high",
            Self::PeakTooLow => "peak_too_low",
            Self::LevelLow => "level_low",
            Self::LevelHigh => "level_high",
            Self::Silent => "silent",
            Self::EdgeSilence => "edge_silence",
            Self::LongSilence => "long_silence",
            Self::DurationTooShort => "duration_too_short",
            Self::DurationTooLong => "duration_too_long",
            Self::AsrFailed => "asr_failed",
        }
    }
}

/// One finding: a code, the measured value, the limit it was held against and, where it has
/// one, a position (milliseconds in the audio, or word index in the target text). No text.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Finding {
    pub code: FindingCode,
    pub severity: Severity,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<f64>,
    /// Start of the finding: milliseconds for signal findings, word index for text findings.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at: Option<u64>,
    /// Size of the finding (words, milliseconds); see `code`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub len: Option<u64>,
}

impl Finding {
    /// The ASR comparison could not run; `code` is the transcriber's error code (not stored).
    pub fn asr_failed() -> Self {
        Self::error(FindingCode::AsrFailed)
    }

    pub(crate) fn error(code: FindingCode) -> Self {
        Self {
            code,
            severity: Severity::Error,
            value: None,
            limit: None,
            at: None,
            len: None,
        }
    }

    pub(crate) fn value(mut self, value: f64, limit: f64) -> Self {
        self.value = Some(value);
        self.limit = Some(limit);
        self
    }

    pub(crate) fn span(mut self, at: u64, len: u64) -> Self {
        self.at = Some(at);
        self.len = Some(len);
        self
    }
}

/// Measured values of one segment version.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Metrics {
    #[serde(flatten)]
    pub signal: SignalMeasure,
    /// Word error rate against the ASR transcript, if one was compared.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wer: Option<f64>,
}

/// Result of all checks of one segment version.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct QualityReport {
    pub segment: String,
    pub metrics: Metrics,
    pub findings: Vec<Finding>,
    /// Whether the ASR comparison ran; without it only the signal checks speak.
    pub asr_checked: bool,
}

impl QualityReport {
    /// No finding of severity `Error`.
    pub fn passed(&self) -> bool {
        self.findings.iter().all(|f| f.severity != Severity::Error)
    }

    /// Runs the signal checks and, with a transcript, the text comparison.
    pub fn assess(
        segment: &str,
        buffer: &nifelheim_audio::AudioBuffer,
        expected_chars: Option<usize>,
        target_text: &str,
        transcript: Option<&str>,
        signal_limits: &SignalLimits,
        asr_limits: &AsrLimits,
    ) -> Self {
        let measure = signal::measure(buffer, signal_limits);
        let mut findings = signal::findings(&measure, expected_chars, signal_limits);
        let mut wer = None;
        if let Some(ist) = transcript {
            let cmp: AsrComparison = crate::compare_text(target_text, ist, asr_limits);
            wer = Some(cmp.wer);
            findings.extend(cmp.findings(asr_limits));
        }
        Self {
            segment: segment.to_owned(),
            metrics: Metrics {
                signal: measure,
                wer,
            },
            findings,
            asr_checked: transcript.is_some(),
        }
    }
}
