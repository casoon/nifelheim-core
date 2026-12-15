//! Production state of a work (ADR 0017): stable sort keys for the exchange view,
//! named passes, the approval history and the 0 to 100 % progress.
//!
//! `production.json` sits next to `casting.json`. It never holds anything the `.onml` needs
//! and the `.onml` never holds anything of it: rendering, checking or approving a part leaves
//! the document byte for byte as it was. What a part is worth (its state) is derived from the
//! plan and the segment store; only decisions that cannot be derived are persisted here:
//! sort keys, seen ids, passes and who approved which version when.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
};

use nifelheim_domain::VoiceId;
use nifelheim_onml::is_valid_id;
use nifelheim_project::{now_ms, write_atomic};
use serde::{Deserialize, Serialize};

use crate::{
    error::BookError,
    render_plan::{ChapterPlan, RenderPlan, SpeechNode},
    sortkey::{between, is_valid_key, spread},
    versions::{Disposition, ReleaseState, SegmentStore},
};

pub const PRODUCTION_FILE: &str = "production.json";
pub const PRODUCTION_VERSION: u32 = 1;
const MAX_BYTES: u64 = 64 << 20;
const MAX_PASSES: usize = 1024;

/// A selection of parts. Every field that is not empty narrows the selection (all of them
/// must match); inside a field any entry matches.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Selector {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub roles: Vec<String>,
    /// Model revisions as `id@revision`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub models: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub voices: Vec<VoiceId>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub chapters: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub segments: Vec<String>,
}

impl Selector {
    pub fn is_empty(&self) -> bool {
        self.roles.is_empty()
            && self.models.is_empty()
            && self.voices.is_empty()
            && self.chapters.is_empty()
            && self.segments.is_empty()
    }

    pub fn matches(&self, node: &SpeechNode) -> bool {
        (self.roles.is_empty() || self.roles.contains(&node.role))
            && (self.models.is_empty() || self.models.contains(&node.model_revision))
            && (self.voices.is_empty() || node.voice.is_some_and(|v| self.voices.contains(&v)))
            && (self.chapters.is_empty() || self.chapters.contains(&node.chapter))
            && (self.segments.is_empty() || self.segments.contains(&node.segment))
    }
}

/// A named pass: a selection of parts that is voiced in plot order. The id is
/// the name.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Pass {
    pub id: String,
    pub selector: Selector,
    /// Voice by voice instead of pure plot order, so a model sees each voice once.
    #[serde(default)]
    pub group_by_voice: bool,
    /// Created by the planning of default passes (one per model).
    #[serde(default)]
    pub auto: bool,
    #[serde(default)]
    pub paused: bool,
    /// The model (`id@revision`) the pass waits for: not installed, no consent to download.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub awaiting_model: Option<String>,
    pub created_at_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_run_ms: Option<i64>,
    #[serde(default)]
    pub runs: u32,
}

/// Who released which version when. Part of the project: it survives rendering again.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Approval {
    pub at_ms: i64,
    pub segment: String,
    pub version: u32,
    /// PCM hash of the released audio.
    pub pcm_sha256: String,
    /// Speech fingerprint the version was current for.
    pub fingerprint: String,
    /// `segment`, `chapter:<id>`, `pass:<id>` or `all`.
    pub scope: String,
    pub by: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct State {
    version: u32,
    /// Sort key per segment id; stays as it is when parts are inserted.
    #[serde(default)]
    sort_keys: BTreeMap<String, String>,
    /// Every segment id that was ever part of the plot: an id is never given out twice.
    #[serde(default)]
    seen_ids: BTreeSet<String>,
    #[serde(default)]
    passes: Vec<Pass>,
    #[serde(default)]
    approvals: Vec<Approval>,
}

/// What [`ProductionStore::sync`] changed.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct SyncReport {
    /// Parts that got a key for the first time.
    pub assigned: usize,
    /// Parts whose key was replaced because they moved in the plot.
    pub moved: usize,
    /// Keys of parts that left the plot.
    pub dropped: usize,
}

impl SyncReport {
    pub fn changed(&self) -> bool {
        self.assigned + self.moved + self.dropped > 0
    }
}

pub struct ProductionStore {
    root: PathBuf,
    state: State,
}

