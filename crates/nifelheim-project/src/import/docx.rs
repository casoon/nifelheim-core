//! DOCX (`BOOK-02`): a ZIP archive whose text lives in `word/document.xml` (body) and
//! optionally `word/footnotes.xml`. Only these two parts are read, into memory, with the limits
//! of the shared archive reader; DOCTYPE and entity declarations are rejected and nothing
//! external is opened. `word/styles.xml` is read as well (optional): it gives every paragraph
//! style its display name, its parent (`w:basedOn`) and its outline level.
//!
//! Mapping: a paragraph style counts as `Heading1..n` / `Title` (and the German `Überschrift n`,
//! `Titel`) by its id, by its display name or, for a derived style such as "Titel 1" based on
//! `Heading1`, through the chain of parents (at most [`MAX_STYLE_CHAIN`] steps, cycles end the
//! walk); a style's own outline level (`w:outlineLvl` 0 to 8, 9 is body text) also makes it a
//! heading of level 1 to 9. Headings (`Title` is level 1), `Quote` / `IntenseQuote` (`Zitat`,
//! `Intensives Zitat`) quotes, verse styles (`Verse`, `Poem`, `Stanza`, `Vers`, `Gedicht`) verse
//! blocks, numbered paragraphs (`w:numPr` with a real `w:numId`) list items; heading beats quote
//! and verse beats list. The nearest style in the chain decides. The runs of a paragraph are joined, so inline formatting never splits it. `w:tab` is
//! a space, `w:br` / `w:cr` a line break (several lines make a verse block, as in HTML), page
//! and column breaks a space. Empty paragraphs are dropped. Tracked changes: `w:ins` is kept,
//! `w:del` and `w:moveFrom` are not. Formatting-change records (`*Change`) and
//! `mc:Fallback` copies are ignored. A footnote reference puts the footnote text as a footnote
//! block directly after the referencing paragraph. Chapters start at every heading of the
//! shallowest level that occurs.

use std::collections::{HashMap, HashSet};

use quick_xml::events::{BytesStart, Event};

use crate::{
    error::{ImportError, ProjectError},
    manuscript::RawBlock,
};

use super::{
    assign_chapters_by_heading,
    epub::{
        Archive, Doc, MAX_XML_DEPTH, attr, check_doctype, local, malformed, reader, resolve_ref,
    },
};

const DOCUMENT: &str = "word/document.xml";
const FOOTNOTES: &str = "word/footnotes.xml";
const STYLES: &str = "word/styles.xml";
/// Largest number of paragraph styles read from `styles.xml`.
const MAX_STYLES: usize = 100_000;
/// Longest `w:basedOn` chain that is followed.
const MAX_STYLE_CHAIN: usize = 32;
/// Largest number of paragraphs read from one part.
const MAX_PARAGRAPHS: usize = 2_000_000;

fn docx(msg: &'static str) -> ProjectError {
    ImportError::InvalidDocx(msg).into()
}

enum Piece {
    Text(String),
    Break,
}

#[derive(Default)]
struct Para {
    style: String,
    numbered: bool,
    pieces: Vec<Piece>,
    notes: Vec<String>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    Heading(u8),
    Quote,
    Verse,
    Item,
    Plain,
}

/// What `styles.xml` says about one paragraph style.
#[derive(Default)]
struct StyleDef {
    /// Display name, lowercase, without whitespace (`Intensives Zitat` -> `intensiveszitat`).
    name: String,
    based_on: Option<String>,
    /// `w:outlineLvl` as written (0 to 9).
    outline: Option<u8>,
}

#[derive(Default)]
struct Styles(HashMap<String, StyleDef>);

