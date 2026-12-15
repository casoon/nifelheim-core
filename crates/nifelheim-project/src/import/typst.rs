//! Typst (ADR 0019, stage 1): static reading of the syntax tree of one `.typ` file.
//!
//! The importer only parses (`typst-syntax`); it never evaluates, never opens another file and
//! never touches the network. Everything that would be code (`#let`, `#show`, `#include`,
//! `#read`, `#eval`, `plugin`, unknown functions, ...) is reported as a finding with a code and
//! a byte/codepoint offset and is not read; findings never carry manuscript text. A syntax
//! error anywhere in the file aborts the import (no best effort).
//!
//! Mapping (ADR 0019 F3): headings `=`..., paragraphs separated by a blank line, a hard line
//! break `\` makes a paragraph verse, `#quote` quotes, `-`/`+` list items, `#footnote[...]` a
//! footnote block after the paragraph it belongs to. Characters are taken as written in the
//! source except for the explicit table in [`shorthand`] and escapes (`\#`, `\u{...}`); quotes
//! stay as typed (O4). Chapters start at the shallowest heading level that occurs (O7).
//!
//! The function set of the package `nifelheim` (`say`, `pause`, `em`, `role`, `style`,
//! `direction`, `skip`, `pronounce`, `verse`) is recognised by its calls with literal
//! arguments. The arguments are checked against the ranges of the ONML schema. Text content
//! (`say`, `em`, `skip`, `pronounce`, `verse`) is read as text; `direction[...]` is editorial
//! and never read. The direction itself (role, style, pause, emphasis, direction, skip,
//! pronunciation) is recorded as spans and points over the text of the block
//! ([`crate::direction`], stage 2a); only what a block cannot carry (a partial `say` or `skip`
//! inside a heading, a `direction` inside a heading) is reported as `unmapped_direction`.

use std::{
    collections::HashMap,
    ops::Range,
    path::{Component, Path},
};

use serde::{Deserialize, Serialize};
use typst_syntax::{SyntaxKind, SyntaxNode, ast};

use crate::{
    direction::{
        BlockDirection, Direction, DirectionParams, DirectionPoint, DirectionSpan, PointKind,
        RoleDecl, SpanKind, StyleDecl,
    },
    error::{ImportError, ProjectError},
    manuscript::{BlockKind, ImportFormat, MAX_BLOCKS, MAX_TEXT_BYTES, Manuscript, RawBlock, tidy},
    text::{LineIndex, sha256_hex},
};

use super::assign_chapters_by_heading;

mod evaluated;

pub use evaluated::{
    TYPST_EVAL_FILE_KIND, TYPST_EVAL_LABEL, import_typst_evaluated, typst_package_imports,
};

/// Largest nesting of content blocks and markup the walk follows (the parser caps itself at
/// the same depth and reports an error node beyond it).
pub const MAX_TYPST_DEPTH: usize = 256;
/// Largest number of syntax nodes.
pub const MAX_TYPST_NODES: usize = 5_000_000;
/// Longest string literal read as a function argument.
pub const MAX_TYPST_STRING_BYTES: usize = 64 * 1024;
/// Largest number of child nodes of one argument list.
pub const MAX_TYPST_ARG_NODES: usize = 4_096;
/// Largest number of findings kept; further findings are counted as truncated.
pub const MAX_TYPST_FINDINGS: usize = 10_000;
/// Largest size of one `.typ` source, checked before it is parsed (the syntax tree is several
/// times larger than the text, so this bounds the memory of the parse).
pub const MAX_TYPST_SOURCE_BYTES: usize = 16 * 1024 * 1024;
/// Largest size of the JSON result of `typst eval` (the JSON tree is much larger than the text
/// it carries, hence the larger bound than for a source).
pub const MAX_TYPST_EVAL_DUMP_BYTES: usize = 64 * 1024 * 1024;
/// Largest number of text pieces one reading keeps.
pub const MAX_TYPST_PIECES: usize = 5_000_000;
/// Largest number of `role` declarations and of `style` declarations.
pub const MAX_TYPST_DECLARATIONS: usize = 10_000;
/// Largest total size of strings copied into the marks of open spans at block boundaries (a
/// span with a long string that stays open over many blocks is copied into each of them).
pub const MAX_TYPST_PAYLOAD_BYTES: usize = 64 * 1024 * 1024;
/// Largest number of entries of a source map: sixteen per block at most, twice over for the
/// evaluated reading.
pub const MAX_TYPST_MAP_ENTRIES: usize = 2 * MAX_BLOCKS * 16;

/// Names of the function set of the package `nifelheim` (ONML element names 1:1).
pub const TYPST_FUNCTIONS: &[&str] = &[
    "role",
    "style",
    "say",
    "em",
    "pause",
    "direction",
    "skip",
    "pronounce",
    "verse",
];
/// `(parameter, min, max)` of the numeric speech parameters (ONML schema `parameter_ranges`).
pub const TYPST_PARAMETER_RANGES: &[(&str, f64, f64)] = &[
    ("intensity", 0.0, 1.0),
    ("rate", 0.5, 2.0),
    ("pitch", -6.0, 6.0),
    ("gain", -12.0, 6.0),
];
/// Range of `pause(ms)` (ONML schema `pause_ms`).
pub const TYPST_PAUSE_MS: (i64, i64) = (0, 30_000);
/// Values of `em(level:)` (ONML schema `em_levels`).
pub const TYPST_EM_LEVELS: &[&str] = &["none", "reduced", "moderate", "strong"];
/// `MAJOR.MINOR` of the package version this importer reads (equals the ONML version).
pub const TYPST_PACKAGE_MAJOR_MINOR: &str = "1.0";
/// Name of the Typst package.
pub const TYPST_PACKAGE_NAME: &str = "nifelheim";

/// Why a construct was reported. Codes only, never text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TypstFindingCode {
    /// Code or an unknown function: not evaluated, content not read.
    UnsupportedConstruct,
    /// Markup that is left out on purpose (`#set`, raw, math, figures, links, labels, ...).
    IgnoredConstruct,
    /// `#include` is never resolved.
    UnsupportedInclude,
    /// Package import of `nifelheim` with a missing or unknown version, or function set used
    /// without an import line.
    UnsupportedPackageVersion,
    /// A call of the function set with a non-literal, unknown, missing or out-of-range argument.
    BadFunctionArgument,
    /// A direction that a block cannot carry (a partial `say` or `skip` or a `direction` inside
    /// a heading); it is dropped.
    UnmappedDirection,
}

impl TypstFindingCode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::UnsupportedConstruct => "unsupported_construct",
            Self::IgnoredConstruct => "ignored_construct",
            Self::UnsupportedInclude => "unsupported_include",
            Self::UnsupportedPackageVersion => "unsupported_package_version",
            Self::BadFunctionArgument => "bad_function_argument",
            Self::UnmappedDirection => "unmapped_direction",
        }
    }
}

fn is_zero(n: &usize) -> bool {
    *n == 0
}

/// A finding: code and position in the `.typ` source, never manuscript text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct TypstFinding {
    pub code: TypstFindingCode,
    /// Index of the file in the list given to the import (0 for a single file).
    #[serde(default, skip_serializing_if = "is_zero")]
    pub file: usize,
    /// Byte offset in the original file.
    pub byte: usize,
    /// Offset in Unicode codepoints of the original file.
    pub codepoint: usize,
}

/// Text piece of a block with the source bytes it came from.
#[derive(Debug, Clone)]
pub(super) struct Piece {
    pub text: String,
    pub bytes: Range<usize>,
}

/// Kind of a mark recorded while walking (resolved to codepoints in `resolve`).
#[derive(Debug, Clone)]
pub(super) enum MarkKind {
    Span(SpanKind),
    Point(PointKind),
}

