//! Version handling: namespace carries the major version, `version` the minor.

use crate::{ast::Document, error::ErrorCode};

/// Namespace of ONML 1.x.
pub const NAMESPACE: &str = "urn:opennarration:onml:1";
/// Prefix shared by all ONML namespaces; a different suffix means an unsupported major version.
pub const NAMESPACE_PREFIX: &str = "urn:opennarration:onml:";
/// Namespace of the format under its earlier name NFML 1.0 (`.nfml`). Read as ONML 1.0 with the
/// warning `legacy_nfml`; never written.
pub const LEGACY_NFML_NAMESPACE: &str = "urn:nifelheim:nfml:1";
/// Prefix of all NFML namespaces; a different suffix means an unsupported major version.
pub const LEGACY_NFML_NAMESPACE_PREFIX: &str = "urn:nifelheim:nfml:";
/// Namespace of the format under its first name OAML 1.0 (`.oaml`). Read as ONML 1.0 with the
/// warning `legacy_oaml`; never written.
pub const LEGACY_OAML_NAMESPACE: &str = "urn:ordliva:oaml:1";
/// Prefix of all OAML namespaces; a different suffix means an unsupported major version.
pub const LEGACY_OAML_NAMESPACE_PREFIX: &str = "urn:ordliva:oaml:";

/// Earlier name of the format under which a document was read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LegacyKind {
    /// NFML 1.0, namespace `urn:nifelheim:nfml:1`.
    Nfml,
    /// OAML 1.0, namespace `urn:ordliva:oaml:1`.
    Oaml,
}

impl LegacyKind {
    /// Stable code of the warning for documents in this legacy namespace.
    pub const fn warning_code(self) -> &'static str {
        match self {
            Self::Nfml => "legacy_nfml",
            Self::Oaml => "legacy_oaml",
        }
    }

    /// Message of that warning.
    pub const fn warning_message(self) -> &'static str {
        match self {
            Self::Nfml => {
                "legacy NFML namespace urn:nifelheim:nfml:1; read as ONML 1.0, migrate with `nifelheim onml migrate`"
            }
            Self::Oaml => {
                "legacy OAML namespace urn:ordliva:oaml:1; read as ONML 1.0, migrate with `nifelheim onml migrate`"
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Version {
    pub major: u32,
    pub minor: u32,
}

/// Version this crate reads and writes.
pub const CURRENT: Version = Version { major: 1, minor: 0 };

impl Version {
    /// Parses `MAJOR.MINOR` (digits only).
    pub fn parse(s: &str) -> Option<Self> {
        let (major, minor) = s.split_once('.')?;
        let num = |p: &str| {
            (!p.is_empty() && p.len() <= 4 && p.bytes().all(|b| b.is_ascii_digit()))
                .then(|| p.parse().ok())
                .flatten()
        };
        Some(Self {
            major: num(major)?,
            minor: num(minor)?,
        })
    }

    pub fn as_string(self) -> String {
        format!("{}.{}", self.major, self.minor)
    }
}

/// One step that upgrades a document from `from` to `to`.
struct Migration {
    from: Version,
    to: Version,
    apply: fn(&mut Document),
}

/// Registered migrations. Empty while 1.0 is the only released version; a future 1.1 adds an
/// entry here instead of changing the parser's contract.
const MIGRATIONS: &[Migration] = &[];

/// Whether a document of version `from` can be read (is current or has a migration chain).
pub fn can_migrate(from: Version) -> bool {
    let mut v = from;
    // Bounded: a chain longer than the table would loop.
    for _ in 0..=MIGRATIONS.len() {
        if v == CURRENT {
            return true;
        }
        match MIGRATIONS.iter().find(|m| m.from == v) {
            Some(m) => v = m.to,
            None => return false,
        }
    }
    false
}

/// Brings a document read as version `from` up to [`CURRENT`].
pub fn migrate(mut doc: Document, from: Version) -> Result<Document, ErrorCode> {
    let mut v = from;
    while v != CURRENT {
        let step = MIGRATIONS
            .iter()
            .find(|m| m.from == v)
            .ok_or(ErrorCode::UnsupportedVersion)?;
        (step.apply)(&mut doc);
        v = step.to;
    }
    Ok(doc)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_versions() {
        assert_eq!(Version::parse("1.0"), Some(CURRENT));
        for bad in [
            "", "1", "1.", ".0", "a.b", "1.0.0", "-1.0", "1.+0", "99999.0",
        ] {
            assert_eq!(Version::parse(bad), None, "{bad}");
        }
    }
}
