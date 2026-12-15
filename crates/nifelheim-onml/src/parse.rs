//! XML to AST. Structure and attribute syntax are checked here, semantics in `validate`.
//!
//! Security (SEC-03): DTDs, custom entities (XXE, Billion Laughs), XInclude and processing
//! instructions are rejected, only the five predefined entities and character references are
//! resolved, and input size, nesting depth and node count are limited.
//!
//! Text normalization: outside `verse`, runs of whitespace collapse to one space and the
//! content of a segment is trimmed; inside `verse`, spaces around line breaks are removed and
//! line breaks are kept. Comments are dropped.

use quick_xml::{
    Reader, XmlVersion,
    errors::Error as XmlError,
    events::{BytesRef, BytesStart, Event, attributes::AttrError},
};

use crate::{
    ast::*,
    error::{Diagnostic, ErrorCode},
    schema::MAX_ID_LEN,
    validate,
    version::{
        self, CURRENT, LEGACY_NFML_NAMESPACE, LEGACY_NFML_NAMESPACE_PREFIX, LEGACY_OAML_NAMESPACE,
        LEGACY_OAML_NAMESPACE_PREFIX, LegacyKind, NAMESPACE, NAMESPACE_PREFIX, Version,
    },
};

pub const MAX_INPUT_BYTES: usize = 32 * 1024 * 1024;
pub const MAX_DEPTH: usize = 32;
pub const MAX_NODES: usize = 1_000_000;
pub const MAX_ATTRIBUTES: usize = 32;

const XINCLUDE_NS: &str = "http://www.w3.org/2001/XInclude";

type PResult<T> = Result<T, Diagnostic>;

/// Parses and fully validates a document. `Ok` means the document is valid.
pub fn parse(input: &str) -> Result<Document, Vec<Diagnostic>> {
    let (doc, diags) = analyze(input);
    match doc {
        Some(doc) if diags.is_empty() => Ok(doc),
        _ => Err(diags),
    }
}

/// Like [`parse`] for raw bytes (must be UTF-8).
pub fn parse_bytes(input: &[u8]) -> Result<Document, Vec<Diagnostic>> {
    let (doc, diags) = analyze_bytes(input);
    match doc {
        Some(doc) if diags.is_empty() => Ok(doc),
        _ => Err(diags),
    }
}

/// Raw-bytes variant of [`analyze`].
pub fn analyze_bytes(input: &[u8]) -> (Option<Document>, Vec<Diagnostic>) {
    if input.len() > MAX_INPUT_BYTES {
        return (
            None,
            vec![Diagnostic::new(ErrorCode::InputTooLarge, Pos::default())],
        );
    }
    match std::str::from_utf8(input) {
        Ok(s) => analyze(s),
        Err(_) => (
            None,
            vec![Diagnostic::new(ErrorCode::InvalidEncoding, Pos::default())],
        ),
    }
}

/// Parses and validates, returning the AST (if the structure could be read) with all findings
/// sorted by position. A returned document with findings must not be used for production.
pub fn analyze(input: &str) -> (Option<Document>, Vec<Diagnostic>) {
    if input.len() > MAX_INPUT_BYTES {
        return (
            None,
            vec![Diagnostic::new(ErrorCode::InputTooLarge, Pos::default())],
        );
    }
    let input = input.strip_prefix('\u{feff}').unwrap_or(input);
    let mut p = Parser::new(input);
    let (doc, mut diags) = match p.document() {
        Ok(doc) => (Some(doc), p.diags),
        Err(fatal) => {
            let mut d = p.diags;
            d.push(fatal);
            (None, d)
        }
    };
    if let Some(doc) = &doc {
        // A missing or malformed attribute already reported by the parser must not cascade
        // into a second finding for the same attribute.
        let seen: Vec<_> = diags
            .iter()
            .filter(|d| d.attribute.is_some())
            .map(|d| (d.line, d.column, d.attribute))
            .collect();
        diags.extend(
            validate::validate(doc)
                .into_iter()
                .filter(|d| !seen.contains(&(d.line, d.column, d.attribute))),
        );
    }
    diags.sort_by_key(|d| (d.line, d.column));
    (doc, diags)
}

