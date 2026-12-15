//! Partial production: stable parts, passes, production state, approvals and the
//! exchange view. Adapters call these; the logic is in `nifelheim-audiobook`.

use std::path::{Path, PathBuf};

use nifelheim_audio::{AudioBuffer, TrimPolicy, silence_frames};
use nifelheim_audiobook::{
    ApproveOutcome, ApproveScope, CheckFinding, MontageOptions, PartsFile, PartsFormat, Pass,
    ProductionStatus, ProductionStore, RunReport, SegmentStore, Selector, SyncReport, approve,
    assemble_preview, book_format, check_parts, check_production, export_parts, pass_nodes,
    production_status,
};
use nifelheim_domain::ProjectId;
use nifelheim_engine::Engine;
use nifelheim_onml::Document;
use nifelheim_transcribe::Transcriber;
use serde::Serialize;

use crate::{
    Actor, Core, CoreError,
    audiobook::{AwaitingModel, RenderOutcome, RenderRequest, casting_models},
};

fn blocking_err(_: tokio::task::JoinError) -> CoreError {
    CoreError::InvalidInput("task")
}

/// A deviation found by [`Core::production_check`]: the production state or the exchange view.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ProductionFinding {
    /// `state` or `parts`.
    pub area: &'static str,
    pub code: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub segment: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