/// A span (`from..to`) or point (`from == to`) over the pieces of a block: indexes into the
/// pieces, not offsets.
#[derive(Debug, Clone)]
pub(super) struct Mark {
    pub kind: MarkKind,
    pub from: usize,
    pub to: usize,
    /// Byte offset of the call in the original file (for findings).
    pub byte: usize,
}

pub(super) struct Analysis {
    pub raw: Vec<RawBlock>,
    /// Pieces per raw block (same index as `raw`).
    pub pieces: Vec<Vec<Piece>>,
    /// Marks per raw block (same index as `raw`).
    pub marks: Vec<Vec<Mark>>,
    pub roles: Vec<RoleDecl>,
    pub styles: Vec<StyleDecl>,
    pub findings: Vec<TypstFinding>,
    pub findings_truncated: bool,
    pub package_version: Option<String>,
}

fn fail(code: &'static str, offset: usize) -> ProjectError {
    ImportError::Typst { code, offset }.into()
}

fn limit(what: &'static str) -> ProjectError {
    ImportError::Limit(what).into()
}

/// Refuses a source that is too large, before anything parses it.
fn check_source_len(bytes: &[u8]) -> Result<(), ProjectError> {
    if bytes.len() > MAX_TYPST_SOURCE_BYTES {
        return Err(limit("typst_source_bytes"));
    }
    Ok(())
}

pub(super) fn parse(bytes: &[u8]) -> Result<Vec<RawBlock>, ProjectError> {
    Ok(analyze(bytes)?.raw)
}

pub(super) fn analyze(bytes: &[u8]) -> Result<Analysis, ProjectError> {
    check_source_len(bytes)?;
    let (bom, body) = match bytes.strip_prefix(b"\xEF\xBB\xBF") {
        Some(rest) => (3, rest),
        None => (0, bytes),
    };
    let src = std::str::from_utf8(body).map_err(|_| ImportError::InvalidEncoding)?;
    let root = typst_syntax::parse(src);
    if root.diagnosis().errors {
        let (offset, code) = first_error(&root);
        return Err(fail(code, bom + offset));
    }
    if count_nodes(&root) > MAX_TYPST_NODES {
        return Err(fail("input_too_large", 0));
    }
    let mut w = Walker::new(bom);
    w.markup(&root, 0)?;
    w.flush();
    w.check()?;
    let findings = resolve_codepoints(src, bom, w.findings);
    let mut raw: Vec<RawBlock> = Vec::with_capacity(w.out.len());
    let mut pieces = Vec::with_capacity(w.out.len());
    let mut marks = Vec::with_capacity(w.out.len());
    let line_index = LineIndex::new(bytes);
    for done in w.out {
        let lines = done
            .pieces
            .iter()
            .map(|p| p.bytes.start)
            .min()
            .map(|start| {
                let end = done
                    .pieces
                    .iter()
                    .map(|p| p.bytes.end)
                    .max()
                    .unwrap_or(start);
                line_index.lines(start, end)
            });
        raw.push(RawBlock {
            kind: done.kind,
            text: done.pieces.iter().map(|p| p.text.as_str()).collect(),
            chapter: 0,
            lines,
        });
        pieces.push(done.pieces);
        marks.push(done.marks);
    }
    assign_chapters_by_heading(&mut raw);
    Ok(Analysis {
        raw,
        pieces,
        marks,
        roles: w.roles,
        styles: w.styles,
        findings,
        findings_truncated: w.truncated,
        package_version: w.package_version,
    })
}

/// Byte offset and code of the first error node in document order.
fn first_error(root: &SyntaxNode) -> (usize, &'static str) {
    let mut node = root;
    let mut off = 0;
    'descend: loop {
        let mut o = off;
        for child in node.children() {
            if child.diagnosis().errors {
                node = child;
                off = o;
                continue 'descend;
            }
            o += child.len();
        }
        break;
    }
    let message = node
        .errors_and_warnings()
        .0
        .into_iter()
        .next()
        .map(|d| d.message.to_string())
        .unwrap_or_default();
    let code = if message.contains("depth") {
        "depth_exceeded"
    } else if message.contains("unclosed") {
        "unterminated_content"
    } else {
        "syntax_error"
    };
    (off, code)
}

fn count_nodes(root: &SyntaxNode) -> usize {
    let mut stack = vec![root];
    let mut n = 0;
    while let Some(node) = stack.pop() {
        n += 1;
        if n > MAX_TYPST_NODES {
            break;
        }
        stack.extend(node.children());
    }
    n
}

/// Turns the recorded byte offsets into codepoint offsets with one sweep over the source.
fn resolve_codepoints(
    src: &str,
    bom: usize,
    raw: Vec<(TypstFindingCode, usize)>,
) -> Vec<TypstFinding> {
    let mut order: Vec<usize> = (0..raw.len()).collect();
    order.sort_by_key(|&i| raw[i].1);
    let mut cp = vec![0usize; raw.len()];
    let mut chars = src.char_indices().peekable();
    let mut count = 0usize;
    for i in order {
        let target = raw[i].1.saturating_sub(bom);
        while let Some(&(b, _)) = chars.peek() {
            if b >= target {
                break;
            }
            chars.next();
            count += 1;
        }
        cp[i] = count + usize::from(bom > 0);
    }
    raw.into_iter()
        .zip(cp)
        .map(|((code, byte), codepoint)| TypstFinding {
            code,
            file: 0,
            byte,
            codepoint,
        })
        .collect()
}

struct Done {
    kind: BlockKind,
    pieces: Vec<Piece>,
    marks: Vec<Mark>,
}

/// A span whose content is being read; it is closed at the end of the call, or at a block
/// boundary inside its content and opened again in the next block.
struct OpenSpan {
    kind: SpanKind,
    from: usize,
    byte: usize,
}

/// Literal argument value.
enum Val {
    Str(String),
    Int(i64),
    Float(f64),
    Other,
}

struct ArgList<'a> {
    pos: Vec<(Val, usize)>,
    named: Vec<(&'a str, Val, usize)>,
    content: Vec<(&'a SyntaxNode, usize)>,
}

/// How the content of a function of the function set is treated.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Content {
    None,
    Read,
    Editorial,
}

struct Sig {
    name: &'static str,
    positional: &'static [&'static str],
    named: &'static [&'static str],
    content: Content,
}

const SIGNATURES: &[Sig] = &[
    Sig {
        name: "role",
        positional: &["id", "name"],
        named: &["description", "default-style"],
        content: Content::None,
    },
    Sig {
        name: "style",
        positional: &["id"],
        named: &["description", "extends"],
        content: Content::None,
    },
    Sig {
        name: "say",
        positional: &["role"],
        named: &["style", "intensity", "rate", "pitch", "gain"],
        content: Content::Read,
    },
    Sig {
        name: "em",
        positional: &[],
        named: &["level"],
        content: Content::Read,
    },
    Sig {
        name: "pause",
        positional: &["ms"],
        named: &[],
        content: Content::None,
    },
    Sig {
        name: "direction",
        positional: &[],
        named: &[],
        content: Content::Editorial,
    },
    Sig {
        name: "skip",
        positional: &["type", "reason"],
        named: &[],
        content: Content::Read,
    },
    Sig {
        name: "pronounce",
        positional: &["as"],
        named: &[],
        content: Content::Read,
    },
    Sig {
        name: "verse",
        positional: &[],
        named: &[],
        content: Content::Read,
    },
];

