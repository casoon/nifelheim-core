//! Correcting a manuscript: the block diff between the frozen extraction a
//! project is built on and a new import, the mapping of ranges through a changed block, and the
//! archive step that replaces the extraction. Pure and deterministic; the ONML side lives in
//! `nifelheim-core`.

use std::{collections::HashMap, path::Path};

use crate::{
    bible::{CharacterBible, Evidence},
    error::ProjectError,
    fsutil::write_atomic,
    manuscript::Manuscript,
    sourcemap::SourceMap,
    store::{
        BIBLE_FILE, EXTRACTED_FILE, MANUSCRIPT_DIR, MANUSCRIPT_INDEX, SOURCE_MAP_FILE,
        write_manuscript_files,
    },
    text::sha256_hex,
};

/// Largest edit distance the diff follows; beyond it the diff falls back to a coarser one.
const MAX_EDITS: usize = 4_000;
/// A removed and an added block count as the same block, corrected, from this similarity.
const SIMILAR: f64 = 0.55;
/// How many new blocks ahead a removed block is compared with (a corrected block stays near
/// its place; the comparison is quadratic otherwise). Reaching past it counts as coarse.
const SEARCH_WINDOW: usize = 256;

/// Longest common subsequence of `a` and `b` as index pairs (Myers). `None` if more than
/// `max_edits` edits are needed.
pub(crate) fn lcs<T: Eq>(a: &[T], b: &[T], max_edits: usize) -> Option<Vec<(usize, usize)>> {
    let (n, m) = (a.len(), b.len());
    let max = (n + m).min(max_edits);
    let off = max + 1;
    let mut v = vec![0usize; 2 * max + 3];
    let mut trace: Vec<Vec<usize>> = Vec::new();
    let mut found = None;
    'outer: for d in 0..=max {
        // Only the part of `v` this step can read: indices off-d-1 ..= off+d+1.
        trace.push(v[off - d - 1..=off + d + 1].to_vec());
        let d_i = d as isize;
        let mut k = -d_i;
        while k <= d_i {
            let idx = (k + off as isize) as usize;
            let mut x = if k == -d_i || (k != d_i && v[idx - 1] < v[idx + 1]) {
                v[idx + 1]
            } else {
                v[idx - 1] + 1
            };
            let mut y = (x as isize - k) as usize;
            while x < n && y < m && a[x] == b[y] {
                x += 1;
                y += 1;
            }
            v[idx] = x;
            if x >= n && y >= m {
                found = Some(d);
                break 'outer;
            }
            k += 2;
        }
    }
    let d_end = found?;
    // Walk back through the trace collecting the diagonal runs.
    let mut pairs = Vec::new();
    let (mut x, mut y) = (n, m);
    for d in (0..=d_end).rev() {
        let v = &trace[d];
        let k = x as isize - y as isize;
        let d_i = d as isize;
        let idx = |k: isize| (k + off as isize) as usize - (off - d - 1);
        let prev_k = if k == -d_i || (k != d_i && v[idx(k - 1)] < v[idx(k + 1)]) {
            k + 1
        } else {
            k - 1
        };
        let (px, py) = if d == 0 {
            (0, 0)
        } else {
            let px = v[idx(prev_k)];
            (px, (px as isize - prev_k) as usize)
        };
        // The diagonal part after the edit step.
        let (sx, sy) = if d == 0 {
            (0, 0)
        } else if prev_k == k + 1 {
            (px, py + 1)
        } else {
            (px + 1, py)
        };
        while x > sx && y > sy {
            x -= 1;
            y -= 1;
            pairs.push((x, y));
        }
        x = px;
        y = py;
    }
    pairs.reverse();
    Some(pairs)
}

/// Common head and tail of two sequences, the coarsest alignment there is.
fn head_tail<T: Eq>(a: &[T], b: &[T]) -> Vec<(usize, usize)> {
    let head = a.iter().zip(b).take_while(|(x, y)| x == y).count();
    let tail = a[head..]
        .iter()
        .rev()
        .zip(b[head..].iter().rev())
        .take_while(|(x, y)| x == y)
        .count();
    (0..head)
        .map(|i| (i, i))
        .chain((0..tail).map(|i| (a.len() - tail + i, b.len() - tail + i)))
        .collect()
}

