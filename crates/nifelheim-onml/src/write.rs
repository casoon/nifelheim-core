//! Deterministic writer: fixed attribute order, two-space indentation, one line per block.
//! Call [`crate::validate`] first; the writer does not check the document.

use std::fmt::Write as _;

use crate::{ast::*, version};

const INDENT: &str = "  ";

/// Writes `doc` as ONML 1.0 (UTF-8, with XML declaration, trailing newline).
pub fn write(doc: &Document) -> String {
    let mut w = Writer { out: String::new() };
    w.out
        .push_str("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n");
    let head = [
        ("xmlns", version::NAMESPACE.to_owned()),
        ("version", version::CURRENT.as_string()),
        ("lang", doc.lang.clone()),
    ];
    w.open(0, "book", &head, false);
    w.out.push('\n');

    w.open(1, "meta", &[], false);
    w.out.push('\n');
    w.text_el(2, "title", &doc.meta.title);
    if let Some(a) = &doc.meta.author {
        w.text_el(2, "author", a);
    }
    if let Some(s) = &doc.meta.source {
        w.text_el(2, "source", s);
    }
    w.close(1, "meta");

    w.open(1, "roles", &[], false);
    w.out.push('\n');
    for r in &doc.roles {
        let mut attrs = vec![("id", r.id.clone()), ("name", r.name.clone())];
        push_opt(&mut attrs, "description", &r.description);
        push_opt(&mut attrs, "default-style", &r.default_style);
        w.open(2, "role", &attrs, true);
        w.out.push('\n');
    }
    w.close(1, "roles");

    if !doc.styles.is_empty() {
        w.open(1, "styles", &[], false);
        w.out.push('\n');
        for s in &doc.styles {
            let mut attrs = vec![("id", s.id.clone())];
            push_opt(&mut attrs, "description", &s.description);
            push_opt(&mut attrs, "extends", &s.extends);
            w.open(2, "style", &attrs, true);
            w.out.push('\n');
        }
        w.close(1, "styles");
    }

    w.open(1, "body", &[], false);
    w.out.push('\n');
    for c in &doc.chapters {
        let mut attrs = vec![("id", c.id.clone()), ("title", c.title.clone())];
        push_opt(&mut attrs, "style", &c.style);
        w.open(2, "chapter", &attrs, false);
        w.out.push('\n');
        w.blocks(3, &c.blocks);
        w.close(2, "chapter");
    }
    w.close(1, "body");
    w.close(0, "book");
    w.out
}

fn push_opt(attrs: &mut Vec<(&'static str, String)>, name: &'static str, v: &Option<String>) {
    if let Some(v) = v {
        attrs.push((name, v.clone()));
    }
}

fn push_num(attrs: &mut Vec<(&'static str, String)>, name: &'static str, v: Option<f64>) {
    if let Some(v) = v {
        attrs.push((name, v.to_string()));
    }
}

fn params_attrs(attrs: &mut Vec<(&'static str, String)>, p: &Params) {
    push_opt(attrs, "style", &p.style);
    push_num(attrs, "intensity", p.intensity);
    push_num(attrs, "rate", p.rate);
    push_num(attrs, "pitch", p.pitch);
    push_num(attrs, "gain", p.gain);
}

pub(crate) fn escape_text(s: &str, out: &mut String) {
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '\r' => out.push_str("&#13;"),
            c => out.push(c),
        }
    }
}

pub(crate) fn escape_attr(s: &str, out: &mut String) {
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\n' => out.push_str("&#10;"),
            '\r' => out.push_str("&#13;"),
            '\t' => out.push_str("&#9;"),
            c => out.push(c),
        }
    }
}

struct Writer {
    out: String,
}

impl Writer {
    fn indent(&mut self, level: usize) {
        for _ in 0..level {
            self.out.push_str(INDENT);
        }
    }

    /// Writes `<name attrs>` or `<name attrs/>` (no newline).
    fn open(&mut self, level: usize, name: &str, attrs: &[(&str, String)], empty: bool) {
        self.indent(level);
        self.inline_open(name, attrs, empty);
    }

