//! Correcting the manuscript of a running production (ADR 0017).
//!
//! A new import of the same work is set against the frozen extraction the document is built
//! on. Changed blocks are mapped to the elements through `src` and the source map, the effect
//! is shown first (preview), and only an explicit adoption replaces text, in particular of
//! parts that are already approved. The source map then moves to the new extraction; the old
//! extraction stays in `manuscript/history/`.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use nifelheim_audiobook::{ProductionStore, SegmentStore};
use nifelheim_domain::ProjectId;
use nifelheim_engine::Engine;
use nifelheim_onml as onml;
use nifelheim_onml::Document;
use nifelheim_project::{
    BibleCarry, BlockDiff, BlockMatch, ImportFormat, Manuscript, SourceMap, carry_bible,
    diff_blocks, map_range, text_boundaries,
};
use serde::Serialize;

use crate::{
    Core, CoreError,
    manuscript::{check_document, derived_id, element_for, segments},
};

/// A part whose source text changed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ChangedPart {
    pub element: String,
    pub chapter: String,
    pub old_text: String,
    pub new_text: String,
    /// A released version exists: only an explicit adoption replaces this part.
    pub approved: bool,
    /// Adopting loses inline markup (emphasis, pronunciation, pauses) of the element: its
    /// passage is gone or changed beyond recognition. Markup around text that stays is kept.
    pub markup_dropped: bool,
    /// Markup nodes (emphasis, pronunciation, pauses, verse) that survive the adoption.
    pub markup_kept: usize,
    /// The element text already differed from its source before (edited by hand).
    pub edited_by_hand: bool,
    /// Length of the audio that becomes outdated, if the part was voiced.
    pub audio_ms: Option<u64>,
    /// Estimated length of the new voicing (see [`UpdatePreview::estimate_basis_chars`]).
    pub estimated_ms: Option<u64>,
}

/// A part whose source text is gone from the new extraction.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RemovedPart {
    pub element: String,
    pub chapter: String,
    pub old_text: String,
    pub approved: bool,
    pub audio_ms: Option<u64>,
}

/// A block of the new extraction no element covers yet.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AddedPart {
    /// Id of the element that will be created (opaque, fixed by the new extraction).
    pub element: String,
    pub block: String,
    pub text: String,
    /// The element starts a new chapter.
    pub new_chapter: bool,
    /// Estimated length of the voicing (see [`UpdatePreview::estimate_basis_chars`]).
    pub estimated_ms: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct UpdatePreview {
    pub old_extraction: String,
    pub new_extraction: String,
    pub changed: Vec<ChangedPart>,
    pub removed: Vec<RemovedPart>,
    pub added: Vec<AddedPart>,
    /// Elements whose text is unchanged but whose block got another id or position.
    pub renumbered: usize,
    pub unchanged: usize,
    /// Audio of the parts that become outdated; `None` if none of them was voiced.
    pub affected_audio_ms: Option<u64>,
    /// Released parts that change or vanish.
    pub approved_affected: Vec<String>,
    /// Estimated time to voice the changed and the added parts anew, from the speaking pace of
    /// the parts voiced so far; `None` if nothing is voiced yet (nothing is made up then).
    pub estimated_revoice_ms: Option<u64>,
    /// Characters of the voiced parts the pace is taken from; 0 means no estimate.
    pub estimate_basis_chars: u64,
    /// The block diff could not follow every region of the change and fell back to the common
    /// head and tail there: corrected blocks may show as removed and added.
    pub coarse_diff: bool,
    /// What happens to the evidence anchors of the character bible; `None` without a bible
    /// (or one that belongs to another extraction).
    pub bible: Option<BibleCarry>,
}

#[derive(Debug, Clone)]
pub struct UpdateOutcome {
    pub preview: UpdatePreview,
    /// The new extraction replaced the old one.
    pub applied: bool,
    /// Released parts that change or vanish and were not adopted: nothing was applied.
    pub refused: Vec<String>,
    /// The document with the adoption, to be saved by the caller.
    pub document: Option<Document>,
    /// Name of the history directory that keeps the old extraction.
    pub history: Option<String>,
    /// Findings of the text check of the new document against the new extraction.
    pub findings: usize,
    /// The character bible moved to the new extraction and was saved with it.
    pub bible_carried: bool,
}

