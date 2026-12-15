//! The exchange view of a production (ADR 0017): one file per part with a name
//! that sorts in plot order, plus `parts.json` (order, hashes, state).
//!
//! The storage by id (`audiobook/segments/<id>/v<N>.<ext>`) is the source of truth and is never
//! renamed. This view is derived from it for DAWs, listening in the Finder and the video
//! workshop: `<key>_<chapter>_<role>_<id>.<ext>`, where `key` is the stored fractional sort
//! key. Because the id is part of the name, [`check_parts`] sees every deviation between the
//! folder, the document and the store.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::Path,
};

use nifelheim_audio::{decode_audio, encode_wav, is_flac};
use nifelheim_project::{sha256_hex, write_atomic};
use serde::{Deserialize, Serialize};

use crate::{
    error::BookError,
    production::{PartState, ProductionStore, Progress, part_state, weight},
    render_plan::RenderPlan,
    versions::SegmentStore,
};

pub const PARTS_FILE: &str = "parts.json";
pub const PARTS_VERSION: u32 = 1;
const MAX_PARTS_BYTES: u64 = 64 << 20;

/// What the files of the view contain.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PartsFormat {
    /// As stored: FLAC for new versions, WAV for older versions.
    Native,
    /// Always WAV (decoded where needed), for tools that do not read FLAC.
    Wav,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PartEntry {
    /// Position in the plot, from 1.
    pub order: usize,
    pub key: String,
    pub segment: String,
    pub chapter: String,
    pub role: String,
    /// `id@revision` of the model the part is voiced with.
    pub model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preset: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub voice: Option<String>,
    /// Model the audio of `version` was rendered with, if recorded (it differs from `model`
    /// while the part is outdated after a change of the role's model).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rendered_model: Option<String>,
    /// Characters of the spoken text: the weight of the part in the progress.
    pub chars: u64,
    pub state: PartState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<u32>,
    /// File name in the view; `None` for a part without current audio.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    /// PCM hash of the audio (identity of the part, independent of the container).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pcm_sha256: Option<String>,
    /// Hash of the file in the view.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frames: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sample_rate: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PartsFile {
    pub version: u32,
    pub montage_id: String,
    pub speech_id: String,
    pub progress: Progress,
    pub parts: Vec<PartEntry>,
}

impl PartsFile {
    pub fn to_json(&self) -> Result<Vec<u8>, BookError> {
        let mut bytes =
            serde_json::to_vec_pretty(self).map_err(|_| BookError::Invalid("serialize"))?;
        bytes.push(b'\n');
        Ok(bytes)
    }
}

impl<'de> Deserialize<'de> for Progress {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        struct Raw {
            parts: usize,
            chars: u64,
            counts: RawCounts,
            rendered_chars: u64,
            checked_chars: u64,
            approved_chars: u64,
        }
        #[derive(Deserialize)]
        struct RawCounts {
            planned: usize,
            rendered: usize,
            checked: usize,
            approved: usize,
            stale: usize,
            faulty: usize,
            rejected: usize,
        }
        let r = Raw::deserialize(d)?;
        let c = r.counts;
        let mut p = Progress {
            parts: r.parts,
            chars: r.chars,
            counts: crate::production::Counts {
                planned: c.planned,
                rendered: c.rendered,
                checked: c.checked,
                approved: c.approved,
                stale: c.stale,
                faulty: c.faulty,
                rejected: c.rejected,
            },
            rendered_chars: r.rendered_chars,
            checked_chars: r.checked_chars,
            approved_chars: r.approved_chars,
            ..Progress::default()
        };
        let pct = |part: u64| {
            if p.chars == 0 {
                0.0
            } else {
                part as f64 * 100.0 / p.chars as f64
            }
        };
        p.rendered_pct = pct(p.rendered_chars);
        p.checked_pct = pct(p.checked_chars);
        p.approved_pct = pct(p.approved_chars);
        Ok(p)
    }
}

/// The name of a part's file in the view.
pub fn file_name(key: &str, chapter: &str, role: &str, segment: &str, ext: &str) -> String {
    format!("{key}_{chapter}_{role}_{segment}.{ext}")
}

fn extension_of(format: PartsFormat, stored: &str) -> &'static str {
    match format {
        PartsFormat::Wav => "wav",
        PartsFormat::Native => {
            if stored.ends_with(".flac") {
                "flac"
            } else {
                "wav"
            }
        }
    }
}