fn fresh_state() -> State {
    State {
        version: PRODUCTION_VERSION,
        sort_keys: BTreeMap::new(),
        seen_ids: BTreeSet::new(),
        passes: Vec::new(),
        approvals: Vec::new(),
    }
}

/// `count` keys strictly between `a` and `b`, balanced so that key length grows with the
/// logarithm of `count`.
fn fill(a: Option<&str>, b: Option<&str>, count: usize, out: &mut Vec<String>) {
    if count == 0 {
        return;
    }
    let Some(mid) = between(a, b) else { return };
    let left = (count - 1) / 2;
    fill(a, Some(&mid), left, out);
    out.push(mid.clone());
    fill(Some(&mid), b, count - 1 - left, out);
}

/// Indices of the longest strictly increasing subsequence of `keys`.
fn longest_increasing(keys: &[Option<&str>]) -> BTreeSet<usize> {
    // tails[k]: index of the smallest tail of an increasing subsequence of length k + 1.
    let mut tails: Vec<usize> = Vec::new();
    let mut prev: Vec<Option<usize>> = vec![None; keys.len()];
    for (i, key) in keys.iter().enumerate() {
        let Some(key) = key else { continue };
        let at = tails.partition_point(|&t| keys[t].is_some_and(|k| k < *key));
        prev[i] = at.checked_sub(1).map(|p| tails[p]);
        if at == tails.len() {
            tails.push(i);
        } else {
            tails[at] = i;
        }
    }
    let mut out = BTreeSet::new();
    let mut cur = tails.last().copied();
    while let Some(i) = cur {
        out.insert(i);
        cur = prev[i];
    }
    out
}

impl ProductionStore {
    pub fn path(root: &Path) -> PathBuf {
        root.join(PRODUCTION_FILE)
    }

