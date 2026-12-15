//! Persistent segment versions and release states (`BOOK-05`).
//!
//! Layout below the project root: `audiobook/state.json` (versioned, atomic) and
//! `audiobook/segments/<segment>/v<N>.flac` (16 bit audio is stored lossless as
//! FLAC, anything else and older WAV versions stay `v<N>.wav`). Identity and the check
//! on resume refer to the PCM content (`pcm_sha256`), not to the container bytes, so a
//! segment is the same whether it is stored as WAV or FLAC. Every render adds a version; nothing is ever
//! deleted or overwritten, older versions stay selectable. A version is written first (atomic
//! rename) and listed in `state.json` afterwards, so a crash leaves at worst an unlisted file
//! that the next version of the same segment replaces; a listed version is always complete.
//! A released (approved) segment is never replaced or deselected without an explicit call.

use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
};

use nifelheim_audio::{
    AudioBuffer, cleanup_orphan_temp_files, decode_audio, encode_flac, write_wav,
};
use nifelheim_domain::{AssetId, SafePath};
use nifelheim_project::{now_ms, sha256_hex, write_atomic};
use nifelheim_quality::{ListeningRating, QualityReport, Verdict};
use serde::{Deserialize, Serialize};

use crate::{error::BookError, render_plan::SpeechNode};

pub const STATE_VERSION: u32 = 1;
pub const STATE_DIR: &str = "audiobook";
pub const STATE_FILE: &str = "state.json";
const MAX_STATE_BYTES: u64 = 64 << 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReleaseState {
    /// Rendered, no check has run.
    Unchecked,
    /// The automatic checks passed.
    Checked,
    /// The automatic checks failed and the retry limit is used up: manual review.
    Failed,
    /// Released by a person.
    Approved,
    /// Turned down by a person; a new render replaces it as the selection.
    Rejected,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Version {
    pub n: u32,
    /// Speech fingerprint of the plan this version was rendered for.
    pub fingerprint: String,
    /// `id@revision` of the model this version was rendered with (empty: not recorded).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub model: String,
    pub file: SafePath,
    /// Hash of the stored file (container bytes).
    pub sha256: String,
    /// Hash of the PCM content ([`AudioBuffer::pcm_sha256`]); older versions
    /// have none and are checked by `sha256`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pcm_sha256: Option<String>,
    pub bytes: u64,
    pub sample_rate: u32,
    pub channels: u16,
    pub frames: u64,
    pub state: ReleaseState,
    /// Render attempt within its run (1 for the first).
    pub attempts: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quality: Option<QualityReport>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ratings: Vec<ListeningRating>,
    pub created_at_ms: i64,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SegmentRecord {
    pub versions: Vec<Version>,
    /// The version the montage uses.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selected: Option<u32>,
}

impl SegmentRecord {
    pub fn version(&self, n: u32) -> Option<&Version> {
        self.versions.iter().find(|v| v.n == n)
    }

    pub fn selected_version(&self) -> Option<&Version> {
        self.version(self.selected?)
    }
}

/// A deliberate export despite open blockers, logged (`AUD-05`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OverrideRecord {
    pub at_ms: i64,
    /// Why. User text.
    pub reason: String,
    /// Segment ids and blocker codes that were overridden.
    pub blockers: Vec<(String, String)>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct State {
    version: u32,
    #[serde(default)]
    segments: BTreeMap<String, SegmentRecord>,
    #[serde(default)]
    overrides: Vec<OverrideRecord>,
}

/// What the plan needs for a speech node, given what is stored.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Disposition {
    /// The selected version was rendered for the current fingerprint and its file is intact.
    Fresh { version: u32 },
    /// Nothing usable: no version, or the file is gone or corrupt.
    Missing,
    /// The selected version was rendered for an older fingerprint. `approved`: it was
    /// released, so it is replaced only on explicit permission.
    Stale { version: u32, approved: bool },
}

pub struct SegmentStore {
    root: PathBuf,
    state: State,
}

fn seg_dir() -> &'static str {
    "audiobook/segments"
}