/// The bytes of the file a version gets in the view.
fn view_bytes(
    store: &SegmentStore,
    v: &crate::versions::Version,
    format: PartsFormat,
) -> Result<Vec<u8>, BookError> {
    let raw = fs::read(store.path_of(v))?;
    match format {
        PartsFormat::Native => {
            // Verify before it leaves the project.
            store.read(v)?;
            Ok(raw)
        }
        PartsFormat::Wav => {
            if is_flac(&raw) {
                let audio = store.read(v)?;
                Ok(encode_wav(&audio)?)
            } else {
                store.read(v)?;
                Ok(raw)
            }
        }
    }
}

/// The entries of the view, without touching any file. The keys must exist
/// ([`ProductionStore::sync`]).
pub fn build_parts(
    plan: &RenderPlan,
    store: &SegmentStore,
    production: &ProductionStore,
    format: PartsFormat,
) -> Result<PartsFile, BookError> {
    let mut parts = Vec::new();
    for (i, n) in plan.speech_nodes().enumerate() {
        let key = production
            .key(&n.segment)
            .ok_or(BookError::Invalid("sort key missing"))?
            .to_owned();
        let (state, version) = part_state(store, n);
        // Only audio that is current for the part goes into the view.
        let current = !matches!(state, PartState::Planned | PartState::Stale);
        let v = version
            .filter(|_| current)
            .and_then(|n_| store.record(&n.segment).and_then(|r| r.version(n_)));
        let rendered_model = v.map(|v| v.model.clone()).filter(|m| !m.is_empty());
        let (file, pcm, frames, rate) = match v {
            Some(v) => (
                Some(file_name(
                    &key,
                    &n.chapter,
                    &n.role,
                    &n.segment,
                    extension_of(format, v.file.as_str()),
                )),
                Some(store.content_hash(v)?),
                Some(v.frames),
                Some(v.sample_rate),
            ),
            None => (None, None, None, None),
        };
        parts.push(PartEntry {
            order: i + 1,
            key,
            segment: n.segment.clone(),
            chapter: n.chapter.clone(),
            role: n.role.clone(),
            model: n.model_revision.clone(),
            preset: n.preset.clone(),
            voice: n.voice.map(|v| v.to_string()),
            rendered_model,
            chars: weight(n),
            state,
            version: if current { version } else { None },
            file,
            pcm_sha256: pcm,
            file_sha256: None,
            frames,
            sample_rate: rate,
        });
    }
    let progress = Progress::of(parts.iter().map(|p| (p.state, p.chars)));
    Ok(PartsFile {
        version: PARTS_VERSION,
        montage_id: plan.montage_id.clone(),
        speech_id: plan.speech_id.clone(),
        progress,
        parts,
    })
}

/// Writes the exchange view into `dir`: new and changed files, `parts.json`, and the removal
/// of files of this view that no longer belong (a part that lost its audio, a renamed role).
/// A file that is already there with the right content is left untouched.
pub fn export_parts(
    dir: &Path,
    plan: &RenderPlan,
    store: &SegmentStore,
    production: &ProductionStore,
    format: PartsFormat,
) -> Result<PartsFile, BookError> {
    let mut file = build_parts(plan, store, production, format)?;
    fs::create_dir_all(dir)?;
    let mut keep: BTreeSet<String> = BTreeSet::new();
    for entry in &mut file.parts {
        let Some(name) = entry.file.clone() else {
            continue;
        };
        let version = entry.version.ok_or(BookError::Invalid("version"))?;
        let v = store
            .record(&entry.segment)
            .and_then(|r| r.version(version))
            .ok_or(BookError::NotFound)?;
        let bytes = view_bytes(store, v, format)?;
        let sha = sha256_hex(&bytes);
        let target = dir.join(&name);
        let same = fs::read(&target).is_ok_and(|b| sha256_hex(&b) == sha);
        if !same {
            write_atomic(&target, &bytes)?;
        }
        entry.file_sha256 = Some(sha);
        keep.insert(name);
    }
    // Files of the view that no longer belong. Only audio files and `parts.json` are touched.
    for e in fs::read_dir(dir)?.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        let ours = name.ends_with(".flac") || name.ends_with(".wav");
        if ours && !keep.contains(&name) && e.path().is_file() {
            fs::remove_file(e.path())?;
        }
    }
    write_atomic(&dir.join(PARTS_FILE), &file.to_json()?)?;
    Ok(file)
}

/// A deviation between the exchange view, the document and the store. Ids and file names
/// (which contain ids only) and codes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PartsFinding {
    pub code: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub segment: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
}

