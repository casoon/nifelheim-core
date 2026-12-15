//! Link between imported manuscripts (`nifelheim-project`) and ONML documents (ADR 0004).
//!
//! `nifelheim-project` knows blocks, hashes and ranges; `nifelheim-onml` knows elements. Only here
//! do they meet: [`segments`] turns a document into neutral segments, [`check_document`] runs
//! the text diff (CONV-02, VTEST-02) and [`draft_document`] derives a reproducible baseline
//! document with its sidecar source map from an import.

use nifelheim_domain::ProjectId;
use nifelheim_engine::Engine;
use nifelheim_onml as onml;
use nifelheim_onml::Document;
pub use nifelheim_project::{
    BibleError, BibleFinding, BibleFindingCode, Block, BlockDirection, BlockKind, Candidate,
    Chapter, Character, CharacterBible, CharacterRole, Direction, DirectionParams, DirectionPoint,
    DirectionSpan, Evidence, Finding, FindingCode, ImportFormat, MAX_ORIGINAL_BYTES, Manuscript,
    PointKind, Relation, Report, ReviewItem, RoleDecl, Segment, SegmentKind, SourceEntry,
    SourceMap, SpanKind, StyleDecl, SuggestOptions, import, read_bible, suggest_candidates,
    write_bible,
};

use crate::{Core, CoreError};

/// Source text and anchors of every text element of `doc`, in document order.
pub fn segments(doc: &Document) -> Vec<Segment> {
    let mut out = Vec::new();
    for chapter in &doc.chapters {
        collect(&chapter.blocks, &mut out);
    }
    out
}

fn collect(blocks: &[onml::Block], out: &mut Vec<Segment>) {
    for block in blocks {
        match block {
            onml::Block::Scene(s) => collect(&s.blocks, out),
            onml::Block::Heading(h) => out.push(Segment {
                element: h.id.clone(),
                kind: SegmentKind::Heading,
                src: h.src.clone(),
                text: inline_text(&h.content),
                skip_type: None,
            }),
            onml::Block::Say(s) => out.push(Segment {
                element: s.id.clone(),
                kind: SegmentKind::Say,
                src: s.src.clone(),
                text: inline_text(&s.content),
                skip_type: None,
            }),
            onml::Block::Skip(s) => out.push(Segment {
                element: s.id.clone(),
                kind: SegmentKind::Skip,
                src: s.src.clone(),
                text: s.text.clone(),
                skip_type: Some(s.kind.clone()),
            }),
            onml::Block::Direction(d) => out.push(Segment {
                element: d.id.clone(),
                kind: SegmentKind::Direction,
                src: d.src.clone(),
                text: d.text.clone(),
                skip_type: None,
            }),
            onml::Block::Pause(_) => {}
        }
    }
}

/// Spoken text of inline content: emphasis and verse are unwrapped, a pronunciation keeps the
/// original spelling, pauses carry no text.
fn inline_text(content: &[onml::Inline]) -> String {
    let mut out = String::new();
    push_inline(content, &mut out);
    out
}

fn push_inline(content: &[onml::Inline], out: &mut String) {
    for inline in content {
        match inline {
            onml::Inline::Text(t) => out.push_str(t),
            onml::Inline::Em(e) => push_inline(&e.content, out),
            onml::Inline::Pronounce(p) => out.push_str(&p.text),
            onml::Inline::Verse(v) => push_inline(&v.content, out),
            onml::Inline::Pause(_) => {}
        }
    }
}

/// Compares `doc` with the manuscript through the source map. Findings block the release;
/// review items list intentional omissions.
pub fn check_document(
    manuscript: &Manuscript,
    map: &SourceMap,
    doc: &Document,
) -> Result<Report, CoreError> {
    Ok(nifelheim_project::check(manuscript, map, &segments(doc))?)
}

#[derive(Debug, Clone)]
pub struct DraftOptions {
    /// Document title; default: the first chapter title.
    pub title: Option<String>,
    /// BCP 47 language of the manuscript.
    pub lang: String,
}

impl Default for DraftOptions {
    fn default() -> Self {
        Self {
            title: None,
            lang: "de-DE".into(),
        }
    }
}

/// Baseline ONML document of an import plus the source map that anchors it.
#[derive(Debug, Clone)]
pub struct Draft {
    pub document: Document,
    pub map: SourceMap,
}

