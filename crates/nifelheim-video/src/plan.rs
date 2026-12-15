//! The video render plan: what an export of one language would play, and what stands in the
//! way. Deterministic: the same project state gives the same plan and fingerprint.

use serde::Serialize;

use crate::{
    DEFAULT_UNDERFILL_PERCENT, Notice, VideoError, VideoProject, conflicts, digest,
    model::MixSettings, need_in, underfilled,
};

pub const PLAN_VERSION: u32 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TakeState {
    /// Speech exists for the current text, voice and model.
    Fresh,
    /// Speech exists but belongs to an older text, voice or model.
    Stale,
    Missing,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PlanItem {
    pub segment: String,
    pub scene_id: String,
    pub speaker: String,
    pub start_ms: u64,
    pub target_end_ms: u64,
    pub need_ms: u64,
    pub tempo_permille: u32,
    pub pause_cut_ms: u64,
    pub take: TakeState,
    pub fingerprint: String,
}

/// Something that keeps an export from running. Codes only.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Blocker {
    pub code: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub segment: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RenderPlan {
    pub version: u32,
    pub language: String,
    pub duration_ms: u64,
    pub items: Vec<PlanItem>,
    pub mix: MixSettings,
    pub blockers: Vec<Blocker>,
    /// Information that does not block (`underfilled`); not part of the fingerprint.
    pub notices: Vec<Notice>,
    pub fingerprint: String,
}

impl RenderPlan {
    pub fn ready(&self) -> bool {
        self.blockers.is_empty()
    }
}

pub fn render_plan(project: &VideoProject, language: &str) -> Result<RenderPlan, VideoError> {
    render_plan_with(project, language, DEFAULT_UNDERFILL_PERCENT)
}

/// [`render_plan`] with the threshold (percent) of the `underfilled` notices.
pub fn render_plan_with(
    project: &VideoProject,
    language: &str,
    underfill_percent: u32,
) -> Result<RenderPlan, VideoError> {
    let t = project.track(language)?;
    let mut blockers = Vec::new();
    let mut block = |code: &str, segment: Option<&str>| {
        blockers.push(Blocker {
            code: code.to_owned(),
            segment: segment.map(str::to_owned),
        });
    };
    for f in project.validate_track(language)? {
        block(f.code, f.segment.as_deref());
    }
    for c in conflicts(project, language)? {
        block(c.kind.as_str(), Some(&c.segment));
    }
    if !project.media.copy_to_mp4 {
        block("video_codec_not_copyable", None);
    }
    let mut items = Vec::new();
    for s in &t.segments {
        let take = match (&s.take, s.valid_take(t)) {
            (_, Some(_)) => TakeState::Fresh,
            (Some(_), None) => TakeState::Stale,
            (None, None) => TakeState::Missing,
        };
        match take {
            TakeState::Stale => block("speech_stale", Some(&s.id)),
            TakeState::Missing => block("speech_missing", Some(&s.id)),
            TakeState::Fresh => {}
        }
        let need = need_in(s, t, &project.settings);
        items.push(PlanItem {
            segment: s.id.clone(),
            scene_id: s.scene_id.clone(),
            speaker: s.speaker.clone(),
            start_ms: s.start_ms,
            target_end_ms: s.target_end_ms,
            need_ms: need.with_retime(s.retime.as_ref()),
            tempo_permille: s.retime.map_or(1000, |r| r.tempo_permille),
            pause_cut_ms: s.retime.map_or(0, |r| r.pause_cut_ms),
            take,
            fingerprint: s.fingerprint(t),
        });
    }
    let mix = project.settings.mix;
    let mut parts = vec![
        "plan/1".to_owned(),
        language.to_owned(),
        project.media.duration_ms.to_string(),
        format!("{:.3}", mix.speaker_gain_db),
    ];
    for (item, s) in items.iter().zip(&t.segments) {
        parts.push(item.fingerprint.clone());
        parts.push(s.take.as_ref().map_or(String::new(), |k| k.sha256.clone()));
    }
    let fingerprint = digest(&parts.iter().map(String::as_str).collect::<Vec<_>>());
    Ok(RenderPlan {
        version: PLAN_VERSION,
        language: language.to_owned(),
        duration_ms: project.media.duration_ms,
        items,
        mix,
        blockers,
        notices: underfilled(project, language, underfill_percent)?,
        fingerprint,
    })
}
