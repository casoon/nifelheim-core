//! The suite file: what is measured, with which text and voice, how often.

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::BenchError;

pub const SCHEMA_VERSION: u32 = 1;
const MAX_TEXT_CHARS: usize = 20_000;
const MAX_MODELS: usize = 16;
const MAX_RUNS: u32 = 20;
const MAX_WARMUP: u32 = 5;
const MAX_SUITE_BYTES: usize = 256 << 10;

/// Identical reference text and voice for every model (`MOD-05`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Suite {
    pub schema_version: u32,
    pub name: String,
    /// Reference text. Blank lines separate segments.
    pub text: String,
    /// Voice profile id; it must be released for production. Without it the model's default
    /// speaker speaks.
    #[serde(default)]
    pub voice: Option<String>,
    /// Catalog model ids, compared in this order.
    pub models: Vec<String>,
    /// Measured runs per model.
    pub runs: u32,
    /// Runs before the measured ones that are not counted.
    #[serde(default)]
    pub warmup: u32,
}

impl Suite {
    /// The suite `nifelheim bench --example-suite` prints. Text is the placeholder of a user's
    /// own reference text.
    pub fn example() -> Self {
        Self {
            schema_version: SCHEMA_VERSION,
            name: "reference-text-de".into(),
            text: "Dies ist ein kurzer Referenztext für den Modellvergleich. Er enthält Zahlen wie 1984 und 3,5 Prozent.\n\nDer zweite Absatz prüft Betonung und Pausen, auch über einen längeren Satz mit Nebensatz hinweg.".into(),
            voice: None,
            models: vec!["<model-id>".into()],
            runs: 3,
            warmup: 1,
        }
    }

    pub fn parse(bytes: &[u8]) -> Result<Self, BenchError> {
        if bytes.len() > MAX_SUITE_BYTES {
            return Err(BenchError::InvalidSuite("file too large"));
        }
        let suite: Self = serde_json::from_slice(bytes)
            .map_err(|_| BenchError::InvalidSuite("not a suite document"))?;
        suite.validate()?;
        Ok(suite)
    }

    pub fn validate(&self) -> Result<(), BenchError> {
        let bad = |why| Err(BenchError::InvalidSuite(why));
        if self.schema_version != SCHEMA_VERSION {
            return bad("unsupported schema_version");
        }
        if self.name.trim().is_empty() || self.name.chars().count() > 80 {
            return bad("name");
        }
        if self.text.trim().is_empty() || self.text.chars().count() > MAX_TEXT_CHARS {
            return bad("text");
        }
        if self.models.is_empty() || self.models.len() > MAX_MODELS {
            return bad("models");
        }
        let mut seen = std::collections::BTreeSet::new();
        if self
            .models
            .iter()
            .any(|m| m.trim().is_empty() || !seen.insert(m))
        {
            return bad("models must be unique and not empty");
        }
        if self.runs == 0 || self.runs > MAX_RUNS {
            return bad("runs");
        }
        if self.warmup > MAX_WARMUP {
            return bad("warmup");
        }
        Ok(())
    }

    /// The paragraphs, which are the segments of every run.
    pub fn segments(&self) -> Vec<String> {
        self.text
            .split("\n\n")
            .map(str::trim)
            .filter(|p| !p.is_empty())
            .map(str::to_owned)
            .collect()
    }

    /// SHA-256 of the canonical form (field order of the struct, no whitespace).
    pub fn sha256(&self) -> String {
        let canonical = serde_json::to_vec(self).unwrap_or_default();
        Sha256::digest(canonical)
            .iter()
            .fold(String::new(), |mut s, b| {
                s.push_str(&format!("{b:02x}"));
                s
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_example_is_valid_and_its_hash_is_stable() {
        let s = Suite::example();
        s.validate().unwrap();
        assert_eq!(s.sha256(), Suite::example().sha256());
        assert_eq!(s.sha256().len(), 64);
        let mut other = s.clone();
        other.runs += 1;
        assert_ne!(s.sha256(), other.sha256());
        // Whitespace in the file does not matter, the content does.
        let pretty = serde_json::to_vec_pretty(&s).unwrap();
        assert_eq!(Suite::parse(&pretty).unwrap().sha256(), s.sha256());
    }

    #[test]
    fn rejects_unusable_suites() {
        let ok = Suite::example();
        let cases: [fn(&mut Suite); 9] = [
            |s| s.schema_version = 2,
            |s| s.name = " ".into(),
            |s| s.text = "\n\n".into(),
            |s| s.models.clear(),
            |s| s.models = vec!["a".into(), "a".into()],
            |s| s.models = vec!["".into()],
            |s| s.runs = 0,
            |s| s.runs = 21,
            |s| s.warmup = 6,
        ];
        for mutate in cases {
            let mut s = ok.clone();
            mutate(&mut s);
            assert!(s.validate().is_err(), "{s:?}");
        }
        assert!(Suite::parse(b"{}").is_err());
        assert!(Suite::parse(br#"{"schema_version":1,"extra":1}"#).is_err());
        assert!(Suite::parse(&vec![b' '; MAX_SUITE_BYTES + 1]).is_err());
    }

    #[test]
    fn segments_are_the_paragraphs() {
        let s = Suite::example();
        assert_eq!(s.segments().len(), 2);
    }
}