    /// Opens `production.json` of the project at `root`; a fresh state before the first save.
    pub fn open(root: &Path) -> Result<Self, BookError> {
        let path = Self::path(root);
        let state = match fs::metadata(&path) {
            Ok(m) if m.is_file() && m.len() <= MAX_BYTES => {
                let state: State = serde_json::from_slice(&fs::read(&path)?)
                    .map_err(|_| BookError::Invalid("production json"))?;
                if state.version > PRODUCTION_VERSION {
                    return Err(BookError::TooNew {
                        found: state.version,
                        supported: PRODUCTION_VERSION,
                    });
                }
                if state.version == 0 {
                    return Err(BookError::Invalid("production version"));
                }
                if state.sort_keys.values().any(|k| !is_valid_key(k))
                    || state.passes.iter().any(|p| !is_valid_id(&p.id))
                    || state.passes.len() > MAX_PASSES
                {
                    return Err(BookError::Invalid("production content"));
                }
                state
            }
            Ok(_) => return Err(BookError::Invalid("production file")),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => fresh_state(),
            Err(e) => return Err(e.into()),
        };
        Ok(Self {
            root: root.to_path_buf(),
            state,
        })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn save(&self) -> Result<(), BookError> {
        let mut bytes =
            serde_json::to_vec_pretty(&self.state).map_err(|_| BookError::Invalid("serialize"))?;
        bytes.push(b'\n');
        write_atomic(&Self::path(&self.root), &bytes)?;
        Ok(())
    }

    pub fn key(&self, segment: &str) -> Option<&str> {
        self.state.sort_keys.get(segment).map(String::as_str)
    }

    pub fn keys(&self) -> &BTreeMap<String, String> {
        &self.state.sort_keys
    }

    /// Every id ever given out or seen in a document.
    pub fn seen_ids(&self) -> &BTreeSet<String> {
        &self.state.seen_ids
    }

    pub fn seen(&self, id: &str) -> bool {
        self.state.seen_ids.contains(id)
    }

    pub fn passes(&self) -> &[Pass] {
        &self.state.passes
    }

    pub fn pass(&self, id: &str) -> Option<&Pass> {
        self.state.passes.iter().find(|p| p.id == id)
    }

    pub fn approvals(&self) -> &[Approval] {
        &self.state.approvals
    }

    /// Brings the keys in line with the plot (`plot`: segment ids in document order) and
    /// remembers the ids. A part keeps its key as long as it stays in order with its
    /// neighbours; a new part gets a key between its neighbours; a part that was moved gets a
    /// new one. Saves only if something changed.
    pub fn sync(&mut self, plot: &[&str]) -> Result<SyncReport, BookError> {
        let before = self.state.clone();
        let mut report = SyncReport::default();
        let present: BTreeSet<&str> = plot.iter().copied().collect();
        let gone: Vec<String> = self
            .state
            .sort_keys
            .keys()
            .filter(|id| !present.contains(id.as_str()))
            .cloned()
            .collect();
        report.dropped = gone.len();
        for id in gone {
            self.state.sort_keys.remove(&id);
        }
        let owned: Vec<Option<String>> = plot
            .iter()
            .map(|id| self.state.sort_keys.get(*id).cloned())
            .collect();
        let current: Vec<Option<&str>> = owned.iter().map(Option::as_deref).collect();
        let keep = longest_increasing(&current);
        let had: Vec<bool> = current.iter().map(Option::is_some).collect();
        let mut new_keys: BTreeMap<usize, String> = BTreeMap::new();
        if keep.is_empty() {
            let keys = spread(plot.len());
            new_keys.extend(keys.into_iter().enumerate());
        } else {
            // Runs of parts without a kept key are filled between the kept neighbours.
            let mut i = 0;
            let mut lower: Option<String> = None;
            while i < plot.len() {
                if keep.contains(&i) {
                    lower = current[i].map(str::to_owned);
                    i += 1;
                    continue;
                }
                let start = i;
                while i < plot.len() && !keep.contains(&i) {
                    i += 1;
                }
                let upper = (i < plot.len())
                    .then(|| current[i].map(str::to_owned))
                    .flatten();
                let mut run = Vec::new();
                fill(lower.as_deref(), upper.as_deref(), i - start, &mut run);
                if run.len() != i - start {
                    return Err(BookError::Invalid("sort key space"));
                }
                for (k, key) in run.into_iter().enumerate() {
                    new_keys.insert(start + k, key);
                }
                // The next kept key becomes `lower` in the loop.
            }
        }
        for (i, key) in new_keys {
            if had[i] {
                report.moved += 1;
            } else {
                report.assigned += 1;
            }
            self.state.sort_keys.insert(plot[i].to_owned(), key);
        }
        self.state
            .seen_ids
            .extend(plot.iter().map(|id| (*id).to_owned()));
        if self.state != before {
            self.save()?;
        }
        Ok(report)
    }

    /// Replaces every key by an evenly spread one (the explicit rebalancing): file names of
    /// the exchange view change. Returns how many keys differ afterwards.
    pub fn rebalance(&mut self, plot: &[&str]) -> Result<usize, BookError> {
        let old = self.state.sort_keys.clone();
        self.state.sort_keys.clear();
        for (id, key) in plot.iter().zip(spread(plot.len())) {
            self.state.sort_keys.insert((*id).to_owned(), key);
        }
        self.state
            .seen_ids
            .extend(plot.iter().map(|id| (*id).to_owned()));
        let changed = plot
            .iter()
            .filter(|id| old.get(**id) != self.state.sort_keys.get(**id))
            .count();
        self.save()?;
        Ok(changed)
    }

    /// A new opaque segment id: not in `taken` (the ids of the document), never given out
    /// before, and without stored audio. Remembered at once.
    pub fn fresh_id(
        &mut self,
        taken: &BTreeSet<String>,
        store: &SegmentStore,
    ) -> Result<String, BookError> {
        let id = nifelheim_onml::new_id(|c| {
            taken.contains(c) || self.state.seen_ids.contains(c) || store.record(c).is_some()
        });
        self.state.seen_ids.insert(id.clone());
        self.save()?;
        Ok(id)
    }

    /// Remembers ids that exist elsewhere (a new document revision) so none is reused.
    pub fn remember_ids<'a>(
        &mut self,
        ids: impl IntoIterator<Item = &'a str>,
    ) -> Result<(), BookError> {
        let before = self.state.seen_ids.len();
        self.state
            .seen_ids
            .extend(ids.into_iter().map(str::to_owned));
        if self.state.seen_ids.len() != before {
            self.save()?;
        }
        Ok(())
    }

