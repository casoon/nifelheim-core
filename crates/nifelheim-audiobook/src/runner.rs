//! Renders what the plan needs and nothing else, and survives an interruption.
//!
//! The runner walks the speech nodes in plan order. A node with a fresh version is reused; a
//! missing or outdated one is synthesized, stored as a new version (persisted before the next
//! segment starts) and, with the quality check on, checked and retried within the limit. A
//! released segment whose fingerprint changed is *held* unless it is named in
//! `allow_replace`. After a crash the next run finds every finished segment in the state and
//! renders only the rest.

use std::{collections::BTreeSet, future::Future};

use nifelheim_audio::AudioBuffer;
use nifelheim_quality::{Decision, QualityReport, RetryPolicy, decide};
use serde::Serialize;

use crate::{
    error::BookError,
    render_plan::{RenderPlan, SpeechNode},
    versions::{Disposition, ReleaseState, SegmentStore},
};

/// Failure of one synthesis. Code only (NFR-08).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SynthError {
    pub code: String,
    /// Another attempt may succeed (it counts against the retry limit).
    pub retryable: bool,
}

/// Produces the audio of one speech node (an engine behind the core).
pub trait Synth: Send + Sync {
    fn synthesize(
        &self,
        node: &SpeechNode,
    ) -> impl Future<Output = Result<AudioBuffer, SynthError>> + Send;
}

/// Checks a rendered segment (signal checks, ASR comparison).
pub trait Checker: Send + Sync {
    fn check(
        &self,
        node: &SpeechNode,
        audio: &AudioBuffer,
    ) -> impl Future<Output = QualityReport> + Send;
}

#[derive(Debug, Clone, Default)]
pub struct RunOptions {
    /// Check every new version and retry within `retry` (`QA-04`).
    pub quality_check: bool,
    pub retry: RetryPolicy,
    /// Released segments that may be replaced by a new render although their fingerprint
    /// changed (or that were named in `rerender`).
    pub allow_replace: BTreeSet<String>,
    /// Render these segments again although their version is fresh.
    pub rerender: BTreeSet<String>,
    /// Also render again segments whose automatic check failed earlier.
    pub retry_failed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Rendered {
    pub segment: String,
    pub version: u32,
    /// Renders in this run for this segment.
    pub attempts: u32,
    /// `None` without quality check.
    pub checked: Option<bool>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct RunReport {
    pub rendered: Vec<Rendered>,
    /// Segments whose fresh version was kept.
    pub reused: Vec<String>,
    /// Released segments with a changed plan, not replaced for lack of permission.
    pub held: Vec<String>,
    /// Segments that failed the check and used up the retries: manual review.
    pub review: Vec<String>,
    /// The run stopped because of this segment and error code.
    pub failed: Option<(String, String)>,
    /// The stop signal ended the run early.
    pub interrupted: bool,
}

/// Runs the plan. `stop` is asked between segments (the safe point).
pub async fn run<S: Synth, C: Checker>(
    plan: &RenderPlan,
    store: &mut SegmentStore,
    synth: &S,
    checker: &C,
    options: &RunOptions,
    stop: &(dyn Fn() -> bool + Send + Sync),
) -> Result<RunReport, BookError> {
    run_nodes(plan.speech_nodes(), store, synth, checker, options, stop).await
}

impl RunReport {
    /// Appends the report of a later part of the same run.
    pub fn merge(&mut self, other: RunReport) {
        self.rendered.extend(other.rendered);
        self.reused.extend(other.reused);
        self.held.extend(other.held);
        self.review.extend(other.review);
        self.failed = self.failed.take().or(other.failed);
        self.interrupted |= other.interrupted;
    }
}

/// Runs the given speech nodes in the given order (a pass); otherwise as [`run`].
pub async fn run_nodes<'a, S: Synth, C: Checker>(
    nodes: impl IntoIterator<Item = &'a SpeechNode>,
    store: &mut SegmentStore,
    synth: &S,
    checker: &C,
    options: &RunOptions,
    stop: &(dyn Fn() -> bool + Send + Sync),
) -> Result<RunReport, BookError> {
    let mut report = RunReport::default();
    for node in nodes {
        let id = &node.segment;
        let state = store
            .record(id)
            .and_then(|r| r.selected_version())
            .map(|v| v.state);
        let needs = match store.classify(node) {
            Disposition::Missing => true,
            Disposition::Stale { approved, .. } => {
                if approved && !options.allow_replace.contains(id) {
                    report.held.push(id.clone());
                    continue;
                }
                true
            }
            Disposition::Fresh { .. } => {
                let approved = state == Some(ReleaseState::Approved);
                let again = options.rerender.contains(id)
                    || state == Some(ReleaseState::Rejected)
                    || (options.retry_failed && state == Some(ReleaseState::Failed));
                if again && approved && !options.allow_replace.contains(id) {
                    report.held.push(id.clone());
                    continue;
                }
                again
            }
        };
        if !needs {
            report.reused.push(id.clone());
            continue;
        }
        if stop() {
            report.interrupted = true;
            return Ok(report);
        }
        let max = options.retry.max_attempts.max(1);
        let mut attempt = 1u32;
        loop {
            match synth.synthesize(node).await {
                Ok(audio) => {
                    let replace = options.allow_replace.contains(id);
                    let n = store.add_version_with(
                        id,
                        &node.fingerprint.speech,
                        &node.model_revision,
                        &audio,
                        attempt,
                        replace,
                    )?;
                    if !options.quality_check {
                        report.rendered.push(Rendered {
                            segment: id.clone(),
                            version: n,
                            attempts: attempt,
                            checked: None,
                        });
                        break;
                    }
                    let q = checker.check(node, &audio).await;
                    let passed = q.passed();
                    let decision = decide(options.retry, attempt, passed);
                    store.set_quality(id, n, q, decision == Decision::Review)?;
                    match decision {
                        Decision::Accept | Decision::Review => {
                            if decision == Decision::Review {
                                report.review.push(id.clone());
                            }
                            report.rendered.push(Rendered {
                                segment: id.clone(),
                                version: n,
                                attempts: attempt,
                                checked: Some(passed),
                            });
                            break;
                        }
                        Decision::Retry { attempt: next } => attempt = next,
                    }
                }
                Err(e) if e.retryable && attempt < max => attempt += 1,
                Err(e) => {
                    report.failed = Some((id.clone(), e.code));
                    return Ok(report);
                }
            }
        }
    }
    Ok(report)
}
