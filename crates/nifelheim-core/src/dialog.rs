//! Dialog production in the core (ADR 0011): the script of a project
//! (`dialog.json`), import and export of its Markdown form, and rendering and mixing through the
//! audiobook machinery. The script becomes an ONML document ([`DialogScript::to_document`]), the
//! project's casting binds the roles to voice profiles, and the render plan, the segment
//! versions, the quality check and the export gate are those of the audiobook (ADR 0010).
//!
//! A project holds either a book or a dialog: both use the project's casting and segment
//! state. Reports carry ids, codes and counts, never script text (NFR-08).

use std::path::Path;

use nifelheim_audio::{MasterFormat, TrimPolicy, apply_gain, encode_wav};
pub use nifelheim_audiobook::dialog::{
    DIALOG_CHAPTER, DIALOG_FILE, DialogCode, DialogError, DialogFinding, DialogScript, Item, Line,
    from_markdown, to_markdown,
};
use nifelheim_audiobook::{
    MontageOptions, RenderPlan, SegmentStore,
    dialog::{DialogMix, Placement, load_dialog, merge_ids, mix_dialog, role_tracks, save_dialog},
    export_blockers,
};
use nifelheim_domain::{ProjectId, SafePath};
use nifelheim_engine::Engine;
use nifelheim_project::write_atomic;
use nifelheim_transcribe::Transcriber;
use serde::Serialize;

use crate::{
    Core, CoreError,
    audiobook::{BookStatus, ExportedFile, RenderOutcome, RenderRequest, frames_to_ms, sha_of},
    fsutil::resolve,
};

fn blocking_err(_: tokio::task::JoinError) -> CoreError {
    CoreError::InvalidInput("task")
}

/// What an import of Markdown changed. Counts only.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct DialogImport {
    pub lines: usize,
    pub pauses: usize,
    /// Lines that kept the id (and so their rendered asset) of the stored script.
    pub kept_ids: usize,
    /// Lines with a new id.
    pub new_ids: usize,
    /// Stored lines that no longer exist.
    pub removed: usize,
    pub roles: usize,
}

/// What to write.
#[derive(Debug, Clone)]
pub struct MixdownRequest {
    /// Directory name below `<project>/exports/`.
    pub name: String,
    /// One file per role on the time base of the mix (`DIA-05`).
    pub tracks: bool,
    pub format: MasterFormat,
    pub trim: TrimPolicy,
    pub montage: MontageOptions,
    /// Mix despite open blockers, with this reason; logged like the audiobook override.
    pub override_reason: Option<String>,
}