    pub fn add_pass(
        &mut self,
        id: &str,
        selector: Selector,
        group_by_voice: bool,
    ) -> Result<(), BookError> {
        if !is_valid_id(id) {
            return Err(BookError::Invalid("pass name"));
        }
        if self.pass(id).is_some() {
            return Err(BookError::Invalid("pass exists"));
        }
        if self.state.passes.len() >= MAX_PASSES {
            return Err(BookError::Invalid("too many passes"));
        }
        self.state.passes.push(Pass {
            id: id.to_owned(),
            selector,
            group_by_voice,
            auto: false,
            paused: false,
            awaiting_model: None,
            created_at_ms: now_ms(),
            last_run_ms: None,
            runs: 0,
        });
        self.save()
    }

    /// Adds the passes of [`default_passes`] that do not exist yet; returns their ids.
    pub fn add_default_passes(&mut self, plan: &RenderPlan) -> Result<Vec<String>, BookError> {
        let fresh = default_passes(plan, &self.state.passes);
        let ids = fresh.iter().map(|p| p.id.clone()).collect();
        if !fresh.is_empty() {
            self.state.passes.extend(fresh);
            self.save()?;
        }
        Ok(ids)
    }

    pub fn remove_pass(&mut self, id: &str) -> Result<(), BookError> {
        let before = self.state.passes.len();
        self.state.passes.retain(|p| p.id != id);
        if self.state.passes.len() == before {
            return Err(BookError::NotFound);
        }
        self.save()
    }

    fn pass_mut(&mut self, id: &str) -> Result<&mut Pass, BookError> {
        self.state
            .passes
            .iter_mut()
            .find(|p| p.id == id)
            .ok_or(BookError::NotFound)
    }

    pub fn set_paused(&mut self, id: &str, paused: bool) -> Result<(), BookError> {
        self.pass_mut(id)?.paused = paused;
        self.save()
    }

    pub fn set_awaiting(&mut self, id: &str, model: Option<String>) -> Result<(), BookError> {
        let pass = self.pass_mut(id)?;
        if pass.awaiting_model != model {
            pass.awaiting_model = model;
            self.save()?;
        }
        Ok(())
    }

    /// Notes a run of the pass (also an interrupted one).
    pub fn note_run(&mut self, id: &str) -> Result<(), BookError> {
        let pass = self.pass_mut(id)?;
        pass.runs += 1;
        pass.last_run_ms = Some(now_ms());
        self.save()
    }

    pub fn record_approvals(&mut self, approvals: Vec<Approval>) -> Result<(), BookError> {
        self.state.approvals.extend(approvals);
        self.save()
    }
}

/// Default passes: one per model of the plan (in order of first appearance), voice by voice
/// inside, so a model is loaded once. Models that already have a pass of their own (a pass
/// whose selector names only that model) are left out.
pub fn default_passes(plan: &RenderPlan, existing: &[Pass]) -> Vec<Pass> {
    let mut models: Vec<&str> = Vec::new();
    for n in plan.speech_nodes() {
        if !n.model_revision.is_empty() && !models.contains(&n.model_revision.as_str()) {
            models.push(&n.model_revision);
        }
    }
    let mut ids: BTreeSet<String> = existing.iter().map(|p| p.id.clone()).collect();
    let mut out = Vec::new();
    for model in models {
        let covered = existing.iter().any(|p| {
            p.selector.models == [model]
                && p.selector.roles.is_empty()
                && p.selector.voices.is_empty()
                && p.selector.chapters.is_empty()
                && p.selector.segments.is_empty()
        });
        if covered {
            continue;
        }
        let mut n = 1;
        let id = loop {
            let id = format!("model-{n}");
            if !ids.contains(&id) {
                break id;
            }
            n += 1;
        };
        ids.insert(id.clone());
        out.push(Pass {
            id,
            selector: Selector {
                models: vec![model.to_owned()],
                ..Selector::default()
            },
            group_by_voice: true,
            auto: true,
            paused: false,
            awaiting_model: None,
            created_at_ms: now_ms(),
            last_run_ms: None,
            runs: 0,
        });
    }
    out
}

