use std::{fmt, path::Path};

use nifelheim_onml::{
    Block, Chapter, Document, Inline, Meta, Params, Pause, Pos, Role, Say, is_standard_style,
    is_valid_id, parameter_ranges,
};
use nifelheim_project::write_atomic;
use serde::{Deserialize, Serialize};

pub const DIALOG_VERSION: u32 = 1;
pub const DIALOG_FILE: &str = "dialog.json";
pub const MAX_DIALOG_BYTES: u64 = 16 << 20;
/// Id of the single chapter of the document derived from a dialog.
pub const DIALOG_CHAPTER: &str = "dialog";
const MAX_ITEMS: usize = 200_000;
const MAX_TEXT_CHARS: usize = 20_000;
const MAX_TITLE_CHARS: usize = 200;
const NARRATOR: &str = "narrator";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DialogCode {
    /// A role id that is not a valid ONML id.
    InvalidRole,
    EmptyText,
    /// Control characters in text, title or style.
    InvalidText,
    /// Text that is not in the normalized form (one line, single spaces).
    TextNotNormalized,
    TextTooLong,
    /// A style id that is not a standard style.
    UnknownStyle,
    /// Volume outside the range of the gain parameter, or not a number.
    InvalidGain,
    PauseOutOfRange,
    DuplicateId,
    InvalidId,
    InvalidTitle,
    InvalidLang,
    TooManyItems,
    /// The script has no spoken line.
    NoLines,
    // Markdown and file errors:
    UnterminatedFrontMatter,
    UnknownKey,
    InvalidHeader,
    InvalidPause,
    DuplicateField,
    EmptyField,
    TextWithoutRole,
    InvalidDocument,
    TooNew,
}

impl DialogCode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::InvalidRole => "invalid_role",
            Self::EmptyText => "empty_text",
            Self::InvalidText => "invalid_text",
            Self::TextNotNormalized => "text_not_normalized",
            Self::TextTooLong => "text_too_long",
            Self::UnknownStyle => "unknown_style",
            Self::InvalidGain => "invalid_gain",
            Self::PauseOutOfRange => "pause_out_of_range",
            Self::DuplicateId => "duplicate_id",
            Self::InvalidId => "invalid_id",
            Self::InvalidTitle => "invalid_title",
            Self::InvalidLang => "invalid_lang",
            Self::TooManyItems => "too_many_items",
            Self::NoLines => "no_lines",
            Self::UnterminatedFrontMatter => "unterminated_front_matter",
            Self::UnknownKey => "unknown_key",
            Self::InvalidHeader => "invalid_header",
            Self::InvalidPause => "invalid_pause",
            Self::DuplicateField => "duplicate_field",
            Self::EmptyField => "empty_field",
            Self::TextWithoutRole => "text_without_role",
            Self::InvalidDocument => "invalid_document",
            Self::TooNew => "too_new",
        }
    }
}

/// An error of the dialog format: a code and, for Markdown, the 1-based line.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("dialog error: {} (line {})", .code.as_str(), .line.unwrap_or(0))]
pub struct DialogError {
    pub code: DialogCode,
    pub line: Option<u32>,
}

impl DialogError {
    pub(crate) const fn new(code: DialogCode, line: Option<u32>) -> Self {
        Self { code, line }
    }
}

/// A finding of [`DialogScript::validate`]: code and item index (0-based).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct DialogFinding {
    pub code: DialogCode,
    pub item: Option<usize>,
}

/// One spoken line. `id` is stable across edits (see `merge_ids`).
#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Line {
    pub id: String,
    pub role: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub style: Option<String>,
    /// Volume of this line in the mix, in dB (`DIA-03`). Applied at the montage, never sent to
    /// the model: changing it renews only the mix, not the speech asset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gain_db: Option<f64>,
    /// Normalized text: one line, single spaces. User content, redacted from `Debug`.
    pub text: String,
}

