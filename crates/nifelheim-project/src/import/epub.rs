//! EPUB: a ZIP archive of XML documents. Only the container, the package document and the
//! content documents of the spine are read, always into memory and never to disk. Entry names,
//! sizes, counts and compression ratios are checked; XML must not contain a DTD with internal
//! subset or entity declarations (XXE), and no external resource is ever opened.

use std::{
    collections::{HashMap, HashSet},
    io::{Cursor, Read},
};

use quick_xml::{
    Reader, XmlVersion,
    events::{BytesRef, BytesStart, Event},
};
use zip::ZipArchive;

use crate::{
    error::{ImportError, ProjectError},
    manuscript::{BlockKind, MAX_BLOCKS, MAX_TEXT_BYTES, RawBlock},
};

const MAX_ENTRIES: usize = 10_000;
/// Largest XML document read from the archive (decompressed).
const MAX_ENTRY_BYTES: u64 = 16 * 1024 * 1024;
/// Largest total of decompressed bytes read.
const MAX_TOTAL_READ: u64 = 128 * 1024 * 1024;
/// Largest sum of the declared sizes of all entries.
const MAX_DECLARED_TOTAL: u64 = 2 * 1024 * 1024 * 1024;
/// Entries above `RATIO_FROM` decompressed bytes may not exceed this compression ratio.
const MAX_RATIO: u64 = 200;
const RATIO_FROM: u64 = 256 * 1024;
const MAX_SPINE: usize = 5_000;
pub(super) const MAX_XML_DEPTH: usize = 256;

fn archive(msg: &'static str) -> ProjectError {
    ImportError::UnsafeArchive(msg).into()
}

fn epub(msg: &'static str) -> ProjectError {
    ImportError::InvalidEpub(msg).into()
}

pub(super) fn unsafe_xml(msg: &'static str) -> ProjectError {
    ImportError::UnsafeXml(msg).into()
}

pub(super) fn malformed() -> ProjectError {
    ImportError::MalformedXml.into()
}

/// A ZIP archive read into memory with all limits applied. Shared with the DOCX importer;
/// `invalid` builds the format-specific "not a valid container" error.
pub(super) struct Archive<'a> {
    zip: ZipArchive<Cursor<&'a [u8]>>,
    index: HashMap<String, usize>,
    total_read: u64,
    invalid: fn(&'static str) -> ProjectError,
}