/// Function set as `(name, positional parameters, named parameters, has content)`; the
/// ONML element attributes 1:1 (checked against the schema by a test of the CLI).
pub fn typst_function_signatures() -> Vec<(&'static str, Vec<&'static str>, Vec<&'static str>, bool)>
{
    SIGNATURES
        .iter()
        .map(|s| {
            (
                s.name,
                s.positional.to_vec(),
                s.named.to_vec(),
                s.content != Content::None,
            )
        })
        .collect()
}

/// Formatting functions whose content is plain text of the paragraph.
const INLINE_FORMAT: &[&str] = &[
    "emph",
    "strong",
    "underline",
    "strike",
    "overline",
    "highlight",
    "smallcaps",
    "sub",
    "super",
    "text",
];
/// Layout functions that are left out (reported as ignored, content not read).
const IGNORED_CALLS: &[&str] = &[
    "pagebreak",
    "colbreak",
    "outline",
    "figure",
    "table",
    "v",
    "h",
    "line",
    "place",
];

struct Walker {
    bom: usize,
    out: Vec<Done>,
    deferred: Vec<Done>,
    cur: Vec<Piece>,
    has_break: bool,
    force_verse: bool,
    heading: Option<u8>,
    quote: u32,
    item: u32,
    footnote: u32,
    depth: usize,
    /// Marks of the block being read (indexes into `cur`).
    marks: Vec<Mark>,
    open: Vec<OpenSpan>,
    roles: Vec<RoleDecl>,
    styles: Vec<StyleDecl>,
    findings: Vec<(TypstFindingCode, usize)>,
    truncated: bool,
    package_version: Option<String>,
    import_seen: bool,
    function_set_flagged: bool,
    /// Findings of the evaluation (element names, no offsets).
    eval_findings: Vec<EvalFinding>,
    /// Bytes of text pushed so far.
    text_bytes: usize,
    /// Pieces pushed so far.
    piece_count: usize,
    /// Bytes of strings copied into marks at block boundaries.
    payload_bytes: usize,
    /// The first limit that was hit; the walk stops at the next check.
    overflow: Option<&'static str>,
}

type Res<T = ()> = Result<T, ProjectError>;

/// The explicit table of shorthands (ADR 0019 F3): `~` -> no-break space, `--`/`---` -> dashes,
/// `...` -> ellipsis. `-?` (soft hyphen request) is dropped; `-` before a digit stays `-`.
fn shorthand(text: &str) -> Option<&'static str> {
    match text {
        "~" => Some("\u{a0}"),
        "--" => Some("\u{2013}"),
        "---" => Some("\u{2014}"),
        "..." => Some("\u{2026}"),
        "-?" => Some(""),
        "-" => Some("-"),
        _ => None,
    }
}