/// Kind a style id or normalized name stands for (`None`: nothing special).
fn named_kind(token: &str) -> Option<Kind> {
    let token = token.to_lowercase().replace(char::is_whitespace, "");
    if matches!(token.as_str(), "title" | "titel") {
        return Some(Kind::Heading(1));
    }
    for prefix in ["heading", "berschrift", "überschrift"] {
        if let Some(n) = token.strip_prefix(prefix)
            && let Ok(n) = n.parse::<u8>()
            && n >= 1
        {
            return Some(Kind::Heading(n.min(9)));
        }
    }
    match token.as_str() {
        "quote" | "intensequote" | "zitat" | "intensiveszitat" => Some(Kind::Quote),
        "verse" | "poem" | "stanza" | "vers" | "gedicht" => Some(Kind::Verse),
        _ => None,
    }
}

impl Styles {
    /// The kind of `id`: the nearest style of the chain with a meaning wins; the id and the
    /// display name of one style count alike.
    fn kind_of(&self, id: &str) -> Option<Kind> {
        let mut current = id.to_owned();
        let mut seen: HashSet<String> = HashSet::new();
        for _ in 0..MAX_STYLE_CHAIN {
            if !seen.insert(current.clone()) {
                break;
            }
            let def = self.0.get(&current);
            if let Some(kind) =
                named_kind(&current).or_else(|| def.and_then(|d| named_kind(&d.name)))
            {
                return Some(kind);
            }
            let def = def?;
            match def.outline {
                Some(n @ 0..=8) => return Some(Kind::Heading(n + 1)),
                // Explicit body text ends the walk: a parent's heading does not apply.
                Some(_) => return None,
                None => {}
            }
            current = def.based_on.clone()?;
        }
        None
    }
}

impl Para {
    fn kind(&self, styles: &Styles) -> Kind {
        match styles.kind_of(&self.style) {
            Some(kind) => kind,
            None if self.numbered => Kind::Item,
            None => Kind::Plain,
        }
    }
}

pub(super) fn parse(bytes: &[u8]) -> Result<Vec<RawBlock>, ProjectError> {
    let mut zip = Archive::open(bytes, docx)?;
    let missing = docx("missing entry");
    let body = zip.read(DOCUMENT).map_err(|e| {
        if e == missing {
            docx("missing document.xml")
        } else {
            e
        }
    })?;
    let paras = parse_part(&body, false)?;
    // A missing styles part is normal (the style ids decide); a broken or oversized one is an error.
    let styles = match zip.read(STYLES) {
        Ok(xml) => parse_styles(&xml)?,
        Err(e) if e == missing => Styles::default(),
        Err(e) => return Err(e),
    };
    // A missing footnotes part is normal; a broken or oversized one is an error.
    let mut notes: HashMap<String, Vec<Para>> = HashMap::new();
    match zip.read(FOOTNOTES) {
        Ok(xml) => {
            for (id, p) in parse_part(&xml, true)? {
                notes.entry(id).or_default().push(p);
            }
        }
        Err(e) if e == missing => {}
        Err(e) => return Err(e),
    }

    let mut doc = Doc::default();
    // Each footnote is emitted once: repeated references must not copy its text again.
    let mut emitted: HashSet<&str> = HashSet::new();
    for (_, p) in &paras {
        emit(&mut doc, p, false, &styles);
        doc.check()?;
        for id in &p.notes {
            if !emitted.insert(id.as_str()) {
                continue;
            }
            for n in notes.get(id).into_iter().flatten() {
                emit(&mut doc, n, true, &styles);
            }
            doc.check()?;
        }
    }
    doc.flush();
    doc.check()?;
    let mut raw = doc.out;
    assign_chapters_by_heading(&mut raw);
    Ok(raw)
}