/// The nodes of a pass in the order they are voiced: plot order, or voice by voice (voices in
/// order of first appearance, plot order inside) with `group_by_voice`.
pub fn pass_nodes<'a>(plan: &'a RenderPlan, pass: &Pass) -> Vec<&'a SpeechNode> {
    let mut nodes: Vec<&SpeechNode> = plan
        .speech_nodes()
        .filter(|n| pass.selector.matches(n))
        .collect();
    if pass.group_by_voice {
        let mut order: Vec<Option<VoiceId>> = Vec::new();
        for n in &nodes {
            if !order.contains(&n.voice) {
                order.push(n.voice);
            }
        }
        nodes.sort_by_key(|n| order.iter().position(|v| *v == n.voice));
    }
    nodes
}

/// State of one part (`geplant`, `vertont`, `geprüft`, `abgenommen`, `veraltet`, `fehlerhaft`,
/// `abgelehnt`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PartState {
    /// No usable audio yet.
    Planned,
    /// Rendered for the current text, voice, style and model; not checked.
    Rendered,
    /// The automatic checks passed.
    Checked,
    /// Released by a person.
    Approved,
    /// The audio belongs to an older version of the part: it does not count as rendered.
    Stale,
    /// The automatic checks failed and the retries are used up.
    Faulty,
    /// Turned down by a person.
    Rejected,
}

impl PartState {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Planned => "planned",
            Self::Rendered => "rendered",
            Self::Checked => "checked",
            Self::Approved => "approved",
            Self::Stale => "stale",
            Self::Faulty => "faulty",
            Self::Rejected => "rejected",
        }
    }

    /// Counts as rendered: current audio that is neither faulty nor turned down.
    pub const fn is_rendered(self) -> bool {
        matches!(self, Self::Rendered | Self::Checked | Self::Approved)
    }

    pub const fn is_checked(self) -> bool {
        matches!(self, Self::Checked | Self::Approved)
    }
}

/// The state of a speech node and the version it refers to.
pub fn part_state(store: &SegmentStore, node: &SpeechNode) -> (PartState, Option<u32>) {
    match store.classify(node) {
        Disposition::Missing => (PartState::Planned, None),
        Disposition::Stale { version, .. } => (PartState::Stale, Some(version)),
        Disposition::Fresh { version } => {
            let state = store
                .record(&node.segment)
                .and_then(|r| r.version(version))
                .map(|v| v.state);
            let s = match state {
                Some(ReleaseState::Approved) => PartState::Approved,
                Some(ReleaseState::Checked) => PartState::Checked,
                Some(ReleaseState::Failed) => PartState::Faulty,
                Some(ReleaseState::Rejected) => PartState::Rejected,
                Some(ReleaseState::Unchecked) | None => PartState::Rendered,
            };
            (s, Some(version))
        }
    }
}