fn is_id(s: &str) -> bool {
    let mut chars = s.chars();
    s.len() <= 64
        && chars.next().is_some_and(|c| c.is_ascii_alphabetic())
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

fn number(v: &Val) -> Option<f64> {
    match v {
        Val::Int(i) => Some(*i as f64),
        Val::Float(f) => Some(*f),
        _ => None,
    }
}

impl Walker {
    pub(super) fn new(bom: usize) -> Self {
        Self {
            bom,
            out: Vec::new(),
            deferred: Vec::new(),
            cur: Vec::new(),
            has_break: false,
            force_verse: false,
            heading: None,
            quote: 0,
            item: 0,
            footnote: 0,
            depth: 0,
            marks: Vec::new(),
            open: Vec::new(),
            roles: Vec::new(),
            styles: Vec::new(),
            findings: Vec::new(),
            truncated: false,
            package_version: None,
            import_seen: false,
            function_set_flagged: false,
            eval_findings: Vec::new(),
            text_bytes: 0,
            piece_count: 0,
            payload_bytes: 0,
            overflow: None,
        }
    }

    fn overflowed(&mut self, what: &'static str) {
        self.overflow.get_or_insert(what);
    }

    pub(super) fn check(&self) -> Res {
        match self.overflow {
            Some(what) => Err(limit(what)),
            None => Ok(()),
        }
    }

    fn note(&mut self, code: TypstFindingCode, byte: usize) {
        if self.findings.len() >= MAX_TYPST_FINDINGS {
            self.truncated = true;
        } else {
            self.findings.push((code, self.bom + byte));
        }
    }

    fn push(&mut self, text: &str, start: usize, end: usize) {
        // Typst collapses adjacent spaces (also around comments and calls without output).
        if text == " " && self.cur.last().is_some_and(|p| p.text.ends_with(' ')) {
            return;
        }
        self.text_bytes += text.len();
        self.piece_count += 1;
        if self.text_bytes > MAX_TEXT_BYTES {
            self.overflowed("text");
        }
        if self.piece_count > MAX_TYPST_PIECES {
            self.overflowed("pieces");
        }
        if self.overflow.is_some() {
            return;
        }
        self.cur.push(Piece {
            text: text.to_owned(),
            bytes: self.bom + start..self.bom + end,
        });
    }

    fn flush(&mut self) {
        let pieces = std::mem::take(&mut self.cur);
        let has_break = std::mem::take(&mut self.has_break);
        let force_verse = std::mem::take(&mut self.force_verse);
        // Open spans end with this block and go on in the next one.
        let mut copied = 0usize;
        for o in &mut self.open {
            if o.from < pieces.len() {
                copied += span_bytes(&o.kind);
                self.marks.push(Mark {
                    kind: MarkKind::Span(o.kind.clone()),
                    from: o.from,
                    to: pieces.len(),
                    byte: o.byte,
                });
            }
            o.from = 0;
        }
        self.payload_bytes += copied;
        if self.payload_bytes > MAX_TYPST_PAYLOAD_BYTES {
            self.overflowed("payload");
        }
        let mut marks = std::mem::take(&mut self.marks);
        let has_text = pieces.iter().any(|p| !p.text.trim().is_empty());
        if has_text || marks.iter().any(|m| matches!(m.kind, MarkKind::Point(_))) {
            let kind = if self.footnote > 0 {
                BlockKind::Footnote
            } else if let Some(level) = self.heading {
                BlockKind::Heading { level }
            } else if self.quote > 0 {
                BlockKind::Quote
            } else if self.item > 0 {
                BlockKind::ListItem
            } else if has_break || force_verse {
                BlockKind::Verse
            } else {
                BlockKind::Paragraph
            };
            if let BlockKind::Heading { .. } = kind {
                marks = self.fit_heading(&pieces, marks);
            }
            let done = Done {
                kind,
                pieces,
                marks,
            };
            if self.out.len() + self.deferred.len() >= MAX_BLOCKS {
                self.overflowed("blocks");
                return;
            }
            if self.footnote > 0 {
                self.deferred.push(done);
            } else {
                self.out.push(done);
            }
        }
        if self.footnote == 0 {
            self.out.append(&mut self.deferred);
        }
    }

    /// A heading is one element: only a `say` or `skip` over the whole heading and a `direction`
    /// at its edges can be carried. Everything else is reported and dropped.
    fn fit_heading(&mut self, pieces: &[Piece], marks: Vec<Mark>) -> Vec<Mark> {
        let words: Vec<usize> = (0..pieces.len())
            .filter(|&i| !pieces[i].text.trim().is_empty())
            .collect();
        let (Some(&first), Some(&last)) = (words.first(), words.last()) else {
            return marks;
        };
        let mut kept = Vec::with_capacity(marks.len());
        for m in marks {
            let carried = match &m.kind {
                MarkKind::Span(SpanKind::Say { .. } | SpanKind::Skip { .. }) => {
                    m.from <= first && m.to > last
                }
                MarkKind::Point(PointKind::Direction { .. }) => m.from <= first || m.from > last,
                _ => true,
            };
            if carried {
                kept.push(m);
            } else {
                self.note(TypstFindingCode::UnmappedDirection, m.byte);
            }
        }
        kept
    }

    fn enter(&mut self) -> Res {
        self.check()?;
        self.depth += 1;
        if self.depth > MAX_TYPST_DEPTH {
            return Err(fail("depth_exceeded", 0));
        }
        Ok(())
    }

    /// Walks the children of a markup node (`off` is its byte offset).
    fn markup(&mut self, node: &SyntaxNode, off: usize) -> Res {
        self.enter()?;
        let mut kids: Vec<(&SyntaxNode, usize)> = Vec::new();
        let mut o = off;
        for c in node.children() {
            kids.push((c, o));
            o += c.len();
        }
        let mut i = 0;
        while i < kids.len() {
            self.check()?;
            let (n, o) = kids[i];
            let end = o + n.len();
            match n.kind() {
                SyntaxKind::Text => self.push(n.leaf_text(), o, end),
                SyntaxKind::Space => self.push(" ", o, end),
                SyntaxKind::Parbreak => self.flush(),
                SyntaxKind::Escape => {
                    let c = n.cast::<ast::Escape>().map(|e| e.get()).unwrap_or_default();
                    self.push(&c.to_string(), o, end);
                }
                SyntaxKind::Shorthand => {
                    let text = n.leaf_text();
                    self.push(shorthand(text).unwrap_or(text), o, end);
                }
                SyntaxKind::SmartQuote => self.push(n.leaf_text(), o, end),
                SyntaxKind::Linebreak => {
                    self.has_break = true;
                    self.push("\n", o, end);
                }
                SyntaxKind::Strong | SyntaxKind::Emph => self.inner(n, o)?,
                SyntaxKind::Heading => {
                    self.flush();
                    let level = n
                        .children()
                        .find(|c| c.kind() == SyntaxKind::HeadingMarker)
                        .map_or(1, |m| m.leaf_text().len());
                    self.heading = Some(u8::try_from(level).unwrap_or(u8::MAX));
                    self.inner(n, o)?;
                    self.flush();
                    self.heading = None;
                }
                SyntaxKind::ListItem | SyntaxKind::EnumItem => {
                    self.flush();
                    self.item += 1;
                    self.inner(n, o)?;
                    self.flush();
                    self.item -= 1;
                }
                SyntaxKind::TermItem => self.note(TypstFindingCode::UnsupportedConstruct, o),
                SyntaxKind::LineComment | SyntaxKind::BlockComment | SyntaxKind::Shebang => {}
                SyntaxKind::Raw
                | SyntaxKind::Equation
                | SyntaxKind::Label
                | SyntaxKind::Ref
                | SyntaxKind::Link => self.note(TypstFindingCode::IgnoredConstruct, o),
                SyntaxKind::Hash => {
                    if let Some(&(expr, eo)) = kids.get(i + 1) {
                        self.hash_expr(expr, eo, o)?;
                        i += 1;
                    }
                }
                _ => self.note(TypstFindingCode::UnsupportedConstruct, o),
            }
            i += 1;
        }
        self.depth -= 1;
        Ok(())
    }

    /// Walks the `Markup` children of a node that has markers around its content.
    fn inner(&mut self, node: &SyntaxNode, off: usize) -> Res {
        let mut o = off;
        for c in node.children() {
            if c.kind() == SyntaxKind::Markup {
                self.markup(c, o)?;
            }
            o += c.len();
        }
        Ok(())
    }

    /// The expression after a `#` in markup (`hash` is the offset of the `#`).
    fn hash_expr(&mut self, expr: &SyntaxNode, off: usize, hash: usize) -> Res {
        match expr.kind() {
            SyntaxKind::FuncCall => self.call(expr, off, hash),
            SyntaxKind::ContentBlock => self.inner(expr, off),
            SyntaxKind::SetRule => {
                self.note(TypstFindingCode::IgnoredConstruct, hash);
                Ok(())
            }
            SyntaxKind::ModuleInclude => {
                self.note(TypstFindingCode::UnsupportedInclude, hash);
                Ok(())
            }
            SyntaxKind::ModuleImport => {
                self.import(expr, hash);
                Ok(())
            }
            _ => {
                self.note(TypstFindingCode::UnsupportedConstruct, hash);
                Ok(())
            }
        }
    }

    /// `#import "@ns/nifelheim:1.0.0": *` is only read, never loaded; every other import is a
    /// finding.
    fn import(&mut self, node: &SyntaxNode, hash: usize) {
        let spec = node
            .children()
            .find(|c| c.kind() == SyntaxKind::Str)
            .and_then(|c| c.cast::<ast::Str>())
            .map(|s| s.get().to_string());
        let Some((namespace, rest)) = spec
            .as_deref()
            .and_then(|s| s.strip_prefix('@'))
            .and_then(|s| s.split_once('/'))
        else {
            self.note(TypstFindingCode::UnsupportedConstruct, hash);
            return;
        };
        let (name, version) = rest
            .split_once(':')
            .map_or((rest, None), |(n, v)| (n, Some(v)));
        if name != TYPST_PACKAGE_NAME || !matches!(namespace, "local" | "preview") {
            self.note(TypstFindingCode::UnsupportedConstruct, hash);
            return;
        }
        self.import_seen = true;
        let supported = version.is_some_and(|v| {
            let mut parts = v.split('.');
            let major_minor = format!(
                "{}.{}",
                parts.next().unwrap_or(""),
                parts.next().unwrap_or("")
            );
            major_minor == TYPST_PACKAGE_MAJOR_MINOR
                && parts
                    .next()
                    .is_some_and(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()))
                && parts.next().is_none()
        });
        if supported {
            self.package_version = version.map(str::to_owned);
        } else {
            self.note(TypstFindingCode::UnsupportedPackageVersion, hash);
        }
    }

    fn callee(call: &SyntaxNode) -> Option<String> {
        let c = call.children().next()?;
        match c.kind() {
            SyntaxKind::Ident => Some(c.leaf_text().to_string()),
            SyntaxKind::FieldAccess => {
                let mut it = c.children().filter(|n| n.kind() == SyntaxKind::Ident);
                let base = it.next()?;
                let field = it.next()?;
                (base.leaf_text() == TYPST_PACKAGE_NAME).then(|| field.leaf_text().to_string())
            }
            _ => None,
        }
    }

    fn call(&mut self, call: &SyntaxNode, off: usize, hash: usize) -> Res {
        let Some(name) = Self::callee(call) else {
            self.note(TypstFindingCode::UnsupportedConstruct, hash);
            return Ok(());
        };
        let mut args_off = off;
        let mut args_node = None;
        for c in call.children() {
            if c.kind() == SyntaxKind::Args {
                args_node = Some(c);
                break;
            }
            args_off += c.len();
        }
        let Some(args_node) = args_node else {
            self.note(TypstFindingCode::UnsupportedConstruct, hash);
            return Ok(());
        };
        if args_node.children().len() > MAX_TYPST_ARG_NODES {
            return Err(fail("input_too_large", self.bom + hash));
        }
        let name = name.as_str();
        if let Some(sig) = SIGNATURES.iter().find(|s| s.name == name) {
            return self.function_set(sig, args_node, args_off, hash);
        }
        match name {
            n if INLINE_FORMAT.contains(&n) => {
                let args = self.args(args_node, args_off)?;
                if args.content.is_empty() {
                    self.note(TypstFindingCode::UnsupportedConstruct, hash);
                } else {
                    self.read_content(&args)?;
                }
            }
            "linebreak" => {
                self.has_break = true;
                self.push("\n", hash, off + call.len());
            }
            "parbreak" => self.flush(),
            "footnote" => self.footnote_call(args_node, args_off, hash)?,
            "quote" => {
                let args = self.args(args_node, args_off)?;
                if args.named.iter().any(|(k, _, _)| *k == "attribution") {
                    self.note(TypstFindingCode::IgnoredConstruct, hash);
                }
                if args.content.is_empty() {
                    self.note(TypstFindingCode::UnsupportedConstruct, hash);
                } else {
                    self.flush();
                    self.quote += 1;
                    self.read_content(&args)?;
                    self.flush();
                    self.quote -= 1;
                }
            }
            n if IGNORED_CALLS.contains(&n) => {
                self.note(TypstFindingCode::IgnoredConstruct, hash);
            }
            _ => self.note(TypstFindingCode::UnsupportedConstruct, hash),
        }
        Ok(())
    }

    fn footnote_call(&mut self, args_node: &SyntaxNode, args_off: usize, hash: usize) -> Res {
        let args = self.args(args_node, args_off)?;
        if args.content.is_empty() || self.footnote > 0 {
            self.note(TypstFindingCode::UnsupportedConstruct, hash);
            return Ok(());
        }
        self.in_footnote(&mut |w| w.read_content(&args))
    }

    /// Reads a footnote: its text is a block of its own after the paragraph it belongs to.
    pub(super) fn in_footnote(&mut self, read: &mut dyn FnMut(&mut Self) -> Res) -> Res {
        let cur = std::mem::take(&mut self.cur);
        let marks = std::mem::take(&mut self.marks);
        let open = std::mem::take(&mut self.open);
        let has_break = std::mem::take(&mut self.has_break);
        let force_verse = std::mem::take(&mut self.force_verse);
        self.footnote += 1;
        let res = read(self);
        self.flush();
        self.footnote -= 1;
        self.cur = cur;
        self.marks = marks;
        self.open = open;
        self.has_break = has_break;
        self.force_verse = force_verse;
        res
    }

    fn read_content(&mut self, args: &ArgList<'_>) -> Res {
        for &(block, o) in &args.content {
            self.inner(block, o)?;
        }
        Ok(())
    }

    fn value(&self, n: &SyntaxNode) -> Res<Val> {
        Ok(match n.kind() {
            SyntaxKind::Str => {
                let s = n.cast::<ast::Str>().map(|s| s.get().to_string());
                match s {
                    Some(s) if s.len() > MAX_TYPST_STRING_BYTES => {
                        return Err(fail("input_too_large", 0));
                    }
                    Some(s) => Val::Str(s),
                    None => Val::Other,
                }
            }
            SyntaxKind::Int => n
                .cast::<ast::Int>()
                .map_or(Val::Other, |v| Val::Int(v.get())),
            SyntaxKind::Float => n
                .cast::<ast::Float>()
                .map_or(Val::Other, |v| Val::Float(v.get())),
            SyntaxKind::Unary => {
                let mut kids = n.children();
                let minus = kids.next().is_some_and(|c| c.kind() == SyntaxKind::Minus);
                let operand = kids.find(|c| c.kind() != SyntaxKind::Space);
                match (minus, operand.map(|c| (c.kind(), c))) {
                    (true, Some((SyntaxKind::Int, c))) => c
                        .cast::<ast::Int>()
                        .and_then(|v| v.get().checked_neg())
                        .map_or(Val::Other, Val::Int),
                    (true, Some((SyntaxKind::Float, c))) => c
                        .cast::<ast::Float>()
                        .map_or(Val::Other, |v| Val::Float(-v.get())),
                    _ => Val::Other,
                }
            }
            _ => Val::Other,
        })
    }

    fn args<'a>(&self, node: &'a SyntaxNode, off: usize) -> Res<ArgList<'a>> {
        let mut list = ArgList {
            pos: Vec::new(),
            named: Vec::new(),
            content: Vec::new(),
        };
        let mut o = off;
        for c in node.children() {
            match c.kind() {
                SyntaxKind::ContentBlock => list.content.push((c, o)),
                SyntaxKind::Named => {
                    let mut kids = c.children().filter(|k| k.kind() != SyntaxKind::Space);
                    let key = kids.next().map_or("", |k| k.leaf_text().as_str());
                    let value = kids.nth(1).map_or(Ok(Val::Other), |v| self.value(v))?;
                    list.named.push((key, value, o));
                }
                SyntaxKind::LeftParen
                | SyntaxKind::RightParen
                | SyntaxKind::Comma
                | SyntaxKind::Space
                | SyntaxKind::LineComment
                | SyntaxKind::BlockComment => {}
                _ => list.pos.push((self.value(c)?, o)),
            }
            o += c.len();
        }
        Ok(list)
    }

    /// A call of the function set: arguments are checked, text content is read, the direction
    /// itself is reported (blocks cannot carry it).
    fn function_set(
        &mut self,
        sig: &Sig,
        args_node: &SyntaxNode,
        args_off: usize,
        hash: usize,
    ) -> Res {
        if !self.import_seen && !self.function_set_flagged {
            self.function_set_flagged = true;
            self.note(TypstFindingCode::UnsupportedPackageVersion, hash);
        }
        let args = self.args(args_node, args_off)?;
        let mut ok = args.pos.len() <= sig.positional.len();
        let mut given: Vec<(&str, &Val)> = Vec::new();
        for (i, (v, _)) in args.pos.iter().enumerate() {
            if let Some(p) = sig.positional.get(i) {
                given.push((p, v));
            }
        }
        for (k, v, _) in &args.named {
            if !(sig.positional.contains(k) || sig.named.contains(k))
                || given.iter().any(|(g, _)| g == k)
            {
                ok = false;
            } else {
                given.push((k, v));
            }
        }
        ok = ok
            && sig
                .positional
                .iter()
                .all(|p| given.iter().any(|(g, _)| g == p))
            && given.iter().all(|(k, v)| valid_arg(k, v));
        match sig.content {
            Content::None => ok = ok && args.content.is_empty(),
            Content::Read | Content::Editorial => ok = ok && !args.content.is_empty(),
        }
        if !ok {
            self.note(TypstFindingCode::BadFunctionArgument, hash);
            return Ok(());
        }
        let mut editorial = None;
        if sig.content == Content::Editorial {
            let mut words = String::new();
            for &(block, _) in &args.content {
                plain_text(block, &mut words);
                if words.len() > MAX_TYPST_STRING_BYTES {
                    return Err(fail("input_too_large", self.bom + hash));
                }
            }
            editorial = Some(words);
        }
        self.apply(sig.name, &given, hash, editorial, &mut |w| {
            w.read_content(&args)
        })
    }

    /// Records one valid call of the function set: declarations, points and spans. `read`
    /// reads the content of the call; `editorial` is the text of a `direction`.
    pub(super) fn apply(
        &mut self,
        name: &str,
        given: &[(&str, &Val)],
        hash: usize,
        editorial: Option<String>,
        read: &mut dyn FnMut(&mut Self) -> Res,
    ) -> Res {
        let text = |name: &str| {
            given.iter().find_map(|(k, v)| match v {
                Val::Str(s) if *k == name => Some(s.clone()),
                _ => None,
            })
        };
        let num = |name: &str| {
            given
                .iter()
                .find_map(|(k, v)| (*k == name).then(|| number(v)).flatten())
        };
        match name {
            "role" if self.roles.len() >= MAX_TYPST_DECLARATIONS => {
                return Err(limit("roles"));
            }
            "style" if self.styles.len() >= MAX_TYPST_DECLARATIONS => {
                return Err(limit("styles"));
            }
            "role" => self.roles.push(RoleDecl {
                id: text("id").unwrap_or_default(),
                name: text("name").unwrap_or_default(),
                description: text("description"),
                default_style: text("default-style"),
            }),
            "style" => self.styles.push(StyleDecl {
                id: text("id").unwrap_or_default(),
                description: text("description"),
                extends: text("extends"),
            }),
            "pause" => {
                let ms = given.iter().find_map(|(k, v)| match v {
                    Val::Int(i) if *k == "ms" => Some(*i),
                    _ => None,
                });
                self.point(
                    PointKind::Pause {
                        ms: ms.unwrap_or(0),
                    },
                    hash,
                );
            }
            "direction" => {
                let words = editorial.unwrap_or_default();
                let words = words.split_whitespace().collect::<Vec<_>>().join(" ");
                if words.is_empty() {
                    self.note(TypstFindingCode::BadFunctionArgument, hash);
                } else {
                    self.point(PointKind::Direction { text: words }, hash);
                }
            }
            "verse" => {
                self.force_verse = true;
                read(self)?;
            }
            name => {
                let kind = match name {
                    "say" => SpanKind::Say {
                        role: text("role").unwrap_or_default(),
                        params: DirectionParams {
                            style: text("style"),
                            intensity: num("intensity"),
                            rate: num("rate"),
                            pitch: num("pitch"),
                            gain: num("gain"),
                        },
                    },
                    "em" => SpanKind::Em {
                        level: text("level").unwrap_or_else(|| "moderate".into()),
                    },
                    "skip" => SpanKind::Skip {
                        kind: text("type").unwrap_or_default(),
                        reason: text("reason").unwrap_or_default(),
                    },
                    _ => SpanKind::Pronounce {
                        alias: text("as").unwrap_or_default(),
                    },
                };
                self.open.push(OpenSpan {
                    kind,
                    from: self.cur.len(),
                    byte: hash,
                });
                let res = read(self);
                let open = self.open.pop();
                res?;
                if let Some(o) = open
                    && o.from < self.cur.len()
                {
                    self.marks.push(Mark {
                        kind: MarkKind::Span(o.kind),
                        from: o.from,
                        to: self.cur.len(),
                        byte: o.byte,
                    });
                }
            }
        }
        Ok(())
    }

    fn point(&mut self, kind: PointKind, byte: usize) {
        self.marks.push(Mark {
            kind: MarkKind::Point(kind),
            from: self.cur.len(),
            to: self.cur.len(),
            byte,
        });
    }
}

