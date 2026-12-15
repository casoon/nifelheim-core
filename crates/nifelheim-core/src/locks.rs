//! Lock of approved parts against agents (ADR 0021).
//!
//! An approved part is locked for an [`Actor::Agent`]: every writing core path that could change
//! it asks [`Core::ensure_unlocked`] first. A person (`Actor::Human`: Studio, CLI) is never
//! locked. An agent can lift the lock itself, as its own explicit step ([`Core::production_unlock`],
//! with a reason), which is logged in `audiobook/audit.jsonl` *before* anything changes, preceded
//! by a snapshot of the text state. The lock is derived from the approval; only the exception is
//! stored (`locks.json`, see `nifelheim_audiobook::LockStore`). Nothing here carries manuscript
//! text, paths or audio: ids, codes, counts and the reason the caller gave.

use std::{
    collections::{BTreeMap, BTreeSet},
    io::Write as _,
    path::{Path, PathBuf},
    sync::Mutex,
};

use nifelheim_audiobook::{
    Disposition, LockState, LockStore, MontageOptions, ProductionStore, RenderPlan, STATE_DIR,
    SegmentStore, Unlock, lock_state, pass_nodes, selected_hash,
};
use nifelheim_domain::ProjectId;
use nifelheim_engine::Engine;
use nifelheim_onml::Document;
use nifelheim_project::{now_ms, write_atomic};
use serde::{Deserialize, Serialize};

use crate::{Core, CoreError, Event};

/// File of the protocol below `<project>/audiobook/`.
pub const AUDIT_FILE: &str = "audit.jsonl";
/// Directory of the snapshots below `<project>/audiobook/`.
pub const HISTORY_DIR: &str = "history";
/// Lifts of the lock one client may make per hour unless a person changed the setting.
pub const DEFAULT_UNLOCK_LIMIT: u32 = 20;
/// The window of the rate limit.
pub const RATE_WINDOW_MS: i64 = 3_600_000;
/// Longest reason (characters).
pub const MAX_REASON_CHARS: usize = 200;
/// Parts an error names at most.
pub const MAX_ERROR_PARTS: usize = 20;
const MAX_NAME_CHARS: usize = 64;

/// Serializes read-modify-write of `locks.json` and appends to the protocol in this process.
static LOCK_FILES: Mutex<()> = Mutex::new(());

fn blocking_err(_: tokio::task::JoinError) -> CoreError {
    CoreError::InvalidInput("task")
}

/// Who acts. Anything that is not known to be a person is an agent: a missing identity must
/// never open a lock (fail closed), so the default is an agent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Actor {
    /// A person at the Studio or the command line. Never locked.
    Human { name: String },
    /// An agent (MCP, REST client). Locked out of approved parts until the lock is lifted.
    Agent { client: String },
}

impl Default for Actor {
    fn default() -> Self {
        Self::agent("unknown")
    }
}

/// Keeps letters, digits and a few separators, at most [`MAX_NAME_CHARS`] characters: a name
/// goes into the protocol and must not break its lines.
fn clean_name(raw: &str, fallback: &str) -> String {
    let name: String = raw
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || matches!(c, '.' | '_' | '-' | ':' | '@') {
                c
            } else {
                '_'
            }
        })
        .take(MAX_NAME_CHARS)
        .collect();
    if name.chars().all(|c| c == '_') {
        fallback.to_owned()
    } else {
        name
    }
}

impl Actor {
    pub fn human(name: &str) -> Self {
        Self::Human {
            name: clean_name(name, "user"),
        }
    }

    pub fn agent(client: &str) -> Self {
        Self::Agent {
            client: clean_name(client, "unknown"),
        }
    }

    pub fn is_human(&self) -> bool {
        matches!(self, Self::Human { .. })
    }

    /// The name without the origin prefix.
    pub fn name(&self) -> &str {
        match self {
            Self::Human { name } => name,
            Self::Agent { client } => client,
        }
    }

    /// `human:<name>` or `agent:<client>`: the form protocol and events carry.
    pub fn by(&self) -> String {
        match self {
            Self::Human { name } => format!("human:{name}"),
            Self::Agent { client } => format!("agent:{client}"),
        }
    }