/// Whether `s` matches `^[A-Za-z][A-Za-z0-9_-]*$` and is at most [`MAX_ID_LEN`] long.
pub fn is_valid_id(s: &str) -> bool {
    let mut bytes = s.bytes();
    s.len() <= MAX_ID_LEN
        && bytes.next().is_some_and(|b| b.is_ascii_alphabetic())
        && bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

fn is_xml_char(c: char) -> bool {
    matches!(c, '\t' | '\n' | '\r') || (c >= ' ' && c != '\u{fffe}' && c != '\u{ffff}')
}

fn is_ws(s: &str) -> bool {
    s.chars().all(|c| matches!(c, ' ' | '\t' | '\r' | '\n'))
}

// ---------------------------------------------------------------------------------------------
// Text normalization

/// Collapses whitespace (`verse == false`) or removes spaces around line breaks and keeps the
/// line breaks (`verse == true`). Idempotent.
pub(crate) fn norm_text(s: &str, verse: bool) -> String {
    let mut out = String::with_capacity(s.len());
    let (mut spaces, mut newlines) = (false, 0usize);
    let normalized;
    let s = if verse && s.contains('\r') {
        normalized = s.replace("\r\n", "\n").replace('\r', "\n");
        normalized.as_str()
    } else {
        s
    };
    let flush = |out: &mut String, spaces: &mut bool, newlines: &mut usize| {
        if *newlines > 0 {
            out.extend(std::iter::repeat_n('\n', *newlines));
        } else if *spaces {
            out.push(' ');
        }
        *spaces = false;
        *newlines = 0;
    };
    for c in s.chars() {
        match c {
            '\n' if verse => newlines += 1,
            ' ' | '\t' | '\r' | '\n' => spaces = true,
            c => {
                flush(&mut out, &mut spaces, &mut newlines);
                out.push(c);
            }
        }
    }
    flush(&mut out, &mut spaces, &mut newlines);
    out
}

fn trim_edge(s: &str, verse: bool, start: bool) -> String {
    let pat = |c: char| c == ' ' || (verse && c == '\n');
    if start {
        s.trim_start_matches(pat)
    } else {
        s.trim_end_matches(pat)
    }
    .to_owned()
}

/// Normalizes the text nodes of inline content; `trim_edges` trims the first and last node.
pub(crate) fn normalize_inlines(items: &mut Vec<Inline>, verse: bool, trim_edges: bool) {
    for item in items.iter_mut() {
        match item {
            Inline::Text(t) => *t = norm_text(t, verse),
            Inline::Em(e) => normalize_inlines(&mut e.content, verse, false),
            Inline::Pronounce(p) => p.text = norm_text(&p.text, verse),
            Inline::Verse(v) => normalize_inlines(&mut v.content, true, true),
            Inline::Pause(_) => {}
        }
    }
    items.retain(|i| !matches!(i, Inline::Text(t) if t.is_empty()));
    if trim_edges {
        if let Some(Inline::Text(t)) = items.first_mut() {
            *t = trim_edge(t, verse, true);
        }
        if let Some(Inline::Text(t)) = items.last_mut() {
            *t = trim_edge(t, verse, false);
        }
        items.retain(|i| !matches!(i, Inline::Text(t) if t.is_empty()));
    }
}

fn plain_norm(s: &str) -> String {
    norm_text(s, false).trim_matches(' ').to_owned()
}

// ---------------------------------------------------------------------------------------------
// Tokens

struct Elem {
    name: String,
    attrs: Vec<(String, String)>,
    pos: Pos,
}

enum Tok {
    Start(Elem),
    Empty(Elem),
    End,
    Text(String),
    Eof,
}

struct Item {
    tok: Tok,
    pos: Pos,
}

enum Step {
    Text(String, Pos),
    Child(Elem, bool),
    Close,
}

/// Converts monotonically increasing byte offsets to line/column in amortized linear time.
struct Tracker<'a> {
    src: &'a str,
    off: usize,
    line: u32,
    col: u32,
}

impl<'a> Tracker<'a> {
    fn new(src: &'a str) -> Self {
        Self {
            src,
            off: 0,
            line: 1,
            col: 1,
        }
    }

    fn at(&mut self, target: usize) -> Pos {
        let mut target = target.min(self.src.len());
        while !self.src.is_char_boundary(target) {
            target -= 1;
        }
        if target < self.off {
            (self.off, self.line, self.col) = (0, 1, 1);
        }
        for c in self.src[self.off..target].chars() {
            if c == '\n' {
                self.line = self.line.saturating_add(1);
                self.col = 1;
            } else {
                self.col = self.col.saturating_add(1);
            }
        }
        self.off = target;
        Pos {
            line: self.line,
            column: self.col,
        }
    }
}