impl fmt::Debug for Line {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Line")
            .field("id", &self.id)
            .field("role", &self.role)
            .field("style", &self.style)
            .field("gain_db", &self.gain_db)
            .field("text_chars", &self.text.chars().count())
            .finish()
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Item {
    Line(Line),
    /// An explicit pause in milliseconds (`[Pause: 1500ms]`).
    Pause {
        ms: u32,
    },
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DialogScript {
    pub version: u32,
    pub title: String,
    pub lang: String,
    /// Counter for new line ids (`d0001`); ids are never reused.
    pub next_id: u64,
    pub items: Vec<Item>,
}

impl fmt::Debug for DialogScript {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DialogScript")
            .field("lang", &self.lang)
            .field("items", &self.items.len())
            .finish_non_exhaustive()
    }
}

/// Whitespace collapsed to single spaces, trimmed.
pub(crate) fn normalize_text(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

pub(crate) fn line_id(n: u64) -> String {
    format!("d{n:04}")
}

fn is_lang(s: &str) -> bool {
    let mut parts = s.split('-');
    let primary = parts.next().unwrap_or("");
    (2..=3).contains(&primary.len())
        && primary.bytes().all(|b| b.is_ascii_alphabetic())
        && parts.all(|p| (1..=8).contains(&p.len()) && p.bytes().all(|b| b.is_ascii_alphanumeric()))
}

impl DialogScript {
    pub fn new(title: &str, lang: &str) -> Self {
        Self {
            version: DIALOG_VERSION,
            title: title.to_owned(),
            lang: lang.to_owned(),
            next_id: 1,
            items: Vec::new(),
        }
    }

    /// Appends a line with a fresh id and returns the id. The text is normalized; nothing is
    /// validated here (see [`validate`](Self::validate)).
    pub fn push_line(
        &mut self,
        role: &str,
        style: Option<&str>,
        gain_db: Option<f64>,
        text: &str,
    ) -> String {
        let id = line_id(self.next_id);
        self.next_id += 1;
        self.items.push(Item::Line(Line {
            id: id.clone(),
            role: role.to_owned(),
            style: style.map(str::to_owned),
            gain_db,
            text: normalize_text(text),
        }));
        id
    }

    pub fn push_pause(&mut self, ms: u32) {
        self.items.push(Item::Pause { ms });
    }

    pub fn lines(&self) -> impl Iterator<Item = &Line> {
        self.items.iter().filter_map(|i| match i {
            Item::Line(l) => Some(l),
            Item::Pause { .. } => None,
        })
    }

    pub fn line(&self, id: &str) -> Option<&Line> {
        self.lines().find(|l| l.id == id)
    }

    /// Roles in order of first use.
    pub fn roles(&self) -> Vec<&str> {
        let mut out: Vec<&str> = Vec::new();
        for l in self.lines() {
            if !out.contains(&l.role.as_str()) {
                out.push(&l.role);
            }
        }
        out
    }

    /// Every finding; empty means the script can be rendered. No text in the findings.
    pub fn validate(&self) -> Vec<DialogFinding> {
        let mut out = Vec::new();
        let mut push = |code, item| out.push(DialogFinding { code, item });
        let gain = parameter_ranges().iter().find(|r| r.name == "gain");
        if self.version != DIALOG_VERSION {
            push(DialogCode::InvalidDocument, None);
        }
        let title_ok = !self.title.is_empty()
            && self.title == self.title.trim()
            && self.title.chars().count() <= MAX_TITLE_CHARS
            && !self.title.chars().any(char::is_control);
        if !title_ok {
            push(DialogCode::InvalidTitle, None);
        }
        if !is_lang(&self.lang) {
            push(DialogCode::InvalidLang, None);
        }
        if self.items.len() > MAX_ITEMS {
            push(DialogCode::TooManyItems, None);
        }
        let mut seen = std::collections::BTreeSet::new();
        for (i, item) in self.items.iter().enumerate() {
            match item {
                Item::Pause { ms } => {
                    if i64::from(*ms) > nifelheim_onml::PAUSE_MS_MAX {
                        push(DialogCode::PauseOutOfRange, Some(i));
                    }
                }
                Item::Line(l) => {
                    if !is_valid_id(&l.id) {
                        push(DialogCode::InvalidId, Some(i));
                    } else if !seen.insert(l.id.as_str()) {
                        push(DialogCode::DuplicateId, Some(i));
                    }
                    if !is_valid_id(&l.role) {
                        push(DialogCode::InvalidRole, Some(i));
                    }
                    if l.text.is_empty() {
                        push(DialogCode::EmptyText, Some(i));
                    } else if l.text != normalize_text(&l.text) {
                        push(DialogCode::TextNotNormalized, Some(i));
                    }
                    if l.text.chars().any(char::is_control) {
                        push(DialogCode::InvalidText, Some(i));
                    }
                    if l.text.chars().count() > MAX_TEXT_CHARS {
                        push(DialogCode::TextTooLong, Some(i));
                    }
                    if l.style.as_deref().is_some_and(|s| !is_standard_style(s)) {
                        push(DialogCode::UnknownStyle, Some(i));
                    }
                    if l.gain_db
                        .is_some_and(|g| !gain.is_some_and(|r| r.contains(g)))
                    {
                        push(DialogCode::InvalidGain, Some(i));
                    }
                }
            }
        }
        if self.lines().next().is_none() {
            push(DialogCode::NoLines, None);
        }
        out
    }

    /// The ONML document of this script: roles in order of first use (plus the required
    /// `narrator`), one chapter [`DIALOG_CHAPTER`], a `say` per line with its style, a `pause`
    /// per pause. The volume stays out of the document (see [`Line::gain_db`]).
    pub fn to_document(&self) -> Document {
        let pos = Pos::default();
        let mut roles: Vec<Role> = self
            .roles()
            .into_iter()
            .map(|r| Role {
                id: r.to_owned(),
                name: r.to_owned(),
                description: None,
                default_style: None,
                pos,
            })
            .collect();
        if !roles.iter().any(|r| r.id == NARRATOR) {
            roles.push(Role {
                id: NARRATOR.to_owned(),
                name: NARRATOR.to_owned(),
                description: None,
                default_style: None,
                pos,
            });
        }
        let blocks = self
            .items
            .iter()
            .map(|item| match item {
                Item::Pause { ms } => Block::Pause(Pause {
                    ms: i64::from(*ms),
                    pos,
                }),
                Item::Line(l) => Block::Say(Say {
                    id: l.id.clone(),
                    role: l.role.clone(),
                    src: None,
                    params: Params {
                        style: l.style.clone(),
                        ..Params::default()
                    },
                    content: vec![Inline::Text(l.text.clone())],
                    pos,
                }),
            })
            .collect();
        Document {
            legacy: nifelheim_onml::LegacySource::default(),
            lang: self.lang.clone(),
            meta: Meta {
                title: self.title.clone(),
                author: None,
                source: None,
                pos,
            },
            roles,
            styles: Vec::new(),
            chapters: vec![Chapter {
                id: DIALOG_CHAPTER.to_owned(),
                title: self.title.clone(),
                style: None,
                blocks,
                pos,
            }],
            pos,
        }
    }

    /// Pretty JSON with a trailing newline.
    pub fn to_json(&self) -> Vec<u8> {
        let mut v = serde_json::to_vec_pretty(self).expect("plain data serializes");
        v.push(b'\n');
        v
    }
}

/// Parses `dialog.json` bytes; refuses newer versions, unknown fields and invalid scripts.
pub fn parse_dialog(bytes: &[u8]) -> Result<DialogScript, DialogError> {
    let bad = |code| DialogError::new(code, None);
    if bytes.len() as u64 > MAX_DIALOG_BYTES {
        return Err(bad(DialogCode::InvalidDocument));
    }
    let value: serde_json::Value =
        serde_json::from_slice(bytes).map_err(|_| bad(DialogCode::InvalidDocument))?;
    if value
        .get("version")
        .and_then(serde_json::Value::as_u64)
        .is_some_and(|v| v > u64::from(DIALOG_VERSION))
    {
        return Err(bad(DialogCode::TooNew));
    }
    let script: DialogScript =
        serde_json::from_value(value).map_err(|_| bad(DialogCode::InvalidDocument))?;
    match script.validate().first() {
        Some(f) => Err(DialogError::new(f.code, None)),
        None => Ok(script),
    }
}

/// `dialog.json` of a project, `None` before the first one was saved.
pub fn load_dialog(project_root: &Path) -> Result<Option<DialogScript>, crate::BookError> {
    let path = project_root.join(DIALOG_FILE);
    let meta = match std::fs::metadata(&path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    if meta.len() > MAX_DIALOG_BYTES {
        return Err(crate::BookError::Invalid("dialog too large"));
    }
    let bytes = std::fs::read(&path)?;
    parse_dialog(&bytes)
        .map(Some)
        .map_err(|_| crate::BookError::Invalid("dialog"))
}

/// Writes `dialog.json` atomically. The script must be valid.
pub fn save_dialog(project_root: &Path, script: &DialogScript) -> Result<(), crate::BookError> {
    if !script.validate().is_empty() {
        return Err(crate::BookError::Invalid("dialog"));
    }
    write_atomic(&project_root.join(DIALOG_FILE), &script.to_json())?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn script() -> DialogScript {
        let mut s = DialogScript::new("Probe", "de");
        s.push_line("anna", Some("friendly"), Some(-3.0), "Hallo   Ben.\n");
        s.push_pause(1500);
        s.push_line("ben", None, None, "Hallo Anna.");
        s
    }

    #[test]
    fn a_fresh_script_is_valid_and_normalizes_text() {
        let s = script();
        assert!(s.validate().is_empty());
        assert_eq!(s.line("d0001").unwrap().text, "Hallo Ben.");
        assert_eq!(s.roles(), vec!["anna", "ben"]);
        assert_eq!(s.next_id, 3);
    }

    #[test]
    fn findings_name_code_and_item_but_no_text() {
        let mut s = DialogScript::new(" x", "d");
        s.push_line("an na", Some("loud"), Some(40.0), "");
        s.push_line("a", None, None, "text");
        s.push_pause(30_001);
        s.items.push(s.items[1].clone());
        let codes: Vec<(DialogCode, Option<usize>)> =
            s.validate().iter().map(|f| (f.code, f.item)).collect();
        for want in [
            (DialogCode::InvalidTitle, None),
            (DialogCode::InvalidLang, None),
            (DialogCode::InvalidRole, Some(0)),
            (DialogCode::EmptyText, Some(0)),
            (DialogCode::UnknownStyle, Some(0)),
            (DialogCode::InvalidGain, Some(0)),
            (DialogCode::PauseOutOfRange, Some(2)),
            (DialogCode::DuplicateId, Some(3)),
        ] {
            assert!(codes.contains(&want), "{want:?} in {codes:?}");
        }
        assert!(!format!("{s:?}").contains("text"));
    }

    #[test]
    fn nan_and_missing_lines_are_findings() {
        let mut s = DialogScript::new("T", "de");
        assert_eq!(s.validate()[0].code, DialogCode::NoLines);
        s.push_line("a", None, Some(f64::NAN), "x");
        assert!(
            s.validate()
                .iter()
                .any(|f| f.code == DialogCode::InvalidGain)
        );
    }

    #[test]
    fn the_document_has_roles_say_blocks_and_pauses_and_validates() {
        let doc = script().to_document();
        assert!(
            nifelheim_onml::validate(&doc).is_empty(),
            "{:?}",
            nifelheim_onml::validate(&doc)
        );
        let ids: Vec<&str> = doc.roles.iter().map(|r| r.id.as_str()).collect();
        assert_eq!(ids, vec!["anna", "ben", "narrator"]);
        let blocks = &doc.chapters[0].blocks;
        assert_eq!(blocks.len(), 3);
        assert!(matches!(&blocks[1], Block::Pause(p) if p.ms == 1500));
        let Block::Say(say) = &blocks[0] else {
            panic!()
        };
        assert_eq!(say.params.style.as_deref(), Some("friendly"));
        assert_eq!(say.params.gain, None, "volume is a montage matter");
        // The document survives a trip through the ONML writer and parser.
        let xml = nifelheim_onml::write(&doc);
        assert_eq!(nifelheim_onml::parse(&xml).unwrap(), doc);
    }

    #[test]
    fn json_round_trip_and_strict_parsing() {
        let s = script();
        assert_eq!(parse_dialog(&s.to_json()).unwrap(), s);
        let mut v: serde_json::Value = serde_json::from_slice(&s.to_json()).unwrap();
        v["version"] = 9.into();
        assert_eq!(
            parse_dialog(v.to_string().as_bytes()).unwrap_err().code,
            DialogCode::TooNew
        );
        v["version"] = 1.into();
        v["items"][0]["extra"] = 1.into();
        assert!(parse_dialog(v.to_string().as_bytes()).is_err());
        assert!(parse_dialog(b"{").is_err());
    }

    #[test]
    fn persistence_is_atomic_and_refuses_invalid_scripts() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(load_dialog(dir.path()).unwrap(), None);
        save_dialog(dir.path(), &script()).unwrap();
        assert_eq!(load_dialog(dir.path()).unwrap(), Some(script()));
        let mut bad = script();
        bad.title.clear();
        assert!(save_dialog(dir.path(), &bad).is_err());
        assert_eq!(load_dialog(dir.path()).unwrap(), Some(script()));
    }
}