fn check_segment_id(id: &str) -> Result<(), BookError> {
    if nifelheim_onml::is_valid_id(id) {
        Ok(())
    } else {
        Err(BookError::Invalid("segment id"))
    }
}

impl SegmentStore {
    /// Opens the state of the project at `root`, creating nothing. Leftover temp files of an
    /// interrupted write are removed.
    pub fn open(root: &Path) -> Result<Self, BookError> {
        let dir = root.join(STATE_DIR);
        let path = dir.join(STATE_FILE);
        let state = match fs::metadata(&path) {
            Ok(m) if m.is_file() && m.len() <= MAX_STATE_BYTES => {
                let state: State = serde_json::from_slice(&fs::read(&path)?)
                    .map_err(|_| BookError::Invalid("json"))?;
                if state.version > STATE_VERSION {
                    return Err(BookError::TooNew {
                        found: state.version,
                        supported: STATE_VERSION,
                    });
                }
                if state.version == 0 {
                    return Err(BookError::Invalid("version"));
                }
                state
            }
            Ok(_) => return Err(BookError::Invalid("state file")),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => State {
                version: STATE_VERSION,
                segments: BTreeMap::new(),
                overrides: Vec::new(),
            },
            Err(e) => return Err(e.into()),
        };
        if dir.is_dir() {
            let _ = cleanup_orphan_temp_files(&dir);
            if let Ok(rd) = fs::read_dir(dir.join("segments")) {
                for d in rd.flatten() {
                    let _ = cleanup_orphan_temp_files(&d.path());
                }
            }
        }
        Ok(Self {
            root: root.to_path_buf(),
            state,
        })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn record(&self, segment: &str) -> Option<&SegmentRecord> {
        self.state.segments.get(segment)
    }

    pub fn segments(&self) -> impl Iterator<Item = (&String, &SegmentRecord)> {
        self.state.segments.iter()
    }

    pub fn overrides(&self) -> &[OverrideRecord] {
        &self.state.overrides
    }

    fn save(&self) -> Result<(), BookError> {
        let dir = self.root.join(STATE_DIR);
        fs::create_dir_all(&dir)?;
        let mut bytes =
            serde_json::to_vec_pretty(&self.state).map_err(|_| BookError::Invalid("serialize"))?;
        bytes.push(b'\n');
        write_atomic(&dir.join(STATE_FILE), &bytes)?;
        Ok(())
    }

    pub fn path_of(&self, v: &Version) -> PathBuf {
        v.file
            .components()
            .fold(self.root.clone(), |p, c| p.join(c))
    }

    /// Reads the audio of a version (FLAC or WAV) and verifies its content: the PCM hash if the
    /// version has one, else the hash of the WAV file.
    pub fn read(&self, v: &Version) -> Result<AudioBuffer, BookError> {
        let bytes = fs::read(self.path_of(v)).map_err(|e| match e.kind() {
            std::io::ErrorKind::NotFound => BookError::Invalid("asset missing"),
            _ => e.into(),
        })?;
        match &v.pcm_sha256 {
            Some(expected) => {
                let audio = decode_audio(&bytes)?;
                if audio.pcm_sha256() != *expected {
                    return Err(BookError::Invalid("asset corrupt"));
                }
                Ok(audio)
            }
            None => {
                if sha256_hex(&bytes) != v.sha256 {
                    return Err(BookError::Invalid("asset corrupt"));
                }
                Ok(decode_audio(&bytes)?)
            }
        }
    }

    /// Whether the file of `v` exists and its content matches the recorded hash.
    pub fn intact(&self, v: &Version) -> bool {
        match fs::metadata(self.path_of(v)) {
            Ok(m) if m.len() == v.bytes => self.read(v).is_ok(),
            _ => false,
        }
    }

    /// The content hash of a version: the recorded PCM hash, or for an older WAV version
    /// the PCM hash of its decoded WAV.
    pub fn content_hash(&self, v: &Version) -> Result<String, BookError> {
        match &v.pcm_sha256 {
            Some(h) => Ok(h.clone()),
            None => Ok(self.read(v)?.pcm_sha256()),
        }
    }

    /// What to do with `node` given what is stored.
    pub fn classify(&self, node: &SpeechNode) -> Disposition {
        let Some(v) = self
            .record(&node.segment)
            .and_then(SegmentRecord::selected_version)
        else {
            return Disposition::Missing;
        };
        if !self.intact(v) {
            return Disposition::Missing;
        }
        if v.fingerprint == node.fingerprint.speech {
            Disposition::Fresh { version: v.n }
        } else {
            Disposition::Stale {
                version: v.n,
                approved: v.state == ReleaseState::Approved,
            }
        }
    }

    /// Stores a new version of `segment` and returns its number. The selection moves to it
    /// unless the selected version is approved and `replace_approved` is not set (that one
    /// stays until a person decides).
    pub fn add_version(
        &mut self,
        segment: &str,
        fingerprint: &str,
        audio: &AudioBuffer,
        attempts: u32,
        replace_approved: bool,
    ) -> Result<u32, BookError> {
        self.add_version_with(segment, fingerprint, "", audio, attempts, replace_approved)
    }

    /// As [`add_version`](Self::add_version), recording the model revision (`id@revision`) the
    /// audio was rendered with: the label that status and the exchange view show.
    pub fn add_version_with(
        &mut self,
        segment: &str,
        fingerprint: &str,
        model: &str,
        audio: &AudioBuffer,
        attempts: u32,
        replace_approved: bool,
    ) -> Result<u32, BookError> {
        check_segment_id(segment)?;
        let record = self.state.segments.entry(segment.to_owned()).or_default();
        let n = record.versions.iter().map(|v| v.n).max().unwrap_or(0) + 1;
        let pcm = audio.pcm_sha256();
        // FLAC for 16 bit audio, verified by decoding it again; anything the encoder cannot
        // take or does not give back bit for bit stays WAV.
        let flac = encode_flac(audio)
            .ok()
            .filter(|b| decode_audio(b).is_ok_and(|a| a.pcm_sha256() == pcm));
        let (file, sha256, bytes) = match flac {
            Some(bytes) => {
                let file = SafePath::new(format!("{}/{segment}/v{n}.flac", seg_dir()))
                    .map_err(|_| BookError::Invalid("path"))?;
                let target = file.components().fold(self.root.clone(), |p, c| p.join(c));
                if let Some(parent) = target.parent() {
                    fs::create_dir_all(parent)?;
                }
                write_atomic(&target, &bytes)?;
                (file, sha256_hex(&bytes), bytes.len() as u64)
            }
            None => {
                let file = SafePath::new(format!("{}/{segment}/v{n}.wav", seg_dir()))
                    .map_err(|_| BookError::Invalid("path"))?;
                let asset = write_wav(&self.root, AssetId::new(), &file, audio)?;
                let bytes = fs::metadata(self.root.join(file.as_str())).map(|m| m.len())?;
                (file, asset.sha256, bytes)
            }
        };
        let record = self.state.segments.get_mut(segment).expect("entry");
        let keep = !replace_approved
            && record
                .selected_version()
                .is_some_and(|v| v.state == ReleaseState::Approved);
        record.versions.push(Version {
            n,
            fingerprint: fingerprint.to_owned(),
            model: model.to_owned(),
            file,
            sha256,
            pcm_sha256: Some(pcm),
            bytes,
            sample_rate: audio.sample_rate,
            channels: audio.channels,
            frames: audio.frames(),
            state: ReleaseState::Unchecked,
            attempts,
            quality: None,
            ratings: Vec::new(),
            created_at_ms: now_ms(),
        });
        if !keep {
            record.selected = Some(n);
        }
        self.save()?;
        Ok(n)
    }

    fn version_mut(&mut self, segment: &str, n: u32) -> Result<&mut Version, BookError> {
        self.state
            .segments
            .get_mut(segment)
            .and_then(|r| r.versions.iter_mut().find(|v| v.n == n))
            .ok_or(BookError::NotFound)
    }

    /// Records the result of the automatic checks: `Checked` if they passed, `Failed` if
    /// `exhausted` (retry limit used up) and they did not. Otherwise the state stays as it is.
    /// An approved version keeps its release.
    pub fn set_quality(
        &mut self,
        segment: &str,
        n: u32,
        report: QualityReport,
        exhausted: bool,
    ) -> Result<(), BookError> {
        let v = self.version_mut(segment, n)?;
        if v.state != ReleaseState::Approved {
            if report.passed() {
                v.state = ReleaseState::Checked;
            } else if exhausted {
                v.state = ReleaseState::Failed;
            }
        }
        v.quality = Some(report);
        self.save()
    }

    /// Releases version `n` and selects it. This is the only way to change which version an
    /// approved segment uses.
    pub fn approve(&mut self, segment: &str, n: u32) -> Result<(), BookError> {
        self.version_mut(segment, n)?.state = ReleaseState::Approved;
        self.state
            .segments
            .get_mut(segment)
            .expect("entry")
            .selected = Some(n);
        self.save()
    }

    /// Releases several versions with one write of the state (`(segment, version)` pairs).
    pub fn approve_many(&mut self, items: &[(String, u32)]) -> Result<(), BookError> {
        for (segment, n) in items {
            self.version_mut(segment, *n)?;
        }
        for (segment, n) in items {
            self.version_mut(segment, *n)?.state = ReleaseState::Approved;
            self.state
                .segments
                .get_mut(segment)
                .expect("entry")
                .selected = Some(*n);
        }
        self.save()
    }

    /// Selects a version for the montage. An approved selection is changed only with
    /// `replace_approved`.
    pub fn select(
        &mut self,
        segment: &str,
        n: u32,
        replace_approved: bool,
    ) -> Result<(), BookError> {
        let record = self
            .state
            .segments
            .get_mut(segment)
            .ok_or(BookError::NotFound)?;
        record.version(n).ok_or(BookError::NotFound)?;
        if !replace_approved
            && record.selected != Some(n)
            && record
                .selected_version()
                .is_some_and(|v| v.state == ReleaseState::Approved)
        {
            return Err(BookError::Approved);
        }
        record.selected = Some(n);
        self.save()
    }

    /// Turns a version down. If it is the selection, the segment needs a new render.
    pub fn reject(&mut self, segment: &str, n: u32) -> Result<(), BookError> {
        self.version_mut(segment, n)?.state = ReleaseState::Rejected;
        self.save()
    }

    /// Records a listening rating (`QA-05`); the verdict moves the state: `Approve` releases
    /// the version, `Reject` and `Rerender` turn it down.
    pub fn rate(
        &mut self,
        segment: &str,
        n: u32,
        rating: ListeningRating,
    ) -> Result<(), BookError> {
        rating
            .validate()
            .map_err(|_| BookError::Invalid("rating"))?;
        let verdict = rating.verdict;
        self.version_mut(segment, n)?.ratings.push(rating);
        match verdict {
            Verdict::Approve => self.approve(segment, n),
            Verdict::Rerender | Verdict::Reject => self.reject(segment, n),
        }
    }

    pub fn log_override(
        &mut self,
        reason: &str,
        blockers: Vec<(String, String)>,
    ) -> Result<(), BookError> {
        self.state.overrides.push(OverrideRecord {
            at_ms: now_ms(),
            reason: reason.to_owned(),
            blockers,
        });
        self.save()
    }
}