struct Attrs {
    items: Vec<(String, String)>,
    pos: Pos,
    element: &'static str,
    id: Option<String>,
}

impl Attrs {
    fn new(e: &Elem, element: &'static str) -> Self {
        Self {
            items: e.attrs.clone(),
            pos: e.pos,
            element,
            id: None,
        }
    }

    fn take(&mut self, name: &str) -> Option<String> {
        let i = self.items.iter().position(|(k, _)| k == name)?;
        Some(self.items.remove(i).1)
    }

    fn diag(&self, code: ErrorCode, attribute: Option<&'static str>) -> Diagnostic {
        Diagnostic {
            code,
            line: self.pos.line,
            column: self.pos.column,
            element: Some(self.element),
            element_id: self.id.clone(),
            attribute,
        }
    }
}

enum Parent {
    Block,
    Em,
    Verse,
}

struct Parser<'a> {
    reader: Reader<&'a [u8]>,
    tracker: Tracker<'a>,
    peeked: Option<Item>,
    nodes: usize,
    diags: Vec<Diagnostic>,
}

fn fatal(code: ErrorCode, pos: Pos) -> Diagnostic {
    Diagnostic::new(code, pos)
}

fn check_chars(s: &str, pos: Pos) -> PResult<()> {
    if s.chars().all(is_xml_char) {
        Ok(())
    } else {
        Err(fatal(ErrorCode::InvalidChar, pos))
    }
}

fn attr_error(e: &AttrError, pos: Pos) -> Diagnostic {
    let code = if matches!(e, AttrError::Duplicated(..)) {
        ErrorCode::DuplicateAttribute
    } else {
        ErrorCode::XmlSyntax
    };
    fatal(code, pos)
}

fn to_elem(b: &BytesStart<'_>, pos: Pos) -> PResult<Elem> {
    let name = b.name().as_ref().to_owned();
    let mut attrs = Vec::new();
    for a in b.attributes() {
        let a = a.map_err(|e| attr_error(&e, pos))?;
        if attrs.len() >= MAX_ATTRIBUTES {
            return Err(fatal(ErrorCode::TooManyNodes, pos));
        }
        let key = a.key.as_ref().to_owned();
        let value = a
            .normalized_value(XmlVersion::Implicit1_0)
            .map_err(|_| fatal(ErrorCode::EntityForbidden, pos))?
            .into_owned();
        check_chars(&value, pos)?;
        if value == XINCLUDE_NS {
            return Err(fatal(ErrorCode::XincludeForbidden, pos));
        }
        attrs.push((key, value));
    }
    Ok(Elem { name, attrs, pos })
}

impl<'a> Parser<'a> {
    fn new(src: &'a str) -> Self {
        let mut reader = Reader::from_str(src);
        let cfg = reader.config_mut();
        cfg.check_end_names = true;
        cfg.check_comments = true;
        cfg.expand_empty_elements = false;
        cfg.trim_text_start = false;
        cfg.trim_text_end = false;
        Self {
            reader,
            tracker: Tracker::new(src),
            peeked: None,
            nodes: 0,
            diags: Vec::new(),
        }
    }

    // --- tokenizing ---------------------------------------------------------------------

    fn read_error(&mut self, e: &XmlError, pos: Pos) -> Diagnostic {
        let code = match e {
            XmlError::InvalidAttr(a) => return attr_error(a, pos),
            XmlError::Encoding(_) => ErrorCode::InvalidEncoding,
            _ => ErrorCode::XmlSyntax,
        };
        fatal(code, pos)
    }

    fn resolve_ref(r: &BytesRef<'_>, pos: Pos) -> PResult<char> {
        match r.resolve_char_ref() {
            Ok(Some(c)) if is_xml_char(c) => return Ok(c),
            Ok(Some(_)) => return Err(fatal(ErrorCode::InvalidChar, pos)),
            Ok(None) => {}
            Err(_) => return Err(fatal(ErrorCode::EntityForbidden, pos)),
        }
        match &**r {
            "amp" => Ok('&'),
            "lt" => Ok('<'),
            "gt" => Ok('>'),
            "quot" => Ok('"'),
            "apos" => Ok('\''),
            _ => Err(fatal(ErrorCode::EntityForbidden, pos)),
        }
    }