impl Default for MixdownRequest {
    fn default() -> Self {
        Self {
            name: "dialog".to_owned(),
            tracks: false,
            format: MasterFormat::Pcm16,
            trim: TrimPolicy::default(),
            montage: MontageOptions::default(),
            override_reason: None,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PlacementInfo {
    pub segment: String,
    pub role: String,
    pub start_ms: u64,
    pub end_ms: u64,
    pub start_frame: u64,
    pub frames: u64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MixdownReport {
    pub mix_id: String,
    pub plan_montage_id: String,
    pub sample_rate: u32,
    pub duration_ms: u64,
    pub frames: u64,
    /// Samples of the mix beyond full scale before conversion (volume of lines can add up).
    pub clipped_samples: u64,
    pub placements: Vec<PlacementInfo>,
    pub files: Vec<ExportedFile>,
    pub overridden: Vec<nifelheim_audiobook::Blocker>,
    pub override_reason: Option<String>,
}

impl<E: Engine + 'static> Core<E> {
    /// The dialog of a project; `NotFound("dialog")` before one was imported.
    pub async fn dialog(&self, project: ProjectId) -> Result<DialogScript, CoreError> {
        let root = self.open_project(project).await?.root;
        let _guard = self.inner.dialog_lock.lock().await;
        tokio::task::spawn_blocking(move || load_dialog(&root))
            .await
            .map_err(blocking_err)??
            .ok_or(CoreError::NotFound("dialog"))
    }

    /// Replaces the dialog. It must be valid (the first finding is the error).
    pub async fn set_dialog(
        &self,
        project: ProjectId,
        script: DialogScript,
    ) -> Result<(), CoreError> {
        if let Some(f) = script.validate().first() {
            return Err(DialogError {
                code: f.code,
                line: None,
            }
            .into());
        }
        let root = self.open_project(project).await?.root;
        let _guard = self.inner.dialog_lock.lock().await;
        tokio::task::spawn_blocking(move || save_dialog(&root, &script))
            .await
            .map_err(blocking_err)?
            .map_err(CoreError::from)
    }

    /// Reads Markdown into the project's dialog. Lines that did not change keep their id
    /// (and so their rendered asset), see `merge_ids`.
    pub async fn import_dialog_markdown(
        &self,
        project: ProjectId,
        markdown: &str,
    ) -> Result<DialogImport, CoreError> {
        let root = self.open_project(project).await?.root;
        let parsed = from_markdown(markdown)?;
        let _guard = self.inner.dialog_lock.lock().await;
        let md_lines = parsed.lines().count();
        tokio::task::spawn_blocking(move || {
            let old = load_dialog(&root)?;
            let script = match &old {
                Some(old) => merge_ids(old, parsed),
                None => parsed,
            };
            if let Some(f) = script.validate().first() {
                return Err(CoreError::from(DialogError {
                    code: f.code,
                    line: None,
                }));
            }
            let new_ids = old.as_ref().map_or(md_lines, |o| {
                script.lines().filter(|l| o.line(&l.id).is_none()).count()
            });
            let kept_ids = md_lines - new_ids;
            let removed = old.as_ref().map_or(0, |o| o.lines().count() - kept_ids);
            save_dialog(&root, &script)?;
            Ok(DialogImport {
                lines: md_lines,
                pauses: script.items.len() - md_lines,
                kept_ids,
                new_ids,
                removed,
                roles: script.roles().len(),
            })
        })
        .await
        .map_err(blocking_err)?
    }

    /// The Markdown form of the project's dialog.
    pub async fn dialog_markdown(&self, project: ProjectId) -> Result<String, CoreError> {
        Ok(to_markdown(&self.dialog(project).await?))
    }

    /// The render plan of the dialog (casting of the project).
    pub async fn dialog_plan(
        &self,
        project: ProjectId,
        montage: MontageOptions,
    ) -> Result<RenderPlan, CoreError> {
        let doc = self.dialog(project).await?.to_document();
        self.audiobook_plan(project, &doc, montage).await
    }

    pub async fn dialog_status(
        &self,
        project: ProjectId,
        montage: MontageOptions,
    ) -> Result<BookStatus, CoreError> {
        let doc = self.dialog(project).await?.to_document();
        self.audiobook_status(project, &doc, montage).await
    }

    /// Renders what the dialog needs and nothing else; see `audiobook_render`. A profile
    /// change of one role renders only the lines of that role (`DIA-02`).
    pub async fn dialog_render<T: Transcriber>(
        &self,
        project: ProjectId,
        request: &RenderRequest,
        asr: Option<&T>,
    ) -> Result<RenderOutcome, CoreError> {
        let doc = self.dialog(project).await?.to_document();
        self.audiobook_render(project, &doc, request, asr).await
    }

    /// Mixes the dialog with the volume of its lines and writes the WAV mix, the report and,
    /// with `request.tracks`, one WAV per role. Refuses like the audiobook export while
    /// segments are missing, outdated, unchecked or faulty, unless an override reason is given.
    pub async fn dialog_mixdown(
        &self,
        project: ProjectId,
        request: MixdownRequest,
    ) -> Result<MixdownReport, CoreError> {
        crate::terms::ensure_accepted(self.data_dir())?;
        SafePath::new(request.name.clone())?;
        if request.name.contains('/') {
            return Err(CoreError::InvalidInput("export name"));
        }
        let script = self.dialog(project).await?;
        let plan = self
            .audiobook_plan(project, &script.to_document(), request.montage)
            .await?;
        if !plan.ready() {
            return Err(CoreError::PlanBlocked(plan.findings.len()));
        }
        let root = self.open_project(project).await?.root;
        tokio::task::spawn_blocking(move || mixdown_blocking(&root, &plan, &script, request))
            .await
            .map_err(blocking_err)?
    }
}

fn mixdown_blocking(
    root: &Path,
    plan: &RenderPlan,
    script: &DialogScript,
    request: MixdownRequest,
) -> Result<MixdownReport, CoreError> {
    let mut store = SegmentStore::open(root)?;
    let blockers = export_blockers(plan, &store);
    let mut override_reason = None;
    if !blockers.is_empty() {
        let Some(reason) = request.override_reason.clone() else {
            return Err(CoreError::ExportBlocked(blockers));
        };
        if reason.trim().is_empty() {
            return Err(CoreError::InvalidInput("override reason"));
        }
        store.log_override(
            &reason,
            blockers
                .iter()
                .map(|b| (b.segment.clone(), b.code.as_str().to_owned()))
                .collect(),
        )?;
        override_reason = Some(reason);
    }
    let format = nifelheim_audiobook::book_format(plan, &store)
        .ok_or(CoreError::InvalidInput("no audio rendered"))?;
    let mix = mix_dialog(plan, script, &store, &request.trim, format)?;
    let rate = mix.audio.sample_rate;

    let out_rel = SafePath::new(format!("exports/{}", request.name))?;
    let out_dir = resolve(root, &out_rel);
    std::fs::create_dir_all(&out_dir)?;
    let mut files = Vec::new();
    let mut write = |kind: &'static str, name: &str, audio: &nifelheim_audio::AudioBuffer| {
        let target = out_dir.join(name);
        write_atomic(
            &target,
            &encode_wav(&apply_gain(audio, 0.0, request.format))?,
        )?;
        let (bytes, sha256) = sha_of(&target)?;
        files.push(ExportedFile {
            kind,
            path: format!("{out_rel}/{name}"),
            bytes,
            sha256,
        });
        Ok::<(), CoreError>(())
    };
    write("mix", "mix.wav", &mix.audio)?;
    if request.tracks {
        for (role, track) in role_tracks(&mix) {
            write("track", &format!("{role}.wav"), &track)?;
        }
    }
    let report = report_of(plan, &mix, files, blockers, override_reason, rate);
    let mut json =
        serde_json::to_vec_pretty(&report).map_err(|_| CoreError::InvalidInput("report"))?;
    json.push(b'\n');
    write_atomic(&out_dir.join("dialog-report.json"), &json)?;
    Ok(report)
}

fn report_of(
    plan: &RenderPlan,
    mix: &DialogMix,
    files: Vec<ExportedFile>,
    blockers: Vec<nifelheim_audiobook::Blocker>,
    override_reason: Option<String>,
    rate: u32,
) -> MixdownReport {
    let frames = mix.audio.frames();
    let clipped_samples = match &mix.audio.samples {
        nifelheim_audio::Samples::Float32(v) => v.iter().filter(|s| s.abs() > 1.0).count() as u64,
        nifelheim_audio::Samples::Pcm16(_) => 0,
    };
    let info = |p: &Placement| PlacementInfo {
        segment: p.segment.clone(),
        role: p.role.clone(),
        start_ms: frames_to_ms(p.start_frame, rate),
        end_ms: frames_to_ms(p.start_frame + p.frames, rate),
        start_frame: p.start_frame,
        frames: p.frames,
    };
    MixdownReport {
        mix_id: mix.mix_id.clone(),
        plan_montage_id: plan.montage_id.clone(),
        sample_rate: rate,
        duration_ms: frames_to_ms(frames, rate),
        frames,
        clipped_samples,
        placements: mix.placements.iter().map(info).collect(),
        files,
        overridden: if override_reason.is_some() {
            blockers
        } else {
            Vec::new()
        },
        override_reason,
    }
}
