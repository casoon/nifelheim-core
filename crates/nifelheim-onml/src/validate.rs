//! Semantic validation of an AST: ids, references, style inheritance, value ranges.
//!
//! Findings carry the position stored in the AST (`0:0` for programmatic nodes), the element
//! name and its id if valid; never user text.

use std::collections::{HashMap, HashSet};

use crate::{
    ast::*,
    error::{Diagnostic, ErrorCode},
    parse::is_valid_id,
    schema::{self, PAUSE_MS_MAX, ParamRange, is_standard_style},
};

/// Validates the semantics of `doc`. Empty result means valid.
pub fn validate(doc: &Document) -> Vec<Diagnostic> {
    let mut v = Validator {
        diags: Vec::new(),
        ids: HashSet::new(),
        roles: doc.roles.iter().map(|r| r.id.as_str()).collect(),
        styles: doc.styles.iter().map(|s| s.id.as_str()).collect(),
    };
    v.document(doc);
    v.diags.sort_by_key(|d| (d.line, d.column));
    v.diags
}

fn is_lang(s: &str) -> bool {
    let mut parts = s.split('-');
    let primary = parts.next().unwrap_or("");
    (2..=3).contains(&primary.len())
        && primary.bytes().all(|b| b.is_ascii_alphabetic())
        && parts.all(|p| (1..=8).contains(&p.len()) && p.bytes().all(|b| b.is_ascii_alphanumeric()))
}

struct Validator<'a> {
    diags: Vec<Diagnostic>,
    ids: HashSet<&'a str>,
    roles: HashSet<&'a str>,
    styles: HashSet<&'a str>,
}

/// Where a finding is reported.
#[derive(Clone, Copy)]
struct At<'a> {
    pos: Pos,
    element: &'static str,
    id: &'a str,
}

impl<'a> Validator<'a> {
    fn report(&mut self, at: At<'_>, code: ErrorCode, attribute: Option<&'static str>) {
        self.diags.push(Diagnostic {
            code,
            line: at.pos.line,
            column: at.pos.column,
            element: Some(at.element),
            element_id: is_valid_id(at.id).then(|| at.id.to_owned()),
            attribute,
        });
    }

    fn register_id(&mut self, id: &'a str, pos: Pos, element: &'static str) {
        let at = At { pos, element, id };
        if !is_valid_id(id) {
            self.report(at, ErrorCode::InvalidId, Some("id"));
        } else if !self.ids.insert(id) {
            self.report(at, ErrorCode::DuplicateId, Some("id"));
        }
    }

    fn style_known(&self, id: &str) -> bool {
        is_standard_style(id) || self.styles.contains(id)
    }

    fn check_style_ref(&mut self, at: At<'_>, style: Option<&str>, attr: &'static str) {
        if let Some(s) = style
            && !self.style_known(s)
        {
            self.report(at, ErrorCode::UnknownStyle, Some(attr));
        }
    }

    fn check_range(&mut self, at: At<'_>, range: &ParamRange, value: Option<f64>) {
        if value.is_some_and(|v| !range.contains(v)) {
            self.report(at, ErrorCode::OutOfRange, Some(range.name));
        }
    }

    fn check_params(&mut self, at: At<'_>, p: &Params) {
        self.check_style_ref(at, p.style.as_deref(), "style");
        self.check_range(at, &schema::INTENSITY, p.intensity);
        self.check_range(at, &schema::RATE, p.rate);
        self.check_range(at, &schema::PITCH, p.pitch);
        self.check_range(at, &schema::GAIN, p.gain);
    }

    fn check_token(&mut self, at: At<'_>, value: Option<&str>, attr: &'static str) {
        if value.is_some_and(|v| !is_valid_id(v)) {
            self.report(at, ErrorCode::InvalidValue, Some(attr));
        }
    }

    fn document(&mut self, doc: &'a Document) {
        let book = At {
            pos: doc.pos,
            element: "book",
            id: "",
        };
        if !is_lang(&doc.lang) {
            self.report(book, ErrorCode::InvalidValue, Some("lang"));
        }
        if doc.meta.title.is_empty() {
            let at = At {
                pos: doc.meta.pos,
                element: "title",
                id: "",
            };
            self.report(at, ErrorCode::EmptyContent, None);
        }
        for r in &doc.roles {
            self.register_id(&r.id, r.pos, "role");
            let at = At {
                pos: r.pos,
                element: "role",
                id: &r.id,
            };
            if r.name.is_empty() {
                self.report(at, ErrorCode::EmptyContent, Some("name"));
            }
            self.check_style_ref(at, r.default_style.as_deref(), "default-style");
        }
        if !doc.roles.iter().any(|r| r.id == "narrator") {
            self.report(book, ErrorCode::MissingNarratorRole, None);
        }
        for s in &doc.styles {
            self.register_id(&s.id, s.pos, "style");
            let at = At {
                pos: s.pos,
                element: "style",
                id: &s.id,
            };
            if is_standard_style(&s.id) {
                self.report(at, ErrorCode::ReservedStyleId, Some("id"));
            }
            self.check_style_ref(at, s.extends.as_deref(), "extends");
        }
        self.style_cycles(&doc.styles);
        for c in &doc.chapters {
            self.register_id(&c.id, c.pos, "chapter");
            let at = At {
                pos: c.pos,
                element: "chapter",
                id: &c.id,
            };
            self.check_style_ref(at, c.style.as_deref(), "style");
            self.blocks(&c.blocks, false);
        }
    }