    /// One XML event as a token; `None` for ignorable events (comments, the declaration).
    fn raw(&mut self) -> PResult<Option<Item>> {
        let start = usize::try_from(self.reader.buffer_position()).unwrap_or(usize::MAX);
        let event = self.reader.read_event();
        let pos = self.tracker.at(start);
        let event = event.map_err(|e| self.read_error(&e, pos))?;
        let tok = match event {
            Event::Start(b) => Tok::Start(to_elem(&b, pos)?),
            Event::Empty(b) => Tok::Empty(to_elem(&b, pos)?),
            Event::End(_) => Tok::End,
            Event::Text(t) => {
                check_chars(&t, pos)?;
                Tok::Text((*t).to_owned())
            }
            Event::CData(c) => {
                check_chars(&c, pos)?;
                Tok::Text((*c).to_owned())
            }
            Event::GeneralRef(r) => Tok::Text(Self::resolve_ref(&r, pos)?.to_string()),
            Event::Comment(c) => {
                check_chars(&c, pos)?;
                return Ok(None);
            }
            Event::Decl(d) => {
                if start != 0 {
                    return Err(fatal(ErrorCode::ProcessingInstructionForbidden, pos));
                }
                if let Some(Ok(enc)) = d.encoding()
                    && !enc.eq_ignore_ascii_case("utf-8")
                {
                    return Err(fatal(ErrorCode::UnsupportedEncoding, pos));
                }
                if !matches!(d.version().as_deref(), Ok("1.0")) {
                    return Err(fatal(ErrorCode::XmlSyntax, pos));
                }
                return Ok(None);
            }
            Event::PI(_) => return Err(fatal(ErrorCode::ProcessingInstructionForbidden, pos)),
            Event::DocType(_) => return Err(fatal(ErrorCode::DtdForbidden, pos)),
            Event::Eof => Tok::Eof,
        };
        Ok(Some(Item { tok, pos }))
    }

    /// Next token; adjacent text, CDATA and references are merged into one `Text`.
    fn next(&mut self) -> PResult<Item> {
        if let Some(item) = self.peeked.take() {
            return Ok(item);
        }
        let mut buf = String::new();
        let mut text_pos = None;
        loop {
            let Some(item) = self.raw()? else { continue };
            match item.tok {
                Tok::Text(s) => {
                    text_pos.get_or_insert(item.pos);
                    buf.push_str(&s);
                    if buf.len() > MAX_INPUT_BYTES {
                        return Err(fatal(ErrorCode::InputTooLarge, item.pos));
                    }
                }
                _ if buf.is_empty() => return Ok(item),
                _ => {
                    self.peeked = Some(item);
                    return Ok(Item {
                        tok: Tok::Text(buf),
                        pos: text_pos.unwrap_or_default(),
                    });
                }
            }
        }
    }

    fn step(&mut self, empty: bool, depth: usize) -> PResult<Step> {
        if empty {
            return Ok(Step::Close);
        }
        let item = self.next()?;
        let child = |p: &mut Self, e: Elem, empty: bool| -> PResult<Step> {
            if depth + 1 > MAX_DEPTH {
                return Err(fatal(ErrorCode::DepthExceeded, e.pos));
            }
            p.nodes += 1;
            if p.nodes > MAX_NODES {
                return Err(fatal(ErrorCode::TooManyNodes, e.pos));
            }
            Ok(Step::Child(e, empty))
        };
        match item.tok {
            Tok::Start(e) => child(self, e, false),
            Tok::Empty(e) => child(self, e, true),
            Tok::End => Ok(Step::Close),
            Tok::Text(s) => Ok(Step::Text(s, item.pos)),
            Tok::Eof => Err(fatal(ErrorCode::XmlSyntax, item.pos)),
        }
    }

    // --- helpers ------------------------------------------------------------------------

    fn unexpected(e: &Elem) -> Diagnostic {
        let xinclude = e.name.contains(':') && e.name.ends_with(":include");
        let code = if xinclude {
            ErrorCode::XincludeForbidden
        } else {
            ErrorCode::UnexpectedElement
        };
        fatal(code, e.pos)
    }

    /// Children of an element-only container; whitespace between them is ignored.
    fn elements(
        &mut self,
        empty: bool,
        depth: usize,
        f: &mut dyn FnMut(&mut Self, Elem, bool) -> PResult<()>,
    ) -> PResult<()> {
        loop {
            match self.step(empty, depth)? {
                Step::Close => return Ok(()),
                Step::Text(s, pos) => {
                    if !is_ws(&s) {
                        return Err(fatal(ErrorCode::UnexpectedText, pos));
                    }
                }
                Step::Child(e, ce) => f(self, e, ce)?,
            }
        }
    }

