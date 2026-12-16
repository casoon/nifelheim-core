//! The check profile: thresholds of the book checks as data (ADR 0028).
//!
//! One versioned JSON file carries the common rules and per-genre sections that replace single
//! values. The default ships in the program ([`DEFAULT_PROFILE`]); a project or user file is an
//! overlay of the same schema, merged value by value before the result is validated strictly.
//! Every threshold keeps its provenance.

use std::{collections::BTreeMap, fmt};

use serde::{Deserialize, Serialize};

pub const PROFILE_FORMAT: &str = "nifelheim-check-profile";
pub const PROFILE_VERSION: u32 = 1;
/// The profile that ships with the program.
pub const DEFAULT_PROFILE: &str = include_str!("../profiles/check-default.json");
/// Largest profile file accepted.
pub const MAX_PROFILE_BYTES: usize = 256 << 10;

/// Where a threshold comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Provenance {
    /// Measured on reference material.
    Measured,
    /// Learned in a production and confirmed by listening.
    Experience,
    /// Not yet confirmed; provisional.
    Guess,
}

/// How serious a finding is. `Error` blocks the export, the others only report.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckSeverity {
    Hint,
    Warning,
    Error,
}

impl CheckSeverity {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Hint => "hint",
            Self::Warning => "warning",
            Self::Error => "error",
        }
    }
}

/// The kind of work a profile section applies to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Genre {
    /// One narrator reads (casting mode `single_narrator`).
    Reading,
    /// An ensemble plays (casting mode `ensemble`).
    Drama,
}

impl Genre {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Reading => "reading",
            Self::Drama => "drama",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "reading" => Some(Self::Reading),
            "drama" => Some(Self::Drama),
            _ => None,
        }
    }
}

/// One rule of the profile.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Rule {
    #[serde(default = "yes")]
    pub enabled: bool,
    pub source: Provenance,
    /// Short note on where the values come from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reference: Option<String>,
    /// Severity of rules without numeric thresholds; the default is fixed per rule.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub severity: Option<CheckSeverity>,
    /// Warning limit of a threshold rule.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub warn: Option<f64>,
    /// Error limit of a threshold rule; only rules with this set can block the export.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<f64>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub params: BTreeMap<String, f64>,
}

fn yes() -> bool {
    true
}

impl Rule {
    /// A named parameter; every parameter of a rule is checked to exist when the profile loads.
    pub fn param(&self, name: &str) -> f64 {
        self.params
            .get(name)
            .copied()
            .expect("rule parameter validated at load")
    }
}

/// Fields of a rule a genre section replaces.
#[derive(Debug, Clone, PartialEq, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct RulePatch {
    enabled: Option<bool>,
    source: Option<Provenance>,
    reference: Option<String>,
    severity: Option<CheckSeverity>,
    warn: Option<f64>,
    error: Option<f64>,
    #[serde(default)]
    params: BTreeMap<String, f64>,
}

impl RulePatch {
    fn apply(&self, rule: &mut Rule) {
        if let Some(v) = self.enabled {
            rule.enabled = v;
        }
        if let Some(v) = self.source {
            rule.source = v;
        }
        if self.reference.is_some() {
            rule.reference.clone_from(&self.reference);
        }
        if self.severity.is_some() {
            rule.severity = self.severity;
        }
        if self.warn.is_some() {
            rule.warn = self.warn;
        }
        if self.error.is_some() {
            rule.error = self.error;
        }
        for (k, v) in &self.params {
            rule.params.insert(k.clone(), *v);
        }
    }
}

#[derive(Debug, Clone, PartialEq, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct GenreSection {
    #[serde(default)]
    rules: BTreeMap<String, RulePatch>,
}

/// Settings that are not rules.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Measure {
    /// Chapters shorter than this are too short for statistics over pauses and dynamics.
    pub min_scope_seconds: f64,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
struct ProfileFile {
    format: String,
    version: u32,
    name: String,
    narrator_roles: Vec<String>,
    measure: Measure,
    rules: BTreeMap<String, Rule>,
    #[serde(default)]
    genres: BTreeMap<Genre, GenreSection>,
}