/// One pass of a production run.
#[derive(Debug, Clone, Serialize)]
pub struct PassRun {
    pub pass: String,
    pub report: Option<RunReport>,
    pub awaiting: Vec<AwaitingModel>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ProductionRun {
    pub plan: nifelheim_audiobook::RenderPlan,
    /// Empty if the casting findings blocked the run.
    pub passes: Vec<PassRun>,
}

impl ProductionRun {
    /// Some part waits for a model.
    pub fn awaiting(&self) -> bool {
        self.passes.iter().any(|p| !p.awaiting.is_empty())
    }
}

/// A pass that waits for a model, with what a person needs to decide on the download.
#[derive(Debug, Clone, Serialize)]
pub struct PassAwaiting {
    pub pass: String,
    #[serde(flatten)]
    pub model: AwaitingModel,
}

/// A chapter for listening to while parts are missing.
#[derive(Debug, Clone)]
pub struct ProductionPreview {
    pub audio: AudioBuffer,
    pub gaps: Vec<nifelheim_audiobook::Gap>,
    pub stale: Vec<String>,
}

impl<E: Engine + 'static> Core<E> {
    /// Runs `f` with the project's production state and segment store off the async threads.
    async fn with_production<R: Send + 'static>(
        &self,
        project: ProjectId,
        f: impl FnOnce(&Path, &mut ProductionStore, &mut SegmentStore) -> Result<R, CoreError>
        + Send
        + 'static,
    ) -> Result<R, CoreError> {
        let root = self.project_root(project).await?;
        tokio::task::spawn_blocking(move || {
            let mut prod = ProductionStore::open(&root)?;
            let mut store = SegmentStore::open(&root)?;
            f(&root, &mut prod, &mut store)
        })
        .await
        .map_err(blocking_err)?
    }

    /// Gives every part of the document its sort key (parts that have one keep it) and creates
    /// the default passes if there are none.
    pub async fn production_sync(
        &self,
        project: ProjectId,
        doc: &Document,
        montage: MontageOptions,
    ) -> Result<SyncReport, CoreError> {
        let plan = self.audiobook_plan(project, doc, montage).await?;
        let ids = nifelheim_onml::all_ids(doc);
        self.with_production(project, move |_, prod, _| {
            prod.remember_ids(ids.iter().map(String::as_str))?;
            let plot: Vec<&str> = plan.speech_nodes().map(|n| n.segment.as_str()).collect();
            let report = prod.sync(&plot)?;
            if prod.passes().is_empty() {
                prod.add_default_passes(&plan)?;
            }
            Ok(report)
        })
        .await
    }

    /// Reads the state; changes nothing.
    pub async fn production_status(
        &self,
        project: ProjectId,
        doc: &Document,
        montage: MontageOptions,
    ) -> Result<ProductionStatus, CoreError> {
        let plan = self.audiobook_plan(project, doc, montage).await?;
        self.with_production(project, move |_, prod, store| {
            Ok(production_status(&plan, store, prod))
        })
        .await
    }

    pub async fn production_passes(&self, project: ProjectId) -> Result<Vec<Pass>, CoreError> {
        self.with_production(project, |_, prod, _| Ok(prod.passes().to_vec()))
            .await
    }

    pub async fn production_add_pass(
        &self,
        project: ProjectId,
        id: &str,
        selector: Selector,
        group_by_voice: bool,
    ) -> Result<(), CoreError> {
        let id = id.to_owned();
        self.with_production(project, move |_, prod, _| {
            Ok(prod.add_pass(&id, selector, group_by_voice)?)
        })
        .await
    }

    pub async fn production_remove_pass(
        &self,
        project: ProjectId,
        id: &str,
    ) -> Result<(), CoreError> {
        let id = id.to_owned();
        self.with_production(project, move |_, prod, _| Ok(prod.remove_pass(&id)?))
            .await
    }

    /// Holds a pass back (`paused`) or lets it run again. A run of all passes skips a paused
    /// pass; naming it explicitly is refused (`pass paused`). Does not stop a run in progress.
    pub async fn production_set_paused(
        &self,
        project: ProjectId,
        id: &str,
        paused: bool,
    ) -> Result<(), CoreError> {
        let id = id.to_owned();
        self.with_production(project, move |_, prod, _| Ok(prod.set_paused(&id, paused)?))
            .await
    }

    /// The passes that wait for a model, with size, license and source from the manifest.
    /// Reads only; the parts are those of the pass that use the model.
    pub async fn production_awaiting(
        &self,
        project: ProjectId,
        doc: &Document,
        montage: MontageOptions,
    ) -> Result<Vec<PassAwaiting>, CoreError> {
        let plan = self.audiobook_plan(project, doc, montage).await?;
        let models = casting_models(&self.casting(project).await?);
        let source = self.model_source();
        let waiting: Vec<(String, String, Vec<String>)> = self
            .with_production(project, move |_, prod, _| {
                Ok(prod
                    .passes()
                    .iter()
                    .filter_map(|p| {
                        let key = p.awaiting_model.clone()?;
                        let parts = pass_nodes(&plan, p)
                            .iter()
                            .filter(|n| n.model_revision == key)
                            .map(|n| n.segment.clone())
                            .collect();
                        Some((p.id.clone(), key, parts))
                    })
                    .collect())
            })
            .await?;
        Ok(waiting
            .into_iter()
            .map(|(pass, key, segments)| {
                let manifest = models.get(&key).and_then(|m| self.manifest_of(m));
                PassAwaiting {
                    pass,
                    model: AwaitingModel::of(key, manifest.as_ref(), source.clone(), segments),
                }
            })
            .collect())
    }

    /// Voices the parts of one pass (or of every pass that is not paused, in order) and
    /// nothing else. A model that is missing puts the pass in `awaiting_model` unless the
    /// download is permitted (`request.allow_download` or the permanent permission of the
    /// source); the other passes run on.
    pub async fn production_run<T: Transcriber>(
        &self,
        project: ProjectId,
        doc: &Document,
        request: &RenderRequest,
        asr: Option<&T>,
        pass: Option<&str>,
    ) -> Result<ProductionRun, CoreError> {
        let plan = self.audiobook_plan(project, doc, request.montage).await?;
        if !plan.ready() {
            return Ok(ProductionRun {
                plan,
                passes: Vec::new(),
            });
        }
        self.production_sync(project, doc, request.montage).await?;
        let wanted = pass.map(str::to_owned);
        let plan_for = plan.clone();
        let selected: Vec<(String, Vec<String>)> = self
            .with_production(project, move |_, prod, _| {
                let mut out = Vec::new();
                match &wanted {
                    Some(id) => {
                        let p = prod.pass(id).ok_or(CoreError::NotFound("pass"))?;
                        if p.paused {
                            return Err(CoreError::InvalidInput("pass paused"));
                        }
                        out.push((
                            p.id.clone(),
                            pass_nodes(&plan_for, p)
                                .iter()
                                .map(|n| n.segment.clone())
                                .collect(),
                        ));
                    }
                    None => {
                        for p in prod.passes().iter().filter(|p| !p.paused) {
                            out.push((
                                p.id.clone(),
                                pass_nodes(&plan_for, p)
                                    .iter()
                                    .map(|n| n.segment.clone())
                                    .collect(),
                            ));
                        }
                    }
                }
                Ok(out)
            })
            .await?;
        let mut passes = Vec::new();
        for (id, segments) in selected {
            let mut req = request.clone();
            req.only = Some(segments);
            req.pass = Some(id.clone());
            let out: RenderOutcome = self.audiobook_render(project, doc, &req, asr).await?;
            let first = out.awaiting.first().map(|a| a.model.clone());
            let pid = id.clone();
            self.with_production(project, move |_, prod, _| {
                prod.set_awaiting(&pid, first)?;
                Ok(prod.note_run(&pid)?)
            })
            .await?;
            let interrupted = out.report.as_ref().is_some_and(|r| r.interrupted);
            passes.push(PassRun {
                pass: id,
                report: out.report,
                awaiting: out.awaiting,
            });
            if interrupted {
                break;
            }
        }
        Ok(ProductionRun { plan, passes })
    }

    /// Releases the current, checked parts in `scope`; the history keeps who and when. Only a
    /// person releases (`approve_requires_human` for an agent), so an agent cannot unlock,
    /// change and release again.
    pub async fn production_approve(
        &self,
        project: ProjectId,
        doc: &Document,
        montage: MontageOptions,
        scope: ApproveScope,
        actor: &Actor,
    ) -> Result<ApproveOutcome, CoreError> {
        actor.require_human("approve")?;
        let plan = self.audiobook_plan(project, doc, montage).await?;
        let by = actor.name().to_owned();
        self.with_production(project, move |_, prod, store| {
            Ok(approve(&plan, store, prod, &scope, &by)?)
        })
        .await
    }

    /// Writes the exchange view (files sorted like the plot, `parts.json`) into `dir`.
    pub async fn production_export_parts(
        &self,
        project: ProjectId,
        doc: &Document,
        montage: MontageOptions,
        dir: PathBuf,
        format: PartsFormat,
    ) -> Result<PartsFile, CoreError> {
        crate::terms::ensure_accepted(self.data_dir())?;
        self.production_sync(project, doc, montage).await?;
        let plan = self.audiobook_plan(project, doc, montage).await?;
        self.with_production(project, move |_, prod, store| {
            Ok(export_parts(&dir, &plan, store, prod, format)?)
        })
        .await
    }

    /// Checks the production state and, with `parts_dir`, the exchange view against the
    /// document and the store.
    pub async fn production_check(
        &self,
        project: ProjectId,
        doc: &Document,
        montage: MontageOptions,
        parts_dir: Option<PathBuf>,
    ) -> Result<Vec<ProductionFinding>, CoreError> {
        let plan = self.audiobook_plan(project, doc, montage).await?;
        self.with_production(project, move |_, prod, store| {
            let mut out: Vec<ProductionFinding> = check_production(&plan, store, prod)
                .into_iter()
                .map(
                    |CheckFinding {
                         code,
                         segment,
                         detail,
                     }| ProductionFinding {
                        area: "state",
                        code,
                        segment,
                        detail,
                    },
                )
                .collect();
            if let Some(dir) = parts_dir {
                out.extend(check_parts(&dir, &plan, store, prod)?.into_iter().map(|f| {
                    ProductionFinding {
                        area: "parts",
                        code: f.code,
                        segment: f.segment,
                        detail: f.file,
                    }
                }));
            }
            Ok(out)
        })
        .await
    }

    /// A chapter to listen to while parts are missing: gaps stand where they will be (the
    /// length is estimated from the parts voiced so far, 0 if none). For listening only.
    pub async fn production_preview(
        &self,
        project: ProjectId,
        doc: &Document,
        chapter: &str,
        montage: MontageOptions,
        trim: TrimPolicy,
    ) -> Result<ProductionPreview, CoreError> {
        let plan = self.audiobook_plan(project, doc, montage).await?;
        let chapter = chapter.to_owned();
        self.with_production(project, move |_, _, store| {
            let ch = plan
                .chapters
                .iter()
                .find(|c| c.id == chapter)
                .ok_or(CoreError::NotFound("chapter"))?;
            let (rate, channels) =
                book_format(&plan, store).ok_or(CoreError::InvalidInput("no audio rendered"))?;
            // Frames per character of what is voiced.
            let (mut frames, mut chars) = (0u64, 0u64);
            for n in plan.speech_nodes() {
                if let Some(v) = store.record(&n.segment).and_then(|r| r.selected_version()) {
                    frames += v.frames;
                    chars += n.speech_text.chars().count() as u64;
                }
            }
            let per_char = frames.checked_div(chars).unwrap_or(0);
            let estimate = move |n: &nifelheim_audiobook::SpeechNode| {
                silence_frames(0, rate).max(per_char * n.speech_text.chars().count() as u64)
            };
            let p = assemble_preview(&plan, ch, store, &trim, (rate, channels), false, &estimate)?;
            Ok(ProductionPreview {
                audio: p.audio,
                gaps: p.gaps,
                stale: p.stale,
            })
        })
        .await
    }

    /// A new opaque segment id for an element the caller inserts into the document.
    pub async fn production_new_id(
        &self,
        project: ProjectId,
        doc: &Document,
    ) -> Result<String, CoreError> {
        let taken = nifelheim_onml::all_ids(doc);
        self.with_production(project, move |_, prod, store| {
            Ok(prod.fresh_id(&taken, store)?)
        })
        .await
    }

    /// Spreads the sort keys evenly again. Only on explicit command; the order does not change.
    pub async fn production_rebalance(
        &self,
        project: ProjectId,
        doc: &Document,
        montage: MontageOptions,
    ) -> Result<usize, CoreError> {
        self.production_sync(project, doc, montage).await?;
        let plan = self.audiobook_plan(project, doc, montage).await?;
        self.with_production(project, move |_, prod, _| {
            let plot: Vec<&str> = plan.speech_nodes().map(|n| n.segment.as_str()).collect();
            Ok(prod.rebalance(&plot)?)
        })
        .await
    }
}