    fn expect_empty(&mut self, empty: bool, depth: usize) -> PResult<()> {
        self.elements(empty, depth, &mut |_, e, _| Err(Self::unexpected(&e)))
    }

    /// Text-only content, unnormalized.
    fn raw_text(&mut self, empty: bool, depth: usize) -> PResult<String> {
        let mut out = String::new();
        loop {
            match self.step(empty, depth)? {
                Step::Close => return Ok(out),
                Step::Text(s, _) => out.push_str(&s),
                Step::Child(e, _) => return Err(Self::unexpected(&e)),
            }
        }
    }

    fn plain_text(
        &mut self,
        e: &Elem,
        name: &'static str,
        empty: bool,
        depth: usize,
    ) -> PResult<String> {
        let a = Attrs::new(e, name);
        self.finish(a);
        Ok(plain_norm(&self.raw_text(empty, depth)?))
    }

    fn rep(&mut self, d: Diagnostic) {
        self.diags.push(d);
    }

    /// Reports attributes that are not part of the element.
    fn finish(&mut self, a: Attrs) {
        if !a.items.is_empty() {
            let d = a.diag(ErrorCode::UnknownAttribute, None);
            self.rep(d);
        }
    }

    fn id(&mut self, a: &mut Attrs) -> String {
        let id = self.req(a, "id");
        if is_valid_id(&id) {
            a.id = Some(id.clone());
        }
        id
    }

    fn req(&mut self, a: &mut Attrs, name: &'static str) -> String {
        a.take(name).unwrap_or_else(|| {
            let d = a.diag(ErrorCode::MissingAttribute, Some(name));
            self.rep(d);
            String::new()
        })
    }

    fn num(&mut self, a: &mut Attrs, name: &'static str) -> Option<f64> {
        let v = a.take(name)?;
        let parsed = parse_decimal(&v);
        if parsed.is_none() {
            let d = a.diag(ErrorCode::InvalidValue, Some(name));
            self.rep(d);
        }
        parsed
    }

    fn params(&mut self, a: &mut Attrs) -> Params {
        Params {
            style: a.take("style"),
            intensity: self.num(a, "intensity"),
            rate: self.num(a, "rate"),
            pitch: self.num(a, "pitch"),
            gain: self.num(a, "gain"),
        }
    }

    // --- document -----------------------------------------------------------------------