/// The id of the element derived from `seed` (a function of the extraction and the block):
/// opaque, short and not in `taken` (ADR 0017). Deterministic: the same import
/// gives the same ids.
pub(crate) fn derived_id(seed: &str, taken: &dyn Fn(&str) -> bool) -> String {
    let mut n = 0u32;
    loop {
        let digest = nifelheim_project::sha256_hex(format!("{seed}:{n}").as_bytes());
        let bits = u32::from_str_radix(&digest[..8], 16).unwrap_or(0);
        let id = onml::id_from_bits(bits);
        if !taken(&id) {
            return id;
        }
        n += 1;
    }
}

/// One element for a block: `heading` for headings, `say` by `role` for everything else,
/// anchored with `src` and holding the block text.
pub(crate) fn element_for(block: &Block, text: String, id: String, role: &str) -> onml::Block {
    let pos = onml::Pos::default();
    let src = Some(block.id.clone());
    match block.kind {
        BlockKind::Heading { .. } => onml::Block::Heading(onml::Heading {
            id,
            speak: true,
            role: None,
            src,
            params: onml::Params::default(),
            content: vec![onml::Inline::Text(text)],
            pos,
        }),
        kind => {
            let inline = if kind == BlockKind::Verse {
                onml::Inline::Verse(onml::Verse {
                    content: vec![onml::Inline::Text(text)],
                    pos,
                })
            } else {
                onml::Inline::Text(text)
            };
            onml::Block::Say(onml::Say {
                id,
                role: role.into(),
                src,
                params: onml::Params::default(),
                content: vec![inline],
                pos,
            })
        }
    }
}

/// Derives a document without any interpretation: one chapter per source chapter, one element
/// per block (`heading` for headings, `say` by the `narrator` for everything else), each
/// anchored with `src` and mapped to the whole block. Element ids are opaque and derived from
/// the extraction hash and the block (`derived_id`); the result is a function of the
/// manuscript only.
pub fn draft_document(manuscript: &Manuscript, options: &DraftOptions) -> Draft {
    draft_document_with_direction(manuscript, options, &Direction::default())
}

/// [`draft_document`] with the direction an importer found next to the text (ADR 0019, stage
/// 2a): roles and styles are declared, a block with direction becomes a sequence of elements
/// (`say` by the role of its span, `skip`, `pause`, `direction`; `em`, `pronounce` and `verse`
/// inside the content), each text element anchored with `src` and mapped to its part of the
/// block. Whether a role or style is known is left to the ONML validator. Without direction
/// the result equals [`draft_document`]; the first element of a block keeps the id it would
/// have without direction.
pub fn draft_document_with_direction(
    manuscript: &Manuscript,
    options: &DraftOptions,
    direction: &Direction,
) -> Draft {
    let pos = onml::Pos::default();
    let mut map = SourceMap::new(&manuscript.extraction_sha256);
    let mut chapters = Vec::new();
    let mut taken: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    let by_block: std::collections::HashMap<&str, &BlockDirection> = direction
        .blocks
        .iter()
        .map(|b| (b.block.as_str(), b))
        .collect();
    for (ci, chapter) in manuscript.chapters.iter().enumerate() {
        let mut blocks = Vec::new();
        for block in manuscript
            .blocks
            .iter()
            .filter(|b| b.chapter as usize == ci)
        {
            let seed = format!("{}:{}", manuscript.extraction_sha256, block.id);
            if let Some(dir) = by_block.get(block.id.as_str()) {
                let mut ids = Ids {
                    seed,
                    next: 0,
                    taken: &mut taken,
                };
                blocks.extend(directed_elements(
                    manuscript, block, dir, &mut ids, &mut map,
                ));
                continue;
            }
            let id = derived_id(&seed, &|c| taken.contains(c));
            taken.insert(id.clone());
            map.push(&id, &block.id, 0, block.len());
            let text = manuscript.block_text(block).to_owned();
            blocks.push(element_for(block, text, id, "narrator"));
        }
        chapters.push(onml::Chapter {
            id: format!("c{:03}", ci + 1),
            title: chapter
                .title
                .clone()
                .unwrap_or_else(|| format!("Chapter {}", ci + 1)),
            style: None,
            blocks,
            pos,
        });
    }
    let title = options
        .title
        .clone()
        .or_else(|| chapters.first().map(|c| c.title.clone()))
        .unwrap_or_else(|| "Untitled".into());
    let document = Document {
        legacy: onml::LegacySource::default(),
        lang: options.lang.clone(),
        meta: onml::Meta {
            title,
            author: None,
            source: None,
            pos,
        },
        roles: declared_roles(direction),
        styles: direction
            .styles
            .iter()
            .map(|s| onml::StyleDef {
                id: s.id.clone(),
                description: s.description.clone(),
                extends: s.extends.clone(),
                pos,
            })
            .collect(),
        chapters,
        pos,
    };
    map.anchor_lines(manuscript);
    Draft { document, map }
}