    fn inline_open(&mut self, name: &str, attrs: &[(&str, String)], empty: bool) {
        let _ = write!(self.out, "<{name}");
        for (k, v) in attrs {
            let _ = write!(self.out, " {k}=\"");
            escape_attr(v, &mut self.out);
            self.out.push('"');
        }
        self.out.push_str(if empty { "/>" } else { ">" });
    }

    fn close(&mut self, level: usize, name: &str) {
        self.indent(level);
        let _ = writeln!(self.out, "</{name}>");
    }

    fn text_el(&mut self, level: usize, name: &str, text: &str) {
        self.open(level, name, &[], false);
        escape_text(text, &mut self.out);
        let _ = writeln!(self.out, "</{name}>");
    }

    fn blocks(&mut self, level: usize, blocks: &[Block]) {
        for b in blocks {
            match b {
                Block::Scene(s) => {
                    let mut attrs = vec![("id", s.id.clone())];
                    push_opt(&mut attrs, "title", &s.title);
                    push_opt(&mut attrs, "style", &s.style);
                    self.open(level, "scene", &attrs, false);
                    self.out.push('\n');
                    self.blocks(level + 1, &s.blocks);
                    self.close(level, "scene");
                }
                Block::Heading(h) => {
                    let mut attrs = vec![("id", h.id.clone()), ("speak", h.speak.to_string())];
                    push_opt(&mut attrs, "role", &h.role);
                    push_opt(&mut attrs, "src", &h.src);
                    params_attrs(&mut attrs, &h.params);
                    self.segment(level, "heading", &attrs, &h.content);
                }
                Block::Say(s) => {
                    let mut attrs = vec![("id", s.id.clone()), ("role", s.role.clone())];
                    push_opt(&mut attrs, "src", &s.src);
                    params_attrs(&mut attrs, &s.params);
                    self.segment(level, "say", &attrs, &s.content);
                }
                Block::Skip(s) => {
                    let mut attrs = vec![
                        ("id", s.id.clone()),
                        ("type", s.kind.clone()),
                        ("reason", s.reason.clone()),
                    ];
                    push_opt(&mut attrs, "src", &s.src);
                    self.open(level, "skip", &attrs, false);
                    escape_text(&s.text, &mut self.out);
                    self.out.push_str("</skip>\n");
                }
                Block::Direction(d) => {
                    let mut attrs = vec![("id", d.id.clone())];
                    push_opt(&mut attrs, "src", &d.src);
                    self.open(level, "direction", &attrs, false);
                    escape_text(&d.text, &mut self.out);
                    self.out.push_str("</direction>\n");
                }
                Block::Pause(p) => {
                    self.open(level, "pause", &[("ms", p.ms.to_string())], true);
                    self.out.push('\n');
                }
            }
        }
    }

    fn segment(&mut self, level: usize, name: &str, attrs: &[(&str, String)], content: &[Inline]) {
        self.open(level, name, attrs, false);
        self.inlines(content);
        let _ = writeln!(self.out, "</{name}>");
    }

    fn inlines(&mut self, content: &[Inline]) {
        for i in content {
            match i {
                Inline::Text(t) => escape_text(t, &mut self.out),
                Inline::Em(e) => {
                    self.inline_open("em", &[("level", e.level.as_str().to_owned())], false);
                    self.inlines(&e.content);
                    self.out.push_str("</em>");
                }
                Inline::Pronounce(p) => {
                    self.inline_open("pronounce", &[("as", p.alias.clone())], false);
                    escape_text(&p.text, &mut self.out);
                    self.out.push_str("</pronounce>");
                }
                Inline::Verse(v) => {
                    self.inline_open("verse", &[], false);
                    self.inlines(&v.content);
                    self.out.push_str("</verse>");
                }
                Inline::Pause(p) => self.inline_open("pause", &[("ms", p.ms.to_string())], true),
            }
        }
    }
}
