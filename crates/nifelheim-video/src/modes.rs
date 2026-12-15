//! The two operating modes on one project (operating-modes.md): *Automatik* assigns the script,
//! forms the time segments, prepares speech and subtitles and collects overlength in the review
//! list; *Bearbeiten* jumps from a review item to its place and adjusts selectively. Both work
//! on the same state, so selection, revisions, proposals and the review list survive a switch
//! and a restart. No UI here, only the functions a UI calls.

use std::{fs, path::Path};

use serde::Serialize;

use crate::{
    Mode, Reconcile, RenderOutcome, RetimePlan, ReviewItem, Segment, Synthesizer, VideoError,
    VideoProject, render_takes, subtitle_files,
};

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AutomaticReport {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub script: Option<Reconcile>,
    pub render: RenderOutcome,
    /// Cues of the prepared subtitles; `None` if they could not be made.
    pub subtitle_cues: Option<usize>,
    /// Why the subtitles could not be made (a finding code).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subtitle_problem: Option<String>,
    pub review_items: usize,
    pub proposals: usize,
}

/// Directory of the prepared subtitle files below the project directory.
pub const SUBTITLES_DIR: &str = "subtitles";

/// Writes `subtitles/<language>.srt` and `.vtt`; returns the number of cues.
pub fn write_subtitles(
    project: &VideoProject,
    dir: &Path,
    language: &str,
) -> Result<usize, VideoError> {
    let subs = subtitle_files(project, language)?;
    let out = dir.join(SUBTITLES_DIR);
    fs::create_dir_all(&out)?;
    fs::write(out.join(format!("{language}.srt")), &subs.srt)?;
    fs::write(out.join(format!("{language}.vtt")), &subs.vtt)?;
    Ok(subs.cues)
}

/// Automatic run for one language: assigns `script` (places fixed by hand only get a proposal),
/// renders speech where it is missing or outdated, prepares subtitles and rebuilds the review
/// list. It does not retime: an overlong segment goes to the review list. The project changes
/// in memory; the caller saves it.
pub async fn automatic<S: Synthesizer>(
    project: &mut VideoProject,
    dir: &Path,
    language: &str,
    script: Option<Vec<Segment>>,
    synth: &S,
) -> Result<AutomaticReport, VideoError> {
    project.switch_mode(Mode::Automatic);
    let script = match script {
        Some(s) => Some(project.assign_script(language, s)?),
        None => None,
    };
    let render = render_takes(project, dir, language, synth).await?;
    let (subtitle_cues, subtitle_problem) = match write_subtitles(project, dir, language) {
        Ok(n) => (Some(n), None),
        Err(e) => (None, Some(e.code().to_owned())),
    };
    project.refresh_review();
    Ok(AutomaticReport {
        script,
        render,
        subtitle_cues,
        subtitle_problem,
        review_items: project.review.len(),
        proposals: project.proposals.len(),
    })
}

/// Where the edit mode lands after a jump from the review list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EditTarget {
    pub item: ReviewItem,
    /// The retiming that would fix an overlong segment, if there is one to propose.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub proposal: Option<RetimePlan>,
}

impl VideoProject {
    /// Edit mode: jumps to the place of a review item (selects it) and offers the fitting
    /// retiming for an overlength.
    pub fn open_review(&mut self, id: &str) -> Result<EditTarget, VideoError> {
        let item = self.conflict_for(id)?.clone();
        self.select(&item.track, &item.segment)?;
        self.switch_mode(Mode::Edit);
        let proposal = if item.kind == crate::ConflictKind::Overlong {
            self.propose_retime(&item.track, &item.segment)?
        } else {
            None
        };
        Ok(EditTarget { item, proposal })
    }

    /// The first open review item, for "next conflict".
    pub fn next_review(&self) -> Option<&ReviewItem> {
        self.review.first()
    }
}