/// The `narrator` (required by ONML, replaced by a declaration of the manuscript) and the
/// declared roles.
fn declared_roles(direction: &Direction) -> Vec<onml::Role> {
    let pos = onml::Pos::default();
    let mut roles = vec![onml::Role {
        id: "narrator".into(),
        name: "Narrator".into(),
        description: None,
        default_style: None,
        pos,
    }];
    let mut narrator_declared = false;
    for r in &direction.roles {
        let role = onml::Role {
            id: r.id.clone(),
            name: r.name.clone(),
            description: r.description.clone(),
            default_style: r.default_style.clone(),
            pos,
        };
        if role.id == "narrator" && !narrator_declared {
            narrator_declared = true;
            roles[0] = role;
        } else {
            roles.push(role);
        }
    }
    roles
}

impl<E: Engine + 'static> Core<E> {
    pub(crate) async fn project_root(
        &self,
        project: ProjectId,
    ) -> Result<std::path::PathBuf, CoreError> {
        Ok(self.open_project(project).await?.root)
    }

    /// Imports `bytes` as `format` into the project: archives the original unchanged, freezes
    /// the extracted text with its SHA-256 and stores the block table in `manuscript/`. A
    /// project holds one import; importing again is refused.
    pub async fn import_manuscript(
        &self,
        project: ProjectId,
        format: ImportFormat,
        bytes: Vec<u8>,
    ) -> Result<Manuscript, CoreError> {
        let root = self.project_root(project).await?;
        let manuscript = tokio::task::spawn_blocking(move || {
            let manuscript = import(format, &bytes)?;
            nifelheim_project::save_manuscript(&root, &manuscript, &bytes)?;
            Ok::<_, CoreError>(manuscript)
        })
        .await
        .map_err(|_| CoreError::InvalidInput("task"))??;
        tracing::info!(
            project_id = %project,
            blocks = manuscript.blocks.len(),
            chapters = manuscript.chapters.len(),
            "manuscript imported"
        );
        Ok(manuscript)
    }

    /// Loads the frozen manuscript of a project; the extraction hash is verified.
    pub async fn manuscript(&self, project: ProjectId) -> Result<Manuscript, CoreError> {
        let root = self.project_root(project).await?;
        tokio::task::spawn_blocking(move || nifelheim_project::load_manuscript(&root))
            .await
            .map_err(|_| CoreError::InvalidInput("task"))?
            .map_err(CoreError::from)
    }

    /// Re-hashes the archived original and compares it with the hash recorded at import.
    pub async fn verify_manuscript(&self, project: ProjectId) -> Result<(), CoreError> {
        let root = self.project_root(project).await?;
        tokio::task::spawn_blocking(move || {
            let m = nifelheim_project::load_manuscript(&root)?;
            nifelheim_project::verify_original(&root, &m)
        })
        .await
        .map_err(|_| CoreError::InvalidInput("task"))?
        .map_err(CoreError::from)
    }

    /// Stores the sidecar source map of the project's manuscript.
    pub async fn save_source_map(
        &self,
        project: ProjectId,
        map: SourceMap,
    ) -> Result<(), CoreError> {
        let root = self.project_root(project).await?;
        tokio::task::spawn_blocking(move || {
            let m = nifelheim_project::load_manuscript(&root)?;
            nifelheim_project::save_source_map(&root, &m, &map)
        })
        .await
        .map_err(|_| CoreError::InvalidInput("task"))?
        .map_err(CoreError::from)
    }

    pub async fn source_map(&self, project: ProjectId) -> Result<SourceMap, CoreError> {
        let root = self.project_root(project).await?;
        tokio::task::spawn_blocking(move || {
            let m = nifelheim_project::load_manuscript(&root)?;
            nifelheim_project::load_source_map(&root, &m)
        })
        .await
        .map_err(|_| CoreError::InvalidInput("task"))?
        .map_err(CoreError::from)
    }

    /// Character bible of the project, `None` before the first one was saved.
    pub async fn character_bible(
        &self,
        project: ProjectId,
    ) -> Result<Option<CharacterBible>, CoreError> {
        let root = self.project_root(project).await?;
        tokio::task::spawn_blocking(move || nifelheim_project::load_bible(&root))
            .await
            .map_err(|_| CoreError::InvalidInput("task"))?
            .map_err(CoreError::from)
    }

    /// Stores the character bible; it must belong to the project's extraction hash.
    pub async fn save_character_bible(
        &self,
        project: ProjectId,
        bible: CharacterBible,
    ) -> Result<(), CoreError> {
        let root = self.project_root(project).await?;
        tokio::task::spawn_blocking(move || {
            let m = nifelheim_project::load_manuscript(&root)?;
            nifelheim_project::save_bible(&root, &m, &bible)
        })
        .await
        .map_err(|_| CoreError::InvalidInput("task"))?
        .map_err(CoreError::from)
    }

    /// Text diff of `doc` against the project's manuscript and stored source map.
    pub async fn check_manuscript_document(
        &self,
        project: ProjectId,
        doc: Document,
    ) -> Result<Report, CoreError> {
        let root = self.project_root(project).await?;
        tokio::task::spawn_blocking(move || {
            let m = nifelheim_project::load_manuscript(&root)?;
            let map = nifelheim_project::load_source_map(&root, &m)?;
            check_document(&m, &map, &doc)
        })
        .await
        .map_err(|_| CoreError::InvalidInput("task"))?
    }
}