impl<'a> Archive<'a> {
    pub(super) fn open(
        bytes: &'a [u8],
        invalid: fn(&'static str) -> ProjectError,
    ) -> Result<Self, ProjectError> {
        let mut zip =
            ZipArchive::new(Cursor::new(bytes)).map_err(|_| invalid("not a zip archive"))?;
        if zip.len() > MAX_ENTRIES {
            return Err(ImportError::Limit("archive entries").into());
        }
        let mut index = HashMap::new();
        let mut declared = 0u64;
        for i in 0..zip.len() {
            let f = zip
                .by_index_raw(i)
                .map_err(|_| archive("unreadable entry"))?;
            // Raw name: the reader's own sanitizing must not hide a hostile name.
            let name = String::from_utf8_lossy(f.name_raw()).into_owned();
            check_name(&name)?;
            if f.encrypted() {
                return Err(archive("encrypted entry"));
            }
            if f.is_symlink() {
                return Err(archive("symbolic link entry"));
            }
            declared = declared.saturating_add(f.size());
            if declared > MAX_DECLARED_TOTAL {
                return Err(ImportError::Limit("archive size").into());
            }
            // The zip reader already merges entries with equal names; this guards its changes.
            if index.insert(name, i).is_some() {
                return Err(archive("duplicate entry"));
            }
        }
        Ok(Self {
            zip,
            index,
            total_read: 0,
            invalid,
        })
    }

    pub(super) fn read(&mut self, name: &str) -> Result<Vec<u8>, ProjectError> {
        let i = *self
            .index
            .get(name)
            .ok_or_else(|| (self.invalid)("missing entry"))?;
        let f = self
            .zip
            .by_index(i)
            .map_err(|_| archive("unreadable entry"))?;
        let size = f.size();
        if size > MAX_ENTRY_BYTES {
            return Err(ImportError::Limit("entry size").into());
        }
        let compressed = f.compressed_size().max(1);
        if size > RATIO_FROM && size / compressed > MAX_RATIO {
            return Err(archive("compression ratio"));
        }
        let mut buf = Vec::new();
        // The declared size is not trusted: read at most one byte more than allowed.
        f.take(MAX_ENTRY_BYTES + 1)
            .read_to_end(&mut buf)
            .map_err(|_| archive("unreadable entry"))?;
        if buf.len() as u64 > MAX_ENTRY_BYTES {
            return Err(ImportError::Limit("entry size").into());
        }
        self.total_read += buf.len() as u64;
        if self.total_read > MAX_TOTAL_READ {
            return Err(ImportError::Limit("total size").into());
        }
        Ok(buf)
    }
}

/// Entry names must stay inside the archive root even if someone extracted them.
fn check_name(name: &str) -> Result<(), ProjectError> {
    let bad = name.is_empty()
        || name.contains(['\0', '\\'])
        || name.starts_with('/')
        || name.split('/').any(|c| c == "..")
        || name.as_bytes().get(1) == Some(&b':');
    if bad {
        return Err(archive("entry path"));
    }
    Ok(())
}

/// Resolves `href` against the directory of `base` inside the archive. `None` for external
/// references; an error if the path would leave the archive root.
fn resolve(base_dir: &str, href: &str) -> Result<Option<String>, ProjectError> {
    let href = href.split(['#', '?']).next().unwrap_or("");
    if href.is_empty()
        || href.starts_with('/')
        || href.split('/').next().is_some_and(|s| s.contains(':'))
    {
        return Ok(None);
    }
    let href = percent_decode(href);
    let mut parts: Vec<&str> = base_dir.split('/').filter(|s| !s.is_empty()).collect();
    for c in href.split('/') {
        match c {
            "" | "." => {}
            ".." => {
                if parts.pop().is_none() {
                    return Err(archive("reference leaves the archive"));
                }
            }
            c => parts.push(c),
        }
    }
    let joined = parts.join("/");
    check_name(&joined)?;
    Ok(Some(joined))
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%'
            && i + 2 < b.len()
            && let (Some(h), Some(l)) = (hex(b[i + 1]), hex(b[i + 2]))
        {
            out.push(h * 16 + l);
            i += 3;
            continue;
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

const fn hex(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn dir_of(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(d, _)| d)
}

pub(super) fn parse(bytes: &[u8]) -> Result<Vec<RawBlock>, ProjectError> {
    let mut zip = Archive::open(bytes, epub)?;
    let container = zip.read("META-INF/container.xml")?;
    let opf_path = root_file(&container)?;
    check_name(&opf_path)?;
    let opf = zip.read(&opf_path)?;
    let spine = spine_files(&opf, dir_of(&opf_path))?;
    let mut raw = Vec::new();
    for (n, file) in spine.iter().enumerate() {
        let doc = zip.read(file)?;
        let chapter = u32::try_from(n).map_err(|_| ImportError::Limit("spine"))?;
        parse_xhtml(&doc, chapter, &mut raw)?;
    }
    Ok(raw)
}

// ---------------------------------------------------------------------------------------
// XML plumbing

pub(super) fn reader(bytes: &[u8]) -> Reader<&[u8]> {
    let bytes = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes);
    let mut r = Reader::from_reader(bytes);
    let c = r.config_mut();
    c.check_end_names = true;
    c.expand_empty_elements = false;
    c.trim_text_start = false;
    c.trim_text_end = false;
    r
}

/// Document type declarations: never in container or package documents. In content documents
/// a plain `<!DOCTYPE html PUBLIC ...>` (EPUB 2) is tolerated, but not an internal subset or
/// entity declarations. External subsets are never fetched.
pub(super) fn check_doctype(raw: &[u8], allow_plain: bool) -> Result<(), ProjectError> {
    if !allow_plain {
        return Err(unsafe_xml("document type declaration"));
    }
    let upper = raw.to_ascii_uppercase();
    let has = |needle: &[u8]| upper.windows(needle.len()).any(|w| w == needle);
    if raw.contains(&b'[') || has(b"ENTITY") {
        return Err(unsafe_xml("entity declaration"));
    }
    Ok(())
}

pub(super) fn local(e: &BytesStart<'_>) -> String {
    e.local_name().as_ref().to_ascii_lowercase()
}

pub(super) fn attr(e: &BytesStart<'_>, name: &str) -> Option<String> {
    e.attributes().flatten().find_map(|a| {
        (a.key.local_name().as_ref() == name).then(|| {
            a.normalized_value(XmlVersion::Implicit1_0)
                .map_or_else(|_| a.value.clone().into_owned(), |v| v.into_owned())
        })
    })
}

fn root_file(xml: &[u8]) -> Result<String, ProjectError> {
    let mut r = reader(xml);
    loop {
        match r.read_event().map_err(|_| malformed())? {
            Event::DocType(d) => check_doctype(d.as_bytes(), false)?,
            Event::Start(e) | Event::Empty(e) if local(&e) == "rootfile" => {
                return attr(&e, "full-path").ok_or_else(|| epub("rootfile"));
            }
            Event::Eof => return Err(epub("no rootfile")),
            _ => {}
        }
    }
}

/// Content documents in spine order, as archive paths.
fn spine_files(opf: &[u8], base_dir: &str) -> Result<Vec<String>, ProjectError> {
    let mut manifest: HashMap<String, String> = HashMap::new();
    let mut spine: Vec<String> = Vec::new();
    let mut r = reader(opf);
    loop {
        match r.read_event().map_err(|_| malformed())? {
            Event::DocType(d) => check_doctype(d.as_bytes(), false)?,
            Event::Start(e) | Event::Empty(e) => match local(&e).as_str() {
                "item" => {
                    let (Some(id), Some(href)) = (attr(&e, "id"), attr(&e, "href")) else {
                        continue;
                    };
                    let media = attr(&e, "media-type").unwrap_or_default();
                    if media == "application/xhtml+xml" || media == "text/html" {
                        if manifest.len() >= MAX_ENTRIES {
                            return Err(ImportError::Limit("manifest").into());
                        }
                        manifest.insert(id, href);
                    }
                }
                "itemref" => {
                    if spine.len() >= MAX_SPINE {
                        return Err(ImportError::Limit("spine").into());
                    }
                    if let Some(idref) = attr(&e, "idref") {
                        spine.push(idref);
                    }
                }
                _ => {}
            },
            Event::Eof => break,
            _ => {}
        }
    }
    let mut files = Vec::new();
    let mut seen = HashSet::new();
    for idref in spine {
        let Some(href) = manifest.get(&idref) else {
            continue;
        };
        if let Some(path) = resolve(base_dir, href)?
            && seen.insert(path.clone())
        {
            files.push(path);
        }
    }
    if files.is_empty() {
        return Err(epub("empty spine"));
    }
    Ok(files)
}

/// Named entities of XHTML 1.0 that occur in books; the DTD that defines them is never read.
pub(super) fn named_entity(name: &str) -> Option<&'static str> {
    Some(match name {
        "amp" => "&",
        "lt" => "<",
        "gt" => ">",
        "quot" => "\"",
        "apos" => "'",
        "nbsp" => "\u{a0}",
        "shy" => "\u{ad}",
        "ndash" => "\u{2013}",
        "mdash" => "\u{2014}",
        "hellip" => "\u{2026}",
        "lsquo" => "\u{2018}",
        "rsquo" => "\u{2019}",
        "sbquo" => "\u{201a}",
        "ldquo" => "\u{201c}",
        "rdquo" => "\u{201d}",
        "bdquo" => "\u{201e}",
        "laquo" => "\u{ab}",
        "raquo" => "\u{bb}",
        "lsaquo" => "\u{2039}",
        "rsaquo" => "\u{203a}",
        "auml" => "\u{e4}",
        "ouml" => "\u{f6}",
        "uuml" => "\u{fc}",
        "Auml" => "\u{c4}",
        "Ouml" => "\u{d6}",
        "Uuml" => "\u{dc}",
        "szlig" => "\u{df}",
        "eacute" => "\u{e9}",
        "egrave" => "\u{e8}",
        "agrave" => "\u{e0}",
        "copy" => "\u{a9}",
        "middot" => "\u{b7}",
        "sect" => "\u{a7}",
        "deg" => "\u{b0}",
        _ => return None,
    })
}

pub(super) fn resolve_ref(r: &BytesRef<'_>) -> Result<String, ProjectError> {
    match r.resolve_char_ref() {
        Ok(Some(c)) if !c.is_control() || c == '\n' => return Ok(c.to_string()),
        Ok(Some(_)) => return Ok(String::new()),
        Ok(None) => {}
        Err(_) => return Err(malformed()),
    }
    named_entity(r)
        .map(str::to_owned)
        .ok_or_else(|| unsafe_xml("undeclared entity"))
}

// ---------------------------------------------------------------------------------------
// XHTML content documents

#[derive(Default)]
struct Frame {
    /// Block-level: its end closes the current text block (inline elements do not).
    block: bool,
    heading: Option<u8>,
    quote: bool,
    item: bool,
    footnote: bool,
    skip: bool,
    verse: bool,
}

#[derive(Default)]
pub(super) struct Doc {
    pub(super) chapter: u32,
    buf: String,
    verse_hint: bool,
    stack: Vec<Frame>,
    heading: Vec<u8>,
    quote: u32,
    item: u32,
    footnote: u32,
    skip: u32,
    verse: u32,
    pub(super) out: Vec<RawBlock>,
    /// Blocks and text bytes already produced (incl. earlier chapters); see `check`.
    blocks: usize,
    bytes: usize,
    over: Option<&'static str>,
}

impl Doc {
    /// Fails once the block or text budget of `Manuscript` is exceeded, so hostile input
    /// is stopped while parsing instead of after it has been expanded in memory.
    pub(super) fn check(&self) -> Result<(), ProjectError> {
        self.over
            .map_or(Ok(()), |m| Err(ImportError::Limit(m).into()))
    }