/// Replays a paragraph through the shared block builder.
fn emit(doc: &mut Doc, p: &Para, footnote: bool, styles: &Styles) {
    let opened = if footnote {
        doc.open("aside", "", "footnote")
    } else {
        match p.kind(styles) {
            Kind::Heading(n) => doc.open(&format!("h{}", n.min(6)), "", ""),
            Kind::Quote => doc.open("blockquote", "", ""),
            Kind::Verse => doc.open("p", "verse", ""),
            Kind::Item => doc.open("li", "", ""),
            Kind::Plain => doc.open("p", "", ""),
        }
    };
    // Depth is bounded by the caller (one frame); opening cannot fail here.
    if opened.is_err() {
        return;
    }
    // A break at either end of a paragraph is no verse line.
    let is_break = |x: &&Piece| matches!(x, Piece::Break);
    let from = p.pieces.iter().take_while(is_break).count();
    let to = p.pieces.len() - p.pieces.iter().rev().take_while(is_break).count();
    for piece in p.pieces.get(from..to.max(from)).unwrap_or_default() {
        match piece {
            Piece::Text(t) => doc.text(t),
            Piece::Break => doc.line_break(),
        }
    }
    doc.end();
}

/// Paragraph styles of `styles.xml`: display name, parent and outline level. Other style types
/// (character, table, numbering) and everything outside `w:style` are ignored.
fn parse_styles(xml: &[u8]) -> Result<Styles, ProjectError> {
    let mut r = reader(xml);
    let mut styles = Styles::default();
    let mut depth = 0usize;
    // Id, definition and nesting depth of the paragraph style being read.
    let mut open: Option<(String, StyleDef, usize)> = None;
    loop {
        let ev = r.read_event().map_err(|_| malformed())?;
        let (e, empty) = match &ev {
            Event::DocType(d) => {
                check_doctype(d.as_bytes(), false)?;
                continue;
            }
            Event::Start(e) => (e, false),
            Event::Empty(e) => (e, true),
            Event::End(_) => {
                depth = depth.checked_sub(1).ok_or_else(malformed)?;
                if open.as_ref().is_some_and(|(_, _, d)| *d == depth)
                    && let Some((id, def, _)) = open.take()
                {
                    styles.0.insert(id, def);
                }
                continue;
            }
            Event::Eof => break,
            _ => continue,
        };
        if !empty {
            if depth >= MAX_XML_DEPTH {
                return Err(ImportError::Limit("xml depth").into());
            }
            depth += 1;
        }
        let name = local(e);
        if name == "style" {
            if attr(e, "type").as_deref() == Some("paragraph")
                && let Some(id) = attr(e, "styleId")
            {
                if styles.0.len() >= MAX_STYLES {
                    return Err(ImportError::Limit("styles").into());
                }
                if empty {
                    styles.0.insert(id, StyleDef::default());
                } else {
                    open = Some((id, StyleDef::default(), depth - 1));
                }
            }
        } else if let Some((_, def, _)) = open.as_mut() {
            let val = attr(e, "val");
            match name.as_str() {
                "name" => {
                    def.name = val
                        .unwrap_or_default()
                        .to_lowercase()
                        .replace(char::is_whitespace, "");
                }
                "basedon" => def.based_on = val.filter(|v| !v.is_empty()),
                "outlinelvl" => def.outline = val.and_then(|v| v.trim().parse().ok()),
                _ => {}
            }
        }
    }
    if depth != 0 {
        return Err(malformed());
    }
    Ok(styles)
}

struct Frame {
    skip: bool,
    para: bool,
    text: bool,
    note: bool,
}

