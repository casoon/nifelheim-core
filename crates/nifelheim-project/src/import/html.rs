//! HTML (`BOOK-02`): a forgiving tokenizer in front of the structure rules of the EPUB importer
//! (headings, quotes, list items, footnotes, verse; `head`, `script`, `style`, `svg` and
//! footnote references are dropped). Real HTML is not well-formed XML, so void elements,
//! omitted end tags and unknown entities are tolerated. Nothing is fetched or executed:
//! `<script>` and `<style>` content is skipped, external resources and doctype subsets are
//! ignored, entities are never expanded beyond the fixed table and numeric references.
//!
//! Chapters start at every heading of the shallowest level that occurs.

use crate::{
    error::{ImportError, ProjectError},
    manuscript::RawBlock,
};

use super::{
    assign_chapters_by_heading,
    epub::{Doc, MAX_XML_DEPTH, named_entity},
};

const VOID: &[&str] = &[
    "area", "base", "br", "col", "embed", "hr", "img", "input", "link", "meta", "param", "source",
    "track", "wbr",
];
/// Elements whose content is never text.
const RAW_TEXT: &[&str] = &["script", "style"];
/// Opening one of these closes an open `p`.
const CLOSES_P: &[&str] = &[
    "p",
    "div",
    "section",
    "article",
    "aside",
    "header",
    "footer",
    "nav",
    "h1",
    "h2",
    "h3",
    "h4",
    "h5",
    "h6",
    "ul",
    "ol",
    "dl",
    "li",
    "dt",
    "dd",
    "blockquote",
    "pre",
    "table",
    "figure",
    "hr",
];
/// Opening the key closes an open element of the same group at the top of the stack.
const IMPLIED: &[(&str, &[&str])] = &[
    ("li", &["li"]),
    ("dt", &["dt", "dd"]),
    ("dd", &["dt", "dd"]),
    ("tr", &["tr", "td", "th"]),
    ("td", &["td", "th"]),
    ("th", &["td", "th"]),
];

pub(super) fn parse(bytes: &[u8]) -> Result<Vec<RawBlock>, ProjectError> {
    let bytes = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes);
    let html = std::str::from_utf8(bytes).map_err(|_| ImportError::InvalidEncoding)?;
    let mut doc = Doc::default();
    let mut open: Vec<String> = Vec::new();
    let mut i = 0;
    while i < html.len() {
        let rest = &html[i..];
        if !rest.starts_with('<') {
            let end = rest.find('<').unwrap_or(rest.len());
            doc.text(&decode(&rest[..end]));
            i += end;
            continue;
        }
        if rest.starts_with("<!--") {
            i += rest.find("-->").map_or(rest.len(), |p| p + 3);
        } else if rest.starts_with("<!") || rest.starts_with("<?") {
            // Doctype (also with an internal subset), CDATA-like or processing instruction:
            // skipped, never interpreted.
            let mut end = rest.find('>').map_or(rest.len(), |p| p + 1);
            if let Some(open) = rest[..end].find('[')
                && !rest[open..end].contains(']')
            {
                end = rest[end..].find("]>").map_or(rest.len(), |p| end + p + 2);
            }
            i += end;
        } else if let Some(tag) = rest.strip_prefix("</") {
            if !tag.starts_with(|c: char| c.is_ascii_alphabetic()) {
                doc.text("<");
                i += 1;
                continue;
            }
            let end = tag.find('>').map_or(tag.len(), |p| p + 1);
            let name = tag_name(tag);
            close(&mut doc, &mut open, &name);
            i += 2 + end;
        } else if rest[1..].starts_with(|c: char| c.is_ascii_alphabetic()) {
            let (name, attrs, len) = read_tag(rest);
            i += len;
            let self_closing = rest[..len].ends_with("/>");
            start(&mut doc, &mut open, &name, &attrs, self_closing)?;
            if RAW_TEXT.contains(&name.as_str()) && !self_closing {
                i += skip_raw(&html[i..], &name);
                close(&mut doc, &mut open, &name);
            }
        } else {
            doc.text("<");
            i += 1;
        }
    }
    while !open.is_empty() {
        open.pop();
        doc.end();
    }
    doc.flush();
    doc.check()?;
    let mut raw = doc.out;
    assign_chapters_by_heading(&mut raw);
    Ok(raw)
}