/// Bytes of the strings a span carries.
fn span_bytes(kind: &SpanKind) -> usize {
    match kind {
        SpanKind::Say { role, params } => role.len() + params.style.as_deref().map_or(0, str::len),
        SpanKind::Skip { kind, reason } => kind.len() + reason.len(),
        SpanKind::Em { level } => level.len(),
        SpanKind::Pronounce { alias } => alias.len(),
    }
}

/// Text of all leaves below `node` (editorial content such as `direction[...]`).
fn plain_text(node: &SyntaxNode, out: &mut String) {
    match node.kind() {
        SyntaxKind::Text | SyntaxKind::SmartQuote => out.push_str(node.leaf_text()),
        SyntaxKind::Space | SyntaxKind::Linebreak | SyntaxKind::Parbreak => out.push(' '),
        SyntaxKind::Escape => {
            if let Some(e) = node.cast::<ast::Escape>() {
                out.push(e.get());
            }
        }
        SyntaxKind::Shorthand => {
            let t = node.leaf_text();
            out.push_str(shorthand(t).unwrap_or(t));
        }
        SyntaxKind::LineComment | SyntaxKind::BlockComment => {}
        _ => {
            for c in node.children() {
                plain_text(c, out);
            }
        }
    }
}

/// Checks one argument of the function set by its parameter name.
fn valid_arg(param: &str, v: &Val) -> bool {
    match param {
        "role" | "id" | "style" | "extends" | "default-style" => {
            matches!(v, Val::Str(s) if is_id(s))
        }
        "name" | "reason" | "as" => matches!(v, Val::Str(s) if !s.trim().is_empty()),
        "description" => matches!(v, Val::Str(_)),
        "type" => matches!(v, Val::Str(s) if !s.is_empty() && !s.contains(char::is_whitespace)),
        "level" => matches!(v, Val::Str(s) if TYPST_EM_LEVELS.contains(&s.as_str())),
        "ms" => matches!(v, Val::Int(i) if (TYPST_PAUSE_MS.0..=TYPST_PAUSE_MS.1).contains(i)),
        _ => TYPST_PARAMETER_RANGES
            .iter()
            .find(|(n, _, _)| *n == param)
            .is_some_and(|(_, lo, hi)| number(v).is_some_and(|x| x >= *lo && x <= *hi)),
    }
}

