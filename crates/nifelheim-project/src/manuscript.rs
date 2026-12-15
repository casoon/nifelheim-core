//! Frozen manuscript: extracted text, hashes, blocks with stable ids and chapters.

use serde::{Deserialize, Serialize};

use crate::{
    error::{ImportError, ProjectError},
    text::{byte_offset, normalize, sha256_hex},
};

/// Largest accepted number of blocks.
pub const MAX_BLOCKS: usize = 500_000;
/// Largest accepted frozen text.
pub const MAX_TEXT_BYTES: usize = 64 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ImportFormat {
    Txt,
    Markdown,
    Epub,
    Html,
    Docx,
    Typst,
}

impl ImportFormat {
    pub const fn extension(self) -> &'static str {
        match self {
            Self::Txt => "txt",
            Self::Markdown => "md",
            Self::Epub => "epub",
            Self::Html => "html",
            Self::Docx => "docx",
            Self::Typst => "typ",
        }
    }

    pub fn from_extension(ext: &str) -> Option<Self> {
        match ext.to_ascii_lowercase().as_str() {
            "txt" | "text" => Some(Self::Txt),
            "md" | "markdown" => Some(Self::Markdown),
            "epub" => Some(Self::Epub),
            "html" | "htm" | "xhtml" => Some(Self::Html),
            "docx" => Some(Self::Docx),
            "typ" => Some(Self::Typst),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum BlockKind {
    Heading {
        level: u8,
    },
    Paragraph,
    /// Lines of verse; `\n` inside the block marks a line break.
    Verse,
    Quote,
    ListItem,
    Footnote,
}

/// A block of the frozen text. `start..end` are codepoint offsets into [`Manuscript::text`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Block {
    pub id: String,
    pub kind: BlockKind,
    pub chapter: u32,
    pub start: usize,
    pub end: usize,
    /// First and last line (1-based, inclusive) of the block in the original file; only for
    /// plain text, Markdown and a single Typst file, whose lines are the user's lines.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lines: Option<[u32; 2]>,
    #[serde(skip)]
    pub(crate) byte_start: usize,
    #[serde(skip)]
    pub(crate) byte_end: usize,
}

impl Block {
    /// Length in codepoints.
    pub fn len(&self) -> usize {
        self.end - self.start
    }

    pub fn is_empty(&self) -> bool {
        self.end == self.start
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Chapter {
    /// First heading of the chapter, if there is one.
    pub title: Option<String>,
    /// Index into [`Manuscript::blocks`].
    pub first_block: usize,
}

/// Result of an import. The text is frozen: its hash is the extraction hash a source map
/// belongs to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Manuscript {
    pub format: ImportFormat,
    pub original_sha256: String,
    pub extraction_sha256: String,
    pub text: String,
    pub blocks: Vec<Block>,
    pub chapters: Vec<Chapter>,
}

/// A block as an importer produced it, before ids and offsets are assigned.
pub(crate) struct RawBlock {
    pub kind: BlockKind,
    pub text: String,
    /// Chapter marker; any values, renumbered in order of appearance.
    pub chapter: u32,
    /// Lines of the original file, if the importer knows them.
    pub lines: Option<[u32; 2]>,
}

pub(crate) fn block_id(index: usize) -> String {
    format!("b{:04}", index + 1)
}

impl Manuscript {
    pub(crate) fn from_raw(
        format: ImportFormat,
        original_sha256: String,
        raw: Vec<RawBlock>,
    ) -> Result<Self, ProjectError> {
        let mut text = String::new();
        let mut blocks = Vec::new();
        let mut chapters: Vec<Chapter> = Vec::new();
        let mut markers: Vec<u32> = Vec::new();
        let mut cp = 0usize;
        for r in raw {
            let body = tidy(&r.text);
            if body.is_empty() {
                continue;
            }
            if blocks.len() >= MAX_BLOCKS {
                return Err(ImportError::Limit("blocks").into());
            }
            if text.len() + body.len() + 2 > MAX_TEXT_BYTES {
                return Err(ImportError::TooLarge.into());
            }
            if !text.is_empty() {
                text.push_str("\n\n");
                cp += 2;
            }
            let chapter = match markers.iter().position(|m| *m == r.chapter) {
                Some(i) => i,
                None => {
                    markers.push(r.chapter);
                    chapters.push(Chapter {
                        title: None,
                        first_block: blocks.len(),
                    });
                    markers.len() - 1
                }
            };
            if chapters[chapter].title.is_none() && matches!(r.kind, BlockKind::Heading { .. }) {
                chapters[chapter].title = Some(body.clone());
            }
            let len = body.chars().count();
            blocks.push(Block {
                id: block_id(blocks.len()),
                kind: r.kind,
                chapter: u32::try_from(chapter).map_err(|_| ImportError::Limit("chapters"))?,
                start: cp,
                end: cp + len,
                lines: r.lines,
                byte_start: text.len(),
                byte_end: text.len() + body.len(),
            });
            text.push_str(&body);
            cp += len;
        }
        if blocks.is_empty() {
            return Err(ImportError::Empty.into());
        }
        Ok(Self {
            format,
            original_sha256,
            extraction_sha256: sha256_hex(text.as_bytes()),
            text,
            blocks,
            chapters,
        })
    }

    /// Rebuilds a manuscript from stored parts; the text must match the stored hash and every
    /// block must lie inside the text.
    pub(crate) fn from_parts(
        format: ImportFormat,
        original_sha256: String,
        extraction_sha256: String,
        text: String,
        mut blocks: Vec<Block>,
        chapters: Vec<Chapter>,
    ) -> Result<Self, ProjectError> {
        if sha256_hex(text.as_bytes()) != extraction_sha256 {
            return Err(ProjectError::Manuscript("extraction hash mismatch"));
        }
        let invalid = || ProjectError::Manuscript("block table");
        let mut cursor = 0usize;
        let mut cp = 0usize;
        for (i, b) in blocks.iter_mut().enumerate() {
            if b.id != block_id(i) || b.start < cp || b.end <= b.start {
                return Err(invalid());
            }
            let rest = &text[cursor..];
            let s = byte_offset(rest, b.start - cp).ok_or_else(invalid)?;
            let e = byte_offset(rest, b.end - cp).ok_or_else(invalid)?;
            b.byte_start = cursor + s;
            b.byte_end = cursor + e;
            cursor = b.byte_end;
            cp = b.end;
            if b.chapter as usize >= chapters.len() {
                return Err(invalid());
            }
        }
        if blocks.is_empty() || chapters.iter().any(|c| c.first_block >= blocks.len()) {
            return Err(invalid());
        }
        Ok(Self {
            format,
            original_sha256,
            extraction_sha256,
            text,
            blocks,
            chapters,
        })
    }

    pub fn block(&self, id: &str) -> Option<&Block> {
        self.block_index(id).map(|i| &self.blocks[i])
    }

    /// Index of a block id; ids are `b0001`, `b0002`, ... so this is a direct lookup.
    pub fn block_index(&self, id: &str) -> Option<usize> {
        let n: usize = id.strip_prefix('b')?.parse().ok()?;
        let i = n.checked_sub(1)?;
        (self.blocks.get(i)?.id == id).then_some(i)
    }

    pub fn block_text(&self, block: &Block) -> &str {
        &self.text[block.byte_start..block.byte_end]
    }

    /// Text of `[start, end)` in codepoints relative to the block start; `None` if the range
    /// is empty or leaves the block.
    pub fn slice(&self, block: &Block, start: usize, end: usize) -> Option<&str> {
        if start >= end || end > block.len() {
            return None;
        }
        let text = self.block_text(block);
        let s = byte_offset(text, start)?;
        let e = byte_offset(text, end)?;
        Some(&text[s..e])
    }
}

/// Normalizes a block body: frozen-text normalization, trimmed lines, no blank lines inside a
/// block, no leading or trailing whitespace.
pub(crate) fn tidy(raw: &str) -> String {
    let norm = normalize(raw);
    let mut out = String::with_capacity(norm.len());
    for line in norm.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str(line);
    }
    out
}