enum Dec {
    Keep {
        block: String,
        start: usize,
        end: usize,
    },
    Changed {
        block: String,
        start: usize,
        end: usize,
        new_text: String,
    },
    Removed,
}

struct Elem {
    id: String,
    chapter: String,
}

fn walk(blocks: &[onml::Block], chapter: &str, out: &mut Vec<Elem>) {
    for b in blocks {
        let id = match b {
            onml::Block::Scene(s) => {
                walk(&s.blocks, chapter, out);
                continue;
            }
            onml::Block::Heading(h) => &h.id,
            onml::Block::Say(s) => &s.id,
            onml::Block::Skip(s) => &s.id,
            onml::Block::Direction(d) => &d.id,
            onml::Block::Pause(_) => continue,
        };
        out.push(Elem {
            id: id.clone(),
            chapter: chapter.to_owned(),
        });
    }
}

fn elements(doc: &Document) -> Vec<Elem> {
    let mut out = Vec::new();
    for c in &doc.chapters {
        walk(&c.blocks, &c.id, &mut out);
    }
    out
}

/// Number of markup nodes (everything but plain text) in `content`.
fn markup_count(content: &[onml::Inline]) -> usize {
    content
        .iter()
        .map(|i| match i {
            onml::Inline::Text(_) => 0,
            onml::Inline::Em(e) => 1 + markup_count(&e.content),
            onml::Inline::Pronounce(_) | onml::Inline::Pause(_) => 1,
            onml::Inline::Verse(v) => 1 + markup_count(&v.content),
        })
        .sum()
}

fn push_text(out: &mut Vec<onml::Inline>, s: &[char]) {
    if s.is_empty() {
        return;
    }
    let s: String = s.iter().collect();
    match out.last_mut() {
        Some(onml::Inline::Text(t)) => t.push_str(&s),
        _ => out.push(onml::Inline::Text(s)),
    }
}

fn reflow(
    items: &[onml::Inline],
    at: &mut usize,
    bounds: &[usize],
    new: &[char],
) -> Vec<onml::Inline> {
    let mut out = Vec::new();
    let take = |n: usize, at: &mut usize| {
        let (a, b) = (bounds[*at], bounds[*at + n]);
        *at += n;
        &new[a..b]
    };
    for item in items {
        match item {
            onml::Inline::Text(t) => push_text(&mut out, take(t.chars().count(), at)),
            onml::Inline::Pronounce(p) => {
                let now = take(p.text.chars().count(), at);
                if now.iter().copied().eq(p.text.chars()) {
                    out.push(item.clone());
                } else {
                    // The word itself changed: the alias no longer says anything.
                    push_text(&mut out, now);
                }
            }
            onml::Inline::Pause(_) => out.push(item.clone()),
            onml::Inline::Em(e) => {
                let content = reflow(&e.content, at, bounds, new);
                if !content.is_empty() {
                    let mut e = e.clone();
                    e.content = content;
                    out.push(onml::Inline::Em(e));
                }
            }
            onml::Inline::Verse(v) => {
                let content = reflow(&v.content, at, bounds, new);
                if !content.is_empty() {
                    let mut v = v.clone();
                    v.content = content;
                    out.push(onml::Inline::Verse(v));
                }
            }
        }
    }
    out
}

/// `content` with its text changed to `new_text`. Markup stays around the text that stays; text
/// is carried over by a character diff of the element's own text against the new text, so a
/// corrected word inside an emphasis keeps the emphasis and an untouched pronunciation keeps its
/// alias. Only markup whose passage is gone or rewritten is lost.
fn reflow_content(content: &[onml::Inline], new_text: &str) -> Vec<onml::Inline> {
    let old = onml::plain_text(content);
    let bounds = text_boundaries(&old, new_text);
    let new: Vec<char> = new_text.chars().collect();
    reflow(content, &mut 0, &bounds, &new)
}