    /// Fails for an agent: what only a person decides (`approve`, `adopt`, `setting`).
    pub fn require_human(&self, what: &'static str) -> Result<(), CoreError> {
        if self.is_human() {
            Ok(())
        } else {
            Err(CoreError::HumanRequired(what))
        }
    }
}

/// What a lock operation reaches.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LockScope {
    Segments(Vec<String>),
    Chapter(String),
    Pass(String),
    All,
}

impl LockScope {
    /// `segment:<id>`, `chapter:<id>`, `pass:<id>` or `all` (the scopes of ADR 0017).
    pub fn parse(s: &str) -> Result<Self, CoreError> {
        let id = |v: &str| -> Result<String, CoreError> {
            if v.is_empty() || v.chars().count() > 128 || v.chars().any(char::is_control) {
                Err(CoreError::InvalidInput("scope"))
            } else {
                Ok(v.to_owned())
            }
        };
        match s.split_once(':') {
            None if s == "all" => Ok(Self::All),
            Some(("segment", v)) => Ok(Self::Segments(vec![id(v)?])),
            Some(("chapter", v)) => Ok(Self::Chapter(id(v)?)),
            Some(("pass", v)) => Ok(Self::Pass(id(v)?)),
            _ => Err(CoreError::InvalidInput("scope")),
        }
    }

    /// The form of the protocol and the events.
    pub fn label(&self) -> String {
        match self {
            Self::Segments(ids) if ids.len() == 1 => format!("segment:{}", ids[0]),
            Self::Segments(ids) => format!("segments:{}", ids.len()),
            Self::Chapter(c) => format!("chapter:{c}"),
            Self::Pass(p) => format!("pass:{p}"),
            Self::All => "all".to_owned(),
        }
    }

    fn is_all(&self) -> bool {
        matches!(self, Self::All)
    }
}

/// Lock state of a group of parts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AggregateState {
    Locked,
    Unlocked,
    Open,
    /// Parts in different states.
    Partial,
}

impl AggregateState {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Locked => "locked",
            Self::Unlocked => "unlocked",
            Self::Open => "open",
            Self::Partial => "partial",
        }
    }

    fn of(locked: usize, unlocked: usize, open: usize) -> Self {
        match (locked, unlocked, open) {
            (0, 0, _) => Self::Open,
            (_, 0, 0) => Self::Locked,
            (0, _, 0) => Self::Unlocked,
            _ => Self::Partial,
        }
    }
}

/// One speech part. No text.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PartLock {
    pub segment: String,
    pub chapter: String,
    pub state: LockState,
    /// The selected version.
    pub version: Option<u32>,
    pub approved_at_ms: Option<i64>,
    pub approved_by: Option<String>,
    pub unlocked_at_ms: Option<i64>,
    pub unlocked_by: Option<String>,
    pub unlocked_reason: Option<String>,
    pub unlock_snapshot: Option<String>,
    /// An unlock entry exists but the part changed since: the lock cannot be set again, the
    /// part needs a new approval.
    pub broken_unlock: bool,
    /// The approved audio is outdated against the plan (text, casting or model changed).
    pub approved_affected: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ChapterLock {
    pub chapter: String,
    pub state: AggregateState,
    pub locked: usize,
    pub unlocked: usize,
    pub open: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LockReport {
    pub work: AggregateState,
    pub locked: usize,
    pub unlocked: usize,
    pub open: usize,
    /// Approved parts whose audio is outdated against the plan.
    pub approved_affected: usize,
    pub chapters: Vec<ChapterLock>,
    pub parts: Vec<PartLock>,
}

/// Result of [`Core::production_unlock`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct UnlockOutcome {
    /// Parts unlocked now.
    pub unlocked: Vec<String>,
    /// Parts that were unlocked already.
    pub already: Vec<String>,
    /// Parts that are not approved (nothing to unlock).
    pub open: Vec<String>,
    /// Segment ids of the scope that are not in the plan.
    pub unknown: Vec<String>,
    /// Id of the snapshot taken before; `None` if nothing was unlocked.
    pub snapshot: Option<String>,
}