/// Element ids of one block: the first is the one the block has without direction.
struct Ids<'a> {
    seed: String,
    next: u32,
    taken: &'a mut std::collections::BTreeSet<String>,
}

impl Ids<'_> {
    fn fresh(&mut self) -> String {
        let seed = if self.next == 0 {
            self.seed.clone()
        } else {
            format!("{}:{}", self.seed, self.next)
        };
        self.next += 1;
        let id = derived_id(&seed, &|c| self.taken.contains(c));
        self.taken.insert(id.clone());
        id
    }
}

/// Part of a block that one element covers: `ctx` is the innermost `say` or `skip` span.
#[derive(Clone)]
struct Seg {
    ctx: Option<usize>,
    start: usize,
    end: usize,
    /// Pauses inside the content: `(position, ms)`.
    pauses: Vec<(usize, i64)>,
}

enum Item {
    Seg(Seg),
    Point(usize),
}

/// Parts of `0..n` by the innermost `say`/`skip` span (`spans`: index, start, end; outer span
/// first at the same start).
fn partition(n: usize, spans: &[(usize, usize, usize)]) -> Vec<(usize, usize, Option<usize>)> {
    let mut out = Vec::new();
    let mut stack: Vec<(usize, usize)> = Vec::new();
    let mut pos = 0usize;
    for &(idx, start, end) in spans {
        let start = start.min(n);
        while let Some(&(top, top_end)) = stack.last() {
            if top_end > start {
                break;
            }
            if pos < top_end {
                out.push((pos, top_end, Some(top)));
                pos = top_end;
            }
            stack.pop();
        }
        if pos < start {
            out.push((pos, start, stack.last().map(|s| s.0)));
            pos = start;
        }
        stack.push((idx, end.min(n).max(start)));
    }
    while let Some((top, top_end)) = stack.pop() {
        if pos < top_end {
            out.push((pos, top_end, Some(top)));
            pos = top_end;
        }
    }
    if pos < n {
        out.push((pos, n, None));
    }
    out
}

/// `[start, end)` without whitespace at both ends.
fn trimmed(chars: &[char], start: usize, end: usize) -> (usize, usize) {
    let mut s = start;
    let mut e = end;
    while s < e && chars[s].is_whitespace() {
        s += 1;
    }
    while e > s && chars[e - 1].is_whitespace() {
        e -= 1;
    }
    (s, e)
}