/// Longest increasing subsequence of `seq` (strictly), as indices into `seq`.
fn increasing(seq: &[usize]) -> Vec<usize> {
    let mut tails: Vec<usize> = Vec::new();
    let mut prev: Vec<Option<usize>> = vec![None; seq.len()];
    for (i, &v) in seq.iter().enumerate() {
        let pos = tails.partition_point(|&t| seq[t] < v);
        prev[i] = pos.checked_sub(1).map(|p| tails[p]);
        if pos == tails.len() {
            tails.push(i);
        } else {
            tails[pos] = i;
        }
    }
    let mut out = Vec::new();
    let mut cur = tails.last().copied();
    while let Some(i) = cur {
        out.push(i);
        cur = prev[i];
    }
    out.reverse();
    out
}

/// Like [`lcs`], but without giving up on large changes: past `max_edits` the sequences are
/// split at the elements that occur exactly once in both (patience diff, longest increasing
/// run of them) and every gap is aligned on its own. Only a gap that has no such anchor and is
/// still too different falls back to common head and tail; then the second value is `true`
/// (a coarse result, to be reported).
pub(crate) fn lcs_robust<T: Eq + std::hash::Hash>(
    a: &[T],
    b: &[T],
    max_edits: usize,
) -> (Vec<(usize, usize)>, bool) {
    let head = a.iter().zip(b).take_while(|(x, y)| x == y).count();
    let tail = a[head..]
        .iter()
        .rev()
        .zip(b[head..].iter().rev())
        .take_while(|(x, y)| x == y)
        .count();
    let (ai, bi) = (&a[head..a.len() - tail], &b[head..b.len() - tail]);
    let (mid, coarse) = if ai.is_empty() || bi.is_empty() {
        (Vec::new(), false)
    } else if let Some(p) = lcs(ai, bi, max_edits) {
        (p, false)
    } else {
        patience(ai, bi, max_edits)
    };
    let pairs = (0..head)
        .map(|i| (i, i))
        .chain(mid.into_iter().map(|(i, j)| (i + head, j + head)))
        .chain((0..tail).map(|i| (a.len() - tail + i, b.len() - tail + i)))
        .collect();
    (pairs, coarse)
}

fn patience<T: Eq + std::hash::Hash>(
    a: &[T],
    b: &[T],
    max_edits: usize,
) -> (Vec<(usize, usize)>, bool) {
    let mut count_a: HashMap<&T, (usize, usize)> = HashMap::new();
    for (i, x) in a.iter().enumerate() {
        let e = count_a.entry(x).or_insert((0, i));
        e.0 += 1;
    }
    let mut count_b: HashMap<&T, (usize, usize)> = HashMap::new();
    for (j, x) in b.iter().enumerate() {
        let e = count_b.entry(x).or_insert((0, j));
        e.0 += 1;
    }
    let mut anchors: Vec<(usize, usize)> = count_a
        .iter()
        .filter(|(_, (n, _))| *n == 1)
        .filter_map(|(x, (_, i))| match count_b.get(x) {
            Some((1, j)) => Some((*i, *j)),
            _ => None,
        })
        .collect();
    anchors.sort_unstable();
    let js: Vec<usize> = anchors.iter().map(|&(_, j)| j).collect();
    let anchors: Vec<(usize, usize)> = increasing(&js).into_iter().map(|k| anchors[k]).collect();
    if anchors.is_empty() {
        return (head_tail(a, b), true);
    }
    let mut out = Vec::new();
    let mut coarse = false;
    let (mut pa, mut pb) = (0usize, 0usize);
    for &(i, j) in anchors.iter().chain(std::iter::once(&(a.len(), b.len()))) {
        let (sa, sb) = (&a[pa..i], &b[pb..j]);
        let (pairs, c) = lcs_robust(sa, sb, max_edits);
        coarse |= c;
        out.extend(pairs.into_iter().map(|(x, y)| (x + pa, y + pb)));
        if i < a.len() {
            out.push((i, j));
        }
        pa = i + 1;
        pb = j + 1;
    }
    (out, coarse)
}

/// What became of a block of the old extraction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BlockMatch {
    /// Same text; the index is the block in the new extraction.
    Same(usize),
    /// Corrected: the text differs but it is the same block.
    Changed(usize),
    Removed,
}

