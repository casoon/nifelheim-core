//! Lock of approved parts against agents (ADR 0021).
//!
//! Whether a part is locked is *derived*: its selected version is approved and no unlock
//! entry matches that version. Only the exception is stored, in `locks.json` next to
//! `production.json` (which has `deny_unknown_fields` and stays as it was). An entry is bound
//! to the version and the PCM hash it was made for: a new render or a new approval makes it
//! void, so a lock can be set again only while the part is unchanged.

use std::{
    fs,
    path::{Path, PathBuf},
};

use nifelheim_project::{now_ms, write_atomic};
use serde::{Deserialize, Serialize};

use crate::{
    error::BookError,
    versions::{ReleaseState, SegmentStore},
};

pub const LOCKS_FILE: &str = "locks.json";
pub const LOCKS_VERSION: u32 = 1;
const MAX_BYTES: u64 = 64 << 20;

/// An approved part an agent may change until the lock is set again.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Unlock {
    pub at_ms: i64,
    pub segment: String,
    /// The approved version that was unlocked.
    pub version: u32,
    /// PCM hash of that version.
    pub pcm_sha256: String,
    /// `segment:<id>`, `chapter:<id>`, `pass:<id>` or `all`.
    pub scope: String,
    /// `human:<name>` or `agent:<client>`.
    pub by: String,
    pub reason: String,
    /// Id of the snapshot taken before.
    pub snapshot: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct State {
    version: u32,
    #[serde(default)]
    unlocks: Vec<Unlock>,
}

/// State of a part with regard to agents.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LockState {
    /// Approved: agents may not change it.
    Locked,
    /// Approved and unlocked; the lock can be set again as long as nothing changed.
    Unlocked,
    /// Not approved: nothing to lock.
    Open,
}

impl LockState {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Locked => "locked",
            Self::Unlocked => "unlocked",
            Self::Open => "open",
        }
    }
}

pub struct LockStore {
    root: PathBuf,
    state: State,
}

impl LockStore {
    pub fn path(root: &Path) -> PathBuf {
        root.join(LOCKS_FILE)
    }

    /// Opens `locks.json` of the project at `root`; empty before the first unlock.
    pub fn open(root: &Path) -> Result<Self, BookError> {
        let path = Self::path(root);
        let state = match fs::metadata(&path) {
            Ok(m) if m.is_file() && m.len() <= MAX_BYTES => {
                let state: State = serde_json::from_slice(&fs::read(&path)?)
                    .map_err(|_| BookError::Invalid("locks json"))?;
                if state.version > LOCKS_VERSION {
                    return Err(BookError::TooNew {
                        found: state.version,
                        supported: LOCKS_VERSION,
                    });
                }
                if state.version == 0 {
                    return Err(BookError::Invalid("locks version"));
                }
                state
            }
            Ok(_) => return Err(BookError::Invalid("locks file")),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => State {
                version: LOCKS_VERSION,
                unlocks: Vec::new(),
            },
            Err(e) => return Err(e.into()),
        };
        Ok(Self {
            root: root.to_path_buf(),
            state,
        })
    }

    pub fn save(&self) -> Result<(), BookError> {
        let mut bytes =
            serde_json::to_vec_pretty(&self.state).map_err(|_| BookError::Invalid("serialize"))?;
        bytes.push(b'\n');
        write_atomic(&Self::path(&self.root), &bytes)?;
        Ok(())
    }

    pub fn entries(&self) -> &[Unlock] {
        &self.state.unlocks
    }

    /// Entries of `segment` (usually one; more only if old ones were never pruned).
    pub fn of<'a>(&'a self, segment: &'a str) -> impl Iterator<Item = &'a Unlock> {
        self.state
            .unlocks
            .iter()
            .filter(move |u| u.segment == segment)
    }

    /// Records the unlock of a part; replaces older entries of the same part.
    pub fn add(&mut self, mut entry: Unlock) {
        entry.at_ms = now_ms();
        self.state.unlocks.retain(|u| u.segment != entry.segment);
        self.state.unlocks.push(entry);
    }

    /// Drops every entry of the listed parts.
    pub fn remove(&mut self, segments: &[String]) {
        self.state
            .unlocks
            .retain(|u| !segments.iter().any(|s| s == &u.segment));
    }
}

/// The lock state of `segment` and the entry that unlocks it.
pub fn lock_state<'a>(
    store: &SegmentStore,
    locks: &'a LockStore,
    segment: &'a str,
) -> (LockState, Option<&'a Unlock>) {
    let Some(v) = store
        .record(segment)
        .and_then(|r| r.selected_version())
        .filter(|v| v.state == ReleaseState::Approved)
    else {
        return (LockState::Open, None);
    };
    let hash = v
        .pcm_sha256
        .clone()
        .or_else(|| store.content_hash(v).ok())
        .unwrap_or_default();
    match locks
        .of(segment)
        .find(|u| u.version == v.n && u.pcm_sha256 == hash)
    {
        Some(u) => (LockState::Unlocked, Some(u)),
        None => (LockState::Locked, None),
    }
}

/// The PCM hash of the selected version, for an entry.
pub fn selected_hash(store: &SegmentStore, segment: &str) -> Option<(u32, String)> {
    let v = store.record(segment)?.selected_version()?;
    let hash = v
        .pcm_sha256
        .clone()
        .or_else(|| store.content_hash(v).ok())?;
    Some((v.n, hash))
}
