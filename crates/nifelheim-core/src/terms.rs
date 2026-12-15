//! Terms of use and the one provable acceptance (ADR 0024).
//!
//! The text is a versioned file of the repository (`docs/terms/terms-<lang>.md`, built in with
//! `include_str!`). A person accepts it once; the acceptance is one line in the append-only
//! protocol `terms.jsonl` of the data directory (version, SHA-256 of the text, time in UTC,
//! program version, actor). It counts only for the text it names: a changed text, with or
//! without a new version number, needs a new acceptance. Everything that creates, clones or uses
//! a voice, and every export, calls `ensure_accepted` at its existing rights gate; without an
//! acceptance of the current text it fails with `terms_not_accepted`. Only a person can accept
//! (`Actor::Human`), an agent gets `terms_requires_human`.

use std::{
    io::Write as _,
    path::{Path, PathBuf},
};

use nifelheim_project::{now_ms, sha256_hex};
use serde::{Deserialize, Serialize};

use crate::{CoreError, locks::Actor};

/// File of the protocol below the data directory.
pub const TERMS_FILE: &str = "terms.jsonl";

const TERMS_DE: &str = include_str!("../../../docs/terms/terms-de.md");
const TERMS_EN: &str = include_str!("../../../docs/terms/terms-en.md");

/// Language of a text of the terms.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TermsLang {
    De,
    En,
}

impl TermsLang {
    pub const ALL: [Self; 2] = [Self::De, Self::En];

    pub fn code(self) -> &'static str {
        match self {
            Self::De => "de",
            Self::En => "en",
        }
    }

    pub fn parse(code: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|l| l.code() == code)
    }
}

/// One text of the terms with its version and checksum.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Terms {
    pub lang: TermsLang,
    /// From the line `Version: <x>` of the text.
    pub version: String,
    /// Lowercase hex SHA-256 over the text bytes.
    pub sha256: String,
    pub text: String,
}

impl Terms {
    /// Builds the terms from a text; the text must carry a line `Version: <x>`.
    pub fn new(lang: TermsLang, text: &str) -> Result<Self, CoreError> {
        let version = text
            .lines()
            .find_map(|l| l.strip_prefix("Version:"))
            .map(str::trim)
            .filter(|v| !v.is_empty() && v.len() <= 32)
            .ok_or(CoreError::InvalidInput("terms version"))?;
        Ok(Self {
            lang,
            version: version.to_owned(),
            sha256: sha256_hex(text.as_bytes()),
            text: text.to_owned(),
        })
    }

    /// The built-in text of the current program version.
    pub fn builtin(lang: TermsLang) -> Self {
        let text = match lang {
            TermsLang::De => TERMS_DE,
            TermsLang::En => TERMS_EN,
        };
        Self::new(lang, text).expect("built-in terms carry a version line")
    }

    /// All built-in texts.
    pub fn builtin_all() -> Vec<Self> {
        TermsLang::ALL.into_iter().map(Self::builtin).collect()
    }
}

/// One line of `terms.jsonl`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TermsRecord {
    pub version: String,
    pub lang: TermsLang,
    pub sha256: String,
    /// RFC 3339, UTC.
    pub accepted_at: String,
    pub accepted_at_ms: i64,
    /// Version of the program that recorded the acceptance.
    pub program_version: String,
    /// `human:<name>`.
    pub actor: String,
}

/// State of the acceptance for the current texts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TermsStatus {
    pub accepted: bool,
    /// Version of the current texts.
    pub current_version: String,
    /// The latest acceptance that matches a current text.
    pub accepted_record: Option<TermsRecord>,
    /// Lines in the protocol (all versions).
    pub records: usize,
}

/// Formats milliseconds since the Unix epoch as RFC 3339 in UTC.
fn rfc3339(ms: i64) -> String {
    let secs = ms.div_euclid(1000);
    let (days, rem) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    // Days to civil date (proleptic Gregorian), after H. Hinnant.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    )
}

fn path(data_dir: &Path) -> PathBuf {
    data_dir.join(TERMS_FILE)
}

/// Reads the protocol; unreadable lines are skipped (they never count as an acceptance).
fn read_records(data_dir: &Path) -> Result<Vec<TermsRecord>, CoreError> {
    let bytes = match std::fs::read(path(data_dir)) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e.into()),
    };
    Ok(bytes
        .split(|b| *b == b'\n')
        .filter(|l| !l.is_empty())
        .filter_map(|l| serde_json::from_slice(l).ok())
        .collect())
}