fn start(
    doc: &mut Doc,
    open: &mut Vec<String>,
    name: &str,
    attrs: &[(String, String)],
    self_closing: bool,
) -> Result<(), ProjectError> {
    doc.check()?;
    if name == "body" {
        close(doc, open, "head");
    }
    if name == "br" {
        doc.line_break();
        return Ok(());
    }
    if VOID.contains(&name) {
        if name == "hr" {
            doc.flush();
        }
        return Ok(());
    }
    if CLOSES_P.contains(&name) && open.last().is_some_and(|t| t == "p") {
        close(doc, open, "p");
    }
    if let Some((_, closes)) = IMPLIED.iter().find(|(n, _)| *n == name)
        && open.last().is_some_and(|t| closes.contains(&t.as_str()))
    {
        let top = open.last().cloned().unwrap_or_default();
        close(doc, open, &top);
    }
    let get = |key: &str| {
        attrs
            .iter()
            .find(|(k, _)| k == key || k.rsplit(':').next() == Some(key))
            .map(|(_, v)| v.to_lowercase())
            .unwrap_or_default()
    };
    doc.open(name, &get("class"), &get("type"))?;
    open.push(name.to_owned());
    if open.len() > MAX_XML_DEPTH {
        return Err(ImportError::Limit("xml depth").into());
    }
    if self_closing {
        close(doc, open, name);
    }
    Ok(())
}

/// Closes `name` and everything opened inside it; an end tag without a start tag is ignored.
fn close(doc: &mut Doc, open: &mut Vec<String>, name: &str) {
    let Some(pos) = open.iter().rposition(|t| t == name) else {
        return;
    };
    while open.len() > pos {
        open.pop();
        doc.end();
    }
}

fn tag_name(s: &str) -> String {
    s.chars()
        .take_while(|c| !c.is_whitespace() && *c != '>' && *c != '/')
        .collect::<String>()
        .to_ascii_lowercase()
}

/// Reads `<name attr=...>`; returns lowercase name, attributes (lowercase keys) and the byte
/// length including the closing `>` (the rest of the input if it never closes).
fn read_tag(s: &str) -> (String, Vec<(String, String)>, usize) {
    let b = s.as_bytes();
    let mut i = 1;
    let name_start = i;
    while i < b.len() && !b[i].is_ascii_whitespace() && b[i] != b'>' && b[i] != b'/' {
        i += 1;
    }
    let name = s[name_start..i].to_ascii_lowercase();
    let mut attrs = Vec::new();
    loop {
        while i < b.len() && (b[i].is_ascii_whitespace() || b[i] == b'/') {
            i += 1;
        }
        if i >= b.len() {
            return (name, attrs, s.len());
        }
        if b[i] == b'>' {
            return (name, attrs, i + 1);
        }
        let ks = i;
        while i < b.len() && !b[i].is_ascii_whitespace() && !matches!(b[i], b'=' | b'>' | b'/') {
            i += 1;
        }
        let key = s[ks..i].to_ascii_lowercase();
        while i < b.len() && b[i].is_ascii_whitespace() {
            i += 1;
        }
        let mut value = String::new();
        if i < b.len() && b[i] == b'=' {
            i += 1;
            while i < b.len() && b[i].is_ascii_whitespace() {
                i += 1;
            }
            if i < b.len() && (b[i] == b'"' || b[i] == b'\'') {
                let q = b[i];
                let vs = i + 1;
                i = vs;
                while i < b.len() && b[i] != q {
                    i += 1;
                }
                value = decode(&s[vs..i.min(b.len())]);
                i = (i + 1).min(b.len());
            } else {
                let vs = i;
                while i < b.len() && !b[i].is_ascii_whitespace() && b[i] != b'>' {
                    i += 1;
                }
                value = decode(&s[vs..i]);
            }
        }
        if !key.is_empty() {
            attrs.push((key, value));
        }
    }
}

/// Length of raw text up to (not including) `</name`; the end tag itself is left to the caller.
fn skip_raw(s: &str, name: &str) -> usize {
    let needle = format!("</{name}");
    let lower = s.to_ascii_lowercase();
    lower.find(&needle).unwrap_or(s.len())
}

/// Decodes character references; unknown names stay literal, control characters are dropped.
/// Whitespace runs are kept as single spaces (the block builder collapses them anyway).
fn decode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(p) = rest.find('&') {
        out.push_str(&rest[..p]);
        let tail = &rest[p + 1..];
        let end = tail
            .char_indices()
            .take(12)
            .find(|(_, c)| *c == ';')
            .map(|(i, _)| i);
        let decoded = end.and_then(|e| {
            let name = &tail[..e];
            let ch = if let Some(num) = name.strip_prefix('#') {
                let code = match num.strip_prefix(['x', 'X']) {
                    Some(h) => u32::from_str_radix(h, 16).ok(),
                    None => num.parse().ok(),
                };
                code.and_then(char::from_u32).map(|c| {
                    if c.is_control() {
                        String::new()
                    } else {
                        c.to_string()
                    }
                })
            } else {
                named_entity(name).map(str::to_owned)
            };
            ch.map(|c| (c, e + 1))
        });
        match decoded {
            Some((c, used)) => {
                out.push_str(&c);
                rest = &tail[used..];
            }
            None => {
                out.push('&');
                rest = tail;
            }
        }
    }
    out.push_str(rest);
    out.replace(['\n', '\r', '\t'], " ")
}