    fn document(&mut self) -> PResult<Document> {
        let (root, root_empty) = loop {
            let item = self.next()?;
            match item.tok {
                Tok::Text(s) if is_ws(&s) => {}
                Tok::Text(_) => return Err(fatal(ErrorCode::UnexpectedText, item.pos)),
                Tok::Start(e) => break (e, false),
                Tok::Empty(e) => break (e, true),
                Tok::End => return Err(fatal(ErrorCode::XmlSyntax, item.pos)),
                Tok::Eof => return Err(fatal(ErrorCode::EmptyDocument, item.pos)),
            }
        };
        self.nodes += 1;
        if root.name != "book" {
            return Err(fatal(ErrorCode::WrongRoot, root.pos));
        }
        let mut a = Attrs::new(&root, "book");
        let version_attr = a.take("version");
        let mut legacy = None;
        match a.take("xmlns").as_deref() {
            Some(NAMESPACE) => {}
            Some(LEGACY_NFML_NAMESPACE) => legacy = Some(LegacyKind::Nfml),
            Some(LEGACY_OAML_NAMESPACE) => legacy = Some(LegacyKind::Oaml),
            Some(ns)
                if ns.starts_with(NAMESPACE_PREFIX)
                    || ns.starts_with(LEGACY_NFML_NAMESPACE_PREFIX)
                    || ns.starts_with(LEGACY_OAML_NAMESPACE_PREFIX) =>
            {
                return Err(fatal(ErrorCode::UnsupportedVersion, root.pos));
            }
            _ => return Err(fatal(ErrorCode::WrongNamespace, root.pos)),
        }
        let version = match version_attr.as_deref().map(Version::parse) {
            None => {
                let d = a.diag(ErrorCode::MissingAttribute, Some("version"));
                self.rep(d);
                CURRENT
            }
            Some(None) => {
                let d = a.diag(ErrorCode::InvalidValue, Some("version"));
                self.rep(d);
                CURRENT
            }
            Some(Some(v)) if version::can_migrate(v) => v,
            Some(Some(_)) => return Err(fatal(ErrorCode::UnsupportedVersion, root.pos)),
        };
        let lang = self.req(&mut a, "lang");
        self.finish(a);

        let (mut meta, mut roles, mut styles, mut chapters) = (None, None, None, None);
        let mut stage = 0u8;
        self.elements(root_empty, 0, &mut |p, e, empty| {
            let order = match e.name.as_str() {
                "meta" => 1,
                "roles" => 2,
                "styles" => 3,
                "body" => 4,
                _ => return Err(Self::unexpected(&e)),
            };
            if order <= stage {
                return Err(fatal(ErrorCode::UnexpectedElement, e.pos));
            }
            stage = order;
            match order {
                1 => meta = Some(p.meta(&e, empty, 1)?),
                2 => roles = Some(p.roles(&e, empty, 1)?),
                3 => styles = Some(p.styles(&e, empty, 1)?),
                _ => chapters = Some(p.body(&e, empty, 1)?),
            }
            Ok(())
        })?;
        let missing = |name: &'static str| Diagnostic {
            element: Some(name),
            ..fatal(ErrorCode::MissingElement, root.pos)
        };
        let doc = Document {
            legacy: LegacySource(legacy),
            lang,
            meta: meta.ok_or_else(|| missing("meta"))?,
            roles: roles.ok_or_else(|| missing("roles"))?,
            styles: styles.unwrap_or_default(),
            chapters: chapters.ok_or_else(|| missing("body"))?,
            pos: root.pos,
        };
        // Nothing but whitespace may follow the root element.
        loop {
            let item = self.next()?;
            match item.tok {
                Tok::Text(s) if is_ws(&s) => {}
                Tok::Text(_) => return Err(fatal(ErrorCode::UnexpectedText, item.pos)),
                Tok::Eof => break,
                _ => return Err(fatal(ErrorCode::XmlSyntax, item.pos)),
            }
        }
        version::migrate(doc, version).map_err(|c| fatal(c, root.pos))
    }

    fn meta(&mut self, e: &Elem, empty: bool, depth: usize) -> PResult<Meta> {
        let a = Attrs::new(e, "meta");
        self.finish(a);
        let (mut title, mut author, mut source) = (None, None, None);
        self.elements(empty, depth, &mut |p, c, ce| {
            let (slot, name): (&mut Option<String>, &'static str) = match c.name.as_str() {
                "title" => (&mut title, "title"),
                "author" => (&mut author, "author"),
                "source" => (&mut source, "source"),
                _ => return Err(Self::unexpected(&c)),
            };
            if slot.is_some() {
                return Err(fatal(ErrorCode::UnexpectedElement, c.pos));
            }
            *slot = Some(p.plain_text(&c, name, ce, depth + 1)?);
            Ok(())
        })?;
        Ok(Meta {
            title: title.ok_or(Diagnostic {
                element: Some("title"),
                ..fatal(ErrorCode::MissingElement, e.pos)
            })?,
            author,
            source,
            pos: e.pos,
        })
    }

    fn roles(&mut self, e: &Elem, empty: bool, depth: usize) -> PResult<Vec<Role>> {
        let a = Attrs::new(e, "roles");
        self.finish(a);
        let mut out = Vec::new();
        self.elements(empty, depth, &mut |p, c, ce| {
            if c.name != "role" {
                return Err(Self::unexpected(&c));
            }
            let mut a = Attrs::new(&c, "role");
            let id = p.id(&mut a);
            let name = p.req(&mut a, "name");
            let role = Role {
                id,
                name,
                description: a.take("description"),
                default_style: a.take("default-style"),
                pos: c.pos,
            };
            p.finish(a);
            p.expect_empty(ce, depth + 1)?;
            out.push(role);
            Ok(())
        })?;
        Ok(out)
    }

    fn styles(&mut self, e: &Elem, empty: bool, depth: usize) -> PResult<Vec<StyleDef>> {
        let a = Attrs::new(e, "styles");
        self.finish(a);
        let mut out = Vec::new();
        self.elements(empty, depth, &mut |p, c, ce| {
            if c.name != "style" {
                return Err(Self::unexpected(&c));
            }
            let mut a = Attrs::new(&c, "style");
            let id = p.id(&mut a);
            let style = StyleDef {
                id,
                description: a.take("description"),
                extends: a.take("extends"),
                pos: c.pos,
            };
            p.finish(a);
            p.expect_empty(ce, depth + 1)?;
            out.push(style);
            Ok(())
        })?;
        Ok(out)
    }

    fn body(&mut self, e: &Elem, empty: bool, depth: usize) -> PResult<Vec<Chapter>> {
        let a = Attrs::new(e, "body");
        self.finish(a);
        let mut out = Vec::new();
        self.elements(empty, depth, &mut |p, c, ce| {
            if c.name != "chapter" {
                return Err(Self::unexpected(&c));
            }
            let mut a = Attrs::new(&c, "chapter");
            let id = p.id(&mut a);
            let title = p.req(&mut a, "title");
            let style = a.take("style");
            p.finish(a);
            let blocks = p.blocks(ce, depth + 1)?;
            out.push(Chapter {
                id,
                title,
                style,
                blocks,
                pos: c.pos,
            });
            Ok(())
        })?;
        Ok(out)
    }

    fn blocks(&mut self, empty: bool, depth: usize) -> PResult<Vec<Block>> {
        let mut out = Vec::new();
        self.elements(empty, depth, &mut |p, c, ce| {
            out.push(p.block(&c, ce, depth + 1)?);
            Ok(())
        })?;
        Ok(out)
    }

    fn block(&mut self, e: &Elem, empty: bool, depth: usize) -> PResult<Block> {
        match e.name.as_str() {
            "scene" => {
                let mut a = Attrs::new(e, "scene");
                let id = self.id(&mut a);
                let (title, style) = (a.take("title"), a.take("style"));
                self.finish(a);
                let blocks = self.blocks(empty, depth)?;
                Ok(Block::Scene(Scene {
                    id,
                    title,
                    style,
                    blocks,
                    pos: e.pos,
                }))
            }
            "heading" => {
                let mut a = Attrs::new(e, "heading");
                let id = self.id(&mut a);
                let speak = match a.take("speak").as_deref() {
                    None | Some("true") => true,
                    Some("false") => false,
                    Some(_) => {
                        let d = a.diag(ErrorCode::InvalidValue, Some("speak"));
                        self.rep(d);
                        true
                    }
                };
                let (role, src) = (a.take("role"), a.take("src"));
                let params = self.params(&mut a);
                self.finish(a);
                let content = self.segment_content(empty, depth)?;
                Ok(Block::Heading(Heading {
                    id,
                    speak,
                    role,
                    src,
                    params,
                    content,
                    pos: e.pos,
                }))
            }
            "say" => {
                let mut a = Attrs::new(e, "say");
                let id = self.id(&mut a);
                let role = self.req(&mut a, "role");
                let src = a.take("src");
                let params = self.params(&mut a);
                self.finish(a);
                let content = self.segment_content(empty, depth)?;
                Ok(Block::Say(Say {
                    id,
                    role,
                    src,
                    params,
                    content,
                    pos: e.pos,
                }))
            }
            "skip" => {
                let mut a = Attrs::new(e, "skip");
                let id = self.id(&mut a);
                let kind = self.req(&mut a, "type");
                let reason = self.req(&mut a, "reason");
                let src = a.take("src");
                self.finish(a);
                let text = plain_norm(&self.raw_text(empty, depth)?);
                Ok(Block::Skip(Skip {
                    id,
                    kind,
                    reason,
                    src,
                    text,
                    pos: e.pos,
                }))
            }
            "direction" => {
                let mut a = Attrs::new(e, "direction");
                let id = self.id(&mut a);
                let src = a.take("src");
                self.finish(a);
                let text = plain_norm(&self.raw_text(empty, depth)?);
                Ok(Block::Direction(Direction {
                    id,
                    src,
                    text,
                    pos: e.pos,
                }))
            }
            "pause" => Ok(Block::Pause(self.pause(e, empty, depth)?)),
            _ => Err(Self::unexpected(e)),
        }
    }

    fn pause(&mut self, e: &Elem, empty: bool, depth: usize) -> PResult<Pause> {
        let mut a = Attrs::new(e, "pause");
        let ms = match a.take("ms") {
            None => {
                let d = a.diag(ErrorCode::MissingAttribute, Some("ms"));
                self.rep(d);
                0
            }
            Some(v) => parse_integer(&v).unwrap_or_else(|| {
                let d = a.diag(ErrorCode::InvalidValue, Some("ms"));
                self.rep(d);
                0
            }),
        };
        self.finish(a);
        self.expect_empty(empty, depth)?;
        Ok(Pause { ms, pos: e.pos })
    }

    fn segment_content(&mut self, empty: bool, depth: usize) -> PResult<Vec<Inline>> {
        let mut content = self.inline(&Parent::Block, empty, depth)?;
        normalize_inlines(&mut content, false, true);
        Ok(content)
    }

    fn inline(&mut self, parent: &Parent, empty: bool, depth: usize) -> PResult<Vec<Inline>> {
        let mut out = Vec::new();
        loop {
            match self.step(empty, depth)? {
                Step::Close => return Ok(out),
                Step::Text(s, _) => out.push(Inline::Text(s)),
                Step::Child(e, ce) => {
                    let item = match e.name.as_str() {
                        "pause" => Inline::Pause(self.pause(&e, ce, depth + 1)?),
                        "em" => {
                            let mut a = Attrs::new(&e, "em");
                            let level = match a.take("level") {
                                None => EmLevel::Moderate,
                                Some(v) => EmLevel::parse(&v).unwrap_or_else(|| {
                                    let d = a.diag(ErrorCode::InvalidValue, Some("level"));
                                    self.rep(d);
                                    EmLevel::Moderate
                                }),
                            };
                            self.finish(a);
                            let content = self.inline(&Parent::Em, ce, depth + 1)?;
                            Inline::Em(Em {
                                level,
                                content,
                                pos: e.pos,
                            })
                        }
                        "pronounce" => {
                            let mut a = Attrs::new(&e, "pronounce");
                            let alias = self.req(&mut a, "as");
                            self.finish(a);
                            let text = self.raw_text(ce, depth + 1)?;
                            Inline::Pronounce(Pronounce {
                                alias,
                                text,
                                pos: e.pos,
                            })
                        }
                        "verse" if matches!(parent, Parent::Block) => {
                            let a = Attrs::new(&e, "verse");
                            self.finish(a);
                            let content = self.inline(&Parent::Verse, ce, depth + 1)?;
                            Inline::Verse(Verse {
                                content,
                                pos: e.pos,
                            })
                        }
                        _ => return Err(Self::unexpected(&e)),
                    };
                    out.push(item);
                }
            }
        }
    }
}