    pub(super) fn flush(&mut self) {
        let text = std::mem::take(&mut self.buf);
        if self.over.is_some() {
            return;
        }
        let hint = std::mem::take(&mut self.verse_hint);
        let lines: Vec<String> = text
            .split('\n')
            .map(|l| {
                // ASCII whitespace only: a no-break space is content.
                l.split(|c: char| c.is_ascii_whitespace())
                    .filter(|w| !w.is_empty())
                    .collect::<Vec<_>>()
                    .join(" ")
            })
            .filter(|l| !l.is_empty())
            .collect();
        if lines.is_empty() {
            return;
        }
        let kind = if let Some(level) = self.heading.last() {
            BlockKind::Heading { level: *level }
        } else if self.footnote > 0 {
            BlockKind::Footnote
        } else if self.quote > 0 {
            BlockKind::Quote
        } else if self.item > 0 {
            BlockKind::ListItem
        } else if lines.len() > 1 || hint || self.verse > 0 {
            BlockKind::Verse
        } else {
            BlockKind::Paragraph
        };
        let text = lines.join("\n");
        self.blocks += 1;
        self.bytes += text.len() + 2;
        if self.blocks > MAX_BLOCKS {
            self.over = Some("blocks");
            return;
        }
        if self.bytes > MAX_TEXT_BYTES {
            self.over = Some("text bytes");
            return;
        }
        self.out.push(RawBlock {
            kind,
            text,
            chapter: self.chapter,
            lines: None,
        });
    }