    fn style_cycles(&mut self, styles: &'a [StyleDef]) {
        let extends: HashMap<&str, &str> = styles
            .iter()
            .filter_map(|s| Some((s.id.as_str(), s.extends.as_deref()?)))
            .collect();
        for s in styles {
            let mut cur = s.id.as_str();
            for _ in 0..=styles.len() {
                let Some(&next) = extends.get(cur) else { break };
                if next == s.id {
                    let at = At {
                        pos: s.pos,
                        element: "style",
                        id: &s.id,
                    };
                    self.report(at, ErrorCode::StyleCycle, Some("extends"));
                    break;
                }
                cur = next;
            }
        }
    }

    fn blocks(&mut self, blocks: &'a [Block], in_scene: bool) {
        for b in blocks {
            match b {
                Block::Scene(s) => {
                    self.register_id(&s.id, s.pos, "scene");
                    let at = At {
                        pos: s.pos,
                        element: "scene",
                        id: &s.id,
                    };
                    if in_scene {
                        self.report(at, ErrorCode::NestedScene, None);
                    }
                    self.check_style_ref(at, s.style.as_deref(), "style");
                    self.blocks(&s.blocks, true);
                }
                Block::Heading(h) => {
                    self.register_id(&h.id, h.pos, "heading");
                    let at = At {
                        pos: h.pos,
                        element: "heading",
                        id: &h.id,
                    };
                    if h.role.as_deref().is_some_and(|r| !self.roles.contains(r)) {
                        self.report(at, ErrorCode::UnknownRole, Some("role"));
                    }
                    self.check_token(at, h.src.as_deref(), "src");
                    self.check_params(at, &h.params);
                    self.inline_root(at, &h.content);
                }
                Block::Say(s) => {
                    self.register_id(&s.id, s.pos, "say");
                    let at = At {
                        pos: s.pos,
                        element: "say",
                        id: &s.id,
                    };
                    if !self.roles.contains(s.role.as_str()) {
                        self.report(at, ErrorCode::UnknownRole, Some("role"));
                    }
                    self.check_token(at, s.src.as_deref(), "src");
                    self.check_params(at, &s.params);
                    self.inline_root(at, &s.content);
                }
                Block::Skip(s) => {
                    self.register_id(&s.id, s.pos, "skip");
                    let at = At {
                        pos: s.pos,
                        element: "skip",
                        id: &s.id,
                    };
                    self.check_token(at, Some(&s.kind), "type");
                    self.check_token(at, s.src.as_deref(), "src");
                    if s.reason.is_empty() {
                        self.report(at, ErrorCode::EmptyContent, Some("reason"));
                    }
                    if s.text.is_empty() {
                        self.report(at, ErrorCode::EmptyContent, None);
                    }
                }
                Block::Direction(d) => {
                    self.register_id(&d.id, d.pos, "direction");
                    let at = At {
                        pos: d.pos,
                        element: "direction",
                        id: &d.id,
                    };
                    self.check_token(at, d.src.as_deref(), "src");
                    if d.text.is_empty() {
                        self.report(at, ErrorCode::EmptyContent, None);
                    }
                }
                Block::Pause(p) => {
                    let at = At {
                        pos: p.pos,
                        element: "pause",
                        id: "",
                    };
                    self.pause(at, p);
                }
            }
        }
    }

    fn pause(&mut self, at: At<'_>, p: &Pause) {
        if !(0..=PAUSE_MS_MAX).contains(&p.ms) {
            self.report(at, ErrorCode::OutOfRange, Some("ms"));
        }
    }

    fn inline_root(&mut self, at: At<'_>, content: &[Inline]) {
        if plain_text(content).is_empty() {
            self.report(
                At {
                    element: at.element,
                    ..at
                },
                ErrorCode::EmptyContent,
                None,
            );
        }
        self.inline(at.id, content);
    }

    /// Checks inline pauses and aliases; findings carry the id of the enclosing segment.
    fn inline(&mut self, id: &str, content: &[Inline]) {
        for i in content {
            match i {
                Inline::Text(_) => {}
                Inline::Em(e) => self.inline(id, &e.content),
                Inline::Verse(v) => self.inline(id, &v.content),
                Inline::Pronounce(p) => {
                    let at = At {
                        pos: p.pos,
                        element: "pronounce",
                        id,
                    };
                    if p.alias.is_empty() {
                        self.report(at, ErrorCode::EmptyContent, Some("as"));
                    }
                    if p.text.is_empty() {
                        self.report(at, ErrorCode::EmptyContent, None);
                    }
                }
                Inline::Pause(p) => {
                    let at = At {
                        pos: p.pos,
                        element: "pause",
                        id,
                    };
                    self.pause(at, p);
                }
            }
        }
    }
}
