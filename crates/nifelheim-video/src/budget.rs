//! Time budget and overlength (`DUB-01`): how long a segment needs against how long it may
//! take, and the conflicts that follow. Measured speech (a rendered take) counts; without it
//! the need is an estimate from the speech rate of the settings, and every conflict says which.

use nifelheim_transcribe::is_language_code;
use serde::{Deserialize, Serialize};

use crate::{
    Retime, Segment, Track, VideoError, VideoProject, codes,
    text::{TextPiece, parse_text},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConflictKind {
    /// The speech needs more time than the segment allows.
    Overlong,
    /// The segment's window reaches into the next one.
    Overlap,
    /// The segment's window ends after the video.
    BeyondVideo,
}

impl ConflictKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Overlong => "overlong",
            Self::Overlap => "overlap",
            Self::BeyondVideo => "beyond_video",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Basis {
    /// From a rendered take.
    Measured,
    /// From characters and the speech rate setting: not a measurement.
    Estimated,
}

/// What a segment's speech needs at normal tempo.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Need {
    pub speech_ms: u64,
    pub pauses_ms: Vec<u64>,
    pub basis: Basis,
}

impl Need {
    pub fn pause_ms(&self) -> u64 {
        self.pauses_ms.iter().sum()
    }

    pub fn natural_ms(&self) -> u64 {
        self.speech_ms + self.pause_ms()
    }

    /// Length with a retiming applied: pauses cut, then the whole sped up (rounded up).
    pub fn with_retime(&self, retime: Option<&Retime>) -> u64 {
        let Some(r) = retime else {
            return self.natural_ms();
        };
        let total = self.speech_ms + self.pause_ms().saturating_sub(r.pause_cut_ms);
        (u128::from(total) * 1000).div_ceil(u128::from(r.tempo_permille.max(1))) as u64
    }
}

/// The need of a segment: measured if its take is current, else estimated.
pub fn need_of(segment: &Segment, track: &Track, chars_per_second: u32) -> Need {
    need_at(segment, track, f64::from(chars_per_second))
}

/// [`need_of`] with the rate of the settings: the measured one of the speaker's model if there
/// is one (`DUB-01`), else the general setting.
pub fn need_in(segment: &Segment, track: &Track, settings: &crate::Settings) -> Need {
    let model = track
        .speakers
        .get(&segment.speaker)
        .and_then(|p| p.model.as_deref());
    need_at(segment, track, settings.rate_for(model))
}

fn need_at(segment: &Segment, track: &Track, chars_per_second: f64) -> Need {
    if let Some(t) = segment.valid_take(track) {
        return Need {
            speech_ms: t.speech_ms(),
            pauses_ms: t.pauses_ms(),
            basis: Basis::Measured,
        };
    }
    let mut chars = 0u64;
    let mut pauses = Vec::new();
    for p in parse_text(&segment.text) {
        match p {
            TextPiece::Speech(s) => chars += s.chars().count() as u64,
            TextPiece::Pause(ms) => pauses.push(ms),
        }
    }
    Need {
        speech_ms: (chars as f64 * 1000.0 / chars_per_second.max(0.001)) as u64,
        pauses_ms: pauses,
        basis: Basis::Estimated,
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Conflict {
    pub track: String,
    pub segment: String,
    pub kind: ConflictKind,
    pub budget_ms: u64,
    pub need_ms: u64,
    pub over_ms: u64,
    pub basis: Basis,
}

/// Budget and need of every segment of a track, in order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BudgetRow {
    pub segment: String,
    pub start_ms: u64,
    pub target_end_ms: u64,
    pub budget_ms: u64,
    pub need_ms: u64,
    pub basis: Basis,
}

pub fn budget_rows(project: &VideoProject, language: &str) -> Result<Vec<BudgetRow>, VideoError> {
    let t = project.track(language)?;
    Ok(t.segments
        .iter()
        .map(|s| {
            let need = need_in(s, t, &project.settings);
            BudgetRow {
                segment: s.id.clone(),
                start_ms: s.start_ms,
                target_end_ms: s.target_end_ms,
                budget_ms: s.budget_ms(),
                need_ms: need.with_retime(s.retime.as_ref()),
                basis: need.basis,
            }
        })
        .collect())
}

/// Every timing conflict of a track (`DUB-01`).
pub fn conflicts(project: &VideoProject, language: &str) -> Result<Vec<Conflict>, VideoError> {
    let t = project.track(language)?;
    let rows = budget_rows(project, language)?;
    let mut out = Vec::new();
    for (i, (s, row)) in t.segments.iter().zip(&rows).enumerate() {
        let mut push = |kind, budget_ms: u64, need_ms: u64, over_ms: u64| {
            out.push(Conflict {
                track: t.language.clone(),
                segment: s.id.clone(),
                kind,
                budget_ms,
                need_ms,
                over_ms,
                basis: row.basis,
            });
        };
        if row.need_ms > row.budget_ms {
            push(
                ConflictKind::Overlong,
                row.budget_ms,
                row.need_ms,
                row.need_ms - row.budget_ms,
            );
        }
        if s.target_end_ms > project.media.duration_ms {
            let over = s.target_end_ms - project.media.duration_ms;
            push(ConflictKind::BeyondVideo, row.budget_ms, row.need_ms, over);
        }
        if let Some(next) = t.segments.get(i + 1)
            && s.target_end_ms > next.start_ms
        {
            let over = s.target_end_ms - next.start_ms;
            push(ConflictKind::Overlap, row.budget_ms, row.need_ms, over);
        }
    }
    Ok(out)
}

/// Default threshold of [`underfilled`]: speech fills less than this share of its window.
pub const DEFAULT_UNDERFILL_PERCENT: u32 = 60;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum NoticeScope {
    Segment,
    Video,
}

/// An information, not a blocker: it never keeps a plan or an export from running.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Notice {
    /// `underfilled`: the speech is much shorter than the window, the rest would be silence.
    pub code: &'static str,
    pub track: String,
    pub scope: NoticeScope,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub segment: Option<String>,
    /// What the speech takes (retiming applied), pauses included.
    pub speech_ms: u64,
    /// The window of the segment, or the duration of the video.
    pub window_ms: u64,
    /// Share of the window the speech fills, in percent (rounded down).
    pub fill_percent: u32,
    pub threshold_percent: u32,
    pub basis: Basis,
}