/// The blocks of two extractions set against each other.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlockDiff {
    /// Per old block.
    pub old: Vec<BlockMatch>,
    /// New blocks that no old block maps to, in order.
    pub added: Vec<usize>,
    /// Part of the alignment is only the common head and tail of a region too different to
    /// follow: blocks in it may be reported as removed and added instead of corrected.
    pub coarse: bool,
}

fn words(s: &str) -> HashMap<&str, u32> {
    let mut m = HashMap::new();
    for w in s.split_whitespace() {
        *m.entry(w).or_insert(0) += 1;
    }
    m
}

/// Dice coefficient of the word multisets; 1.0 for identical text.
fn similarity(a: &str, b: &str) -> f64 {
    let (wa, wb) = (words(a), words(b));
    let (na, nb): (u32, u32) = (wa.values().sum(), wb.values().sum());
    if na + nb == 0 {
        return 1.0;
    }
    let common: u32 = wa
        .iter()
        .map(|(w, c)| (*c).min(wb.get(w).copied().unwrap_or(0)))
        .sum();
    f64::from(2 * common) / f64::from(na + nb)
}

/// Sets the blocks of `old` against those of `new`: unchanged blocks by exact text, corrected
/// blocks by similarity between two unchanged ones, the rest removed or added.
pub fn diff_blocks(old: &Manuscript, new: &Manuscript) -> BlockDiff {
    let a: Vec<&str> = old.blocks.iter().map(|b| old.block_text(b)).collect();
    let b: Vec<&str> = new.blocks.iter().map(|b| new.block_text(b)).collect();
    let mut matches = vec![BlockMatch::Removed; a.len()];
    let mut taken = vec![false; b.len()];
    let (pairs, mut coarse) = lcs_robust(&a, &b, MAX_EDITS);
    for &(i, j) in &pairs {
        matches[i] = BlockMatch::Same(j);
        taken[j] = true;
    }
    // Between two unchanged blocks: pair removed and added blocks that are alike, in order.
    let mut anchors: Vec<(usize, usize)> = vec![(0, 0)];
    anchors.extend(pairs.iter().map(|&(i, j)| (i + 1, j + 1)));
    anchors.push((a.len() + 1, b.len() + 1));
    // `anchors` hold the start of each gap: (old, new) positions after the previous match.
    let mut gaps = Vec::new();
    let mut prev = (0usize, 0usize);
    for &(i, j) in &pairs {
        gaps.push((prev, (i, j)));
        prev = (i + 1, j + 1);
    }
    gaps.push((prev, (a.len(), b.len())));
    for ((i0, j0), (i1, j1)) in gaps {
        let mut next_new = j0;
        for i in i0..i1 {
            let reach = j1.min(next_new + SEARCH_WINDOW);
            coarse |= reach < j1;
            let best = (next_new..reach)
                .map(|j| (j, similarity(a[i], b[j])))
                .filter(|(_, s)| *s >= SIMILAR)
                .max_by(|x, y| x.1.total_cmp(&y.1).then(y.0.cmp(&x.0)));
            if let Some((j, _)) = best {
                matches[i] = BlockMatch::Changed(j);
                taken[j] = true;
                next_new = j + 1;
            }
        }
    }
    let added = (0..b.len()).filter(|j| !taken[*j]).collect();
    BlockDiff {
        old: matches,
        added,
        coarse,
    }
}

/// Maps the range `[start, end)` (codepoints) of `old` to the corresponding range of `new`.
/// Text inserted at a boundary stays with the earlier range. `None` if the range is gone.
pub fn map_range(old: &str, new: &str, start: usize, end: usize) -> Option<(usize, usize)> {
    let a: Vec<char> = old.chars().collect();
    let b: Vec<char> = new.chars().collect();
    let (pairs, _) = lcs_robust(&a, &b, MAX_EDITS);
    // First matched character at or after `start`, and the matched one at `end` or later.
    let at_or_after = |p: usize| pairs.iter().find(|(i, _)| *i >= p).map(|(_, j)| *j);
    let before = |p: usize| {
        pairs
            .iter()
            .rev()
            .find(|(i, _)| *i < p)
            .map(|(_, j)| *j + 1)
    };
    // The start follows the last match before it (text inserted there is in front of the
    // range), the end is the next match at or after it.
    let s = before(start).unwrap_or(0);
    let e = at_or_after(end).unwrap_or(b.len());
    // An insertion at the start boundary belongs to the earlier range: skip to the first
    // matched character of the range itself if there is one inside it.
    let first_inside = pairs
        .iter()
        .find(|(i, _)| *i >= start && *i < end)
        .map(|(_, j)| *j);
    let s = match first_inside {
        Some(j) => j.min(e).max(s),
        None => s,
    };
    (s < e).then_some((s, e))
}