/// The status of the acceptance against `current`.
pub fn status_for(data_dir: &Path, current: &[Terms]) -> Result<TermsStatus, CoreError> {
    let records = read_records(data_dir)?;
    let accepted_record = records
        .iter()
        .rev()
        .find(|r| {
            current
                .iter()
                .any(|t| t.lang == r.lang && t.version == r.version && t.sha256 == r.sha256)
        })
        .cloned();
    Ok(TermsStatus {
        accepted: accepted_record.is_some(),
        current_version: current
            .first()
            .map(|t| t.version.clone())
            .unwrap_or_default(),
        accepted_record,
        records: records.len(),
    })
}

/// Records the acceptance of `terms` by a person. The line is on disk before this returns; a
/// failure is an error and nothing is accepted. Only appends, never rewrites the protocol.
pub fn accept_for(
    data_dir: &Path,
    terms: &Terms,
    actor: &Actor,
    program_version: &str,
) -> Result<TermsRecord, CoreError> {
    actor.require_human("terms")?;
    let at = now_ms();
    let record = TermsRecord {
        version: terms.version.clone(),
        lang: terms.lang,
        sha256: terms.sha256.clone(),
        accepted_at: rfc3339(at),
        accepted_at_ms: at,
        program_version: program_version.to_owned(),
        actor: actor.by(),
    };
    let mut line = serde_json::to_vec(&record).map_err(|_| CoreError::InvalidInput("terms"))?;
    line.push(b'\n');
    std::fs::create_dir_all(data_dir)?;
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path(data_dir))?;
    f.write_all(&line)?;
    f.sync_all()?;
    tracing::info!(version = %record.version, "terms accepted");
    Ok(record)
}

/// The status for the built-in texts; needs no open core.
pub fn status(data_dir: &Path) -> Result<TermsStatus, CoreError> {
    status_for(data_dir, &Terms::builtin_all())
}

/// A person accepts the built-in text in `lang`; needs no open core. An agent gets
/// `terms_requires_human`.
pub fn accept(data_dir: &Path, actor: &Actor, lang: TermsLang) -> Result<TermsRecord, CoreError> {
    accept_for(
        data_dir,
        &Terms::builtin(lang),
        actor,
        env!("CARGO_PKG_VERSION"),
    )
}

/// The central check: fails with [`CoreError::TermsNotAccepted`] unless a person accepted the
/// current text. Called at the rights gates of voices and exports, nowhere else.
pub(crate) fn ensure_accepted(data_dir: &Path) -> Result<(), CoreError> {
    ensure_accepted_for(data_dir, &Terms::builtin_all())
}

pub fn ensure_accepted_for(data_dir: &Path, current: &[Terms]) -> Result<(), CoreError> {
    if status_for(data_dir, current)?.accepted {
        Ok(())
    } else {
        Err(CoreError::TermsNotAccepted)
    }
}

impl<E: nifelheim_engine::Engine + 'static> crate::Core<E> {
    /// The built-in text of the terms.
    pub fn terms_text(&self, lang: TermsLang) -> Terms {
        Terms::builtin(lang)
    }

    /// Whether a person accepted the current text.
    pub fn terms_status(&self) -> Result<TermsStatus, CoreError> {
        status(self.data_dir())
    }

    /// A person accepts the text in `lang`. An agent gets `terms_requires_human`.
    pub fn terms_accept(&self, actor: &Actor, lang: TermsLang) -> Result<TermsRecord, CoreError> {
        accept(self.data_dir(), actor, lang)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rfc3339_known_points() {
        assert_eq!(rfc3339(0), "1970-01-01T00:00:00Z");
        assert_eq!(
            rfc3339(1_781_222_400_000 + 3_661_000),
            "2026-06-12T01:01:01Z"
        );
        assert_eq!(rfc3339(951_782_400_000), "2000-02-29T00:00:00Z");
    }

    #[test]
    fn builtin_texts_carry_the_same_version() {
        let (de, en) = (Terms::builtin(TermsLang::De), Terms::builtin(TermsLang::En));
        assert_eq!(de.version, en.version);
        assert_ne!(de.sha256, en.sha256);
        assert!(
            de.text
                .contains("Entwurf, vor Veröffentlichung juristisch zu prüfen")
        );
        assert!(
            en.text
                .contains("to be reviewed by a lawyer before publication")
        );
    }
}