/// The elements of a block with direction (see [`draft_document_with_direction`]).
fn directed_elements(
    manuscript: &Manuscript,
    block: &Block,
    dir: &BlockDirection,
    ids: &mut Ids<'_>,
    map: &mut SourceMap,
) -> Vec<onml::Block> {
    let chars: Vec<char> = manuscript.block_text(block).chars().collect();
    let n = chars.len();
    let outer: Vec<(usize, usize, usize)> = dir
        .spans
        .iter()
        .enumerate()
        .filter(|(_, s)| matches!(s.kind, SpanKind::Say { .. } | SpanKind::Skip { .. }))
        .map(|(i, s)| (i, s.start, s.end))
        .collect();
    let mut items: Vec<Item> = Vec::new();
    let intervals: Vec<(usize, usize, Option<usize>)> = partition(n, &outer)
        .into_iter()
        .filter_map(|(s, e, c)| {
            let (s, e) = trimmed(&chars, s, e);
            (s < e).then_some((s, e, c))
        })
        .collect();
    let pts = &dir.points;
    let mut pi = 0usize;
    for (s, e, ctx) in intervals {
        while pi < pts.len() && pts[pi].at <= s {
            items.push(Item::Point(pi));
            pi += 1;
        }
        let skip = ctx.is_some_and(|c| matches!(dir.spans[c].kind, SpanKind::Skip { .. }));
        let mut from = s;
        let mut pauses: Vec<(usize, i64)> = Vec::new();
        let mut pending: Vec<usize> = Vec::new();
        while pi < pts.len() && pts[pi].at < e {
            let at = pts[pi].at;
            match (&pts[pi].kind, skip) {
                (PointKind::Pause { ms }, false) => {
                    pauses.push((at, *ms));
                    pending.push(pi);
                }
                _ => {
                    flush_seg(&chars, &mut items, ctx, from, at, &mut pauses, &mut pending);
                    items.push(Item::Point(pi));
                    from = at;
                }
            }
            pi += 1;
        }
        flush_seg(&chars, &mut items, ctx, from, e, &mut pauses, &mut pending);
    }
    while pi < pts.len() {
        items.push(Item::Point(pi));
        pi += 1;
    }

    let inline_spans: Vec<&DirectionSpan> = dir
        .spans
        .iter()
        .filter(|s| matches!(s.kind, SpanKind::Em { .. } | SpanKind::Pronounce { .. }))
        .collect();
    let pos = onml::Pos::default();
    let mut out = Vec::new();
    for item in items {
        match item {
            Item::Point(i) => match &pts[i].kind {
                PointKind::Pause { ms } => {
                    out.push(onml::Block::Pause(onml::Pause { ms: *ms, pos }))
                }
                PointKind::Direction { text } => {
                    out.push(onml::Block::Direction(onml::Direction {
                        id: ids.fresh(),
                        src: None,
                        text: text.clone(),
                        pos,
                    }))
                }
            },
            Item::Seg(seg) => {
                let ctx = seg.ctx.map(|c| &dir.spans[c].kind);
                let id = ids.fresh();
                map.push(&id, &block.id, seg.start, seg.end);
                let src = Some(block.id.clone());
                if let Some(SpanKind::Skip { kind, reason }) = ctx {
                    out.push(onml::Block::Skip(onml::Skip {
                        id,
                        kind: kind.clone(),
                        reason: reason.clone(),
                        src,
                        text: chars[seg.start..seg.end].iter().collect(),
                        pos,
                    }));
                    continue;
                }
                let (role, params) = match ctx {
                    Some(SpanKind::Say { role, params }) => (
                        role.clone(),
                        onml::Params {
                            style: params.style.clone(),
                            intensity: params.intensity,
                            rate: params.rate,
                            pitch: params.pitch,
                            gain: params.gain,
                        },
                    ),
                    _ => ("narrator".to_owned(), onml::Params::default()),
                };
                let mut content = {
                    let mut at = 0usize;
                    let mut pi = 0usize;
                    let clipped: Vec<DirectionSpan> = inline_spans
                        .iter()
                        .filter_map(|sp| {
                            let (a, b) = (sp.start.max(seg.start), sp.end.min(seg.end));
                            (a < b).then(|| DirectionSpan {
                                kind: sp.kind.clone(),
                                start: a,
                                end: b,
                            })
                        })
                        .collect();
                    inline_content(
                        &chars,
                        seg.start,
                        seg.end,
                        &clipped,
                        &mut at,
                        &seg.pauses,
                        &mut pi,
                    )
                };
                if block.kind == BlockKind::Verse {
                    content = vec![onml::Inline::Verse(onml::Verse { content, pos })];
                }
                if matches!(block.kind, BlockKind::Heading { .. }) {
                    out.push(onml::Block::Heading(onml::Heading {
                        id,
                        speak: true,
                        role: matches!(ctx, Some(SpanKind::Say { .. })).then_some(role),
                        src,
                        params,
                        content,
                        pos,
                    }));
                } else {
                    out.push(onml::Block::Say(onml::Say {
                        id,
                        role,
                        src,
                        params,
                        content,
                        pos,
                    }));
                }
            }
        }
    }
    out
}