/// A layer over the shipped profile: the same schema, every field optional.
#[derive(Debug, Clone, PartialEq, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct Overlay {
    format: Option<String>,
    version: Option<u32>,
    name: Option<String>,
    narrator_roles: Option<Vec<String>>,
    measure: Option<Measure>,
    #[serde(default)]
    rules: BTreeMap<String, RulePatch>,
    #[serde(default)]
    genres: BTreeMap<Genre, GenreSection>,
}

/// What a rule id may carry.
struct RuleDef {
    id: &'static str,
    /// Has `warn`/`error` limits (and is violated by a value *below* them).
    thresholds: bool,
    params: &'static [&'static str],
}

const RULES: &[RuleDef] = &[
    RuleDef {
        id: "A-01",
        thresholds: true,
        params: &["min_pause_ms"],
    },
    RuleDef {
        id: "A-02",
        thresholds: true,
        params: &["min_pause_ms"],
    },
    RuleDef {
        id: "A-03",
        thresholds: true,
        params: &["min_pause_ms"],
    },
    RuleDef {
        id: "A-04",
        thresholds: true,
        params: &["min_pause_ms"],
    },
    RuleDef {
        id: "A-05",
        thresholds: true,
        params: &[],
    },
    RuleDef {
        id: "A-06",
        thresholds: false,
        params: &["min", "max", "margin"],
    },
    RuleDef {
        id: "B-01",
        thresholds: true,
        params: &[],
    },
    RuleDef {
        id: "B-02",
        thresholds: true,
        params: &[],
    },
    RuleDef {
        id: "B-03",
        thresholds: false,
        params: &["target_lufs", "tolerance_lu", "true_peak_dbtp"],
    },
    RuleDef {
        id: "R-01",
        thresholds: true,
        params: &["min_voiced_frames"],
    },
    RuleDef {
        id: "R-02",
        thresholds: false,
        params: &["min_roles", "min_segments"],
    },
    RuleDef {
        id: "R-03",
        thresholds: false,
        params: &["min_wpm", "max_wpm", "min_seconds"],
    },
    RuleDef {
        id: "O-01",
        thresholds: false,
        params: &["max_sentences", "max_words"],
    },
    RuleDef {
        id: "O-02",
        thresholds: true,
        params: &["min_pause_ms", "words_per_minute", "min_minutes"],
    },
    RuleDef {
        id: "O-03",
        thresholds: false,
        params: &["min_pause_ms"],
    },
    RuleDef {
        id: "O-04",
        thresholds: false,
        params: &["max_share", "min_says"],
    },
    RuleDef {
        id: "O-05",
        thresholds: false,
        params: &["min_pauses"],
    },
];

/// Why a profile was refused. Messages name fields and rules, never file content.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ProfileError {
    #[error("profile is not valid JSON or does not match the schema")]
    Invalid,
    #[error("profile is too large")]
    TooLarge,
    #[error("not a {PROFILE_FORMAT} file")]
    Format,
    #[error("profile version {found} is newer than {PROFILE_VERSION}")]
    TooNew { found: u32 },
    #[error("unknown rule {0}")]
    UnknownRule(String),
    #[error("rule {0} is missing")]
    MissingRule(String),
    #[error("rule {rule}: unknown or missing parameter {param}")]
    Param { rule: String, param: String },
    #[error("rule {0}: limits are not allowed here or not finite")]
    Limits(String),
    #[error("rule {0}: the error limit lies beyond the warning limit")]
    LimitOrder(String),
    #[error("rule {0}: a parameter is not finite")]
    NotFinite(String),
}

impl ProfileError {
    pub const fn code(&self) -> &'static str {
        match self {
            Self::Invalid => "profile_invalid",
            Self::TooLarge => "profile_too_large",
            Self::Format => "profile_format",
            Self::TooNew { .. } => "profile_too_new",
            Self::UnknownRule(_) => "profile_unknown_rule",
            Self::MissingRule(_) => "profile_missing_rule",
            Self::Param { .. } => "profile_param",
            Self::Limits(_) | Self::LimitOrder(_) => "profile_limits",
            Self::NotFinite(_) => "profile_not_finite",
        }
    }
}

