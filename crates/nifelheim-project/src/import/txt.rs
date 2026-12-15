//! Plain text: blocks are separated by blank lines.

use crate::{
    error::{ImportError, ProjectError},
    manuscript::{BlockKind, RawBlock},
    text::normalize,
};

use super::assign_chapters_by_heading;

/// Lines up to this length in a multi-line block are taken as verse; longer lines are
/// hard-wrapped prose and are joined with spaces.
const VERSE_MAX_LINE: usize = 60;

pub(super) fn parse(bytes: &[u8]) -> Result<Vec<RawBlock>, ProjectError> {
    let text = std::str::from_utf8(bytes).map_err(|_| ImportError::InvalidEncoding)?;
    let text = normalize(text);
    let mut raw = Vec::new();
    let mut group: Vec<&str> = Vec::new();
    let mut first = 0u32;
    for (i, line) in text.lines().chain(std::iter::once("")).enumerate() {
        let number = u32::try_from(i + 1).unwrap_or(u32::MAX);
        let line = line.trim();
        if !line.is_empty() {
            if group.is_empty() {
                first = number;
            }
            group.push(line);
            continue;
        }
        if group.is_empty() {
            continue;
        }
        raw.push(block(&group, [first, number - 1]));
        group.clear();
    }
    assign_chapters_by_heading(&mut raw);
    Ok(raw)
}

fn block(lines: &[&str], source: [u32; 2]) -> RawBlock {
    let (kind, text) = if let [line] = lines {
        let kind = if is_chapter_heading(line) {
            BlockKind::Heading { level: 1 }
        } else {
            BlockKind::Paragraph
        };
        (kind, (*line).to_owned())
    } else if lines.iter().all(|l| l.chars().count() <= VERSE_MAX_LINE) {
        (BlockKind::Verse, lines.join("\n"))
    } else {
        (BlockKind::Paragraph, lines.join(" "))
    };
    RawBlock {
        kind,
        text,
        chapter: 0,
        lines: Some(source),
    }
}

/// `Kapitel 3`, `Chapter IV`, `Prolog`, ... : one short line that starts with a heading word.
fn is_chapter_heading(line: &str) -> bool {
    if line.chars().count() > 80 {
        return false;
    }
    let lower = line.to_lowercase();
    let mut words = lower.split_whitespace();
    let (first, second) = (words.next(), words.next());
    match first {
        Some("prolog" | "epilog" | "prologue" | "epilogue") => second.is_none(),
        Some("kapitel" | "chapter" | "teil" | "buch" | "part" | "book") => second.is_some(),
        _ => false,
    }
}