/// Where the speech fills less than `threshold_percent` of its window (`underfilled`): one
/// notice for the whole video (sum of the speech against the duration), one for every segment.
/// Measured from the takes where they exist, else estimated (the notice says which).
pub fn underfilled(
    project: &VideoProject,
    language: &str,
    threshold_percent: u32,
) -> Result<Vec<Notice>, VideoError> {
    let rows = budget_rows(project, language)?;
    let under = |need: u64, window: u64| {
        window > 0 && u128::from(need) * 100 < u128::from(window) * u128::from(threshold_percent)
    };
    let fill = |need: u64, window: u64| (u128::from(need) * 100 / u128::from(window.max(1))) as u32;
    let mut out = Vec::new();
    let total: u64 = rows.iter().map(|r| r.need_ms).sum();
    let video = project.media.duration_ms;
    if under(total, video) {
        let basis = if rows.iter().all(|r| r.basis == Basis::Measured) {
            Basis::Measured
        } else {
            Basis::Estimated
        };
        out.push(Notice {
            code: "underfilled",
            track: language.to_owned(),
            scope: NoticeScope::Video,
            segment: None,
            speech_ms: total,
            window_ms: video,
            fill_percent: fill(total, video),
            threshold_percent,
            basis,
        });
    }
    for r in &rows {
        if r.need_ms > 0 && under(r.need_ms, r.budget_ms) {
            out.push(Notice {
                code: "underfilled",
                track: language.to_owned(),
                scope: NoticeScope::Segment,
                segment: Some(r.segment.clone()),
                speech_ms: r.need_ms,
                window_ms: r.budget_ms,
                fill_percent: fill(r.need_ms, r.budget_ms),
                threshold_percent,
                basis: r.basis,
            });
        }
    }
    Ok(out)
}

pub fn review_id(track: &str, segment: &str, kind: ConflictKind) -> String {
    format!("{track}/{segment}/{}", kind.as_str())
}

impl VideoProject {
    /// Rebuilds the review list from the conflicts of all tracks. Items that are gone are
    /// dropped, new ones appear; the order is track, then position.
    pub fn refresh_review(&mut self) {
        let mut items = Vec::new();
        for t in &self.tracks {
            if !is_language_code(&t.language) {
                continue;
            }
            for c in conflicts(self, &t.language).unwrap_or_default() {
                items.push(crate::ReviewItem {
                    id: review_id(&c.track, &c.segment, c.kind),
                    track: c.track,
                    segment: c.segment,
                    kind: c.kind,
                    over_ms: c.over_ms,
                    estimated: c.basis == Basis::Estimated,
                });
            }
        }
        self.review = items;
    }

    pub fn conflicts(&self, language: &str) -> Result<Vec<Conflict>, VideoError> {
        conflicts(self, language)
    }

    pub(crate) fn conflict_for(&self, id: &str) -> Result<&crate::ReviewItem, VideoError> {
        self.review
            .iter()
            .find(|r| r.id == id)
            .ok_or_else(|| VideoError::invalid(codes::UNKNOWN_REVIEW))
    }
}
