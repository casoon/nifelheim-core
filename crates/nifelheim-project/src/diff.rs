//! Text diff between a frozen manuscript and an annotated document (CONV-02, VTEST-02).
//!
//! The document side is described by neutral [`Segment`]s so that ONML, a later Typst importer
//! or any other producer is checked the same way. Findings carry codes and offsets only, never
//! manuscript text (NFR-08). Any finding blocks the release; intentional omissions (`skip`)
//! are listed as review items with their source location.

use serde::Serialize;

use crate::{
    error::ProjectError, manuscript::Manuscript, sourcemap::SourceMap, text::collapse_whitespace,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SegmentKind {
    Say,
    Heading,
    /// Unspoken source text kept for review (intentional omission).
    Skip,
    /// Stage direction; without `src` it is editorial and not compared.
    Direction,
}

/// One text-carrying element of the annotated document, in document order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Segment {
    pub element: String,
    pub kind: SegmentKind,
    /// Value of the `src` attribute.
    pub src: Option<String>,
    /// Text as it will be spoken or kept (markup removed, original spelling of pronounce).
    pub text: String,
    /// `type` of a `skip`.
    pub skip_type: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FindingCode {
    /// Text element without source anchor: invented passage.
    MissingSource,
    /// Element has `src` but no source map entry.
    MissingMapEntry,
    /// `src` differs from the block of the source map entry.
    SourceMismatch,
    /// Source map entry points to an unknown block or outside of it.
    InvalidRange,
    /// Text differs from the source range (deleted, added or altered words).
    TextMismatch,
    /// The same source range is used more than once (doubled passage).
    DuplicateRange,
    /// Elements are not in source order (moved passage).
    OutOfOrder,
    /// Source text that no element covers (deleted passage).
    UncoveredSource,
}

impl FindingCode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::MissingSource => "missing_source",
            Self::MissingMapEntry => "missing_map_entry",
            Self::SourceMismatch => "source_mismatch",
            Self::InvalidRange => "invalid_range",
            Self::TextMismatch => "text_mismatch",
            Self::DuplicateRange => "duplicate_range",
            Self::OutOfOrder => "out_of_order",
            Self::UncoveredSource => "uncovered_source",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Finding {
    pub code: FindingCode,
    pub element: Option<String>,
    pub block: Option<String>,
    /// Range in codepoints relative to the block start.
    pub start: Option<usize>,
    pub end: Option<usize>,
    /// For `text_mismatch`: codepoint offset of the first difference in the whitespace-
    /// collapsed text.
    pub at: Option<usize>,
}

/// An intentional omission that needs a human decision.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ReviewItem {
    pub element: String,
    pub block: String,
    pub start: usize,
    pub end: usize,
    pub skip_type: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Report {
    pub findings: Vec<Finding>,
    pub review_items: Vec<ReviewItem>,
    pub segments_checked: usize,
}

impl Report {
    /// True if the document reconstructs the source completely: nothing deleted, doubled,
    /// moved or invented. Review items do not block.
    pub fn is_complete(&self) -> bool {
        self.findings.is_empty()
    }
}

fn finding(code: FindingCode, seg: &Segment) -> Finding {
    Finding {
        code,
        element: Some(seg.element.clone()),
        block: None,
        start: None,
        end: None,
        at: None,
    }
}

fn first_difference(a: &str, b: &str) -> usize {
    a.chars().zip(b.chars()).take_while(|(x, y)| x == y).count()
}

/// Compares `segments` (document order) with the manuscript through `map`.
///
/// Errors only if the map cannot belong to the manuscript (other extraction hash, duplicate
/// element ids); all content problems are findings.
pub fn check(
    manuscript: &Manuscript,
    map: &SourceMap,
    segments: &[Segment],
) -> Result<Report, ProjectError> {
    if map.extraction_sha256 != manuscript.extraction_sha256 {
        return Err(ProjectError::SourceMap("extraction hash mismatch"));
    }
    let entries = map.index()?;
    let mut findings = Vec::new();
    let mut review = Vec::new();
    let mut checked = 0usize;
    // Per block: covered codepoints (count of uses).
    let mut covered: Vec<Option<Vec<u8>>> = vec![None; manuscript.blocks.len()];
    let mut previous: Option<(usize, usize)> = None;

    for seg in segments {
        let Some(src) = &seg.src else {
            if seg.kind != SegmentKind::Direction {
                findings.push(finding(FindingCode::MissingSource, seg));
            }
            continue;
        };
        checked += 1;
        let Some(entry) = entries.get(seg.element.as_str()) else {
            findings.push(finding(FindingCode::MissingMapEntry, seg));
            continue;
        };
        let located = |code| Finding {
            block: Some(entry.block.clone()),
            start: Some(entry.start),
            end: Some(entry.end),
            ..finding(code, seg)
        };
        if &entry.block != src {
            findings.push(located(FindingCode::SourceMismatch));
            continue;
        }
        let Some(index) = manuscript.block_index(&entry.block) else {
            findings.push(located(FindingCode::InvalidRange));
            continue;
        };
        let block = &manuscript.blocks[index];
        let Some(source) = manuscript.slice(block, entry.start, entry.end) else {
            findings.push(located(FindingCode::InvalidRange));
            continue;
        };

        let want = collapse_whitespace(source);
        let got = collapse_whitespace(&seg.text);
        if want != got {
            let mut f = located(FindingCode::TextMismatch);
            f.at = Some(first_difference(&want, &got));
            findings.push(f);
        }

        let key = (index, entry.start);
        if previous.is_some_and(|p| key < p) {
            findings.push(located(FindingCode::OutOfOrder));
        }
        previous = Some(key);

        let marks = covered[index].get_or_insert_with(|| vec![0; block.len()]);
        let mut duplicate = false;
        for m in &mut marks[entry.start..entry.end] {
            duplicate |= *m > 0;
            *m = m.saturating_add(1);
        }
        if duplicate {
            findings.push(located(FindingCode::DuplicateRange));
        }
        if seg.kind == SegmentKind::Skip {
            review.push(ReviewItem {
                element: seg.element.clone(),
                block: entry.block.clone(),
                start: entry.start,
                end: entry.end,
                skip_type: seg.skip_type.clone(),
            });
        }
    }

    for (index, block) in manuscript.blocks.iter().enumerate() {
        let uncovered = |start, end| Finding {
            code: FindingCode::UncoveredSource,
            element: None,
            block: Some(block.id.clone()),
            start: Some(start),
            end: Some(end),
            at: None,
        };
        let Some(marks) = &covered[index] else {
            findings.push(uncovered(0, block.len()));
            continue;
        };
        // Runs of uncovered codepoints that contain text; whitespace at their edges and
        // whitespace-only gaps are not reported.
        let mut run: Option<(usize, usize)> = None;
        for (i, c) in manuscript.block_text(block).chars().enumerate() {
            if marks[i] > 0 {
                if let Some((s, e)) = run.take() {
                    findings.push(uncovered(s, e));
                }
            } else if !c.is_whitespace() {
                run = Some(run.map_or((i, i + 1), |(s, _)| (s, i + 1)));
            }
        }
        if let Some((s, e)) = run {
            findings.push(uncovered(s, e));
        }
    }

    Ok(Report {
        findings,
        review_items: review,
        segments_checked: checked,
    })
}