/// Version of `typst-map.json` written for a single file read statically (the stage 1 form).
pub const TYPST_MAP_VERSION: u32 = 1;
/// Version written when the map lists several files or holds evaluated entries.
pub const TYPST_MAP_VERSION_EVALUATED: u32 = 2;

fn is_false(b: &bool) -> bool {
    !*b
}

/// One piece of a block: the codepoints `text` (relative to the block start) came from the
/// bytes `bytes` of the `.typ` file `file` (relative name only). An `evaluated` piece exists
/// only in the result of the evaluation (macro expansion, `#include`); it has no byte span
/// (`bytes` is `[0, 0]`) and is locked for a write-back (ADR 0019 F1, F5).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TypstMapEntry {
    pub block: String,
    /// `[start, end)` in codepoints, relative to the block start.
    pub text: [usize; 2],
    pub file: String,
    /// `[start, end)` in bytes of the original `.typ` file.
    pub bytes: [usize; 2],
    #[serde(default, skip_serializing_if = "is_false")]
    pub evaluated: bool,
}

/// A source file of a map.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TypstMapFile {
    /// Relative name (never a path), as in [`TypstMapEntry::file`].
    pub name: String,
    pub sha256: String,
}

/// Sidecar `typst-map.json` (ADR 0019 F3): block pieces to byte spans of the `.typ` file. Bound
/// to the extraction hash and to the hash of the `.typ` file. For several files
/// `source_sha256` is the SHA-256 of the file hashes (hex, each followed by a line feed), in
/// reading order, and `files` lists them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TypstMap {
    pub version: u32,
    pub extraction_sha256: String,
    pub source_sha256: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<TypstMapFile>,
    pub entries: Vec<TypstMapEntry>,
}

/// End of the last text piece of a block and of its last byte span `(file, end)`.
type BlockEnd<'a> = (usize, Option<(&'a str, usize)>);

/// A map file name is one plain name: no separator, no `..`, not empty, no NUL.
fn is_file_name(name: &str) -> bool {
    if name.is_empty() || name.contains(['\0', '/', '\\']) {
        return false;
    }
    let mut parts = Path::new(name).components();
    matches!(
        (parts.next(), parts.next()),
        (Some(Component::Normal(_)), None)
    )
}

/// A file given to the import: its relative `name` (a label, never a path) and its bytes.
#[derive(Debug, Clone, Copy)]
pub struct TypstSource<'a> {
    pub name: &'a str,
    pub bytes: &'a [u8],
}