/// Paragraphs of one part in document order, each with the id of the footnote it belongs to
/// (empty in the body). Separator footnotes (`w:type`) are left out.
fn parse_part(xml: &[u8], footnotes: bool) -> Result<Vec<(String, Para)>, ProjectError> {
    let mut r = reader(xml);
    let mut out: Vec<(String, Para)> = Vec::new();
    let mut stack: Vec<Frame> = Vec::new();
    let mut paras: Vec<Para> = Vec::new();
    let mut skip = 0u32;
    let mut in_text = 0u32;
    let mut note: Option<String> = None;
    let mut count = 0usize;
    loop {
        let ev = r.read_event().map_err(|_| malformed())?;
        match ev {
            Event::DocType(d) => check_doctype(d.as_bytes(), false)?,
            Event::Start(e) => {
                if stack.len() >= MAX_XML_DEPTH {
                    return Err(ImportError::Limit("xml depth").into());
                }
                let name = local(&e);
                let skipped = skip > 0
                    || matches!(name.as_str(), "del" | "movefrom" | "fallback")
                    || name.ends_with("change");
                let mut frame = Frame {
                    skip: skipped,
                    para: false,
                    text: false,
                    note: false,
                };
                if !skipped {
                    match name.as_str() {
                        "p" => {
                            count += 1;
                            if count > MAX_PARAGRAPHS {
                                return Err(ImportError::Limit("paragraphs").into());
                            }
                            paras.push(Para::default());
                            frame.para = true;
                        }
                        "t" => {
                            in_text += 1;
                            frame.text = true;
                        }
                        "footnote" if footnotes => {
                            // Separators carry a type other than "normal".
                            let ty = attr(&e, "type").unwrap_or_default();
                            frame.note = true;
                            note = (ty.is_empty() || ty == "normal")
                                .then(|| attr(&e, "id").unwrap_or_default());
                        }
                        _ => leaf(&name, &e, paras.last_mut()),
                    }
                }
                skip += u32::from(skipped);
                stack.push(frame);
            }
            Event::Empty(e) => {
                if skip == 0 {
                    let name = local(&e);
                    if !matches!(name.as_str(), "del" | "movefrom" | "fallback")
                        && !name.ends_with("change")
                    {
                        leaf(&name, &e, paras.last_mut());
                    }
                }
            }
            Event::End(_) => {
                let Some(f) = stack.pop() else { continue };
                skip -= u32::from(f.skip);
                in_text -= u32::from(f.text);
                if f.para
                    && let Some(p) = paras.pop()
                {
                    match (&note, footnotes) {
                        (Some(id), true) => out.push((id.clone(), p)),
                        (None, true) => {}
                        (_, false) => out.push((String::new(), p)),
                    }
                }
                if f.note {
                    note = None;
                }
            }
            Event::Text(t) if in_text > 0 && skip == 0 => {
                if let Some(p) = paras.last_mut() {
                    p.pieces
                        .push(Piece::Text(t.replace(['\n', '\r', '\t'], " ")));
                }
            }
            Event::CData(t) if in_text > 0 && skip == 0 => {
                if let Some(p) = paras.last_mut() {
                    p.pieces
                        .push(Piece::Text(t.replace(['\n', '\r', '\t'], " ")));
                }
            }
            Event::GeneralRef(rf) if in_text > 0 && skip == 0 => {
                let s = resolve_ref(&rf)?;
                if let Some(p) = paras.last_mut() {
                    p.pieces.push(Piece::Text(s));
                }
            }
            Event::Eof => break,
            _ => {}
        }
    }
    if !stack.is_empty() {
        return Err(malformed());
    }
    Ok(out)
}

/// Elements that carry their meaning in the tag or an attribute.
fn leaf(name: &str, e: &BytesStart<'_>, para: Option<&mut Para>) {
    let Some(p) = para else { return };
    match name {
        "pstyle" => p.style = attr(e, "val").unwrap_or_default(),
        "numid" => p.numbered = attr(e, "val").is_some_and(|v| v.trim() != "0"),
        "tab" => p.pieces.push(Piece::Text(" ".to_owned())),
        "br" => {
            let ty = attr(e, "type").unwrap_or_default();
            p.pieces.push(if ty == "page" || ty == "column" {
                Piece::Text(" ".to_owned())
            } else {
                Piece::Break
            });
        }
        "cr" => p.pieces.push(Piece::Break),
        "nobreakhyphen" => p.pieces.push(Piece::Text("\u{2011}".to_owned())),
        "footnotereference" => {
            if let Some(id) = attr(e, "id") {
                p.notes.push(id);
            }
        }
        _ => {}
    }
}
