//! Sidecar source map (ADR 0004): ONML element id -> block id and `[start, end)` in Unicode
//! codepoints relative to the block start. A map belongs to exactly one extraction hash.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

use crate::{error::ProjectError, manuscript::Manuscript};

/// Version 2 adds the optional line anchor of an entry (ADR 0004, addendum); version 1 files
/// stay readable and gain their anchors when they are loaded ([`SourceMap::anchor_lines`]).
pub const SOURCE_MAP_VERSION: u32 = 2;
/// Oldest version that is still read.
const OLDEST_SOURCE_MAP_VERSION: u32 = 1;
/// Largest accepted source map document.
pub const MAX_SOURCE_MAP_BYTES: usize = 64 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceEntry {
    /// ONML element id (`say`, `heading`, `skip`, `direction`).
    pub element: String,
    /// Block id; equals the element's `src` attribute.
    pub block: String,
    /// First codepoint, relative to the block start.
    pub start: usize,
    /// One past the last codepoint, relative to the block start.
    pub end: usize,
    /// First and last line (1-based, inclusive) of the block in the original file; the anchor
    /// is that of the whole block, not of the part. Only for formats whose lines are the
    /// user's lines (TXT, Markdown, one Typst file); absent otherwise and in version 1.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lines: Option<[u32; 2]>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceMap {
    pub version: u32,
    /// Hash of the frozen text this map refers to.
    pub extraction_sha256: String,
    pub entries: Vec<SourceEntry>,
}

impl SourceMap {
    pub fn new(extraction_sha256: impl Into<String>) -> Self {
        Self {
            version: SOURCE_MAP_VERSION,
            extraction_sha256: extraction_sha256.into(),
            entries: Vec::new(),
        }
    }

    pub fn push(&mut self, element: &str, block: &str, start: usize, end: usize) {
        self.entries.push(SourceEntry {
            element: element.to_owned(),
            block: block.to_owned(),
            start,
            end,
            lines: None,
        });
    }

    /// Takes the line anchor of each entry from its block in `manuscript` (entries whose block
    /// has none stay without). This is also the migration of a version 1 map: it is
    /// idempotent and moves the map to the current version.
    pub fn anchor_lines(&mut self, manuscript: &Manuscript) {
        self.version = SOURCE_MAP_VERSION;
        for e in &mut self.entries {
            e.lines = manuscript.block(&e.block).and_then(|b| b.lines);
        }
    }

    pub fn to_json(&self) -> Result<Vec<u8>, ProjectError> {
        serde_json::to_vec_pretty(self).map_err(|_| ProjectError::SourceMap("serialize"))
    }

    pub fn from_json(bytes: &[u8]) -> Result<Self, ProjectError> {
        if bytes.len() > MAX_SOURCE_MAP_BYTES {
            return Err(ProjectError::SourceMap("too large"));
        }
        let map: Self =
            serde_json::from_slice(bytes).map_err(|_| ProjectError::SourceMap("malformed json"))?;
        if !(OLDEST_SOURCE_MAP_VERSION..=SOURCE_MAP_VERSION).contains(&map.version) {
            return Err(ProjectError::SourceMap("unsupported version"));
        }
        Ok(map)
    }

    /// Element id -> entry. Duplicate element ids are rejected.
    pub(crate) fn index(&self) -> Result<HashMap<&str, &SourceEntry>, ProjectError> {
        let mut map = HashMap::with_capacity(self.entries.len());
        for e in &self.entries {
            if map.insert(e.element.as_str(), e).is_some() {
                return Err(ProjectError::SourceMap("duplicate element"));
            }
        }
        Ok(map)
    }

    /// Checks that the map belongs to `manuscript` (extraction hash), that no element occurs
    /// twice and that every range lies inside its block.
    pub fn validate(&self, manuscript: &Manuscript) -> Result<(), ProjectError> {
        if self.extraction_sha256 != manuscript.extraction_sha256 {
            return Err(ProjectError::SourceMap("extraction hash mismatch"));
        }
        self.index()?;
        for e in &self.entries {
            let block = manuscript
                .block(&e.block)
                .ok_or(ProjectError::SourceMap("unknown block"))?;
            if e.start >= e.end || e.end > block.len() {
                return Err(ProjectError::SourceMap("range outside block"));
            }
            if let Some([first, last]) = e.lines
                && (first == 0 || first > last || block.lines.is_some_and(|l| l != [first, last]))
            {
                return Err(ProjectError::SourceMap("line anchor"));
            }
        }
        Ok(())
    }
}