/// The profile in force for one check: the common rules with the genre section applied.
#[derive(Debug, Clone, PartialEq)]
pub struct CheckProfile {
    pub name: String,
    pub version: u32,
    pub genre: Genre,
    /// Role ids that count as narrator in an ensemble (rule O-01).
    pub narrator_roles: Vec<String>,
    pub measure: Measure,
    rules: BTreeMap<String, Rule>,
}

impl fmt::Display for Genre {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

fn check_rule(
    id: &str,
    def: &RuleDef,
    warn: Option<f64>,
    error: Option<f64>,
) -> Result<(), ProfileError> {
    let finite = |v: Option<f64>| v.is_none_or(f64::is_finite);
    if !finite(warn) || !finite(error) || (!def.thresholds && (warn.is_some() || error.is_some())) {
        return Err(ProfileError::Limits(id.to_owned()));
    }
    if let (Some(w), Some(e)) = (warn, error)
        && e > w
    {
        return Err(ProfileError::LimitOrder(id.to_owned()));
    }
    Ok(())
}

fn def_of(id: &str) -> Result<&'static RuleDef, ProfileError> {
    RULES
        .iter()
        .find(|d| d.id == id)
        .ok_or_else(|| ProfileError::UnknownRule(id.to_owned()))
}

fn check_params(
    id: &str,
    def: &RuleDef,
    params: &BTreeMap<String, f64>,
) -> Result<(), ProfileError> {
    for (k, v) in params {
        if !def.params.contains(&k.as_str()) {
            return Err(ProfileError::Param {
                rule: id.to_owned(),
                param: k.clone(),
            });
        }
        if !v.is_finite() {
            return Err(ProfileError::NotFinite(id.to_owned()));
        }
    }
    Ok(())
}

impl CheckProfile {
    /// The shipped profile for `genre`.
    pub fn default_for(genre: Genre) -> Self {
        Self::load(&[], genre).expect("the shipped profile is valid")
    }

    /// The shipped profile for `genre`, then `overlays` in order (later wins). Each layer applies
    /// its common rules and then its section of `genre`, so a later layer's common value beats
    /// an earlier layer's genre value. The result is validated strictly.
    pub fn load(overlays: &[&str], genre: Genre) -> Result<Self, ProfileError> {
        let file: ProfileFile =
            serde_json::from_str(DEFAULT_PROFILE).map_err(|_| ProfileError::Invalid)?;
        if file.format != PROFILE_FORMAT {
            return Err(ProfileError::Format);
        }
        if !file.measure.min_scope_seconds.is_finite() {
            return Err(ProfileError::NotFinite("measure".into()));
        }
        for (id, rule) in &file.rules {
            let def = def_of(id)?;
            check_rule(id, def, rule.warn, rule.error)?;
            check_params(id, def, &rule.params)?;
        }
        for def in RULES {
            let rule = file
                .rules
                .get(def.id)
                .ok_or_else(|| ProfileError::MissingRule(def.id.to_owned()))?;
            if let Some(p) = def.params.iter().find(|p| !rule.params.contains_key(**p)) {
                return Err(ProfileError::Param {
                    rule: def.id.to_owned(),
                    param: (*p).to_owned(),
                });
            }
        }
        let mut profile = Self {
            name: file.name,
            version: file.version,
            genre,
            narrator_roles: file.narrator_roles,
            measure: file.measure,
            rules: file.rules,
        };
        if let Some(section) = file.genres.get(&genre) {
            profile.apply_rules(&section.rules)?;
        }
        for text in overlays {
            if text.len() > MAX_PROFILE_BYTES {
                return Err(ProfileError::TooLarge);
            }
            let over: Overlay = serde_json::from_str(text).map_err(|_| ProfileError::Invalid)?;
            if over.format.as_deref().is_some_and(|f| f != PROFILE_FORMAT) {
                return Err(ProfileError::Format);
            }
            if let Some(found) = over.version.filter(|v| *v > PROFILE_VERSION) {
                return Err(ProfileError::TooNew { found });
            }
            if let Some(n) = over.name {
                profile.name = n;
            }
            if let Some(r) = over.narrator_roles {
                profile.narrator_roles = r;
            }
            if let Some(m) = over.measure {
                if !m.min_scope_seconds.is_finite() {
                    return Err(ProfileError::NotFinite("measure".into()));
                }
                profile.measure.min_scope_seconds = m.min_scope_seconds;
            }
            profile.apply_rules(&over.rules)?;
            for (id, patch) in over.genres.values().flat_map(|s| &s.rules) {
                // Sections of other genres are checked but not applied.
                let def = def_of(id)?;
                check_rule(id, def, patch.warn, patch.error)?;
                check_params(id, def, &patch.params)?;
            }
            if let Some(section) = over.genres.get(&genre) {
                profile.apply_rules(&section.rules)?;
            }
        }
        for (id, rule) in &profile.rules {
            check_rule(id, def_of(id)?, rule.warn, rule.error)?;
        }
        Ok(profile)
    }