/// Result of [`Core::production_relock`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct RelockOutcome {
    /// Parts locked again.
    pub relocked: Vec<String>,
    /// Parts that were locked already (or not approved).
    pub already: Vec<String>,
    /// Parts that changed after the unlock: they cannot be locked again, they need a new
    /// approval.
    pub changed: Vec<String>,
    pub unknown: Vec<String>,
}

/// What a protocol line records.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuditAction {
    Unlock,
    Relock,
    /// An agent tried to change locked parts.
    Blocked,
    /// An agent changed unlocked parts.
    ChangeInUnlocked,
}

/// One line of `audiobook/audit.jsonl`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuditEntry {
    pub at_ms: i64,
    /// `human:<name>` or `agent:<client>`.
    pub actor: String,
    pub action: AuditAction,
    /// Scope of an unlock or relock, `-` otherwise.
    pub scope: String,
    pub count: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot: Option<String>,
    /// The reason of an unlock.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// The operation a blocked or unlocked change belongs to (`render`, `select`, ...).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub operation: Option<String>,
}

/// State a lock event reports.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LockChange {
    Locked,
    Unlocked,
}

fn audit_path(root: &Path) -> PathBuf {
    root.join(STATE_DIR).join(AUDIT_FILE)
}

/// Appends one line and waits until it is on disk. A failure is an error: the operation the
/// line belongs to does not happen (fail closed).
fn append_audit(root: &Path, entry: &AuditEntry) -> Result<(), CoreError> {
    let path = audit_path(root);
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let mut line = serde_json::to_vec(entry).map_err(|_| CoreError::InvalidInput("audit"))?;
    line.push(b'\n');
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)?;
    f.write_all(&line)?;
    f.sync_all()?;
    Ok(())
}

fn read_audit(root: &Path) -> Result<Vec<AuditEntry>, CoreError> {
    let bytes = match std::fs::read(audit_path(root)) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e.into()),
    };
    Ok(bytes
        .split(|b| *b == b'\n')
        .filter(|l| !l.is_empty())
        .filter_map(|l| serde_json::from_slice(l).ok())
        .collect())
}

fn entry(actor: &Actor, action: AuditAction, scope: &str, count: usize) -> AuditEntry {
    AuditEntry {
        at_ms: now_ms(),
        actor: actor.by(),
        action,
        scope: scope.to_owned(),
        count,
        snapshot: None,
        reason: None,
        operation: None,
    }
}