fn content_of(doc_block: &onml::Block) -> Option<&Vec<onml::Inline>> {
    match doc_block {
        onml::Block::Heading(h) => Some(&h.content),
        onml::Block::Say(s) => Some(&s.content),
        _ => None,
    }
}

/// Applies `f` to every text element, scenes included.
fn each_mut(blocks: &mut [onml::Block], f: &mut dyn FnMut(&mut onml::Block)) {
    for b in blocks {
        if let onml::Block::Scene(s) = b {
            each_mut(&mut s.blocks, f);
        } else {
            f(b);
        }
    }
}

fn id_of(b: &onml::Block) -> Option<&str> {
    match b {
        onml::Block::Heading(h) => Some(&h.id),
        onml::Block::Say(s) => Some(&s.id),
        onml::Block::Skip(s) => Some(&s.id),
        onml::Block::Direction(d) => Some(&d.id),
        _ => None,
    }
}

fn set_src(b: &mut onml::Block, src: &str) {
    let slot = match b {
        onml::Block::Heading(h) => &mut h.src,
        onml::Block::Say(s) => &mut s.src,
        onml::Block::Skip(s) => &mut s.src,
        onml::Block::Direction(d) => &mut d.src,
        _ => return,
    };
    *slot = Some(src.to_owned());
}

fn remove_ids(blocks: &mut Vec<onml::Block>, gone: &BTreeSet<String>) {
    blocks.retain(|b| id_of(b).is_none_or(|id| !gone.contains(id)));
    for b in blocks.iter_mut() {
        if let onml::Block::Scene(s) = b {
            remove_ids(&mut s.blocks, gone);
        }
    }
}

/// Inserts `new` right after the element `anchor`; `false` if there is no such element.
fn insert_after(
    blocks: &mut Vec<onml::Block>,
    anchor: &str,
    new: &mut Option<onml::Block>,
) -> bool {
    if let Some(i) = blocks.iter().position(|b| id_of(b) == Some(anchor)) {
        blocks.insert(i + 1, new.take().expect("block"));
        return true;
    }
    for b in blocks.iter_mut() {
        if let onml::Block::Scene(s) = b
            && insert_after(&mut s.blocks, anchor, new)
        {
            return true;
        }
    }
    false
}

/// Everything the preview and the adoption need, derived from the two extractions, the map and
/// the document alone.
struct Plan {
    preview: UpdatePreview,
    decisions: BTreeMap<String, Dec>,
    /// New blocks that get an element, in order: (new block index, element id, new chapter).
    added: Vec<(usize, String, bool)>,
    diff: BlockDiff,
}