    pub(super) fn text(&mut self, s: &str) {
        if self.skip == 0 && self.over.is_none() {
            self.buf.push_str(s);
        }
    }

    fn start(&mut self, e: &BytesStart<'_>) -> Result<(), ProjectError> {
        let class = attr(e, "class").unwrap_or_default().to_lowercase();
        let etype = attr(e, "type").unwrap_or_default().to_lowercase();
        self.open(&local(e), &class, &etype)
    }

    /// Opens an element. `name`, `class` and `etype` (`epub:type`) are lowercase.
    pub(super) fn open(
        &mut self,
        name: &str,
        class: &str,
        etype: &str,
    ) -> Result<(), ProjectError> {
        if self.stack.len() >= MAX_XML_DEPTH {
            return Err(ImportError::Limit("xml depth").into());
        }
        if name == "br" {
            self.line_break();
        }
        let mut f = Frame::default();
        match name {
            "head" | "script" | "style" | "svg" | "math" | "iframe" | "object" => f.skip = true,
            "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                self.flush();
                f.block = true;
                f.heading = Some(name.as_bytes()[1] - b'0');
            }
            "li" => {
                self.flush();
                f.block = true;
                f.item = true;
            }
            "blockquote" => {
                self.flush();
                f.block = true;
                f.quote = true;
            }
            "p" | "div" | "section" | "article" | "aside" | "body" | "ul" | "ol" | "dl" | "dt"
            | "dd" | "table" | "tr" | "td" | "th" | "caption" | "figure" | "figcaption" | "pre"
            | "header" | "footer" | "nav" => {
                self.flush();
                f.block = true;
            }
            _ => {}
        }
        let words = |s: &str| s.split_whitespace().map(str::to_owned).collect::<Vec<_>>();
        if words(etype)
            .iter()
            .any(|t| matches!(t.as_str(), "footnote" | "endnote" | "rearnote"))
        {
            self.flush();
            f.block = true;
            f.footnote = true;
        }
        if words(etype).iter().any(|t| t == "noteref") {
            f.skip = true;
        }
        if words(class)
            .iter()
            .any(|c| matches!(c.as_str(), "verse" | "poem" | "stanza" | "vers" | "gedicht"))
        {
            self.flush();
            f.block = true;
            f.verse = true;
        }
        if let Some(h) = f.heading {
            self.heading.push(h);
        }
        self.quote += u32::from(f.quote);
        self.item += u32::from(f.item);
        self.footnote += u32::from(f.footnote);
        self.skip += u32::from(f.skip);
        self.verse += u32::from(f.verse);
        self.stack.push(f);
        Ok(())
    }

