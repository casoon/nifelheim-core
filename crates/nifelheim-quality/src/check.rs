//! Findings of the book checks (ADR 0028): a rule id, a severity, a scope and numbers. Never
//! manuscript text (NFR-08).

use serde::{Deserialize, Serialize};

use crate::profile::{CheckSeverity, Provenance, Rule};

/// One finding of a book check.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CheckFinding {
    /// Rule id (`A-01`, `O-03`, `Q-01`).
    pub rule: String,
    pub severity: CheckSeverity,
    /// What was measured: `book`, `chapter:<id>`, `role:<id>`, `scene:<id>`, `say:<id>`,
    /// `segment:<id>` or `file`.
    pub scope: String,
    /// Position in the audio of the scope in milliseconds, where the rule has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<f64>,
    /// Provenance of the threshold.
    pub source: Provenance,
    /// A person released this finding for the current state of the book.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub released: bool,
}

impl CheckFinding {
    pub(crate) fn new(
        rule_id: &str,
        rule: &Rule,
        severity: CheckSeverity,
        scope: impl Into<String>,
    ) -> Self {
        Self {
            rule: rule_id.to_owned(),
            severity,
            scope: scope.into(),
            at_ms: None,
            value: None,
            limit: None,
            source: rule.source,
            released: false,
        }
    }

    /// A finding of the transcript comparison (`Q-01` omission, `Q-02` repetition, `Q-03`
    /// mismatch): an error, as in ADR 0009.
    pub(crate) fn transcript(rule: &str, segment: &str, value: f64, limit: f64) -> Self {
        Self {
            rule: rule.to_owned(),
            severity: CheckSeverity::Error,
            scope: format!("segment:{segment}"),
            at_ms: None,
            value: Some(round(value)),
            limit: Some(round(limit)),
            source: Provenance::Experience,
            released: false,
        }
    }

    pub(crate) fn measured(mut self, value: f64, limit: f64) -> Self {
        self.value = Some(round(value));
        self.limit = Some(round(limit));
        self
    }

    /// Identifies the finding for a release: rule and scope.
    pub fn key(&self) -> String {
        format!("{}@{}", self.rule, self.scope)
    }

    /// Blocks the export: an error that nobody released.
    pub fn blocks(&self) -> bool {
        self.severity == CheckSeverity::Error && !self.released
    }
}

/// Rules that did not run, and why. A skipped rule is never a passed rule.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Skipped {
    pub rules: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
    pub reason: String,
}

impl Skipped {
    pub fn new(rules: &[&str], scope: Option<&str>, reason: &str) -> Self {
        Self {
            rules: rules.iter().map(|r| (*r).to_owned()).collect(),
            scope: scope.map(str::to_owned),
            reason: reason.to_owned(),
        }
    }
}

/// Four decimals: enough for every limit, short in the report.
pub(crate) fn round(v: f64) -> f64 {
    (v * 10_000.0).round() / 10_000.0
}