#[allow(clippy::too_many_arguments)]
fn plan_update(
    old: &Manuscript,
    new: &Manuscript,
    map: &SourceMap,
    doc: &Document,
    approved: &BTreeSet<String>,
    audio_ms: &BTreeMap<String, u64>,
    taken_extra: &BTreeSet<String>,
) -> Plan {
    let diff = diff_blocks(old, new);
    let entries: HashMap<&str, &nifelheim_project::SourceEntry> = map
        .entries
        .iter()
        .map(|e| (e.element.as_str(), e))
        .collect();
    let texts: HashMap<String, String> = segments(doc)
        .into_iter()
        .map(|s| (s.element, s.text))
        .collect();
    let blocks_by_id: HashMap<String, &onml::Block> = {
        let mut m = HashMap::new();
        fn collect<'a>(b: &'a [onml::Block], m: &mut HashMap<String, &'a onml::Block>) {
            for x in b {
                match x {
                    onml::Block::Scene(s) => collect(&s.blocks, m),
                    _ => {
                        if let Some(id) = id_of(x) {
                            m.insert(id.to_owned(), x);
                        }
                    }
                }
            }
        }
        for c in &doc.chapters {
            collect(&c.blocks, &mut m);
        }
        m
    };
    let mut decisions = BTreeMap::new();
    let mut changed = Vec::new();
    let mut removed = Vec::new();
    let (mut renumbered, mut unchanged) = (0usize, 0usize);
    let mut last_end: HashMap<usize, usize> = HashMap::new();
    let ms = |id: &str| audio_ms.get(id).copied();
    for el in elements(doc) {
        let Some(entry) = entries.get(el.id.as_str()) else {
            continue;
        };
        let Some(idx) = old.block_index(&entry.block) else {
            continue;
        };
        let old_block = &old.blocks[idx];
        let old_text = old
            .slice(old_block, entry.start, entry.end)
            .unwrap_or_default()
            .to_owned();
        let dec = match diff.old[idx] {
            BlockMatch::Same(j) => {
                let nb = &new.blocks[j];
                if nb.id == entry.block {
                    unchanged += 1;
                } else {
                    renumbered += 1;
                }
                Dec::Keep {
                    block: nb.id.clone(),
                    start: entry.start,
                    end: entry.end,
                }
            }
            BlockMatch::Changed(j) => {
                let nb = &new.blocks[j];
                let floor = last_end.get(&idx).copied().unwrap_or(0);
                let mapped = map_range(
                    old.block_text(old_block),
                    new.block_text(nb),
                    entry.start,
                    entry.end,
                )
                .map(|(s, e)| (s.max(floor), e))
                .filter(|(s, e)| s < e);
                match mapped {
                    None => Dec::Removed,
                    Some((s, e)) => {
                        last_end.insert(idx, e);
                        let new_text = new.slice(nb, s, e).unwrap_or_default().to_owned();
                        if new_text == old_text {
                            renumbered += 1;
                            Dec::Keep {
                                block: nb.id.clone(),
                                start: s,
                                end: e,
                            }
                        } else {
                            Dec::Changed {
                                block: nb.id.clone(),
                                start: s,
                                end: e,
                                new_text,
                            }
                        }
                    }
                }
            }
            BlockMatch::Removed => Dec::Removed,
        };
        match &dec {
            Dec::Changed { new_text, .. } => {
                let blk = blocks_by_id.get(&el.id);
                let (before, after) = blk.and_then(|b| content_of(b)).map_or((0, 0), |c| {
                    (markup_count(c), markup_count(&reflow_content(c, new_text)))
                });
                changed.push(ChangedPart {
                    element: el.id.clone(),
                    chapter: el.chapter.clone(),
                    old_text: old_text.clone(),
                    new_text: new_text.clone(),
                    approved: approved.contains(&el.id),
                    markup_dropped: after < before,
                    markup_kept: after,
                    edited_by_hand: texts.get(&el.id).is_some_and(|t| *t != old_text),
                    audio_ms: ms(&el.id),
                    estimated_ms: None,
                });
            }
            Dec::Removed => removed.push(RemovedPart {
                element: el.id.clone(),
                chapter: el.chapter.clone(),
                old_text: old_text.clone(),
                approved: approved.contains(&el.id),
                audio_ms: ms(&el.id),
            }),
            Dec::Keep { .. } => {}
        }
        decisions.insert(el.id, dec);
    }
    // New blocks nothing maps to: those no element covers (a block that is only partly
    // covered by an element is left to the text check).
    let mut taken: BTreeSet<String> = onml::all_ids(doc);
    taken.extend(taken_extra.iter().cloned());
    let chapter_starts: BTreeSet<usize> = new.chapters.iter().map(|c| c.first_block).collect();
    let mut added = Vec::new();
    let mut parts = Vec::new();
    for &j in &diff.added {
        let b = &new.blocks[j];
        let seed = format!("{}:{}", new.extraction_sha256, b.id);
        let id = derived_id(&seed, &|c| taken.contains(c));
        taken.insert(id.clone());
        let new_chapter = chapter_starts.contains(&j)
            && matches!(b.kind, nifelheim_project::BlockKind::Heading { .. });
        parts.push(AddedPart {
            element: id.clone(),
            block: b.id.clone(),
            text: new.block_text(b).to_owned(),
            new_chapter,
            estimated_ms: None,
        });
        added.push((j, id, new_chapter));
    }
    // Pace of what is voiced: its audio over the characters of its current text.
    let voiced_chars: u64 = audio_ms
        .keys()
        .filter_map(|id| texts.get(id))
        .map(|t| t.chars().count() as u64)
        .sum();
    let voiced_ms: u64 = audio_ms.values().sum();
    let estimate = |text: &str| {
        (voiced_chars > 0 && voiced_ms > 0).then(|| {
            (u128::from(voiced_ms) * text.chars().count() as u128 / u128::from(voiced_chars)) as u64
        })
    };
    for c in &mut changed {
        c.estimated_ms = estimate(&c.new_text);
    }
    for a in &mut parts {
        a.estimated_ms = estimate(&a.text);
    }
    let revoice: Vec<u64> = changed
        .iter()
        .filter_map(|c| c.estimated_ms)
        .chain(parts.iter().filter_map(|a| a.estimated_ms))
        .collect();
    let affected: Vec<u64> = changed
        .iter()
        .filter_map(|c| c.audio_ms)
        .chain(removed.iter().filter_map(|r| r.audio_ms))
        .collect();
    let approved_affected = changed
        .iter()
        .filter(|c| c.approved)
        .map(|c| c.element.clone())
        .chain(
            removed
                .iter()
                .filter(|r| r.approved)
                .map(|r| r.element.clone()),
        )
        .collect();
    Plan {
        preview: UpdatePreview {
            old_extraction: old.extraction_sha256.clone(),
            new_extraction: new.extraction_sha256.clone(),
            changed,
            removed,
            added: parts,
            renumbered,
            unchanged,
            affected_audio_ms: (!affected.is_empty()).then(|| affected.iter().sum()),
            approved_affected,
            estimated_revoice_ms: (voiced_chars > 0 && voiced_ms > 0).then(|| revoice.iter().sum()),
            estimate_basis_chars: if voiced_ms > 0 { voiced_chars } else { 0 },
            coarse_diff: diff.coarse,
            bible: None,
        },
        decisions,
        added,
        diff,
    }
}

