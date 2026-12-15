//! The interface for scripts such as the video workshop: text and
//! wished time marks in, a WAV and the actual durations and time marks out, without a GUI and
//! without a project. The JSON forms are documented by `schema/speak-*.schema.json`.

use std::collections::BTreeSet;

use nifelheim_audio::AudioBuffer;
use nifelheim_transcribe::is_language_code;
use serde::{Deserialize, Serialize};

use crate::{
    Basis, Need, PieceKind, Retime, RetimeLimits, Synthesizer, VideoError, codes, model::valid_id,
    plan_retime, shape, speech::SegmentAudio, synthesize_text, to_pcm16,
};

pub const SPEAK_VERSION: u32 = 1;
pub const REQUEST_SCHEMA: &str = include_str!("../schema/speak-request.schema.json");
pub const RESULT_SCHEMA: &str = include_str!("../schema/speak-result.schema.json");
const MAX_SEGMENTS: usize = 2_000;
const MAX_TEXT_CHARS: usize = 4_000;

fn default_gap() -> u64 {
    250
}

fn yes() -> bool {
    true
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LimitsRequest {
    #[serde(default = "d_max")]
    pub max_tempo_permille: u32,
    #[serde(default = "d_min")]
    pub min_tempo_permille: u32,
    #[serde(default = "d_pause")]
    pub min_pause_ms: u64,
}

fn d_max() -> u32 {
    RetimeLimits::default().max_tempo_permille
}
fn d_min() -> u32 {
    RetimeLimits::default().min_tempo_permille
}
fn d_pause() -> u64 {
    RetimeLimits::default().min_pause_ms
}

#[derive(Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SpeakSegment {
    pub id: String,
    pub text: String,
    #[serde(default)]
    pub start_ms: Option<u64>,
    #[serde(default)]
    pub target_end_ms: Option<u64>,
}

impl std::fmt::Debug for SpeakSegment {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SpeakSegment")
            .field("id", &self.id)
            .field("start_ms", &self.start_ms)
            .field("target_end_ms", &self.target_end_ms)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SpeakRequest {
    pub version: u32,
    pub language: String,
    #[serde(default)]
    pub voice: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub duration_ms: Option<u64>,
    #[serde(default = "default_gap")]
    pub gap_ms: u64,
    #[serde(default = "yes")]
    pub auto_retime: bool,
    #[serde(default)]
    pub limits: Option<LimitsRequest>,
    pub segments: Vec<SpeakSegment>,
}

impl SpeakRequest {
    pub fn parse(bytes: &[u8]) -> Result<Self, VideoError> {
        let bad = || VideoError::invalid(codes::REQUEST_INVALID);
        let r: Self = serde_json::from_slice(bytes).map_err(|_| bad())?;
        let mut ids = BTreeSet::new();
        let ok = r.version == SPEAK_VERSION
            && is_language_code(&r.language)
            && (1..=MAX_SEGMENTS).contains(&r.segments.len())
            && r.gap_ms <= 60_000
            && r.duration_ms != Some(0)
            && r.segments.iter().all(|s| {
                valid_id(&s.id)
                    && ids.insert(s.id.clone())
                    && !s.text.trim().is_empty()
                    && s.text.chars().count() <= MAX_TEXT_CHARS
                    && s.target_end_ms.is_none_or(|e| e > s.start_ms.unwrap_or(0))
            });
        if !ok {
            return Err(bad());
        }
        r.limits().check()?;
        Ok(r)
    }

