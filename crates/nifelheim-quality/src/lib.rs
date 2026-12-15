//! Automatic quality checks for generated speech (ADR 0009).
//!
//! Pure functions over decoded audio and plain transcript strings: no model, no I/O, no
//! process. The ASR transcript comes from `nifelheim-transcribe`; this crate only compares text.
//! Reports carry codes, positions and measured values, never manuscript text (NFR-08).
//!
//! * [`compare_text`]: normalized target text against the ASR transcript (omission,
//!   repetition, word error rate; `QA-02`).
//! * [`check_signal`]: level, peak, clipping, silence and duration against configurable
//!   limits (`QA-03`).
//! * [`QualityReport`]: both results of one segment version.
//! * [`decide`]: retry limit (`QA-04`).
//! * [`ListeningRating`]: subjective rating and release (`QA-05`).

mod asr;
mod rating;
mod report;
mod retry;
mod signal;

pub use asr::{AsrComparison, AsrLimits, Omission, Repetition, compare_text, normalize_words};
pub use rating::{ListeningRating, RatingError, Verdict};
pub use report::{Finding, FindingCode, Metrics, QualityReport, Severity};
pub use retry::{Decision, RetryPolicy, decide};
pub use signal::{SignalLimits, SignalMeasure, check_signal, measure};