    fn apply_rules(&mut self, patches: &BTreeMap<String, RulePatch>) -> Result<(), ProfileError> {
        for (id, patch) in patches {
            let def = def_of(id)?;
            check_rule(id, def, patch.warn, patch.error)?;
            check_params(id, def, &patch.params)?;
            if let Some(rule) = self.rules.get_mut(id) {
                patch.apply(rule);
            }
        }
        Ok(())
    }

    /// The rule `id` if it is enabled.
    pub fn rule(&self, id: &str) -> Option<&Rule> {
        self.rules.get(id).filter(|r| r.enabled)
    }

    /// All rules (also disabled ones), for the report.
    pub fn rules(&self) -> &BTreeMap<String, Rule> {
        &self.rules
    }

    /// Whether `role` counts as narrator (case-insensitive id match).
    pub fn is_narrator(&self, role: &str) -> bool {
        self.narrator_roles
            .iter()
            .any(|r| r.eq_ignore_ascii_case(role))
    }
}

/// How a rule judges a value that must not fall below its limits: `Error` under `error`,
/// `Warning` under `warn`; the limit that was missed is returned with the severity.
pub(crate) fn judge_below(rule: &Rule, value: f64) -> Option<(CheckSeverity, f64)> {
    if let Some(e) = rule.error
        && value < e
    {
        return Some((CheckSeverity::Error, e));
    }
    if let Some(w) = rule.warn
        && value < w
    {
        return Some((CheckSeverity::Warning, w));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_shipped_profile_loads_for_every_genre() {
        for g in [Genre::Reading, Genre::Drama] {
            let p = CheckProfile::load(&[], g).unwrap();
            assert_eq!(p.name, "default");
            assert_eq!(p.rules().len(), RULES.len());
        }
    }

    #[test]
    fn reading_values_are_measured_and_drama_overrides_are_guesses() {
        let reading = CheckProfile::default_for(Genre::Reading);
        let a01 = reading.rule("A-01").unwrap();
        assert_eq!((a01.warn, a01.error), (Some(4.0), Some(2.0)));
        assert_eq!(a01.source, Provenance::Measured);
        let drama = CheckProfile::default_for(Genre::Drama);
        let a01 = drama.rule("A-01").unwrap();
        assert_eq!((a01.warn, a01.error), (Some(3.0), Some(1.5)));
        assert_eq!(a01.source, Provenance::Guess);
        // Fields the section does not name stay.
        assert_eq!(a01.param("min_pause_ms"), 700.0);
        assert_eq!(drama.rule("A-05").unwrap().warn, Some(0.10));
        assert_eq!(drama.rule("O-04").unwrap().param("max_share"), 0.9);
        assert_eq!(drama.rule("O-04").unwrap().param("min_says"), 6.0);
    }

    #[test]
    fn an_overlay_replaces_single_values_only() {
        let o = r#"{"rules":{"A-01":{"warn":5.0}},"genres":{"drama":{"rules":{"A-01":{"error":1.0}}}}}"#;
        let r = CheckProfile::load(&[o], Genre::Reading).unwrap();
        let a = r.rule("A-01").unwrap();
        assert_eq!((a.warn, a.error), (Some(5.0), Some(2.0)));
        assert_eq!(a.source, Provenance::Measured);
        // In an overlay the genre section beats its common rules.
        let d = CheckProfile::load(&[o], Genre::Drama).unwrap();
        let a = d.rule("A-01").unwrap();
        assert_eq!((a.warn, a.error), (Some(5.0), Some(1.0)));
        assert_eq!(a.source, Provenance::Guess);
    }

    #[test]
    fn a_later_layers_common_value_beats_the_shipped_genre_section() {
        let o = r#"{"rules":{"A-01":{"warn":2.5}}}"#;
        let a = CheckProfile::load(&[o], Genre::Drama).unwrap();
        assert_eq!(a.rule("A-01").unwrap().warn, Some(2.5));
        // Values it does not name keep the shipped genre section.
        assert_eq!(a.rule("A-01").unwrap().error, Some(1.5));
    }

    #[test]
    fn later_overlays_win_and_a_rule_can_be_switched_off() {
        let a = r#"{"rules":{"A-02":{"warn":9.0}}}"#;
        let b = r#"{"rules":{"A-02":{"warn":7.0},"A-03":{"enabled":false}}}"#;
        let p = CheckProfile::load(&[a, b], Genre::Reading).unwrap();
        assert_eq!(p.rule("A-02").unwrap().warn, Some(7.0));
        assert!(p.rule("A-03").is_none());
        assert_eq!(p.rules().len(), RULES.len());
    }

    #[test]
    fn invalid_profiles_are_refused() {
        let bad = |s: &str| CheckProfile::load(&[s], Genre::Reading).unwrap_err();
        assert_eq!(bad("not json"), ProfileError::Invalid);
        assert_eq!(bad(r#"{"surprise":1}"#), ProfileError::Invalid);
        assert_eq!(bad(r#"{"format":"other"}"#), ProfileError::Format);
        assert_eq!(bad(r#"{"version":2}"#), ProfileError::TooNew { found: 2 });
        assert_eq!(
            bad(r#"{"rules":{"X-99":{"source":"guess"}}}"#),
            ProfileError::UnknownRule("X-99".into())
        );
        assert!(matches!(
            bad(r#"{"rules":{"A-01":{"params":{"nope":1}}}}"#),
            ProfileError::Param { .. }
        ));
        assert_eq!(
            bad(r#"{"rules":{"A-01":{"warn":1.0,"error":2.0}}}"#),
            ProfileError::LimitOrder("A-01".into())
        );
        assert_eq!(
            bad(r#"{"rules":{"O-01":{"warn":1.0}}}"#),
            ProfileError::Limits("O-01".into())
        );
        assert_eq!(
            bad(r#"{"genres":{"opera":{"rules":{}}}}"#),
            ProfileError::Invalid
        );
        assert_eq!(
            bad(r#"{"genres":{"drama":{"rules":{"A-09":{"warn":1.0}}}}}"#),
            ProfileError::UnknownRule("A-09".into())
        );
        assert_eq!(
            bad(&" ".repeat(MAX_PROFILE_BYTES + 1)),
            ProfileError::TooLarge
        );
    }

    #[test]
    fn the_judge_prefers_the_error_limit() {
        let p = CheckProfile::default_for(Genre::Reading);
        let r = p.rule("A-01").unwrap();
        assert_eq!(judge_below(r, 1.0), Some((CheckSeverity::Error, 2.0)));
        assert_eq!(judge_below(r, 3.0), Some((CheckSeverity::Warning, 4.0)));
        assert_eq!(judge_below(r, 5.0), None);
    }

    #[test]
    fn narrator_roles_match_case_insensitively() {
        let p = CheckProfile::default_for(Genre::Drama);
        assert!(p.is_narrator("Narrator") && p.is_narrator("erzaehler"));
        assert!(!p.is_narrator("oren"));
    }
}