    fn limits(&self) -> Limits {
        let l = self.limits.as_ref();
        Limits(RetimeLimits {
            max_tempo_permille: l.map_or_else(d_max, |l| l.max_tempo_permille),
            min_tempo_permille: l.map_or_else(d_min, |l| l.min_tempo_permille),
            min_pause_ms: l.map_or_else(d_pause, |l| l.min_pause_ms),
        })
    }
}

struct Limits(RetimeLimits);

impl Limits {
    fn check(&self) -> Result<(), VideoError> {
        let l = &self.0;
        if (500..=1000).contains(&l.min_tempo_permille)
            && (1000..=2000).contains(&l.max_tempo_permille)
            && l.min_pause_ms <= crate::text::MAX_PAUSE_MS
        {
            Ok(())
        } else {
            Err(VideoError::invalid(codes::REQUEST_INVALID))
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SpeakStatus {
    Ok,
    Retimed,
    Overlong,
    Overlap,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SpeakSegmentResult {
    pub id: String,
    pub start_ms: u64,
    pub end_ms: u64,
    pub speech_ms: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_end_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub budget_ms: Option<u64>,
    pub tempo_permille: u32,
    pub pause_cut_ms: u64,
    pub status: SpeakStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub over_ms: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SpeakResult {
    pub version: u32,
    pub language: String,
    pub sample_rate: u32,
    pub duration_ms: u64,
    pub conflicts: u32,
    pub segments: Vec<SpeakSegmentResult>,
}

fn need_of_audio(a: &SegmentAudio) -> Need {
    let ms = |f: u64| (u128::from(f) * 1000 / u128::from(a.rate)) as u64;
    Need {
        speech_ms: ms(a
            .pieces
            .iter()
            .filter(|p| p.kind == PieceKind::Speech)
            .map(|p| p.frames)
            .sum()),
        pauses_ms: a
            .pieces
            .iter()
            .filter(|p| p.kind == PieceKind::Pause)
            .map(|p| ms(p.frames))
            .collect(),
        basis: Basis::Measured,
    }
}

/// Speaks the request: the WAV (mono, 16 bit) and what happened to each segment. A segment
/// that does not fit its target stays a conflict in the result (`conflicts` > 0); the audio is
/// produced anyway so that the caller can listen to it.
pub async fn speak<S: Synthesizer>(
    request: &SpeakRequest,
    synth: &S,
) -> Result<(SpeakResult, AudioBuffer), VideoError> {
    let limits = request.limits().0;
    let mut placed: Vec<(u64, Vec<f32>)> = Vec::new();
    let mut results = Vec::new();
    let mut rate = None;
    let mut cursor = 0u64;
    let mut prev_end = 0u64;
    for (i, seg) in request.segments.iter().enumerate() {
        let audio = synthesize_text(
            synth,
            &seg.text,
            &request.language,
            request.voice.as_deref(),
            request.model.as_deref(),
        )
        .await?;
        if rate.is_some_and(|r| r != audio.rate) {
            return Err(VideoError::failure(codes::RATE_MISMATCH));
        }
        rate = Some(audio.rate);
        let start = seg
            .start_ms
            .unwrap_or_else(|| if i == 0 { 0 } else { cursor + request.gap_ms });
        let need = need_of_audio(&audio);
        let budget = seg.target_end_ms.map(|e| e - start.min(e - 1));
        let mut retime: Option<Retime> = None;
        let mut status = SpeakStatus::Ok;
        let mut over = None;
        if let Some(b) = budget
            && need.natural_ms() > b
        {
            let plan = request
                .auto_retime
                .then(|| plan_retime(&need, b, &limits))
                .flatten();
            match plan {
                Some(p) if p.pause_cut_ms > 0 || p.tempo_permille != 1000 => {
                    retime = Some(p.retime());
                    if p.resolves() {
                        status = SpeakStatus::Retimed;
                    } else {
                        status = SpeakStatus::Overlong;
                        over = Some(p.remaining_over_ms);
                    }
                }
                _ => {
                    status = SpeakStatus::Overlong;
                    over = Some(need.natural_ms() - b);
                }
            }
        }
        let after = need.with_retime(retime.as_ref());
        if i > 0 && start < prev_end && status != SpeakStatus::Overlong {
            status = SpeakStatus::Overlap;
            over = Some(prev_end - start);
        }
        let shaped = shape(
            &audio.samples,
            audio.rate,
            &audio.pieces,
            retime.as_ref(),
            &limits,
        )?;
        placed.push((start, shaped));
        let end = start + after;
        results.push(SpeakSegmentResult {
            id: seg.id.clone(),
            start_ms: start,
            end_ms: end,
            speech_ms: need.natural_ms(),
            target_end_ms: seg.target_end_ms,
            budget_ms: budget,
            tempo_permille: retime.map_or(1000, |r| r.tempo_permille),
            pause_cut_ms: retime.map_or(0, |r| r.pause_cut_ms),
            status,
            over_ms: over,
        });
        cursor = end;
        prev_end = end;
    }
    let rate = rate.ok_or_else(|| VideoError::invalid(codes::REQUEST_INVALID))?;
    let end_of_speech = results.iter().map(|r| r.end_ms).max().unwrap_or(0);
    let duration = request
        .duration_ms
        .unwrap_or(end_of_speech)
        .max(end_of_speech);
    let frames = |ms: u64| (u128::from(ms) * u128::from(rate) / 1000) as usize;
    let mut mix = vec![0.0f32; frames(duration)];
    for (start, samples) in placed {
        let at = frames(start);
        for (k, s) in samples.iter().enumerate() {
            if let Some(slot) = mix.get_mut(at + k) {
                *slot += s;
            }
        }
    }
    let conflicts = results
        .iter()
        .filter(|r| matches!(r.status, SpeakStatus::Overlong | SpeakStatus::Overlap))
        .count() as u32;
    Ok((
        SpeakResult {
            version: SPEAK_VERSION,
            language: request.language.clone(),
            sample_rate: rate,
            duration_ms: duration,
            conflicts,
            segments: results,
        },
        to_pcm16(&mix, rate),
    ))
}