/// The text state before a lock is lifted: the document, `production.json`, `casting.json` and
/// `locks.json` below `audiobook/history/<id>/`. Audio is not copied (every version stays in
/// the segment store). Returns the id.
fn take_snapshot(root: &Path, document: &str) -> Result<String, CoreError> {
    let history = root.join(STATE_DIR).join(HISTORY_DIR);
    std::fs::create_dir_all(&history)?;
    let base = format!("{:013}", now_ms());
    let (id, dir) = (0..1000)
        .map(|n| {
            let id = if n == 0 {
                base.clone()
            } else {
                format!("{base}-{n}")
            };
            let dir = history.join(&id);
            (id, dir)
        })
        .find(|(_, dir)| !dir.exists())
        .ok_or(CoreError::InvalidInput("snapshot"))?;
    std::fs::create_dir(&dir)?;
    write_atomic(&dir.join("document.onml"), document.as_bytes())?;
    for name in [
        nifelheim_audiobook::PRODUCTION_FILE,
        nifelheim_audiobook::CASTING_FILE,
        nifelheim_audiobook::LOCKS_FILE,
    ] {
        match std::fs::read(root.join(name)) {
            Ok(bytes) => write_atomic(&dir.join(name), &bytes)?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
    }
    Ok(id)
}

/// `(segment, chapter)` pairs of a scope and the ids of it that are not in the plan.
type ScopeParts = (Vec<(String, String)>, Vec<String>);

/// Segments of `scope` with their chapters, and the ids of the scope that are not in the plan.
fn resolve_scope(
    plan: &RenderPlan,
    production: &ProductionStore,
    scope: &LockScope,
) -> Result<ScopeParts, CoreError> {
    let all: Vec<(String, String)> = plan
        .speech_nodes()
        .map(|n| (n.segment.clone(), n.chapter.clone()))
        .collect();
    match scope {
        LockScope::All => Ok((all, Vec::new())),
        LockScope::Chapter(c) => {
            if !plan.chapters.iter().any(|ch| &ch.id == c) {
                return Err(CoreError::NotFound("chapter"));
            }
            Ok((all.into_iter().filter(|(_, ch)| ch == c).collect(), vec![]))
        }
        LockScope::Pass(id) => {
            let pass = production.pass(id).ok_or(CoreError::NotFound("pass"))?;
            Ok((
                pass_nodes(plan, pass)
                    .iter()
                    .map(|n| (n.segment.clone(), n.chapter.clone()))
                    .collect(),
                vec![],
            ))
        }
        LockScope::Segments(ids) => {
            let mut found = Vec::new();
            let mut unknown = Vec::new();
            for id in ids {
                match all.iter().find(|(s, _)| s == id) {
                    Some(p) => found.push(p.clone()),
                    None => unknown.push(id.clone()),
                }
            }
            Ok((found, unknown))
        }
    }
}

/// Rate limit of an agent's lifts (ADR 0021, question 1).
fn check_rate(
    root: &Path,
    actor: &Actor,
    scope: &LockScope,
    limit: u32,
    now: i64,
) -> Result<(), CoreError> {
    let recent: Vec<AuditEntry> = read_audit(root)?
        .into_iter()
        .filter(|e| e.action == AuditAction::Unlock && e.at_ms > now - RATE_WINDOW_MS)
        .collect();
    let own = recent.iter().filter(|e| e.actor == actor.by()).count();
    if own >= limit as usize {
        return Err(CoreError::UnlockRateLimited("client"));
    }
    if scope.is_all()
        && recent
            .iter()
            .any(|e| e.scope == "all" && e.actor.starts_with("agent:"))
    {
        return Err(CoreError::UnlockRateLimited("all"));
    }
    Ok(())
}

/// What the agent render policy decided.
#[derive(Debug, Default)]
pub(crate) struct RenderPolicy {
    /// Locked parts left out of the run.
    pub skipped_locked: Vec<String>,
    /// Unlocked, outdated parts the agent may replace now.
    pub replace: Vec<String>,
}

impl<E: Engine + 'static> Core<E> {
    /// Runs `f` with the stores of the project off the async threads; one writer at a time.
    async fn with_locks<R: Send + 'static>(
        &self,
        project: ProjectId,
        f: impl FnOnce(
            &Path,
            &mut SegmentStore,
            &mut ProductionStore,
            &mut LockStore,
        ) -> Result<R, CoreError>
        + Send
        + 'static,
    ) -> Result<R, CoreError> {
        let root = self.project_root(project).await?;
        tokio::task::spawn_blocking(move || {
            let _guard = LOCK_FILES.lock().unwrap_or_else(|p| p.into_inner());
            let mut store = SegmentStore::open(&root)?;
            let mut production = ProductionStore::open(&root)?;
            let mut locks = LockStore::open(&root)?;
            f(&root, &mut store, &mut production, &mut locks)
        })
        .await
        .map_err(blocking_err)?
    }

    /// The lock state of every part, per chapter and for the work. Reads only; no text.
    pub async fn production_locks(
        &self,
        project: ProjectId,
        doc: &Document,
        montage: MontageOptions,
    ) -> Result<LockReport, CoreError> {
        let plan = self.audiobook_plan(project, doc, montage).await?;
        self.with_locks(project, move |_, store, production, locks| {
            let mut parts = Vec::new();
            for node in plan.speech_nodes() {
                let (state, entry) = lock_state(store, locks, &node.segment);
                let selected = store
                    .record(&node.segment)
                    .and_then(|r| r.selected_version())
                    .map(|v| v.n);
                let approval = selected.and_then(|n| {
                    production
                        .approvals()
                        .iter()
                        .rev()
                        .find(|a| a.segment == node.segment && a.version == n)
                });
                let affected = state != LockState::Open
                    && matches!(
                        store.classify(node),
                        Disposition::Stale { approved: true, .. }
                    );
                parts.push(PartLock {
                    segment: node.segment.clone(),
                    chapter: node.chapter.clone(),
                    state,
                    version: selected,
                    approved_at_ms: approval.map(|a| a.at_ms),
                    approved_by: approval.map(|a| a.by.clone()),
                    unlocked_at_ms: entry.map(|u| u.at_ms),
                    unlocked_by: entry.map(|u| u.by.clone()),
                    unlocked_reason: entry.map(|u| u.reason.clone()),
                    unlock_snapshot: entry.map(|u| u.snapshot.clone()),
                    broken_unlock: state == LockState::Open
                        && locks.of(&node.segment).next().is_some(),
                    approved_affected: affected,
                });
            }
            let count = |s: LockState| parts.iter().filter(|p| p.state == s).count();
            let (locked, unlocked, open) = (
                count(LockState::Locked),
                count(LockState::Unlocked),
                count(LockState::Open),
            );
            let chapters = plan
                .chapters
                .iter()
                .map(|c| {
                    let of = |s: LockState| {
                        parts
                            .iter()
                            .filter(|p| p.chapter == c.id && p.state == s)
                            .count()
                    };
                    let (l, u, o) = (
                        of(LockState::Locked),
                        of(LockState::Unlocked),
                        of(LockState::Open),
                    );
                    ChapterLock {
                        chapter: c.id.clone(),
                        state: AggregateState::of(l, u, o),
                        locked: l,
                        unlocked: u,
                        open: o,
                    }
                })
                .collect();
            Ok(LockReport {
                work: AggregateState::of(locked, unlocked, open),
                locked,
                unlocked,
                open,
                approved_affected: parts.iter().filter(|p| p.approved_affected).count(),
                chapters,
                parts,
            })
        })
        .await
    }

    /// Lifts the lock of the approved parts in `scope`: an explicit step of its own. An agent
    /// needs a reason (up to 200 characters), stays within the rate limit and gets one
    /// snapshot of the text state per call; a person needs none of it but is logged all the
    /// same. The protocol line is written before the lock changes; if it or the snapshot
    /// fails, nothing is unlocked.
    pub async fn production_unlock(
        &self,
        project: ProjectId,
        doc: &Document,
        montage: MontageOptions,
        scope: LockScope,
        actor: &Actor,
        reason: &str,
    ) -> Result<UnlockOutcome, CoreError> {
        let reason: String = reason
            .chars()
            .map(|c| if c.is_control() { ' ' } else { c })
            .collect::<String>()
            .trim()
            .to_owned();
        if reason.chars().count() > MAX_REASON_CHARS || (!actor.is_human() && reason.is_empty()) {
            return Err(CoreError::InvalidInput("reason"));
        }
        let limit = self.unlock_limit().await?;
        let plan = self.audiobook_plan(project, doc, montage).await?;
        let document = nifelheim_onml::write(doc);
        let label = scope.label();
        let (by, human) = (actor.by(), actor.is_human());
        let (event_scope, event_by) = (label.clone(), by.clone());
        let actor = actor.clone();
        let outcome = self
            .with_locks(project, move |root, store, production, locks| {
                let (parts, unknown) = resolve_scope(&plan, production, &scope)?;
                let mut out = UnlockOutcome {
                    unknown,
                    ..UnlockOutcome::default()
                };
                let mut entries = Vec::new();
                for (segment, _) in &parts {
                    match lock_state(store, locks, segment).0 {
                        LockState::Locked => {
                            let (version, pcm) = selected_hash(store, segment)
                                .ok_or(CoreError::NotFound("segment"))?;
                            entries.push((segment.clone(), version, pcm));
                        }
                        LockState::Unlocked => out.already.push(segment.clone()),
                        LockState::Open => out.open.push(segment.clone()),
                    }
                }
                if entries.is_empty() {
                    return Ok(out);
                }
                if !human {
                    check_rate(root, &actor, &scope, limit, now_ms())?;
                }
                let snapshot = take_snapshot(root, &document)?;
                let mut line = entry(&actor, AuditAction::Unlock, &label, entries.len());
                line.snapshot = Some(snapshot.clone());
                line.reason = Some(reason.clone());
                append_audit(root, &line)?;
                for (segment, version, pcm) in entries {
                    out.unlocked.push(segment.clone());
                    locks.add(Unlock {
                        at_ms: 0,
                        segment,
                        version,
                        pcm_sha256: pcm,
                        scope: label.clone(),
                        by: by.clone(),
                        reason: reason.clone(),
                        snapshot: snapshot.clone(),
                    });
                }
                locks.save()?;
                out.snapshot = Some(snapshot);
                Ok(out)
            })
            .await?;
        if !outcome.unlocked.is_empty() {
            self.inner.bus.emit(Event::ApprovalLockChanged {
                project_id: project,
                scope: event_scope,
                state: LockChange::Unlocked,
                by: event_by,
                count: outcome.unlocked.len(),
            });
        }
        tracing::info!(project_id = %project, count = outcome.unlocked.len(), "approval lock lifted");
        Ok(outcome)
    }

    /// Sets the lock again for the parts in `scope` that are unchanged since the unlock. A part
    /// that was changed meanwhile is reported in `changed`; it needs a new approval.
    pub async fn production_relock(
        &self,
        project: ProjectId,
        doc: &Document,
        montage: MontageOptions,
        scope: LockScope,
        actor: &Actor,
    ) -> Result<RelockOutcome, CoreError> {
        let plan = self.audiobook_plan(project, doc, montage).await?;
        let label = scope.label();
        let (event_scope, event_by) = (label.clone(), actor.by());
        let actor = actor.clone();
        let outcome = self
            .with_locks(project, move |root, store, production, locks| {
                let (parts, unknown) = resolve_scope(&plan, production, &scope)?;
                let mut out = RelockOutcome {
                    unknown,
                    ..RelockOutcome::default()
                };
                let mut drop_entries = Vec::new();
                for (segment, _) in &parts {
                    match lock_state(store, locks, segment).0 {
                        LockState::Unlocked => {
                            out.relocked.push(segment.clone());
                            drop_entries.push(segment.clone());
                        }
                        LockState::Locked => out.already.push(segment.clone()),
                        LockState::Open => {
                            if locks.of(segment).next().is_some() {
                                out.changed.push(segment.clone());
                                drop_entries.push(segment.clone());
                            } else {
                                out.already.push(segment.clone());
                            }
                        }
                    }
                }
                if drop_entries.is_empty() {
                    return Ok(out);
                }
                if !out.relocked.is_empty() {
                    let line = entry(&actor, AuditAction::Relock, &label, out.relocked.len());
                    append_audit(root, &line)?;
                }
                locks.remove(&drop_entries);
                locks.save()?;
                Ok(out)
            })
            .await?;
        if !outcome.relocked.is_empty() {
            self.inner.bus.emit(Event::ApprovalLockChanged {
                project_id: project,
                scope: event_scope,
                state: LockChange::Locked,
                by: event_by,
                count: outcome.relocked.len(),
            });
        }
        Ok(outcome)
    }

    /// The protocol of the project, oldest first. Ids, codes, counts and reasons.
    pub async fn production_audit(&self, project: ProjectId) -> Result<Vec<AuditEntry>, CoreError> {
        let root = self.project_root(project).await?;
        tokio::task::spawn_blocking(move || read_audit(&root))
            .await
            .map_err(blocking_err)?
    }

    /// Fails with `approved_locked` if an agent would change a locked part among `segments`.
    /// A person is never locked. The attempt is logged and published.
    pub async fn ensure_unlocked(
        &self,
        project: ProjectId,
        actor: &Actor,
        operation: &'static str,
        segments: &[String],
    ) -> Result<(), CoreError> {
        if actor.is_human() || segments.is_empty() {
            return Ok(());
        }
        let wanted: BTreeSet<String> = segments.iter().cloned().collect();
        let locked: Vec<String> = self
            .with_locks(project, move |_, store, _, locks| {
                Ok(wanted
                    .into_iter()
                    .filter(|s| lock_state(store, locks, s).0 == LockState::Locked)
                    .collect())
            })
            .await?;
        if locked.is_empty() {
            return Ok(());
        }
        self.note_blocked(project, actor, operation, locked.len())
            .await;
        Err(CoreError::ApprovedLocked {
            parts: locked.iter().take(MAX_ERROR_PARTS).cloned().collect(),
            count: locked.len(),
        })
    }

    /// Logs and publishes that an agent was kept from `count` locked parts. A protocol that
    /// cannot be written does not turn the refusal into a success.
    pub(crate) async fn note_blocked(
        &self,
        project: ProjectId,
        actor: &Actor,
        operation: &'static str,
        count: usize,
    ) {
        if let Ok(root) = self.project_root(project).await {
            let mut line = entry(actor, AuditAction::Blocked, "-", count);
            line.operation = Some(operation.to_owned());
            let _ = tokio::task::spawn_blocking(move || {
                let _guard = LOCK_FILES.lock().unwrap_or_else(|p| p.into_inner());
                append_audit(&root, &line)
            })
            .await;
        }
        self.inner.bus.emit(Event::ApprovedChangeBlocked {
            project_id: project,
            count,
            by: actor.by(),
        });
    }

    /// For a change of the document or the casting an agent makes: refuses it if the speech of
    /// a locked part would change or the part would vanish (compares the plans before and
    /// after).
    pub async fn ensure_plan_change_unlocked(
        &self,
        project: ProjectId,
        actor: &Actor,
        operation: &'static str,
        before: &RenderPlan,
        after: &RenderPlan,
    ) -> Result<(), CoreError> {
        if actor.is_human() {
            return Ok(());
        }
        let now: BTreeMap<&str, &str> = after
            .speech_nodes()
            .map(|n| (n.segment.as_str(), n.fingerprint.speech.as_str()))
            .collect();
        let changed: Vec<String> = before
            .speech_nodes()
            .filter(|n| now.get(n.segment.as_str()) != Some(&n.fingerprint.speech.as_str()))
            .map(|n| n.segment.clone())
            .collect();
        self.ensure_unlocked(project, actor, operation, &changed)
            .await
    }

    /// For a new ONML document an agent wants to save (the ONML edit tools call it):
    /// refuses it if it changes or removes a locked part.
    pub async fn ensure_document_unlocked(
        &self,
        project: ProjectId,
        actor: &Actor,
        before: &Document,
        after: &Document,
        montage: MontageOptions,
    ) -> Result<(), CoreError> {
        if actor.is_human() {
            return Ok(());
        }
        let b = self.audiobook_plan(project, before, montage).await?;
        let a = self.audiobook_plan(project, after, montage).await?;
        self.ensure_plan_change_unlocked(project, actor, "document", &b, &a)
            .await
    }

    /// As [`update_casting`](Self::update_casting) for a caller that may be an agent: a change
    /// that would alter the speech of a locked part is refused (`doc`: the document the plans
    /// are made for).
    pub async fn update_casting_as<R, F>(
        &self,
        project: ProjectId,
        actor: &Actor,
        doc: &Document,
        montage: MontageOptions,
        f: F,
    ) -> Result<(nifelheim_audiobook::Casting, R), CoreError>
    where
        R: Send + 'static,
        F: FnOnce(&mut nifelheim_audiobook::Casting) -> Result<R, CoreError> + Send + 'static,
    {
        if actor.is_human() {
            return self.update_casting(project, f).await;
        }
        let current = self.casting(project).await?;
        let mut next = current.clone();
        let result = f(&mut next)?;
        let before = self
            .render_plan_for(&current, doc, Some(project), montage)
            .await?;
        let after = self
            .render_plan_for(&next, doc, Some(project), montage)
            .await?;
        self.ensure_plan_change_unlocked(project, actor, "casting", &before, &after)
            .await?;
        let (saved, ()) = self
            .update_casting(project, move |c| {
                *c = next;
                Ok(())
            })
            .await?;
        Ok((saved, result))
    }

    /// What an agent's render run may do with locked and unlocked parts (see
    /// `audiobook_render`). Names that bypass the lock (`allow_replace`, `rerender`) fail.
    pub(crate) async fn render_policy(
        &self,
        project: ProjectId,
        actor: &Actor,
        wanted: &[nifelheim_audiobook::SpeechNode],
        named: &BTreeSet<String>,
        only: Option<&[String]>,
        rerender: &BTreeSet<String>,
    ) -> Result<RenderPolicy, CoreError> {
        let nodes: Vec<nifelheim_audiobook::SpeechNode> = wanted.to_vec();
        let named = named.clone();
        let rerender = rerender.clone();
        let only_one = only.and_then(|o| (o.len() == 1).then(|| o[0].clone()));
        let (locked_named, policy) = self
            .with_locks(project, move |_, store, _, locks| {
                let locked = |s: &str| lock_state(store, locks, s).0 == LockState::Locked;
                let mut bypass: Vec<String> = named
                    .iter()
                    .chain(rerender.iter())
                    .filter(|s| locked(s))
                    .cloned()
                    .collect();
                if let Some(one) = only_one
                    && locked(&one)
                {
                    bypass.push(one);
                }
                bypass.sort();
                bypass.dedup();
                let mut policy = RenderPolicy::default();
                for n in &nodes {
                    match lock_state(store, locks, &n.segment).0 {
                        LockState::Locked => policy.skipped_locked.push(n.segment.clone()),
                        LockState::Unlocked => {
                            if matches!(
                                store.classify(n),
                                Disposition::Stale { approved: true, .. }
                            ) || rerender.contains(&n.segment)
                            {
                                policy.replace.push(n.segment.clone());
                            }
                        }
                        LockState::Open => {}
                    }
                }
                Ok((bypass, policy))
            })
            .await?;
        if !locked_named.is_empty() {
            self.note_blocked(project, actor, "render", locked_named.len())
                .await;
            return Err(CoreError::ApprovedLocked {
                parts: locked_named.iter().take(MAX_ERROR_PARTS).cloned().collect(),
                count: locked_named.len(),
            });
        }
        if !policy.skipped_locked.is_empty() {
            self.note_blocked(project, actor, "render", policy.skipped_locked.len())
                .await;
        }
        if !policy.replace.is_empty() {
            let root = self.project_root(project).await?;
            let mut line = entry(
                actor,
                AuditAction::ChangeInUnlocked,
                "-",
                policy.replace.len(),
            );
            line.operation = Some("render".to_owned());
            tokio::task::spawn_blocking(move || {
                let _guard = LOCK_FILES.lock().unwrap_or_else(|p| p.into_inner());
                append_audit(&root, &line)
            })
            .await
            .map_err(blocking_err)??;
        }
        Ok(policy)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_unknown_caller_is_an_agent() {
        assert!(!Actor::default().is_human());
        assert_eq!(Actor::default().by(), "agent:unknown");
        assert!(Actor::default().require_human("approve").is_err());
        assert!(Actor::human("Jörn").require_human("approve").is_ok());
    }

    #[test]
    fn names_cannot_break_a_protocol_line() {
        let a = Actor::agent("evil\n{\"action\":\"x\"}\t\u{0}");
        assert!(!a.by().contains(['\n', '\t', '"', '{', ' ']), "{}", a.by());
        assert_eq!(Actor::agent("").by(), "agent:unknown");
        assert_eq!(Actor::human("  ").by(), "human:user");
        assert_eq!(
            Actor::agent(&"a".repeat(500)).name().chars().count(),
            MAX_NAME_CHARS
        );
    }

    #[test]
    fn scopes_parse_like_the_approval_scopes() {
        assert_eq!(LockScope::parse("all").unwrap(), LockScope::All);
        assert_eq!(
            LockScope::parse("chapter:c2").unwrap(),
            LockScope::Chapter("c2".into())
        );
        assert_eq!(LockScope::parse("pass:p1").unwrap().label(), "pass:p1");
        assert_eq!(
            LockScope::parse("segment:s1").unwrap().label(),
            "segment:s1"
        );
        for bad in [
            "",
            "segment",
            "segment:",
            "chapter:\n",
            "everything",
            "all:x",
        ] {
            assert!(LockScope::parse(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn aggregate_states() {
        use AggregateState::*;
        assert_eq!(AggregateState::of(0, 0, 0), Open);
        assert_eq!(AggregateState::of(3, 0, 0), Locked);
        assert_eq!(AggregateState::of(0, 2, 0), Unlocked);
        assert_eq!(AggregateState::of(0, 0, 4), Open);
        assert_eq!(AggregateState::of(1, 1, 0), Partial);
        assert_eq!(AggregateState::of(2, 0, 1), Partial);
    }
}