/// For a text change `old` -> `new`: where each of the `old.chars().count() + 1` boundaries
/// between old characters (and its ends) falls in the new text, in codepoints and never
/// decreasing. Text that stays keeps its place; text inserted exactly between two kept
/// characters goes to the earlier side, a replaced stretch to the side that owned the old
/// characters at its start. Used to carry inline markup through a correction.
pub fn text_boundaries(old: &str, new: &str) -> Vec<usize> {
    let a: Vec<char> = old.chars().collect();
    let b: Vec<char> = new.chars().collect();
    let (pairs, _) = lcs_robust(&a, &b, MAX_EDITS);
    let mut to: Vec<Option<usize>> = vec![None; a.len()];
    for &(i, j) in &pairs {
        to[i] = Some(j);
    }
    // First matched new index at or after each old index.
    let mut next = vec![b.len(); a.len() + 1];
    for i in (0..a.len()).rev() {
        next[i] = to[i].unwrap_or(next[i + 1]);
    }
    let mut out = Vec::with_capacity(a.len() + 1);
    for p in 0..=a.len() {
        let v = if p == 0 {
            0
        } else if p == a.len() {
            b.len()
        } else if to[p - 1].is_some() && to[p].is_none() {
            to[p - 1].map_or(0, |j| j + 1)
        } else {
            next[p]
        };
        out.push(v.max(out.last().copied().unwrap_or(0)));
    }
    out
}

/// What became of the character bible when the extraction changed.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize)]
pub struct BibleCarry {
    /// Evidence anchors moved to a block of the new extraction (range kept or mapped).
    pub moved: usize,
    /// Anchors whose passage is gone: `(figure id, old block id)`; the figure stays.
    pub dropped: Vec<(String, String)>,
    /// Figures that lost all their evidence this way (and had some before).
    pub without_evidence: Vec<String>,
}

/// Moves the evidence anchors of `bible` (bound to `old`) onto `new`, following the block
/// `diff`. Unchanged blocks keep the range under their new id, corrected blocks map it through
/// the text change, anchors in removed blocks or whose range vanished are dropped and listed.
/// Everything else (names, aliases, relations, notes, uncertainty) is carried over unchanged.
/// `None` if the bible does not belong to `old`.
pub fn carry_bible(
    old: &Manuscript,
    new: &Manuscript,
    diff: &BlockDiff,
    bible: &CharacterBible,
) -> Option<(CharacterBible, BibleCarry)> {
    if bible.extraction_sha256 != old.extraction_sha256 {
        return None;
    }
    let mut out = CharacterBible {
        version: bible.version,
        extraction_sha256: new.extraction_sha256.clone(),
        characters: bible.characters.clone(),
    };
    let mut carry = BibleCarry::default();
    for c in &mut out.characters {
        let before = std::mem::take(&mut c.evidence);
        for ev in &before {
            let target = old.block_index(&ev.block).and_then(|i| {
                let ob = &old.blocks[i];
                match diff.old[i] {
                    BlockMatch::Same(j) => Some((j, ev.start, ev.end)),
                    BlockMatch::Changed(j) => {
                        let nb = &new.blocks[j];
                        map_range(old.block_text(ob), new.block_text(nb), ev.start, ev.end)
                            .map(|(s, e)| (j, s, e))
                    }
                    BlockMatch::Removed => None,
                }
            });
            match target {
                Some((j, start, end)) => {
                    let moved = Evidence {
                        block: new.blocks[j].id.clone(),
                        start,
                        end,
                    };
                    if !c.evidence.contains(&moved) {
                        c.evidence.push(moved);
                    }
                    carry.moved += 1;
                }
                None => carry.dropped.push((c.id.clone(), ev.block.clone())),
            }
        }
        if !before.is_empty() && c.evidence.is_empty() {
            carry.without_evidence.push(c.id.clone());
        }
    }
    Some((out, carry))
}

fn history_name(manuscript: &Manuscript) -> String {
    manuscript.extraction_sha256.chars().take(16).collect()
}