/// `[+-]?digits[.digits]`, no exponent, no `NaN`/`inf`.
fn parse_decimal(s: &str) -> Option<f64> {
    let body = s.strip_prefix(['+', '-']).unwrap_or(s);
    let (int, frac) = body
        .split_once('.')
        .map_or((body, None), |(i, f)| (i, Some(f)));
    let digits = |p: &str| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit());
    if s.len() > 24 || !digits(int) || frac.is_some_and(|f| !digits(f)) {
        return None;
    }
    s.parse().ok()
}

/// `-?digits`, at most 15 digits.
fn parse_integer(s: &str) -> Option<i64> {
    let body = s.strip_prefix('-').unwrap_or(s);
    if body.is_empty() || body.len() > 15 || !body.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn id_pattern() {
        assert!(is_valid_id("a"));
        assert!(is_valid_id("Sc_01-b"));
        for bad in ["", "1a", "_a", "a b", "ä", "a.b", &"a".repeat(65)] {
            assert!(!is_valid_id(bad), "{bad}");
        }
    }

    #[test]
    fn decimal_and_integer_syntax() {
        assert_eq!(parse_decimal("0.9"), Some(0.9));
        assert_eq!(parse_decimal("+6"), Some(6.0));
        assert_eq!(parse_decimal("-12.5"), Some(-12.5));
        for bad in ["", ".5", "5.", "1e3", "NaN", "inf", "--1", "1,5", " 1"] {
            assert_eq!(parse_decimal(bad), None, "{bad}");
        }
        assert_eq!(parse_integer("700"), Some(700));
        assert_eq!(parse_integer("-5"), Some(-5));
        for bad in ["", "1.5", "+5", "1e3", "9999999999999999"] {
            assert_eq!(parse_integer(bad), None, "{bad}");
        }
    }

    #[test]
    fn text_normalization_is_idempotent() {
        for verse in [false, true] {
            for s in ["  a \t b\n\n c  ", "a \n b \r\n c", " ", "\n", "x"] {
                let once = norm_text(s, verse);
                assert_eq!(norm_text(&once, verse), once, "{s:?} {verse}");
            }
        }
        assert_eq!(norm_text(" a \n b ", false), " a b ");
        assert_eq!(norm_text(" a \n b ", true), " a\nb ");
        assert_eq!(norm_text("a \n \n b", true), "a\n\nb");
    }
}
