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
//! * [`CheckProfile`], [`check_onml`], [`AudioCheck`]: the book checks against a profile file of
//!   thresholds (`nifelheim check`, ADR 0028).
//! * [`ListeningRating`]: subjective rating and release (`QA-05`).

mod asr;
mod audio_check;
mod check;
mod numerals;
mod onml_check;
mod profile;
mod prosody;
mod rating;
mod report;
mod retry;
mod signal;

pub use asr::{
    AsrComparison, AsrLimits, Omission, Repetition, compare_text, count_words, normalize_words,
};
pub use audio_check::{AudioCheck, AudioReport, BookMeasure, RoleMeasure, ScopeMeasure, Span};
pub use check::{CheckFinding, Skipped};
pub use onml_check::{Narration, check_onml, count_sentences};
pub use profile::{
    CheckProfile, CheckSeverity, DEFAULT_PROFILE, Genre, MAX_PROFILE_BYTES, PROFILE_FORMAT,
    PROFILE_VERSION, ProfileError, Provenance, Rule,
};
pub use rating::{ListeningRating, RatingError, Verdict};
pub use report::{Finding, FindingCode, Metrics, QualityReport, Severity};
pub use retry::{Decision, RetryPolicy, decide};
pub use signal::{SignalLimits, SignalMeasure, check_signal, measure};