fn copy_if_exists(from: &Path, to: &Path) -> Result<(), ProjectError> {
    match std::fs::read(from) {
        Ok(bytes) => write_atomic(to, &bytes),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.into()),
    }
}

/// Replaces the project's manuscript by `new` (with `original`) and its source map by `map`.
/// The files of the old extraction (original, text, block table, source map, character bible)
/// are kept in `manuscript/history/<first 16 hex of the old extraction hash>/` first. Returns
/// the name of that history directory.
pub fn replace_manuscript(
    root: &Path,
    old: &Manuscript,
    new: &Manuscript,
    original: &[u8],
    map: &SourceMap,
) -> Result<String, ProjectError> {
    if sha256_hex(original) != new.original_sha256 {
        return Err(ProjectError::Manuscript("original hash mismatch"));
    }
    let mut map = map.clone();
    map.anchor_lines(new);
    map.validate(new)?;
    let dir = root.join(MANUSCRIPT_DIR);
    let name = history_name(old);
    let hist = dir.join("history").join(&name);
    std::fs::create_dir_all(&hist)?;
    let original_old = format!("original.{}", old.format.extension());
    for f in [
        original_old.as_str(),
        EXTRACTED_FILE,
        MANUSCRIPT_INDEX,
        SOURCE_MAP_FILE,
        BIBLE_FILE,
    ] {
        copy_if_exists(&dir.join(f), &hist.join(f))?;
    }
    // The old bible is bound to the old extraction: it stays in the history only.
    let _ = std::fs::remove_file(dir.join(BIBLE_FILE));
    if old.format != new.format {
        let _ = std::fs::remove_file(dir.join(&original_old));
    }
    write_atomic(&dir.join(SOURCE_MAP_FILE), &map.to_json()?)?;
    write_manuscript_files(root, new, original)?;
    Ok(name)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{import::import, manuscript::ImportFormat};

    fn md(text: &str) -> Manuscript {
        import(ImportFormat::Markdown, text.as_bytes()).unwrap()
    }

    #[test]
    fn lcs_finds_the_common_subsequence() {
        let a: Vec<char> = "ABCABBA".chars().collect();
        let b: Vec<char> = "CBABAC".chars().collect();
        let pairs = lcs(&a, &b, 100).unwrap();
        assert_eq!(pairs.len(), 4);
        assert!(pairs.windows(2).all(|w| w[0].0 < w[1].0 && w[0].1 < w[1].1));
        assert!(pairs.iter().all(|&(i, j)| a[i] == b[j]));
        assert_eq!(lcs(&a, &a, 0).unwrap().len(), a.len());
        assert!(lcs(&a, &b, 1).is_none());
    }

    #[test]
    fn a_corrected_block_is_matched_and_an_inserted_one_is_added() {
        let old = md(
            "# Eins\n\nDas Haus stand am See.\n\nEs war kalt und still im Haus.\n\nNiemand kam vorbei.",
        );
        let new = md(
            "# Eins\n\nDas Haus stand am grossen See.\n\nEs war kalt und still im Haus.\n\nEin neuer Absatz ganz anderer Art.\n\nNiemand kam vorbei.",
        );
        let d = diff_blocks(&old, &new);
        assert_eq!(
            d.old,
            [
                BlockMatch::Same(0),
                BlockMatch::Changed(1),
                BlockMatch::Same(2),
                BlockMatch::Same(4)
            ]
        );
        assert_eq!(d.added, [3]);
        // Removing a block.
        let gone = md("# Eins\n\nEs war kalt und still im Haus.\n\nNiemand kam vorbei.");
        let d = diff_blocks(&old, &gone);
        assert_eq!(d.old[1], BlockMatch::Removed);
        assert!(d.added.is_empty());
    }

    #[test]
    fn ranges_follow_the_text_through_a_correction() {
        let old = "Er sagte: Komm her. Dann ging er.";
        let new = "Er sagte leise: Komm doch her. Dann ging er fort.";
        // "Komm her." (old 10..19) is "Komm doch her." in the new text.
        let (s, e) = map_range(old, new, 10, 19).unwrap();
        assert_eq!(
            &new.chars().skip(s).take(e - s).collect::<String>(),
            "Komm doch her."
        );
        // The whole block maps to the whole block.
        assert_eq!(
            map_range(old, new, 0, old.chars().count()),
            Some((0, new.chars().count()))
        );
        // A range that is deleted is gone.
        assert_eq!(map_range("abc def ghi", "abc ghi", 4, 8), None);
    }

    fn paragraphs(prefix: &str, n: usize, shared_every: usize) -> String {
        (0..n)
            .map(|i| {
                if i % shared_every == 0 {
                    format!("Gemeinsamer Absatz Nummer {i}.")
                } else {
                    format!("{prefix} eigener Absatz mit der Nummer {i} und etwas Text.")
                }
            })
            .collect::<Vec<_>>()
            .join("\n\n")
    }

    #[test]
    fn a_large_rewrite_is_aligned_on_the_blocks_both_versions_share() {
        // About 5800 edits: beyond what the exact diff follows.
        let old = md(&paragraphs("Alt", 3000, 100));
        let new = md(&paragraphs("Neu", 3000, 100));
        let d = diff_blocks(&old, &new);
        assert!(!d.coarse, "anchored on the shared blocks");
        let same = d
            .old
            .iter()
            .filter(|m| matches!(m, BlockMatch::Same(_)))
            .count();
        assert_eq!(same, 30);
        // The blocks in between are recognised as corrected, not removed and added.
        let changed = d
            .old
            .iter()
            .filter(|m| matches!(m, BlockMatch::Changed(_)))
            .count();
        assert!(changed > 2900, "{changed}");
    }

    #[test]
    fn a_rewrite_without_any_shared_block_is_reported_as_coarse() {
        let old = md(&paragraphs("Alt", 2500, usize::MAX));
        let new = md(&paragraphs("Neu", 2500, usize::MAX));
        // Nothing is shared at all (no anchor): head and tail only, and it says so.
        let d = diff_blocks(&old, &new);
        assert!(d.coarse);
        // A small correction is exact.
        let small = diff_blocks(&old, &old);
        assert!(!small.coarse);
    }

    #[test]
    fn evidence_of_the_character_bible_follows_the_text() {
        let old = md("# Eins\n\nAnna sagte leise: Komm her.\n\nBerta schwieg.\n\nDie Tür ging zu.");
        let new = md(
            "# Eins\n\nVorweg ein neuer Satz. Anna sagte sehr leise: Komm doch her.\n\nDie Tür ging zu.",
        );
        let mut bible = CharacterBible::new(&old.extraction_sha256);
        let a = bible
            .add_character("Anna", crate::CharacterRole::Character)
            .unwrap();
        let b = bible
            .add_character("Berta", crate::CharacterRole::Character)
            .unwrap();
        // "Anna" in block 1 (chars 0..4), "Berta" in the block that is going to be removed.
        bible
            .add_evidence("Anna", &old, &old.blocks[1].id, 0, Some(4))
            .unwrap();
        bible
            .add_evidence("Anna", &old, &old.blocks[3].id, 0, Some(3))
            .unwrap();
        bible
            .add_evidence("Berta", &old, &old.blocks[2].id, 0, Some(5))
            .unwrap();
        let diff = diff_blocks(&old, &new);
        let (moved, carry) = carry_bible(&old, &new, &diff, &bible).unwrap();
        assert_eq!(moved.extraction_sha256, new.extraction_sha256);
        assert!(
            moved.validate(&new).is_empty(),
            "{:?}",
            moved.validate(&new)
        );
        let anna = &moved.characters[moved.find(&a).unwrap()];
        assert_eq!(anna.evidence.len(), 2);
        let first = &anna.evidence[0];
        assert_eq!(first.block, new.blocks[1].id);
        let text: String = new
            .block_text(&new.blocks[1])
            .chars()
            .skip(first.start)
            .take(first.end - first.start)
            .collect();
        assert_eq!(text, "Anna");
        // The unchanged last block moved under its new id and the same range.
        assert_eq!(anna.evidence[1].block, new.blocks[2].id);
        // Berta's passage is gone: the figure stays, the anchor is reported.
        assert_eq!(carry.dropped, [(b.clone(), old.blocks[2].id.clone())]);
        assert_eq!(carry.without_evidence, [b]);
        assert_eq!(carry.moved, 2);
        // A bible of another extraction is not touched.
        let other = CharacterBible::new("x");
        assert!(carry_bible(&old, &new, &diff, &other).is_none());
    }
}