    pub(super) fn end(&mut self) {
        let Some(f) = self.stack.pop() else { return };
        if f.block {
            self.flush();
        }
        if f.heading.is_some() {
            self.heading.pop();
        }
        self.quote -= u32::from(f.quote);
        self.item -= u32::from(f.item);
        self.footnote -= u32::from(f.footnote);
        self.skip -= u32::from(f.skip);
        self.verse -= u32::from(f.verse);
    }

    pub(super) fn line_break(&mut self) {
        if self.skip == 0 {
            self.buf.push('\n');
            self.verse_hint = true;
        }
    }
}

fn parse_xhtml(xml: &[u8], chapter: u32, out: &mut Vec<RawBlock>) -> Result<(), ProjectError> {
    let mut doc = Doc {
        chapter,
        blocks: out.len(),
        bytes: out.iter().map(|b| b.text.len() + 2).sum(),
        ..Doc::default()
    };
    let mut r = reader(xml);
    loop {
        match r.read_event().map_err(|_| malformed())? {
            Event::DocType(d) => check_doctype(d.as_bytes(), true)?,
            Event::Start(e) => {
                doc.start(&e)?;
                doc.check()?;
            }
            Event::Empty(e) => {
                if local(&e) == "br" {
                    doc.line_break();
                }
            }
            Event::End(_) => doc.end(),
            Event::Text(t) => {
                doc.text(&t.replace(['\n', '\r', '\t'], " "));
            }
            Event::CData(t) => {
                doc.text(&t.replace(['\n', '\r', '\t'], " "));
            }
            Event::GeneralRef(rf) => {
                let s = resolve_ref(&rf)?;
                doc.text(&s);
            }
            Event::Eof => break,
            _ => {}
        }
    }
    doc.flush();
    doc.check()?;
    out.append(&mut doc.out);
    Ok(())
}