fn pf(code: &'static str, segment: Option<&str>, file: Option<&str>) -> PartsFinding {
    PartsFinding {
        code,
        segment: segment.map(str::to_owned),
        file: file.map(str::to_owned),
    }
}

/// Compares `dir` with the plan and the store. Empty: the view is complete, sorted like the
/// plot and up to date.
pub fn check_parts(
    dir: &Path,
    plan: &RenderPlan,
    store: &SegmentStore,
    production: &ProductionStore,
) -> Result<Vec<PartsFinding>, BookError> {
    let path = dir.join(PARTS_FILE);
    let meta = match fs::metadata(&path) {
        Ok(m) if m.is_file() && m.len() <= MAX_PARTS_BYTES => m,
        Ok(_) => return Ok(vec![pf("parts_json_invalid", None, None)]),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Ok(vec![pf("parts_json_missing", None, None)]);
        }
        Err(e) => return Err(e.into()),
    };
    let _ = meta;
    let Ok(listed) = serde_json::from_slice::<PartsFile>(&fs::read(&path)?) else {
        return Ok(vec![pf("parts_json_invalid", None, None)]);
    };
    let mut out = Vec::new();
    let nodes: Vec<_> = plan.speech_nodes().collect();
    let by_segment: BTreeMap<&str, &PartEntry> = listed
        .parts
        .iter()
        .map(|p| (p.segment.as_str(), p))
        .collect();
    // Order of the document against the order of the view.
    let plot: Vec<&str> = nodes.iter().map(|n| n.segment.as_str()).collect();
    let in_view: Vec<&str> = listed
        .parts
        .iter()
        .map(|p| p.segment.as_str())
        .filter(|s| plot.contains(s))
        .collect();
    let expected: Vec<&str> = plot
        .iter()
        .copied()
        .filter(|s| by_segment.contains_key(s))
        .collect();
    if in_view != expected {
        out.push(pf("order_mismatch", None, None));
    }
    let keys: Vec<&str> = listed.parts.iter().map(|p| p.key.as_str()).collect();
    if keys.windows(2).any(|w| w[0] >= w[1]) {
        out.push(pf("key_order", None, None));
    }
    for p in &listed.parts {
        if !plot.contains(&p.segment.as_str()) {
            out.push(pf("segment_not_in_document", Some(&p.segment), None));
        }
    }
    let mut expected_files: BTreeSet<&str> = BTreeSet::new();
    for n in &nodes {
        let Some(entry) = by_segment.get(n.segment.as_str()) else {
            out.push(pf("segment_not_in_view", Some(&n.segment), None));
            continue;
        };
        if production.key(&n.segment) != Some(entry.key.as_str()) {
            out.push(pf("key_changed", Some(&n.segment), None));
        }
        let (state, version) = part_state(store, n);
        let current = !matches!(state, PartState::Planned | PartState::Stale);
        let now_hash = version
            .filter(|_| current)
            .and_then(|v| store.record(&n.segment).and_then(|r| r.version(v)))
            .map(|v| store.content_hash(v))
            .transpose()?;
        if entry.pcm_sha256 != now_hash || entry.state != state {
            out.push(pf("part_outdated", Some(&n.segment), entry.file.as_deref()));
        }
        if let Some(name) = &entry.file {
            expected_files.insert(name);
            match fs::read(dir.join(name)) {
                Err(_) => out.push(pf("file_missing", Some(&n.segment), Some(name))),
                Ok(bytes) => {
                    if entry.file_sha256.as_deref() != Some(sha256_hex(&bytes).as_str()) {
                        out.push(pf("file_hash_mismatch", Some(&n.segment), Some(name)));
                    } else if let Some(pcm) = &entry.pcm_sha256
                        && decode_audio(&bytes).map(|a| a.pcm_sha256()).ok().as_ref() != Some(pcm)
                    {
                        out.push(pf("file_content_mismatch", Some(&n.segment), Some(name)));
                    }
                    let expected_name = file_name(
                        &entry.key,
                        &n.chapter,
                        &n.role,
                        &n.segment,
                        name.rsplit('.').next().unwrap_or(""),
                    );
                    if &expected_name != name {
                        out.push(pf("file_name_mismatch", Some(&n.segment), Some(name)));
                    }
                }
            }
        }
    }
    for e in fs::read_dir(dir)?.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        if (name.ends_with(".flac") || name.ends_with(".wav"))
            && !expected_files.contains(name.as_str())
        {
            out.push(pf("unexpected_file", None, Some(&name)));
        }
    }
    Ok(out)
}
