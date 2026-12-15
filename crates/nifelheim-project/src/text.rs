//! Freezing of extracted text: normalization and hashing. Offsets everywhere count Unicode
//! codepoints (`char`), so a combining mark counts on its own and an astral character as one.

use sha2::{Digest, Sha256};

/// Lowercase hex SHA-256.
pub fn sha256_hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    let mut out = String::with_capacity(64);
    for b in Sha256::digest(bytes) {
        let _ = write!(out, "{b:02x}");
    }
    out
}

/// Normalization applied when text is frozen: a leading BOM is dropped, `\r\n` and `\r` become
/// `\n`, tabs become spaces and other control characters are removed. Unicode normal forms
/// (NFC/NFD) are deliberately not applied, so combining sequences stay as written.
pub fn normalize(input: &str) -> String {
    let input = input.strip_prefix('\u{feff}').unwrap_or(input);
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
                out.push('\n');
            }
            '\n' => out.push('\n'),
            '\t' => out.push(' '),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

/// Start offsets of the lines of a source file (`\n`, `\r\n` and a lone `\r` end a line), to
/// turn a byte offset into a 1-based line number for source anchors (ADR 0004 addendum).
pub(crate) struct LineIndex(Vec<usize>);

impl LineIndex {
    pub(crate) fn new(bytes: &[u8]) -> Self {
        let mut starts = vec![0];
        let mut i = 0;
        while i < bytes.len() {
            match bytes[i] {
                b'\n' => starts.push(i + 1),
                b'\r' => {
                    if bytes.get(i + 1) == Some(&b'\n') {
                        i += 1;
                    }
                    starts.push(i + 1);
                }
                _ => {}
            }
            i += 1;
        }
        Self(starts)
    }

    /// 1-based line of the byte at `offset`.
    pub(crate) fn line(&self, offset: usize) -> u32 {
        let n = self.0.partition_point(|&s| s <= offset);
        u32::try_from(n).unwrap_or(u32::MAX)
    }

    /// Lines of the half-open byte range `start..end` (inclusive, at least one line).
    pub(crate) fn lines(&self, start: usize, end: usize) -> [u32; 2] {
        let first = self.line(start);
        [
            first,
            self.line(end.saturating_sub(1).max(start)).max(first),
        ]
    }
}

/// Collapses every whitespace run to one space and trims; used to compare text across the
/// whitespace normalization of ONML.
pub fn collapse_whitespace(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for word in s.split_whitespace() {
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(word);
    }
    out
}

/// Byte offset of the `n`-th codepoint of `s` (`s.len()` for `n == count`), `None` beyond.
pub(crate) fn byte_offset(s: &str, n: usize) -> Option<usize> {
    if n == 0 {
        return Some(0);
    }
    let mut count = 0;
    for (i, _) in s.char_indices() {
        if count == n {
            return Some(i);
        }
        count += 1;
    }
    (count == n).then_some(s.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_line_endings_and_controls() {
        assert_eq!(normalize("\u{feff}a\r\nb\rc\td\u{0}e"), "a\nb\nc de");
    }

    #[test]
    fn keeps_combining_sequences() {
        let s = "e\u{301}";
        assert_eq!(normalize(s), s);
        assert_eq!(s.chars().count(), 2);
    }

    #[test]
    fn byte_offsets_count_codepoints() {
        let s = "a\u{1F600}e\u{301}";
        assert_eq!(byte_offset(s, 0), Some(0));
        assert_eq!(byte_offset(s, 2), Some(5));
        assert_eq!(byte_offset(s, 4), Some(s.len()));
        assert_eq!(byte_offset(s, 5), None);
    }

    #[test]
    fn hash_is_sha256() {
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }
}