/// Closes the part `[from, end)` of an element: trimmed; without text it is dropped and its
/// pauses become pauses between elements.
fn flush_seg(
    chars: &[char],
    items: &mut Vec<Item>,
    ctx: Option<usize>,
    from: usize,
    end: usize,
    pauses: &mut Vec<(usize, i64)>,
    pending: &mut Vec<usize>,
) {
    let (s, e) = trimmed(chars, from, end);
    if s < e {
        items.push(Item::Seg(Seg {
            ctx,
            start: s,
            end: e,
            pauses: std::mem::take(pauses),
        }));
        pending.clear();
    } else {
        pauses.clear();
        items.extend(pending.drain(..).map(Item::Point));
    }
}

fn text_chunk(chars: &[char], a: usize, b: usize, out: &mut Vec<onml::Inline>) {
    if a < b {
        out.push(onml::Inline::Text(chars[a..b].iter().collect()));
    }
}

/// Text of `[a, b)` with the pauses up to `b` (`pi`: next pause).
fn text_with_pauses(
    chars: &[char],
    a: usize,
    b: usize,
    pauses: &[(usize, i64)],
    pi: &mut usize,
    out: &mut Vec<onml::Inline>,
) {
    let mut cur = a;
    while *pi < pauses.len() && pauses[*pi].0 <= b {
        let (at, ms) = pauses[*pi];
        *pi += 1;
        let at = at.clamp(cur, b);
        text_chunk(chars, cur, at, out);
        out.push(onml::Inline::Pause(onml::Pause {
            ms,
            pos: onml::Pos::default(),
        }));
        cur = at;
    }
    text_chunk(chars, cur, b, out);
}

/// Inline content of `[lo, hi)`: text, `em`, `pronounce` and pauses. `spans` are clipped to the
/// element and ordered outer first; `idx` is the next span.
fn inline_content(
    chars: &[char],
    lo: usize,
    hi: usize,
    spans: &[DirectionSpan],
    idx: &mut usize,
    pauses: &[(usize, i64)],
    pi: &mut usize,
) -> Vec<onml::Inline> {
    let pos = onml::Pos::default();
    let mut out = Vec::new();
    let mut at = lo;
    while *idx < spans.len() && spans[*idx].start < hi {
        let sp = &spans[*idx];
        *idx += 1;
        let start = sp.start.max(at);
        let end = sp.end.min(hi);
        if start >= end {
            continue;
        }
        text_with_pauses(chars, at, start, pauses, pi, &mut out);
        match &sp.kind {
            SpanKind::Em { level } => {
                let content = inline_content(chars, start, end, spans, idx, pauses, pi);
                out.push(onml::Inline::Em(onml::Em {
                    level: onml::EmLevel::parse(level).unwrap_or(onml::EmLevel::Moderate),
                    content,
                    pos,
                }));
            }
            SpanKind::Pronounce { alias } => {
                // Nothing nests inside a pronunciation; pauses inside it follow it.
                while *idx < spans.len() && spans[*idx].start < end {
                    *idx += 1;
                }
                out.push(onml::Inline::Pronounce(onml::Pronounce {
                    alias: alias.clone(),
                    text: chars[start..end].iter().collect(),
                    pos,
                }));
            }
            SpanKind::Say { .. } | SpanKind::Skip { .. } => {}
        }
        at = end;
    }
    text_with_pauses(chars, at, hi, pauses, pi, &mut out);
    out
}