/// Weight of a part: characters of the spoken text (the duration is unknown before rendering).
pub fn weight(node: &SpeechNode) -> u64 {
    node.speech_text.chars().count() as u64
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct Counts {
    pub planned: usize,
    pub rendered: usize,
    pub checked: usize,
    pub approved: usize,
    pub stale: usize,
    pub faulty: usize,
    pub rejected: usize,
}

/// Progress of a group of parts: three values from 0 to 100, weighted by characters.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize)]
pub struct Progress {
    pub parts: usize,
    pub chars: u64,
    pub counts: Counts,
    pub rendered_chars: u64,
    pub checked_chars: u64,
    pub approved_chars: u64,
    /// Percent of the characters of current audio (`rendered`, `checked` and `approved`).
    pub rendered_pct: f64,
    /// Percent of the characters that passed the checks or were released.
    pub checked_pct: f64,
    /// Percent of the characters released by a person.
    pub approved_pct: f64,
}

impl Progress {
    pub fn of(parts: impl IntoIterator<Item = (PartState, u64)>) -> Self {
        let mut p = Self::default();
        for (state, chars) in parts {
            p.parts += 1;
            p.chars += chars;
            match state {
                PartState::Planned => p.counts.planned += 1,
                PartState::Rendered => p.counts.rendered += 1,
                PartState::Checked => p.counts.checked += 1,
                PartState::Approved => p.counts.approved += 1,
                PartState::Stale => p.counts.stale += 1,
                PartState::Faulty => p.counts.faulty += 1,
                PartState::Rejected => p.counts.rejected += 1,
            }
            if state.is_rendered() {
                p.rendered_chars += chars;
            }
            if state.is_checked() {
                p.checked_chars += chars;
            }
            if state == PartState::Approved {
                p.approved_chars += chars;
            }
        }
        let pct = |part: u64| {
            if p.chars == 0 {
                0.0
            } else {
                part as f64 * 100.0 / p.chars as f64
            }
        };
        p.rendered_pct = pct(p.rendered_chars);
        p.checked_pct = pct(p.checked_chars);
        p.approved_pct = pct(p.approved_chars);
        p
    }

    /// Every part is released and there is something to release.
    pub fn complete(&self) -> bool {
        self.chars > 0 && self.approved_chars == self.chars && self.counts.approved == self.parts
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Group {
    pub id: String,
    pub progress: Progress,
}

/// Where a pass stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PassState {
    /// Nothing selected (the selector matches no part).
    Empty,
    /// Parts are still to be voiced.
    Pending,
    Paused,
    /// Waits for a model that is not installed.
    AwaitingModel,
    /// Every selected part has current audio.
    Done,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PassStatus {
    pub id: String,
    pub state: PassState,
    pub selector: Selector,
    pub group_by_voice: bool,
    pub models: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub awaiting_model: Option<String>,
    pub runs: u32,
    pub progress: Progress,
}

/// One part of the production: what the exchange view lists.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PartStatus {
    pub segment: String,
    pub chapter: String,
    pub role: String,
    /// `id@revision` of the model this part is voiced with.
    pub model: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub preset: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub voice: Option<VoiceId>,
    pub chars: u64,
    pub state: PartState,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ProductionStatus {
    pub work: Progress,
    pub chapters: Vec<Group>,
    pub roles: Vec<Group>,
    pub models: Vec<Group>,
    pub passes: Vec<PassStatus>,
    pub parts: Vec<PartStatus>,
    /// 100 % released: the standard export is open.
    pub export_ready: bool,
    /// Overrides of the export gate on record.
    pub overrides: usize,
    pub approvals: usize,
}

fn group_by<'a, K: Ord + Clone>(
    parts: &'a [PartStatus],
    key: impl Fn(&'a PartStatus) -> K,
    order: Vec<K>,
    name: impl Fn(&K) -> String,
) -> Vec<Group> {
    order
        .into_iter()
        .map(|k| Group {
            id: name(&k),
            progress: Progress::of(
                parts
                    .iter()
                    .filter(|p| key(p) == k)
                    .map(|p| (p.state, p.chars)),
            ),
        })
        .collect()
}

pub fn part_statuses(
    plan: &RenderPlan,
    store: &SegmentStore,
    production: &ProductionStore,
) -> Vec<PartStatus> {
    plan.speech_nodes()
        .map(|n| {
            let (state, version) = part_state(store, n);
            PartStatus {
                segment: n.segment.clone(),
                chapter: n.chapter.clone(),
                role: n.role.clone(),
                model: n.model_revision.clone(),
                preset: n.preset.clone(),
                voice: n.voice,
                chars: weight(n),
                state,
                version,
                key: production.key(&n.segment).map(str::to_owned),
            }
        })
        .collect()
}

pub fn production_status(
    plan: &RenderPlan,
    store: &SegmentStore,
    production: &ProductionStore,
) -> ProductionStatus {
    let parts = part_statuses(plan, store, production);
    let work = Progress::of(parts.iter().map(|p| (p.state, p.chars)));
    let mut chapters_order: Vec<String> = plan
        .chapters
        .iter()
        .map(|c: &ChapterPlan| c.id.clone())
        .collect();
    chapters_order.retain(|c| parts.iter().any(|p| &p.chapter == c));
    let mut roles_order: Vec<String> = Vec::new();
    let mut models_order: Vec<String> = Vec::new();
    for p in &parts {
        if !roles_order.contains(&p.role) {
            roles_order.push(p.role.clone());
        }
        if !models_order.contains(&p.model) {
            models_order.push(p.model.clone());
        }
    }
    let by_segment: BTreeMap<&str, &PartStatus> =
        parts.iter().map(|p| (p.segment.as_str(), p)).collect();
    let passes = production
        .passes()
        .iter()
        .map(|pass| {
            let nodes = pass_nodes(plan, pass);
            let progress = Progress::of(
                nodes
                    .iter()
                    .filter_map(|n| by_segment.get(n.segment.as_str()))
                    .map(|p| (p.state, p.chars)),
            );
            let mut models: Vec<String> = Vec::new();
            for n in &nodes {
                if !models.contains(&n.model_revision) {
                    models.push(n.model_revision.clone());
                }
            }
            let state = if pass.paused {
                PassState::Paused
            } else if pass.awaiting_model.is_some() {
                PassState::AwaitingModel
            } else if nodes.is_empty() {
                PassState::Empty
            } else if progress.counts.planned
                + progress.counts.stale
                + progress.counts.faulty
                + progress.counts.rejected
                == 0
            {
                PassState::Done
            } else {
                PassState::Pending
            };
            PassStatus {
                id: pass.id.clone(),
                state,
                selector: pass.selector.clone(),
                group_by_voice: pass.group_by_voice,
                models,
                awaiting_model: pass.awaiting_model.clone(),
                runs: pass.runs,
                progress,
            }
        })
        .collect();
    ProductionStatus {
        export_ready: work.complete(),
        chapters: group_by(&parts, |p| p.chapter.clone(), chapters_order, Clone::clone),
        roles: group_by(&parts, |p| p.role.clone(), roles_order, Clone::clone),
        models: group_by(
            &parts,
            |p| p.model.clone(),
            models_order,
            |m| {
                if m.is_empty() {
                    "-".to_owned()
                } else {
                    m.clone()
                }
            },
        ),
        passes,
        overrides: store.overrides().len(),
        approvals: production.approvals().len(),
        work,
        parts,
    }
}

/// What to release.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApproveScope {
    Segments(Vec<String>),
    Chapter(String),
    Pass(String),
    All,
}

impl ApproveScope {
    fn label(&self) -> String {
        match self {
            Self::Segments(_) => "segment".to_owned(),
            Self::Chapter(c) => format!("chapter:{c}"),
            Self::Pass(p) => format!("pass:{p}"),
            Self::All => "all".to_owned(),
        }
    }
}

/// Why a part could not be released.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Refusal {
    pub segment: String,
    /// `planned`, `stale`, `unchecked`, `faulty`, `rejected` or `unknown`.
    pub code: &'static str,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct ApproveOutcome {
    /// `(segment, version)` released now.
    pub approved: Vec<(String, u32)>,
    /// Released before: nothing to do.
    pub already: Vec<String>,
    pub refused: Vec<Refusal>,
}

/// Releases the current, checked versions in `scope` and records who did it. A part whose
/// audio is outdated, unchecked, faulty or turned down is refused, not released.
pub fn approve(
    plan: &RenderPlan,
    store: &mut SegmentStore,
    production: &mut ProductionStore,
    scope: &ApproveScope,
    by: &str,
) -> Result<ApproveOutcome, BookError> {
    let wanted: Vec<&SpeechNode> = match scope {
        ApproveScope::All => plan.speech_nodes().collect(),
        ApproveScope::Chapter(c) => plan.speech_nodes().filter(|n| &n.chapter == c).collect(),
        ApproveScope::Pass(id) => {
            let pass = production.pass(id).ok_or(BookError::NotFound)?;
            pass_nodes(plan, pass)
        }
        ApproveScope::Segments(ids) => {
            let nodes: BTreeMap<&str, &SpeechNode> = plan
                .speech_nodes()
                .map(|n| (n.segment.as_str(), n))
                .collect();
            let mut out = Vec::new();
            let mut outcome = ApproveOutcome::default();
            for id in ids {
                match nodes.get(id.as_str()) {
                    Some(n) => out.push(*n),
                    None => outcome.refused.push(Refusal {
                        segment: id.clone(),
                        code: "unknown",
                    }),
                }
            }
            return approve_nodes(out, outcome, store, production, scope, by);
        }
    };
    approve_nodes(
        wanted,
        ApproveOutcome::default(),
        store,
        production,
        scope,
        by,
    )
}

fn approve_nodes(
    nodes: Vec<&SpeechNode>,
    mut outcome: ApproveOutcome,
    store: &mut SegmentStore,
    production: &mut ProductionStore,
    scope: &ApproveScope,
    by: &str,
) -> Result<ApproveOutcome, BookError> {
    let mut records = Vec::new();
    for node in nodes {
        let (state, version) = part_state(store, node);
        match (state, version) {
            (PartState::Approved, _) => outcome.already.push(node.segment.clone()),
            (PartState::Checked, Some(n)) => {
                let v = store
                    .record(&node.segment)
                    .and_then(|r| r.version(n))
                    .ok_or(BookError::NotFound)?;
                records.push(Approval {
                    at_ms: now_ms(),
                    segment: node.segment.clone(),
                    version: n,
                    pcm_sha256: store.content_hash(v)?,
                    fingerprint: node.fingerprint.speech.clone(),
                    scope: scope.label(),
                    by: by.to_owned(),
                });
                outcome.approved.push((node.segment.clone(), n));
            }
            (state, _) => outcome.refused.push(Refusal {
                segment: node.segment.clone(),
                code: match state {
                    PartState::Planned => "planned",
                    PartState::Stale => "stale",
                    PartState::Rendered => "unchecked",
                    PartState::Faulty => "faulty",
                    PartState::Rejected => "rejected",
                    PartState::Checked | PartState::Approved => "unknown",
                },
            }),
        }
    }
    if !outcome.approved.is_empty() {
        store.approve_many(&outcome.approved)?;
        production.record_approvals(records)?;
    }
    Ok(outcome)
}

/// One finding of [`check_production`]. Ids and codes only.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CheckFinding {
    pub code: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub segment: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

fn finding(code: &'static str, segment: Option<&str>, detail: Option<&str>) -> CheckFinding {
    CheckFinding {
        code,
        segment: segment.map(str::to_owned),
        detail: detail.map(str::to_owned),
    }
}

/// Consistency of the production state with the plan and the segment store: sort keys in plot
/// order, ids remembered, passes that name something that exists, approvals on record.
pub fn check_production(
    plan: &RenderPlan,
    store: &SegmentStore,
    production: &ProductionStore,
) -> Vec<CheckFinding> {
    let mut out = Vec::new();
    let mut last: Option<&str> = None;
    for n in plan.speech_nodes() {
        match production.key(&n.segment) {
            None => out.push(finding("sort_key_missing", Some(&n.segment), None)),
            Some(k) => {
                if last.is_some_and(|l| l >= k) {
                    out.push(finding("sort_key_order", Some(&n.segment), None));
                }
                last = Some(k);
            }
        }
        if !production.seen(&n.segment) {
            out.push(finding("id_not_remembered", Some(&n.segment), None));
        }
    }
    let roles: BTreeSet<&str> = plan.speech_nodes().map(|n| n.role.as_str()).collect();
    let chapters: BTreeSet<&str> = plan.chapters.iter().map(|c| c.id.as_str()).collect();
    let segments: BTreeSet<&str> = plan.speech_nodes().map(|n| n.segment.as_str()).collect();
    let models: BTreeSet<&str> = plan
        .speech_nodes()
        .map(|n| n.model_revision.as_str())
        .collect();
    for pass in production.passes() {
        let s = &pass.selector;
        let unknown = s.roles.iter().any(|r| !roles.contains(r.as_str()))
            || s.chapters.iter().any(|c| !chapters.contains(c.as_str()))
            || s.segments.iter().any(|c| !segments.contains(c.as_str()))
            || s.models.iter().any(|m| !models.contains(m.as_str()));
        if unknown {
            out.push(finding("pass_selector_unknown", None, Some(&pass.id)));
        }
        if pass_nodes(plan, pass).is_empty() {
            out.push(finding("pass_empty", None, Some(&pass.id)));
        }
        if let Some(m) = &pass.awaiting_model
            && !models.contains(m.as_str())
        {
            out.push(finding("pass_awaiting_unknown_model", None, Some(&pass.id)));
        }
    }
    for n in plan.speech_nodes() {
        let (state, version) = part_state(store, n);
        if state == PartState::Approved
            && let Some(v) = version
            && !production
                .approvals()
                .iter()
                .any(|a| a.segment == n.segment && a.version == v)
        {
            out.push(finding("approval_unrecorded", Some(&n.segment), None));
        }
    }
    out
}
