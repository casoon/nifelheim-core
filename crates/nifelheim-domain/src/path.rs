use std::{fmt, str::FromStr};

use serde::{Deserialize, Serialize};

use crate::error::DomainError;

const MAX_PATH_LEN: usize = 1024;
const MAX_COMPONENT_LEN: usize = 255;

/// Reason a path was rejected. Never contains the offending input (NFR-08).
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum PathError {
    #[error("empty path")]
    Empty,
    #[error("path too long")]
    TooLong,
    #[error("absolute path")]
    Absolute,
    #[error("path traversal or empty/dot component")]
    Traversal,
    #[error("backslash")]
    Backslash,
    #[error("NUL or control character")]
    Control,
    #[error("disallowed character")]
    DisallowedChar,
}

/// Relative, forward-slash separated project path that is safe to join and pass on (SEC-03).
///
/// Allowed per component: alphanumerics (incl. non-ASCII letters), `_`, `-`, `.`.
/// Rejected: `..`/`.`/empty components, absolute paths, backslashes, drive prefixes,
/// control characters, whitespace, shell metacharacters, leading `-` or `.`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct SafePath(String);

impl SafePath {
    pub fn new(input: impl Into<String>) -> Result<Self, PathError> {
        let s = input.into();
        validate(&s)?;
        Ok(Self(s))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Iterates over the validated components.
    pub fn components(&self) -> impl Iterator<Item = &str> {
        self.0.split('/')
    }
}

fn validate(s: &str) -> Result<(), PathError> {
    if s.is_empty() {
        return Err(PathError::Empty);
    }
    if s.len() > MAX_PATH_LEN {
        return Err(PathError::TooLong);
    }
    if s.chars().any(char::is_control) {
        return Err(PathError::Control);
    }
    if s.contains('\\') {
        return Err(PathError::Backslash);
    }
    if s.starts_with('/') {
        return Err(PathError::Absolute);
    }
    for comp in s.split('/') {
        // Covers "", ".", "..", hidden files and option-like names.
        if comp.is_empty() || comp.starts_with(['.', '-']) {
            return Err(PathError::Traversal);
        }
        if comp.len() > MAX_COMPONENT_LEN {
            return Err(PathError::TooLong);
        }
        // Drive prefixes (`C:`) and shell metacharacters fail this whitelist.
        if !comp
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, '_' | '-' | '.'))
        {
            return Err(PathError::DisallowedChar);
        }
    }
    Ok(())
}

impl fmt::Display for SafePath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl FromStr for SafePath {
    type Err = PathError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::new(s)
    }
}

impl TryFrom<String> for SafePath {
    type Error = DomainError;

    fn try_from(s: String) -> Result<Self, Self::Error> {
        Ok(Self::new(s)?)
    }
}

impl From<SafePath> for String {
    fn from(p: SafePath) -> Self {
        p.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_valid() {
        for p in [
            "a",
            "assets/seg_01.wav",
            "audio/Käpitel-1/out.v2.wav",
            "x.y/z",
        ] {
            let sp = SafePath::new(p).unwrap();
            assert_eq!(sp.as_str(), p);
            assert_eq!(sp.to_string(), p);
        }
    }

    #[test]
    fn rejects_attacks() {
        let cases: &[(&str, PathError)] = &[
            ("", PathError::Empty),
            ("/etc/passwd", PathError::Absolute),
            ("..", PathError::Traversal),
            ("../x", PathError::Traversal),
            ("a/../b", PathError::Traversal),
            ("a/..", PathError::Traversal),
            ("./a", PathError::Traversal),
            ("a//b", PathError::Traversal),
            ("a/", PathError::Traversal),
            (".hidden", PathError::Traversal),
            ("-rf", PathError::Traversal),
            ("a\0b", PathError::Control),
            ("a\nb", PathError::Control),
            ("a\\b", PathError::Backslash),
            ("..\\x", PathError::Backslash),
            ("C:\\x", PathError::Backslash),
            ("C:x", PathError::DisallowedChar),
            ("a b", PathError::DisallowedChar),
            ("a;b", PathError::DisallowedChar),
            ("a|b", PathError::DisallowedChar),
            ("a&b", PathError::DisallowedChar),
            ("$(x)", PathError::DisallowedChar),
            ("`x`", PathError::DisallowedChar),
            ("a>b", PathError::DisallowedChar),
            ("a*b", PathError::DisallowedChar),
            ("~/x", PathError::DisallowedChar),
            ("a%2e%2e", PathError::DisallowedChar),
            ("a\u{202e}b", PathError::DisallowedChar),
        ];
        for (input, expected) in cases {
            assert_eq!(SafePath::new(*input), Err(*expected), "{input:?}");
        }
    }

    #[test]
    fn rejects_too_long() {
        assert_eq!(SafePath::new("a".repeat(256)), Err(PathError::TooLong));
        let long = vec!["abcdefgh"; 200].join("/");
        assert_eq!(SafePath::new(long), Err(PathError::TooLong));
    }

    #[test]
    fn serde_validates() {
        let p: SafePath = serde_json::from_str("\"a/b.wav\"").unwrap();
        assert_eq!(serde_json::to_string(&p).unwrap(), "\"a/b.wav\"");
        assert!(serde_json::from_str::<SafePath>("\"../x\"").is_err());
    }

    #[test]
    fn error_does_not_leak_input() {
        let msg = DomainError::from(SafePath::new("../secret-text").unwrap_err()).to_string();
        assert!(!msg.contains("secret"));
    }
}
