//! Status of a book and the export gate (`AUD-05`): the standard export refuses unchecked,
//! outdated and faulty segments; a deliberate override is logged.

use serde::Serialize;

use crate::{
    render_plan::RenderPlan,
    versions::{Disposition, ReleaseState, SegmentStore},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum BlockerCode {
    /// No usable version (never rendered, or the file is missing or corrupt).
    Missing,
    /// The selected version belongs to an older plan (text, voice, style or model changed).
    Stale,
    /// Rendered but not checked.
    Unchecked,
    /// The automatic checks failed and nobody released the segment.
    Failed,
    /// Turned down by a person.
    Rejected,
    /// Checked and current, but not yet released by a person (the standard
    /// export of a produced work needs 100 % released).
    NotApproved,
}

impl BlockerCode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Missing => "missing",
            Self::Stale => "stale",
            Self::Unchecked => "unchecked",
            Self::Failed => "failed",
            Self::Rejected => "rejected",
            Self::NotApproved => "not_approved",
        }
    }
}

/// One segment that blocks the standard export. Ids and codes only.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub struct Blocker {
    pub segment: String,
    pub code: BlockerCode,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<u32>,
}

/// Segments that keep the standard export from running. Empty: every segment of the plan has
/// a current, intact version that passed the checks or was released.
pub fn export_blockers(plan: &RenderPlan, store: &SegmentStore) -> Vec<Blocker> {
    export_blockers_with(plan, store, false)
}

/// As [`export_blockers`]; with `require_approval` a segment that only passed the checks also
/// blocks until a person has released it (the same gate, one more condition).
pub fn export_blockers_with(
    plan: &RenderPlan,
    store: &SegmentStore,
    require_approval: bool,
) -> Vec<Blocker> {
    let mut out = Vec::new();
    for node in plan.speech_nodes() {
        let id = node.segment.clone();
        let (code, version) = match store.classify(node) {
            Disposition::Missing => (Some(BlockerCode::Missing), None),
            Disposition::Stale { version, .. } => (Some(BlockerCode::Stale), Some(version)),
            Disposition::Fresh { version } => {
                let state = store
                    .record(&id)
                    .and_then(|r| r.version(version))
                    .map(|v| v.state);
                (
                    match state {
                        Some(ReleaseState::Approved) => None,
                        Some(ReleaseState::Checked) if require_approval => {
                            Some(BlockerCode::NotApproved)
                        }
                        Some(ReleaseState::Checked) => None,
                        Some(ReleaseState::Unchecked) | None => Some(BlockerCode::Unchecked),
                        Some(ReleaseState::Failed) => Some(BlockerCode::Failed),
                        Some(ReleaseState::Rejected) => Some(BlockerCode::Rejected),
                    },
                    Some(version),
                )
            }
        };
        if let Some(code) = code {
            out.push(Blocker {
                segment: id,
                code,
                version,
            });
        }
    }
    out
}

/// One line per segment for `audiobook status`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SegmentStatus {
    pub segment: String,
    pub chapter: String,
    /// `fresh`, `stale` or `missing`.
    pub disposition: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub selected: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub state: Option<ReleaseState>,
    pub versions: usize,
    /// Finding codes of the selected version's quality report.
    pub findings: Vec<String>,
}

pub fn status(plan: &RenderPlan, store: &SegmentStore) -> Vec<SegmentStatus> {
    plan.speech_nodes()
        .map(|n| {
            let record = store.record(&n.segment);
            let selected = record.and_then(|r| r.selected_version());
            SegmentStatus {
                segment: n.segment.clone(),
                chapter: n.chapter.clone(),
                disposition: match store.classify(n) {
                    Disposition::Fresh { .. } => "fresh",
                    Disposition::Stale { .. } => "stale",
                    Disposition::Missing => "missing",
                },
                selected: selected.map(|v| v.n),
                state: selected.map(|v| v.state),
                versions: record.map_or(0, |r| r.versions.len()),
                findings: selected
                    .and_then(|v| v.quality.as_ref())
                    .map(|q| {
                        q.findings
                            .iter()
                            .map(|f| f.code.as_str().to_owned())
                            .collect()
                    })
                    .unwrap_or_default(),
            }
        })
        .collect()
}