fn combined_sha(files: &[TypstSource<'_>]) -> String {
    if let [one] = files {
        return sha256_hex(one.bytes);
    }
    let mut joined = String::new();
    for f in files {
        joined.push_str(&sha256_hex(f.bytes));
        joined.push('\n');
    }
    sha256_hex(joined.as_bytes())
}

impl TypstMap {
    pub fn to_json(&self) -> Result<Vec<u8>, ProjectError> {
        serde_json::to_vec_pretty(self).map_err(|_| ProjectError::SourceMap("serialize"))
    }

    pub fn from_json(bytes: &[u8]) -> Result<Self, ProjectError> {
        let map: Self =
            serde_json::from_slice(bytes).map_err(|_| ProjectError::SourceMap("malformed json"))?;
        if map.version != TYPST_MAP_VERSION && map.version != TYPST_MAP_VERSION_EVALUATED {
            return Err(ProjectError::SourceMap("unsupported version"));
        }
        Ok(map)
    }

    /// Checks a map of a single file: see [`TypstMap::validate_files`].
    pub fn validate(&self, manuscript: &Manuscript, source: &[u8]) -> Result<(), ProjectError> {
        let name = self.entries.first().map(|e| e.file.as_str()).unwrap_or("");
        self.validate_files(
            manuscript,
            &[TypstSource {
                name,
                bytes: source,
            }],
        )
    }

    /// Checks the hashes, that every entry lies inside its block and inside its file, that
    /// byte spans sit on character boundaries and that the pieces of a block ascend without
    /// overlap (text and bytes). Evaluated entries have no byte span.
    pub fn validate_files(
        &self,
        manuscript: &Manuscript,
        sources: &[TypstSource<'_>],
    ) -> Result<(), ProjectError> {
        self.validate_files_limited(manuscript, sources, MAX_TYPST_MAP_ENTRIES)
    }

    fn validate_files_limited(
        &self,
        manuscript: &Manuscript,
        sources: &[TypstSource<'_>],
        max_entries: usize,
    ) -> Result<(), ProjectError> {
        let bad = |m: &'static str| ProjectError::SourceMap(m);
        if self.entries.len() > max_entries {
            return Err(bad("too many entries"));
        }
        if self.files.iter().any(|f| !is_file_name(&f.name)) {
            return Err(bad("file is not a plain name"));
        }
        if self.extraction_sha256 != manuscript.extraction_sha256
            || self.source_sha256 != combined_sha(sources)
        {
            return Err(bad("hash mismatch"));
        }
        if !self.files.is_empty()
            && (self.files.len() != sources.len()
                || self
                    .files
                    .iter()
                    .zip(sources)
                    .any(|(m, s)| m.name != s.name || m.sha256 != sha256_hex(s.bytes)))
        {
            return Err(bad("hash mismatch"));
        }
        // End of the last entry per block: entries of one block ascend without overlap even
        // when other blocks lie between them.
        let mut last: HashMap<&str, BlockEnd<'_>> = HashMap::new();
        for e in &self.entries {
            if !is_file_name(&e.file) {
                return Err(bad("file is not a plain name"));
            }
            let block = manuscript.block(&e.block).ok_or(bad("unknown block"))?;
            let [ts, te] = e.text;
            let [bs, be] = e.bytes;
            if ts >= te || te > block.len() {
                return Err(bad("range outside block"));
            }
            let state = last.entry(e.block.as_str()).or_insert((0, None));
            let (last_text, last_bytes) = (state.0, state.1);
            if e.evaluated {
                if [bs, be] != [0, 0] {
                    return Err(bad("evaluated entry with a byte span"));
                }
            } else {
                let source = sources
                    .iter()
                    .find(|s| s.name == e.file)
                    .ok_or(bad("unknown file"))?;
                let body = source
                    .bytes
                    .strip_prefix(b"\xEF\xBB\xBF")
                    .unwrap_or(source.bytes);
                let bom = source.bytes.len() - body.len();
                let text = std::str::from_utf8(body).map_err(|_| bad("source is not UTF-8"))?;
                if bs >= be || be > source.bytes.len() {
                    return Err(bad("range outside block"));
                }
                if bs < bom || !text.is_char_boundary(bs - bom) || !text.is_char_boundary(be - bom)
                {
                    return Err(bad("byte span off a character boundary"));
                }
                // Escapes and shorthands turn several bytes into one codepoint and nothing
                // turns a byte into more than one, so the text cannot be longer than its
                // source; the exact text is not derivable from the source here.
                if te - ts > be - bs {
                    return Err(bad("text longer than its source span"));
                }
                if last_bytes.is_some_and(|(f, end)| f == e.file && bs < end) {
                    return Err(bad("pieces overlap or descend"));
                }
                state.1 = Some((&e.file, be));
            }
            if ts < last_text {
                return Err(bad("pieces overlap or descend"));
            }
            state.0 = te;
        }
        Ok(())
    }
}

/// A finding of the evaluation: code and the Typst element it concerns (`figure`, `raw`, ...),
/// never manuscript text. The evaluation has no byte offsets.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EvalFinding {
    pub code: TypstFindingCode,
    /// Name of the Typst element (a fixed vocabulary).
    pub element: String,
}

/// Result of [`import_typst`].
#[derive(Debug, Clone)]
pub struct TypstImport {
    pub manuscript: Manuscript,
    pub findings: Vec<TypstFinding>,
    /// More findings occurred than [`MAX_TYPST_FINDINGS`].
    pub findings_truncated: bool,
    /// Version of the `nifelheim` package import line, if a supported one was found.
    pub package_version: Option<String>,
    pub map: TypstMap,
    /// Roles, styles, spans and points found next to the text (stage 2a).
    pub direction: Direction,
    /// The text is the result of the evaluation (`typst eval`), not of the static reading.
    pub evaluated: bool,
    /// Findings of the evaluation (empty for the static reading).
    pub eval_findings: Vec<EvalFinding>,
}

/// Normalization of one character as [`crate::text::normalize`] does it (`first`: first
/// character of the block text, where a BOM is dropped); `None`: removed.
fn normalized(c: char, first: bool) -> Option<char> {
    match c {
        '\u{feff}' if first => None,
        '\r' | '\n' => Some('\n'),
        '\t' => Some(' '),
        c if c.is_control() => None,
        c => Some(c),
    }
}

/// Blocks of all files in reading order.
pub(super) struct Combined {
    pub raw: Vec<RawBlock>,
    pub pieces: Vec<Vec<Piece>>,
    pub marks: Vec<Vec<Mark>>,
    /// Index of the file of each raw block.
    pub file_of: Vec<usize>,
    pub roles: Vec<RoleDecl>,
    pub styles: Vec<StyleDecl>,
    pub findings: Vec<TypstFinding>,
    pub findings_truncated: bool,
    pub package_version: Option<String>,
}

pub(super) fn check_sources(files: &[TypstSource<'_>]) -> Result<(), ProjectError> {
    if files.is_empty() {
        return Err(ProjectError::InvalidInput("no files"));
    }
    for f in files {
        check_source_len(f.bytes)?;
    }
    let total: usize = files.iter().map(|f| f.bytes.len()).sum();
    if total > super::MAX_ORIGINAL_BYTES {
        return Err(ImportError::TooLarge.into());
    }
    Ok(())
}

pub(super) fn analyze_files(files: &[TypstSource<'_>]) -> Result<Combined, ProjectError> {
    check_sources(files)?;
    let mut c = Combined {
        raw: Vec::new(),
        pieces: Vec::new(),
        marks: Vec::new(),
        file_of: Vec::new(),
        roles: Vec::new(),
        styles: Vec::new(),
        findings: Vec::new(),
        findings_truncated: false,
        package_version: None,
    };
    let mut text_bytes = 0usize;
    for (i, f) in files.iter().enumerate() {
        let a = analyze(f.bytes)?;
        text_bytes += a.raw.iter().map(|r| r.text.len()).sum::<usize>();
        if c.raw.len() + a.raw.len() > MAX_BLOCKS {
            return Err(limit("blocks"));
        }
        if text_bytes > MAX_TEXT_BYTES {
            return Err(limit("text"));
        }
        if c.roles.len() + a.roles.len() > MAX_TYPST_DECLARATIONS
            || c.styles.len() + a.styles.len() > MAX_TYPST_DECLARATIONS
        {
            return Err(limit("declarations"));
        }
        c.file_of.extend(std::iter::repeat_n(i, a.raw.len()));
        let mut raw = a.raw;
        if files.len() > 1 {
            // Lines count per file; with several files a block has no single line anchor.
            raw.iter_mut().for_each(|r| r.lines = None);
        }
        c.raw.extend(raw);
        c.pieces.extend(a.pieces);
        c.marks.extend(a.marks);
        c.roles.extend(a.roles);
        c.styles.extend(a.styles);
        for mut finding in a.findings {
            if c.findings.len() >= MAX_TYPST_FINDINGS {
                c.findings_truncated = true;
            } else {
                finding.file = i;
                c.findings.push(finding);
            }
        }
        c.findings_truncated |= a.findings_truncated;
        c.package_version = c.package_version.or(a.package_version);
    }
    Ok(c)
}

/// Raw blocks, pieces and marks, resolved against the frozen text.
pub(super) struct Resolved {
    pub manuscript: Manuscript,
    /// Map entries per block of the manuscript.
    pub entries: Vec<Vec<TypstMapEntry>>,
    pub direction: Direction,
}

/// Freezes the raw blocks and resolves pieces and marks to codepoints of the frozen text.
#[allow(clippy::too_many_arguments)]
pub(super) fn resolve(
    names: &[&str],
    original_sha256: String,
    mut raw: Vec<RawBlock>,
    pieces: Vec<Vec<Piece>>,
    marks: Vec<Vec<Mark>>,
    file_of: &[usize],
    roles: Vec<RoleDecl>,
    styles: Vec<StyleDecl>,
) -> Result<Resolved, ProjectError> {
    assign_chapters_by_heading(&mut raw);
    let keep: Vec<bool> = raw.iter().map(|r| !tidy(&r.text).is_empty()).collect();
    let manuscript = Manuscript::from_raw(ImportFormat::Typst, original_sha256, raw)?;
    let n = manuscript.blocks.len();
    let mut entries: Vec<Vec<TypstMapEntry>> = vec![Vec::new(); n];
    let mut spans: Vec<Vec<DirectionSpan>> = vec![Vec::new(); n];
    let mut points: Vec<Vec<DirectionPoint>> = vec![Vec::new(); n];
    // Points of blocks without text belong to the block before (at its end) or, before the
    // first block, to the next one (at its start).
    let mut leading: Vec<PointKind> = Vec::new();
    let mut bi = 0usize;
    for (i, ((block_pieces, block_marks), kept)) in
        pieces.into_iter().zip(marks).zip(keep).enumerate()
    {
        if !kept {
            for m in block_marks {
                if let MarkKind::Point(kind) = m.kind {
                    if bi == 0 {
                        leading.push(kind);
                    } else {
                        let at = manuscript.blocks[bi - 1].len();
                        points[bi - 1].push(DirectionPoint { kind, at });
                    }
                }
            }
            continue;
        }
        let block = &manuscript.blocks[bi];
        let file = names[file_of[i]];
        let finals: Vec<char> = manuscript.block_text(block).chars().collect();
        let mut j = 0usize;
        let mut first = true;
        let mut bounds = Vec::with_capacity(block_pieces.len() + 1);
        for piece in &block_pieces {
            let start = j;
            bounds.push(j);
            let mut whole = true;
            for c in piece.text.chars() {
                let Some(n) = normalized(c, first) else {
                    first = false;
                    continue;
                };
                first = false;
                if finals.get(j) == Some(&n) {
                    j += 1;
                } else {
                    whole = false;
                }
            }
            if !whole || j == start {
                continue;
            }
            let evaluated = piece.bytes.is_empty();
            let bytes = [piece.bytes.start, piece.bytes.end];
            let list = &mut entries[bi];
            if let Some(last) = list.last_mut()
                && last.evaluated == evaluated
                && last.text[1] == start
                && (evaluated || last.bytes[1] == piece.bytes.start)
            {
                last.text[1] = j;
                last.bytes[1] = bytes[1];
            } else {
                list.push(TypstMapEntry {
                    block: block.id.clone(),
                    text: [start, j],
                    file: file.to_owned(),
                    bytes,
                    evaluated,
                });
            }
        }
        bounds.push(j);
        if bi == 0 {
            for kind in leading.drain(..) {
                points[0].push(DirectionPoint { kind, at: 0 });
            }
        }
        for m in block_marks {
            let (from, to) = (bounds[m.from], bounds[m.to]);
            match m.kind {
                MarkKind::Span(kind) if from < to => spans[bi].push(DirectionSpan {
                    kind,
                    start: from,
                    end: to,
                }),
                MarkKind::Span(_) => {}
                MarkKind::Point(kind) => points[bi].push(DirectionPoint { kind, at: from }),
            }
        }
        bi += 1;
    }
    let mut blocks = Vec::new();
    for (i, (mut s, mut p)) in spans.into_iter().zip(points).enumerate() {
        if s.is_empty() && p.is_empty() {
            continue;
        }
        s.sort_by(|a, b| a.start.cmp(&b.start).then(b.end.cmp(&a.end)));
        p.sort_by_key(|x| x.at);
        blocks.push(BlockDirection {
            block: manuscript.blocks[i].id.clone(),
            spans: s,
            points: p,
        });
    }
    Ok(Resolved {
        manuscript,
        entries,
        direction: Direction {
            roles,
            styles,
            blocks,
        },
    })
}

/// Imports a `.typ` file with findings and the byte map. `file` is the label of the file in
/// the map (a relative name, never a path).
pub fn import_typst(bytes: &[u8], file: &str) -> Result<TypstImport, ProjectError> {
    import_typst_files(&[TypstSource { name: file, bytes }])
}

/// Imports several `.typ` files read statically, in the given order. The blocks of the files
/// follow each other; chapters are formed over all of them. Each file is parsed alone
/// (`#include` is not followed).
pub fn import_typst_files(files: &[TypstSource<'_>]) -> Result<TypstImport, ProjectError> {
    let c = analyze_files(files)?;
    let names: Vec<&str> = files.iter().map(|f| f.name).collect();
    let r = resolve(
        &names,
        combined_sha(files),
        c.raw,
        c.pieces,
        c.marks,
        &c.file_of,
        c.roles,
        c.styles,
    )?;
    Ok(TypstImport {
        findings: c.findings,
        findings_truncated: c.findings_truncated,
        package_version: c.package_version,
        map: build_map(files, &r, false),
        direction: r.direction,
        manuscript: r.manuscript,
        evaluated: false,
        eval_findings: Vec::new(),
    })
}

pub(super) fn build_map(files: &[TypstSource<'_>], r: &Resolved, evaluated: bool) -> TypstMap {
    let listed = evaluated || files.len() > 1;
    TypstMap {
        version: if listed {
            TYPST_MAP_VERSION_EVALUATED
        } else {
            TYPST_MAP_VERSION
        },
        extraction_sha256: r.manuscript.extraction_sha256.clone(),
        source_sha256: combined_sha(files),
        files: if listed {
            files
                .iter()
                .map(|f| TypstMapFile {
                    name: f.name.to_owned(),
                    sha256: sha256_hex(f.bytes),
                })
                .collect()
        } else {
            Vec::new()
        },
        entries: r.entries.iter().flatten().cloned().collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn too_many_map_entries_are_refused() {
        let src = b"Text.\n";
        let i = import_typst(src, "buch.typ").unwrap();
        let mut map = i.map.clone();
        let one = map.entries[0].clone();
        map.entries = vec![one; 4];
        let files = [TypstSource {
            name: "buch.typ",
            bytes: src,
        }];
        // Within the limit the overlap is what fails; beyond it the count is.
        let at = |max| map.validate_files_limited(&i.manuscript, &files, max);
        assert!(matches!(
            at(4),
            Err(ProjectError::SourceMap("pieces overlap or descend"))
        ));
        assert!(matches!(
            at(3),
            Err(ProjectError::SourceMap("too many entries"))
        ));
    }
}
