//! Manuscript archive inside a project directory:
//!
//! ```text
//! manuscript/original.<ext>   the imported bytes, unchanged
//! manuscript/extracted.txt    the frozen text
//! manuscript/manuscript.json  hashes, format, block table, chapters
//! manuscript/sourcemap.json   sidecar source map (optional)
//! ```
//!
//! All paths are fixed relative names below the project directory.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::{
    bible::{CharacterBible, read_bible, write_bible},
    error::ProjectError,
    fsutil::write_atomic,
    manuscript::{Block, Chapter, ImportFormat, Manuscript},
    sourcemap::{MAX_SOURCE_MAP_BYTES, SourceMap},
    text::sha256_hex,
};

pub const MANUSCRIPT_DIR: &str = "manuscript";
pub const MANUSCRIPT_INDEX: &str = "manuscript.json";
pub const EXTRACTED_FILE: &str = "extracted.txt";
pub const SOURCE_MAP_FILE: &str = "sourcemap.json";
pub const BIBLE_FILE: &str = "characters.json";
const INDEX_VERSION: u32 = 1;
const MAX_INDEX_BYTES: u64 = 256 * 1024 * 1024;

#[derive(Serialize, Deserialize)]
struct Index {
    version: u32,
    format: ImportFormat,
    original_sha256: String,
    extraction_sha256: String,
    blocks: Vec<Block>,
    chapters: Vec<Chapter>,
}

fn dir(root: &Path) -> PathBuf {
    root.join(MANUSCRIPT_DIR)
}

fn original_name(format: ImportFormat) -> String {
    format!("original.{}", format.extension())
}

fn read_limited(path: &Path, limit: u64) -> Result<Vec<u8>, ProjectError> {
    let meta = std::fs::metadata(path)?;
    if !meta.is_file() || meta.len() > limit {
        return Err(ProjectError::Manuscript("file size"));
    }
    Ok(std::fs::read(path)?)
}

/// Archives the original bytes, the frozen text and the block table in `root/manuscript/`.
/// Refuses to overwrite an existing import.
pub fn save_manuscript(
    root: &Path,
    manuscript: &Manuscript,
    original: &[u8],
) -> Result<(), ProjectError> {
    if sha256_hex(original) != manuscript.original_sha256 {
        return Err(ProjectError::Manuscript("original hash mismatch"));
    }
    let dir = dir(root);
    if dir.join(MANUSCRIPT_INDEX).exists() {
        return Err(ProjectError::Manuscript("already imported"));
    }
    write_manuscript_files(root, manuscript, original)
}

/// Writes the files of an import (the index last: its presence marks a complete import).
pub(crate) fn write_manuscript_files(
    root: &Path,
    manuscript: &Manuscript,
    original: &[u8],
) -> Result<(), ProjectError> {
    let dir = dir(root);
    std::fs::create_dir_all(&dir)?;
    write_atomic(&dir.join(original_name(manuscript.format)), original)?;
    write_atomic(&dir.join(EXTRACTED_FILE), manuscript.text.as_bytes())?;
    let index = Index {
        version: INDEX_VERSION,
        format: manuscript.format,
        original_sha256: manuscript.original_sha256.clone(),
        extraction_sha256: manuscript.extraction_sha256.clone(),
        blocks: manuscript.blocks.clone(),
        chapters: manuscript.chapters.clone(),
    };
    let bytes =
        serde_json::to_vec_pretty(&index).map_err(|_| ProjectError::Manuscript("serialize"))?;
    // The index goes last: its presence marks a complete import.
    write_atomic(&dir.join(MANUSCRIPT_INDEX), &bytes)
}

/// Loads the archived manuscript and checks the frozen text against its hash.
pub fn load_manuscript(root: &Path) -> Result<Manuscript, ProjectError> {
    let dir = dir(root);
    let bytes = read_limited(&dir.join(MANUSCRIPT_INDEX), MAX_INDEX_BYTES)?;
    let index: Index =
        serde_json::from_slice(&bytes).map_err(|_| ProjectError::Manuscript("malformed index"))?;
    if index.version != INDEX_VERSION {
        return Err(ProjectError::Manuscript("unsupported index version"));
    }
    let text = read_limited(
        &dir.join(EXTRACTED_FILE),
        crate::manuscript::MAX_TEXT_BYTES as u64,
    )?;
    let text = String::from_utf8(text).map_err(|_| ProjectError::Manuscript("text encoding"))?;
    Manuscript::from_parts(
        index.format,
        index.original_sha256,
        index.extraction_sha256,
        text,
        index.blocks,
        index.chapters,
    )
}

/// Re-hashes the archived original and compares with the recorded hash (byte-identical check).
pub fn verify_original(root: &Path, manuscript: &Manuscript) -> Result<(), ProjectError> {
    let path = dir(root).join(original_name(manuscript.format));
    let bytes = read_limited(&path, crate::import::MAX_ORIGINAL_BYTES as u64)?;
    if sha256_hex(&bytes) == manuscript.original_sha256 {
        Ok(())
    } else {
        Err(ProjectError::Manuscript("original hash mismatch"))
    }
}

/// Stores the sidecar source map; it must belong to `manuscript` and be consistent with it.
pub fn save_source_map(
    root: &Path,
    manuscript: &Manuscript,
    map: &SourceMap,
) -> Result<(), ProjectError> {
    let mut map = map.clone();
    map.anchor_lines(manuscript);
    map.validate(manuscript)?;
    write_atomic(&dir(root).join(SOURCE_MAP_FILE), &map.to_json()?)
}

pub fn load_source_map(root: &Path, manuscript: &Manuscript) -> Result<SourceMap, ProjectError> {
    let bytes = read_limited(
        &dir(root).join(SOURCE_MAP_FILE),
        MAX_SOURCE_MAP_BYTES as u64,
    )?;
    let mut map = SourceMap::from_json(&bytes)?;
    map.validate(manuscript)?;
    // A version 1 map is moved to the current one in memory; the file changes on the next save.
    map.anchor_lines(manuscript);
    Ok(map)
}

/// Stores the character bible sidecar; it must belong to `manuscript`'s extraction.
pub fn save_bible(
    root: &Path,
    manuscript: &Manuscript,
    bible: &CharacterBible,
) -> Result<(), ProjectError> {
    if bible.extraction_sha256 != manuscript.extraction_sha256 {
        return Err(ProjectError::Bible("extraction hash mismatch"));
    }
    write_bible(&dir(root).join(BIBLE_FILE), bible)
}

/// Loads the character bible sidecar of a project; `None` when there is none yet.
pub fn load_bible(root: &Path) -> Result<Option<CharacterBible>, ProjectError> {
    let path = dir(root).join(BIBLE_FILE);
    if !path.exists() {
        return Ok(None);
    }
    read_bible(&path).map(Some)
}
