//! Typed AST of an ONML 1.0 document.
//!
//! Text content is stored whitespace-normalized (see `parse`), so `parse -> write -> parse`
//! yields an equal AST. Source positions are carried for diagnostics and ignored by `==`.

/// 1-based source position. Compares equal to every other position so that ASTs from different
/// sources can be compared structurally.
#[derive(Debug, Clone, Copy, Default)]
pub struct Pos {
    pub line: u32,
    pub column: u32,
}

impl PartialEq for Pos {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

impl Eq for Pos {}

/// Which earlier format name the document was read under (`urn:nifelheim:nfml:1` or
/// `urn:ordliva:oaml:1`), `None` for the current namespace. Compares equal to every other value so
/// that a migrated document equals its original structurally; the writer always emits the ONML
/// namespace.
#[derive(Debug, Clone, Copy, Default)]
pub struct LegacySource(pub Option<crate::version::LegacyKind>);

impl PartialEq for LegacySource {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

impl Eq for LegacySource {}

#[derive(Debug, Clone, PartialEq)]
pub struct Document {
    pub legacy: LegacySource,
    pub lang: String,
    pub meta: Meta,
    pub roles: Vec<Role>,
    pub styles: Vec<StyleDef>,
    pub chapters: Vec<Chapter>,
    pub pos: Pos,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Meta {
    pub title: String,
    pub author: Option<String>,
    pub source: Option<String>,
    pub pos: Pos,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Role {
    pub id: String,
    pub name: String,
    pub description: Option<String>,
    pub default_style: Option<String>,
    pub pos: Pos,
}

#[derive(Debug, Clone, PartialEq)]
pub struct StyleDef {
    pub id: String,
    pub description: Option<String>,
    pub extends: Option<String>,
    pub pos: Pos,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Chapter {
    pub id: String,
    pub title: String,
    pub style: Option<String>,
    pub blocks: Vec<Block>,
    pub pos: Pos,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Block {
    Heading(Heading),
    Scene(Scene),
    Say(Say),
    Skip(Skip),
    Direction(Direction),
    Pause(Pause),
}

/// Scenes must not be nested; the parser accepts nesting so the validator can report it.
#[derive(Debug, Clone, PartialEq)]
pub struct Scene {
    pub id: String,
    pub title: Option<String>,
    pub style: Option<String>,
    pub blocks: Vec<Block>,
    pub pos: Pos,
}

/// Optional per-segment speech parameters. `None` inherits.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Params {
    pub style: Option<String>,
    pub intensity: Option<f64>,
    pub rate: Option<f64>,
    pub pitch: Option<f64>,
    pub gain: Option<f64>,
}

/// Spoken only if `speak` is true.
#[derive(Debug, Clone, PartialEq)]
pub struct Heading {
    pub id: String,
    pub speak: bool,
    pub role: Option<String>,
    pub src: Option<String>,
    pub params: Params,
    pub content: Vec<Inline>,
    pub pos: Pos,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Say {
    pub id: String,
    pub role: String,
    pub src: Option<String>,
    pub params: Params,
    pub content: Vec<Inline>,
    pub pos: Pos,
}

/// Unspoken source text that is kept for review.
#[derive(Debug, Clone, PartialEq)]
pub struct Skip {
    pub id: String,
    pub kind: String,
    pub reason: String,
    pub src: Option<String>,
    pub text: String,
    pub pos: Pos,
}

/// Unspoken stage direction.
#[derive(Debug, Clone, PartialEq)]
pub struct Direction {
    pub id: String,
    pub src: Option<String>,
    pub text: String,
    pub pos: Pos,
}

/// Additional silence in milliseconds (valid range 0..=30000, checked by the validator).
#[derive(Debug, Clone, PartialEq)]
pub struct Pause {
    pub ms: i64,
    pub pos: Pos,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EmLevel {
    None,
    Reduced,
    Moderate,
    Strong,
}

impl EmLevel {
    pub const ALL: [EmLevel; 4] = [Self::None, Self::Reduced, Self::Moderate, Self::Strong];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Reduced => "reduced",
            Self::Moderate => "moderate",
            Self::Strong => "strong",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|l| l.as_str() == s)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Inline {
    Text(String),
    Em(Em),
    Pronounce(Pronounce),
    Verse(Verse),
    Pause(Pause),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Em {
    pub level: EmLevel,
    pub content: Vec<Inline>,
    pub pos: Pos,
}

/// Pronunciation alias; the text stays the original, `alias` is what is pronounced.
#[derive(Debug, Clone, PartialEq)]
pub struct Pronounce {
    pub alias: String,
    pub text: String,
    pub pos: Pos,
}

/// Lines of verse; `\n` in text nodes marks line boundaries.
#[derive(Debug, Clone, PartialEq)]
pub struct Verse {
    pub content: Vec<Inline>,
    pub pos: Pos,
}

/// Concatenated text of inline content (aliases are not applied).
pub fn plain_text(content: &[Inline]) -> String {
    fn go(items: &[Inline], out: &mut String) {
        for i in items {
            match i {
                Inline::Text(t) => out.push_str(t),
                Inline::Em(e) => go(&e.content, out),
                Inline::Pronounce(p) => out.push_str(&p.text),
                Inline::Verse(v) => go(&v.content, out),
                Inline::Pause(_) => {}
            }
        }
    }
    let mut s = String::new();
    go(content, &mut s);
    s
}