/// The document and source map with `adopt` applied (and the new blocks inserted).
fn build(
    plan: &Plan,
    new: &Manuscript,
    doc: &Document,
    adopt: &BTreeSet<String>,
) -> (Document, SourceMap) {
    let mut out = doc.clone();
    let mut gone: BTreeSet<String> = BTreeSet::new();
    for c in &mut out.chapters {
        each_mut(&mut c.blocks, &mut |b| {
            let Some(id) = id_of(b).map(str::to_owned) else {
                return;
            };
            match plan.decisions.get(&id) {
                Some(Dec::Keep { block, .. }) => set_src(b, block),
                Some(Dec::Changed {
                    block, new_text, ..
                }) => {
                    set_src(b, block);
                    if adopt.contains(&id) {
                        match b {
                            onml::Block::Heading(h) => {
                                h.content = reflow_content(&h.content, new_text)
                            }
                            onml::Block::Say(s) => s.content = reflow_content(&s.content, new_text),
                            onml::Block::Skip(s) => s.text.clone_from(new_text),
                            onml::Block::Direction(d) => d.text.clone_from(new_text),
                            _ => {}
                        }
                    }
                }
                Some(Dec::Removed) if adopt.contains(&id) => {
                    gone.insert(id);
                }
                _ => {}
            }
        });
        remove_ids(&mut c.blocks, &gone);
    }
    // A chapter that lost all its elements through the adoption goes with them.
    out.chapters.retain(|c| {
        !c.blocks.is_empty()
            || doc
                .chapters
                .iter()
                .any(|d| d.id == c.id && d.blocks.is_empty())
    });

    // New elements: after the nearest earlier block that has an element.
    // The last element in document order per block.
    let order: HashMap<String, usize> = elements(&out)
        .into_iter()
        .enumerate()
        .map(|(i, e)| (e.id, i))
        .collect();
    let mut last: BTreeMap<usize, (usize, String)> = BTreeMap::new();
    for (id, d) in &plan.decisions {
        let (Dec::Keep { block, .. } | Dec::Changed { block, .. }) = d else {
            continue;
        };
        let (Some(j), Some(pos)) = (new.block_index(block), order.get(id)) else {
            continue;
        };
        if last.get(&j).is_none_or(|(p, _)| pos > p) {
            last.insert(j, (*pos, id.clone()));
        }
    }
    let role = if out.roles.iter().any(|r| r.id == "narrator") {
        "narrator".to_owned()
    } else {
        out.roles
            .first()
            .map_or_else(|| "narrator".into(), |r| r.id.clone())
    };
    let mut chapter_ids: BTreeSet<String> = out.chapters.iter().map(|c| c.id.clone()).collect();
    let mut new_entries: Vec<(String, String, usize)> = Vec::new();
    for (j, id, new_chapter) in &plan.added {
        let block = &new.blocks[*j];
        let text = new.block_text(block).to_owned();
        let element = element_for(block, text, id.clone(), &role);
        let anchor = last.range(..*j).next_back().map(|(_, (_, a))| a.clone());
        let mut slot = Some(element);
        let mut inserted = false;
        if let Some(anchor) = &anchor {
            // A heading that starts a chapter after the last element of a chapter opens one.
            let tail = out
                .chapters
                .iter()
                .position(|c| elements_last(&c.blocks).as_deref() == Some(anchor.as_str()));
            if *new_chapter && let Some(ci) = tail {
                let cid = derived_id(
                    &format!("{}:chapter:{}", new.extraction_sha256, block.id),
                    &|c| chapter_ids.contains(&format!("c{}", &c[1..])),
                );
                let cid = format!("c{}", &cid[1..]);
                chapter_ids.insert(cid.clone());
                let title = new.block_text(block).to_owned();
                out.chapters.insert(
                    ci + 1,
                    onml::Chapter {
                        id: cid,
                        title,
                        style: None,
                        blocks: vec![slot.take().expect("block")],
                        pos: onml::Pos::default(),
                    },
                );
                inserted = true;
            } else {
                for c in &mut out.chapters {
                    if insert_after(&mut c.blocks, anchor, &mut slot) {
                        inserted = true;
                        break;
                    }
                }
            }
        }
        if !inserted {
            // Nothing before it: the start of the document.
            let block_el = slot.take().expect("block");
            match out.chapters.first_mut() {
                Some(c) if !*new_chapter => c.blocks.insert(0, block_el),
                _ => {
                    let cid = derived_id(
                        &format!("{}:chapter:{}", new.extraction_sha256, block.id),
                        &|c| chapter_ids.contains(&format!("c{}", &c[1..])),
                    );
                    let cid = format!("c{}", &cid[1..]);
                    chapter_ids.insert(cid.clone());
                    out.chapters.insert(
                        0,
                        onml::Chapter {
                            id: cid,
                            title: new.block_text(block).to_owned(),
                            style: None,
                            blocks: vec![block_el],
                            pos: onml::Pos::default(),
                        },
                    );
                }
            }
        }
        last.insert(*j, (usize::MAX, id.clone()));
        new_entries.push((id.clone(), block.id.clone(), block.len()));
    }

    let mut map = SourceMap::new(&new.extraction_sha256);
    let added: HashMap<&str, (&str, usize)> = new_entries
        .iter()
        .map(|(e, b, l)| (e.as_str(), (b.as_str(), *l)))
        .collect();
    for el in elements(&out) {
        match plan.decisions.get(&el.id) {
            Some(Dec::Keep { block, start, end })
            | Some(Dec::Changed {
                block, start, end, ..
            }) => {
                map.push(&el.id, block, *start, *end);
            }
            Some(Dec::Removed) => {}
            None => {
                if let Some((b, len)) = added.get(el.id.as_str()) {
                    map.push(&el.id, b, 0, *len);
                }
            }
        }
    }
    map.anchor_lines(new);
    (out, map)
}

