//! SSML 1.1 export of the mappable subset (VAML-04) with a loss report.
//!
//! Mapped: spoken text, pauses (`break`), emphasis (`emphasis`), pronunciation aliases
//! (`sub`), rate, pitch and gain (`prosody`), language. Not mappable: roles, scenes, styles
//! and intensity, metadata, source references; unspoken elements are omitted. All of that is
//! listed in the [`LossReport`]. An SSML import is not provided: SSML cannot carry roles,
//! scenes or styles, so an import would not be a safe inverse.

use std::{collections::BTreeMap, fmt::Write as _};

use crate::{
    ast::*,
    json::Json,
    parse::is_valid_id,
    resolve::resolve_document,
    schema::{GAIN, INTENSITY, PITCH, RATE},
    write::{escape_attr, escape_text},
};

const SSML_NS: &str = "http://www.w3.org/2001/10/synthesis";

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum LossKind {
    /// Information that SSML cannot carry.
    Dropped,
    /// Carried only approximately.
    Approximated,
    /// Intentionally unspoken content that is not part of the SSML output.
    NotSpoken,
}

impl LossKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Dropped => "dropped",
            Self::Approximated => "approximated",
            Self::NotSpoken => "not_spoken",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LossEntry {
    pub code: &'static str,
    pub kind: LossKind,
    pub description: &'static str,
    pub count: usize,
    /// Ids of the affected elements (only valid ids).
    pub ids: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LossReport {
    pub entries: Vec<LossEntry>,
}

impl LossReport {
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn to_json(&self) -> Json {
        Json::arr(self.entries.iter().map(|e| {
            Json::obj([
                ("code", Json::str(e.code)),
                ("kind", Json::str(e.kind.as_str())),
                ("description", Json::str(e.description)),
                ("count", Json::from(e.count)),
                (
                    "ids",
                    Json::arr(e.ids.iter().map(|i| Json::str(i.as_str()))),
                ),
            ])
        }))
    }

    /// Human-readable report, one block per entry.
    pub fn to_text(&self) -> String {
        if self.entries.is_empty() {
            return "No information lost.\n".to_owned();
        }
        let mut s = String::new();
        for e in &self.entries {
            let _ = writeln!(
                s,
                "[{}] {}: {} ({} element{})",
                e.kind.as_str(),
                e.code,
                e.description,
                e.count,
                if e.count == 1 { "" } else { "s" }
            );
            if !e.ids.is_empty() {
                let _ = writeln!(s, "    ids: {}", e.ids.join(", "));
            }
        }
        s
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SsmlExport {
    pub ssml: String,
    pub report: LossReport,
}

#[derive(Default)]
struct Losses(BTreeMap<&'static str, (LossKind, &'static str, usize, Vec<String>)>);

impl Losses {
    fn add(&mut self, code: &'static str, kind: LossKind, description: &'static str, id: &str) {
        let e = self
            .0
            .entry(code)
            .or_insert((kind, description, 0, Vec::new()));
        e.2 += 1;
        if is_valid_id(id) {
            e.3.push(id.to_owned());
        }
    }

    fn finish(self) -> LossReport {
        LossReport {
            entries: self
                .0
                .into_iter()
                .map(|(code, (kind, description, count, ids))| LossEntry {
                    code,
                    kind,
                    description,
                    count,
                    ids,
                })
                .collect(),
        }
    }
}

/// Exports a valid document. Segment order and text are preserved.
pub fn to_ssml(doc: &Document) -> SsmlExport {
    let resolved = resolve_document(doc);
    let mut lost = Losses::default();
    let mut out = String::new();
    out.push_str("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n");
    let _ = write!(
        out,
        "<speak version=\"1.1\" xmlns=\"{SSML_NS}\" xml:lang=\""
    );
    escape_attr(&doc.lang, &mut out);
    out.push_str("\">\n");

    lost.add(
        "metadata_dropped",
        LossKind::Dropped,
        "title, author and source metadata",
        "",
    );
    for r in &doc.roles {
        lost.add(
            "role_definitions_dropped",
            LossKind::Dropped,
            "role names, descriptions and default styles",
            &r.id,
        );
    }
    for s in &doc.styles {
        lost.add(
            "style_definitions_dropped",
            LossKind::Dropped,
            "project-specific style profiles",
            &s.id,
        );
    }

    let mut cursor = resolved.iter();
    for c in &doc.chapters {
        lost.add(
            "chapter_title_dropped",
            LossKind::Dropped,
            "chapter titles and ids (chapters become paragraphs)",
            &c.id,
        );
        out.push_str("  <p>\n");
        blocks(&c.blocks, &mut cursor, &mut out, &mut lost);
        out.push_str("  </p>\n");
    }
    out.push_str("</speak>\n");
    SsmlExport {
        ssml: out,
        report: lost.finish(),
    }
}

fn blocks<'a>(
    items: &[Block],
    cursor: &mut impl Iterator<Item = &'a crate::resolve::ResolvedSegment>,
    out: &mut String,
    lost: &mut Losses,
) {
    for b in items {
        match b {
            Block::Scene(s) => {
                lost.add(
                    "scene_dropped",
                    LossKind::Dropped,
                    "scene containers and scene styles",
                    &s.id,
                );
                blocks(&s.blocks, cursor, out, lost);
            }
            Block::Heading(h) if h.speak => {
                if let Some(seg) = cursor.next() {
                    segment(seg, &h.id, h.src.is_some(), &h.content, out, lost);
                }
            }
            Block::Heading(h) => lost.add(
                "silent_heading_omitted",
                LossKind::NotSpoken,
                "headings with speak=\"false\"",
                &h.id,
            ),
            Block::Say(s) => {
                if let Some(seg) = cursor.next() {
                    segment(seg, &s.id, s.src.is_some(), &s.content, out, lost);
                }
            }
            Block::Skip(s) => lost.add(
                "skip_omitted",
                LossKind::NotSpoken,
                "skipped source text",
                &s.id,
            ),
            Block::Direction(d) => lost.add(
                "direction_omitted",
                LossKind::NotSpoken,
                "stage directions",
                &d.id,
            ),
            Block::Pause(p) => {
                let _ = writeln!(out, "    <break time=\"{}ms\"/>", p.ms);
            }
        }
    }
}

fn segment(
    seg: &crate::resolve::ResolvedSegment,
    id: &str,
    has_src: bool,
    content: &[Inline],
    out: &mut String,
    lost: &mut Losses,
) {
    let r = &seg.resolved;
    lost.add(
        "role_dropped",
        LossKind::Dropped,
        "speaker role of a segment (SSML has no voices without a casting)",
        id,
    );
    if r.style != crate::schema::DEFAULT_STYLE {
        lost.add(
            "style_dropped",
            LossKind::Dropped,
            "segment styles other than the default",
            id,
        );
    }
    if r.intensity != INTENSITY.default {
        lost.add(
            "intensity_dropped",
            LossKind::Dropped,
            "style intensity",
            id,
        );
    }
    if has_src {
        lost.add(
            "source_ref_dropped",
            LossKind::Dropped,
            "source references (src)",
            id,
        );
    }
    let mut prosody = String::new();
    if r.rate != RATE.default {
        let _ = write!(prosody, " rate=\"{}%\"", (r.rate * 100.0).round());
    }
    if r.pitch != PITCH.default {
        let _ = write!(prosody, " pitch=\"{:+}st\"", r.pitch);
    }
    if r.gain != GAIN.default {
        let _ = write!(prosody, " volume=\"{:+}dB\"", r.gain);
    }
    out.push_str("    <s>");
    if !prosody.is_empty() {
        let _ = write!(out, "<prosody{prosody}>");
    }
    inline(content, out, lost, id);
    if !prosody.is_empty() {
        out.push_str("</prosody>");
    }
    out.push_str("</s>\n");
}

fn inline(content: &[Inline], out: &mut String, lost: &mut Losses, id: &str) {
    for i in content {
        match i {
            Inline::Text(t) => escape_text(t, out),
            Inline::Em(e) => {
                let _ = write!(out, "<emphasis level=\"{}\">", e.level.as_str());
                inline(&e.content, out, lost, id);
                out.push_str("</emphasis>");
            }
            Inline::Pronounce(p) => {
                out.push_str("<sub alias=\"");
                escape_attr(&p.alias, out);
                out.push_str("\">");
                escape_text(&p.text, out);
                out.push_str("</sub>");
            }
            Inline::Verse(v) => {
                lost.add(
                    "verse_boundaries_approximated",
                    LossKind::Approximated,
                    "verse line boundaries are kept only as line breaks in the text",
                    id,
                );
                inline(&v.content, out, lost, id);
            }
            Inline::Pause(p) => {
                let _ = write!(out, "<break time=\"{}ms\"/>", p.ms);
            }
        }
    }
}
