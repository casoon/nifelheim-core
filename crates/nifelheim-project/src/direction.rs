//! Direction (role, style, pause, emphasis, ...) that an importer found in a manuscript next to
//! its text (ADR 0019, stage 2a).
//!
//! The frozen text stays what ADR 0004 says: the extracted text. The direction is a second,
//! neutral layer on top of it: spans and points in codepoints relative to the start of a block.
//! `nifelheim-core` turns it into ONML elements (`say`, `skip`, `pause`, `direction`, `em`,
//! `pronounce`); this crate does not know ONML. Which roles and styles exist is not checked
//! here: an unknown role is the business of the ONML validator (`unknown_role`).

/// Optional speech parameters of a `say` (the attributes of the ONML element; `None` inherits).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct DirectionParams {
    pub style: Option<String>,
    pub intensity: Option<f64>,
    pub rate: Option<f64>,
    pub pitch: Option<f64>,
    pub gain: Option<f64>,
}

/// What a span of block text is.
#[derive(Debug, Clone, PartialEq)]
pub enum SpanKind {
    /// Spoken by `role` (ONML `say`).
    Say {
        role: String,
        params: DirectionParams,
    },
    /// Unspoken source text kept for review (ONML `skip`).
    Skip { kind: String, reason: String },
    /// Emphasis (ONML `em`, `level` is one of `none`, `reduced`, `moderate`, `strong`).
    Em { level: String },
    /// Pronunciation alias (ONML `pronounce`).
    Pronounce { alias: String },
}

/// A part of the text of a block: `[start, end)` in codepoints relative to the block start.
#[derive(Debug, Clone, PartialEq)]
pub struct DirectionSpan {
    pub kind: SpanKind,
    pub start: usize,
    pub end: usize,
}

/// A position in the text that carries no text of its own.
#[derive(Debug, Clone, PartialEq)]
pub enum PointKind {
    /// Additional silence in milliseconds (ONML `pause`).
    Pause { ms: i64 },
    /// Unspoken stage direction (ONML `direction`, without `src`).
    Direction { text: String },
}

/// A point between two codepoints of a block (`at` in codepoints relative to the block start;
/// `0` is before the first, the block length after the last codepoint).
#[derive(Debug, Clone, PartialEq)]
pub struct DirectionPoint {
    pub kind: PointKind,
    pub at: usize,
}

/// Direction of one block. Spans lie properly nested or apart; they are ordered by start and,
/// at the same start, the longer (outer) one first. Points are ordered by position.
#[derive(Debug, Clone, PartialEq)]
pub struct BlockDirection {
    /// Id of the block (`b0001`, ...).
    pub block: String,
    pub spans: Vec<DirectionSpan>,
    pub points: Vec<DirectionPoint>,
}

/// A declared role (ONML `role`).
#[derive(Debug, Clone, PartialEq)]
pub struct RoleDecl {
    pub id: String,
    pub name: String,
    pub description: Option<String>,
    pub default_style: Option<String>,
}

/// A declared style (ONML `style`).
#[derive(Debug, Clone, PartialEq)]
pub struct StyleDecl {
    pub id: String,
    pub description: Option<String>,
    pub extends: Option<String>,
}

/// All direction of an import, in document order.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Direction {
    pub roles: Vec<RoleDecl>,
    pub styles: Vec<StyleDecl>,
    /// Only blocks that carry direction.
    pub blocks: Vec<BlockDirection>,
}

impl Direction {
    pub fn is_empty(&self) -> bool {
        self.roles.is_empty() && self.styles.is_empty() && self.blocks.is_empty()
    }

    /// Direction of the block `id`.
    pub fn block(&self, id: &str) -> Option<&BlockDirection> {
        self.blocks.iter().find(|b| b.block == id)
    }
}