fn elements_last(blocks: &[onml::Block]) -> Option<String> {
    let mut out = Vec::new();
    walk(blocks, "", &mut out);
    out.pop().map(|e| e.id)
}

impl<E: Engine + 'static> Core<E> {
    /// Sets a new import of the work (`bytes` as `format`) against the extraction `doc` is built
    /// on. With `adopt: None` nothing changes: the result is the preview. With `adopt: Some(ids)`
    /// the corrections are applied: changed text of parts that are not released is replaced,
    /// released parts only if listed, new blocks get new elements, and the source map moves to
    /// the new extraction. Released parts that change and are not listed refuse the whole
    /// application ([`UpdateOutcome::refused`]).
    pub async fn manuscript_update(
        &self,
        project: ProjectId,
        doc: &Document,
        format: ImportFormat,
        bytes: Vec<u8>,
        adopt: Option<BTreeSet<String>>,
        actor: &crate::locks::Actor,
    ) -> Result<UpdateOutcome, CoreError> {
        let root = self.project_root(project).await?;
        let by_human = actor.is_human();
        let doc = doc.clone();
        let outcome = tokio::task::spawn_blocking(move || {
            let old = nifelheim_project::load_manuscript(&root)?;
            let map = nifelheim_project::load_source_map(&root, &old)?;
            let new = nifelheim_project::import(format, &bytes)?;
            let store = SegmentStore::open(&root)?;
            let mut production = ProductionStore::open(&root)?;
            let mut approved = BTreeSet::new();
            let mut audio = BTreeMap::new();
            let mut taken_extra: BTreeSet<String> =
                store.segments().map(|(id, _)| id.clone()).collect();
            taken_extra.extend(production.seen_ids().iter().cloned());
            for el in elements(&doc) {
                let Some(rec) = store.record(&el.id) else {
                    continue;
                };
                if rec
                    .versions
                    .iter()
                    .any(|v| v.state == nifelheim_audiobook::ReleaseState::Approved)
                {
                    approved.insert(el.id.clone());
                }
                if let Some(v) = rec.selected_version()
                    && v.sample_rate > 0
                {
                    audio.insert(el.id.clone(), v.frames * 1000 / u64::from(v.sample_rate));
                }
            }
            let mut plan = plan_update(&old, &new, &map, &doc, &approved, &audio, &taken_extra);
            let carried = nifelheim_project::load_bible(&root)?
                .and_then(|b| carry_bible(&old, &new, &plan.diff, &b));
            plan.preview.bible = carried.as_ref().map(|(_, c)| c.clone());
            let mut outcome = UpdateOutcome {
                preview: plan.preview.clone(),
                applied: false,
                refused: Vec::new(),
                document: None,
                history: None,
                findings: 0,
                bible_carried: false,
            };
            let Some(adopt) = adopt else {
                return Ok::<_, CoreError>(outcome);
            };
            if old.extraction_sha256 == new.extraction_sha256 {
                return Ok(outcome);
            }
            // An agent never takes over released parts (ADR 0021): that stays with a person.
            if !by_human && adopt.iter().any(|id| approved.contains(id)) {
                return Err(CoreError::HumanRequired("adopt"));
            }
            outcome.refused = plan
                .preview
                .approved_affected
                .iter()
                .filter(|id| !adopt.contains(*id))
                .cloned()
                .collect();
            if !outcome.refused.is_empty() {
                return Ok(outcome);
            }
            // Parts that are not released are replaced without being asked; released ones only
            // if listed.
            let mut effective = adopt.clone();
            effective.extend(
                plan.preview
                    .changed
                    .iter()
                    .filter(|c| !c.approved)
                    .map(|c| c.element.clone())
                    .chain(
                        plan.preview
                            .removed
                            .iter()
                            .filter(|r| !r.approved)
                            .map(|r| r.element.clone()),
                    ),
            );
            let (new_doc, new_map) = build(&plan, &new, &doc, &effective);
            outcome.findings = check_document(&new, &new_map, &new_doc)?.findings.len();
            let history =
                nifelheim_project::replace_manuscript(&root, &old, &new, &bytes, &new_map)?;
            if let Some((bible, _)) = &carried {
                nifelheim_project::save_bible(&root, &new, bible)?;
                outcome.bible_carried = true;
            }
            production.remember_ids(plan.added.iter().map(|(_, id, _)| id.as_str()))?;
            outcome.applied = true;
            outcome.document = Some(new_doc);
            outcome.history = Some(history);
            Ok(outcome)
        })
        .await
        .map_err(|_| CoreError::InvalidInput("task"))??;
        tracing::info!(
            project_id = %project,
            applied = outcome.applied,
            changed = outcome.preview.changed.len(),
            removed = outcome.preview.removed.len(),
            added = outcome.preview.added.len(),
            "manuscript update"
        );
        Ok(outcome)
    }
}
