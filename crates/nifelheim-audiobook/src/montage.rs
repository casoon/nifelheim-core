//! Chapter montage from the plan and the stored versions (`AUD-01`, `VTEST-04`): speech
//! assets trimmed by the [`TrimPolicy`], silence as exact PCM zeros, in plan order.

use std::collections::BTreeMap;

use nifelheim_audio::{
    AudioBuffer, LimitStats, Loudness, LoudnessMeter, Part, RoleSound, TrimPolicy, apply_sound,
    assemble, limit_peaks, resample, silence_frames,
};

use crate::{
    error::BookError,
    render_plan::{ChapterPlan, NodeKind, RenderPlan, SilenceReason},
    versions::SegmentStore,
};

/// Output sample rates a book can be exported at (Hz): 48 000 matches AAC (M4A) and video
/// and is the default; 44 100 is for CD- and ACX-like delivery.
pub const OUTPUT_SAMPLE_RATES: [u32; 2] = [44_100, 48_000];

/// Default output sample rate (Hz).
pub const DEFAULT_OUTPUT_SAMPLE_RATE: u32 = 48_000;

/// Format of the montage: the channel count of the first speech asset and the chosen output
/// rate (one of [`OUTPUT_SAMPLE_RATES`]; segments with another rate are converted in memory).
pub fn output_format(plan: &RenderPlan, store: &SegmentStore, rate: u32) -> Option<(u32, u16)> {
    book_format(plan, store).map(|(_, channels)| (rate, channels))
}

/// Sample rate and channel count of the first speech asset.
pub fn book_format(plan: &RenderPlan, store: &SegmentStore) -> Option<(u32, u16)> {
    plan.speech_nodes().find_map(|n| {
        let v = store.record(&n.segment)?.selected_version()?;
        Some((v.sample_rate, v.channels))
    })
}

/// Speech audio in the book's sample rate. An asset with another rate (models differ: 24 kHz
/// and 48 kHz) is converted in memory by [`resample`]; the stored asset stays as it is.
/// A different channel count is not converted and fails in the montage.
fn conform(audio: AudioBuffer, format: (u32, u16)) -> Result<AudioBuffer, BookError> {
    if audio.sample_rate != format.0 && audio.channels == format.1 {
        return Ok(resample(&audio, format.0)?);
    }
    Ok(audio)
}

/// Segments of the plan whose selected version has another sample rate than the book and is
/// converted when the montage is assembled, in plan order.
pub fn resampled_segments(
    plan: &RenderPlan,
    store: &SegmentStore,
    format: (u32, u16),
) -> Vec<String> {
    plan.speech_nodes()
        .filter_map(|n| {
            let v = store.record(&n.segment)?.selected_version()?;
            (v.sample_rate != format.0 && v.channels == format.1).then(|| n.segment.clone())
        })
        .collect()
}

/// Sound and level per role for the montage (ADR 0027). The default changes nothing.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SoundPlan {
    /// Settings per role id of the plan, already resolved (voice profile, then casting).
    pub roles: BTreeMap<String, RoleSound>,
    /// Leveling group per role id; the roles of one group share one gain.
    pub groups: BTreeMap<String, String>,
    /// Gain per group in dB. A role whose group has no gain is not leveled or limited.
    pub gains: BTreeMap<String, f64>,
    /// Peak ceiling of the limiter after the gain, in dBFS.
    pub ceiling_dbfs: f64,
}

impl SoundPlan {
    /// Filters and tempo of `role`, without gain.
    fn shape(&self, role: &str, audio: AudioBuffer) -> Result<AudioBuffer, BookError> {
        match self.roles.get(role) {
            Some(s) if !s.is_neutral() => Ok(apply_sound(&audio, s)?),
            _ => Ok(audio),
        }
    }

    /// The group and gain of `role`, if it is leveled.
    fn gain_of(&self, role: &str) -> Option<(&String, f64)> {
        let group = self.groups.get(role)?;
        Some((group, *self.gains.get(group)?))
    }
}

/// Applies the group gain with the peak limiter to the trimmed speech of each node, after the
/// montage: trimming decides on the shaped take before any gain, as it did without a plan.
fn level_nodes(
    audio: &mut AudioBuffer,
    spans: &[(&str, u64, u64)],
    sound: &SoundPlan,
    limited_frames: &mut BTreeMap<String, u64>,
) -> Result<(), BookError> {
    let channels = usize::from(audio.channels);
    let rate = audio.sample_rate;
    let nifelheim_audio::Samples::Float32(data) = &mut audio.samples else {
        return Err(BookError::Invalid("montage format"));
    };
    for (role, start, end) in spans {
        let Some((group, gain)) = sound.gain_of(role) else {
            continue;
        };
        let range = (*start as usize * channels)..(*end as usize * channels);
        let slice = AudioBuffer {
            sample_rate: rate,
            channels: audio.channels,
            samples: nifelheim_audio::Samples::Float32(data[range.clone()].to_vec()),
        };
        let (out, LimitStats { limited_frames: n }) = limit_peaks(&slice, gain, sound.ceiling_dbfs);
        let nifelheim_audio::Samples::Float32(out) = out.samples else {
            return Err(BookError::Invalid("montage format"));
        };
        data[range].copy_from_slice(&out);
        *limited_frames.entry(group.clone()).or_default() += n;
    }
    Ok(())
}

/// Integrated loudness of every leveling group of `sound` over the whole book, after filters
/// and tempo (ADR 0027). Groups are measured on the selected version of each speech node,
/// untrimmed (the gating of the meter ignores silence).
pub fn measure_groups(
    plan: &RenderPlan,
    store: &SegmentStore,
    format: (u32, u16),
    sound: &SoundPlan,
) -> Result<BTreeMap<String, Loudness>, BookError> {
    let (rate, channels) = format;
    let mut meters: BTreeMap<String, LoudnessMeter> = BTreeMap::new();
    for node in plan.speech_nodes() {
        let Some(group) = sound.groups.get(&node.role) else {
            continue;
        };
        let v = store
            .record(&node.segment)
            .and_then(|r| r.selected_version())
            .ok_or(BookError::Invalid("segment missing"))?;
        let audio = sound.shape(&node.role, conform(store.read(v)?, format)?)?;
        if !meters.contains_key(group) {
            meters.insert(group.clone(), LoudnessMeter::new(rate, channels)?);
        }
        if let Some(m) = meters.get_mut(group) {
            m.add(&audio)?;
        }
    }
    Ok(meters.into_iter().map(|(g, m)| (g, m.finish())).collect())
}

/// Audio of one chapter (32-bit float). `with_gap` includes the silence to the next chapter
/// (the book master does, per-chapter files do not). Uses the selected version of every
/// segment; a segment without one is `Invalid("segment missing")`. Whether the version is
/// current or released is the export gate's business, not the montage's. `sound` shapes and
/// levels every speech segment by its role before it is trimmed and placed.
pub fn assemble_chapter(
    plan: &RenderPlan,
    chapter: &ChapterPlan,
    store: &SegmentStore,
    policy: &TrimPolicy,
    format: (u32, u16),
    with_gap: bool,
    sound: &SoundPlan,
) -> Result<AudioBuffer, BookError> {
    Ok(assemble_chapter_timed(plan, chapter, store, policy, format, with_gap, sound)?.audio)
}

/// A speech or silence node of a chapter and where it lies in the chapter audio.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TimedNode {
    /// Id of the plan node (`speech:<segment>`, `silence:<segment>:lead|after`,
    /// `silence:<chapter>:gap`).
    pub node: String,
    /// First frame, counted in the chapter audio.
    pub start_frame: u64,
    /// One past the last frame (the trimmed length of a speech node).
    pub end_frame: u64,
}

/// A chapter with the frame range of each of its nodes (markers have no audio and are left
/// out); the ranges are adjacent and end at the chapter's length.
#[derive(Debug, Clone, PartialEq)]
pub struct TimedChapter {
    pub audio: AudioBuffer,
    pub nodes: Vec<TimedNode>,
    /// Frames the peak limiter reduced, per leveling group (ADR 0027).
    pub limited_frames: BTreeMap<String, u64>,
}

/// As [`assemble_chapter`], with the frame ranges of the nodes.
pub fn assemble_chapter_timed(
    plan: &RenderPlan,
    chapter: &ChapterPlan,
    store: &SegmentStore,
    policy: &TrimPolicy,
    format: (u32, u16),
    with_gap: bool,
    sound: &SoundPlan,
) -> Result<TimedChapter, BookError> {
    let (rate, channels) = format;
    let mut limited_frames: BTreeMap<String, u64> = BTreeMap::new();
    let mut roles: Vec<Option<&str>> = Vec::new();
    let mut audio: Vec<AudioBuffer> = Vec::new();
    let mut order: Vec<Result<usize, u64>> = Vec::new();
    let mut ids: Vec<&str> = Vec::new();
    for id in &chapter.nodes {
        let node = plan.node(id).ok_or(BookError::Invalid("plan"))?;
        match &node.kind {
            NodeKind::Marker(_) => {}
            NodeKind::Silence(s) => {
                if s.reason == SilenceReason::ChapterGap && !with_gap {
                    continue;
                }
                order.push(Err(silence_frames(u64::from(s.ms), rate)));
                ids.push(&node.id);
                roles.push(None);
            }
            NodeKind::Speech(s) => {
                let v = store
                    .record(&s.segment)
                    .and_then(|r| r.selected_version())
                    .ok_or(BookError::Invalid("segment missing"))?;
                audio.push(sound.shape(&s.role, conform(store.read(v)?, format)?)?);
                order.push(Ok(audio.len() - 1));
                ids.push(&node.id);
                roles.push(Some(&s.role));
            }
        }
    }
    let parts: Vec<Part<'_>> = order
        .iter()
        .map(|o| match o {
            Ok(i) => Part::Speech(&audio[*i]),
            Err(frames) => Part::Silence(*frames),
        })
        .collect();
    let mut chapter = assemble(&parts, rate, channels, policy)?;
    let total = chapter.audio.frames();
    if !sound.gains.is_empty() {
        let spans: Vec<(&str, u64, u64)> = roles
            .iter()
            .enumerate()
            .filter_map(|(i, r)| {
                let end = chapter.part_starts.get(i + 1).copied().unwrap_or(total);
                r.map(|r| (r, chapter.part_starts[i], end))
            })
            .collect();
        level_nodes(&mut chapter.audio, &spans, sound, &mut limited_frames)?;
    }
    let nodes = ids
        .iter()
        .enumerate()
        .map(|(i, id)| TimedNode {
            node: (*id).to_owned(),
            start_frame: chapter.part_starts[i],
            end_frame: chapter.part_starts.get(i + 1).copied().unwrap_or(total),
        })
        .collect();
    Ok(TimedChapter {
        audio: chapter.audio,
        nodes,
        limited_frames,
    })
}

/// A part without audio in a preview montage: a marked gap.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct Gap {
    pub segment: String,
    /// First frame of the gap in the chapter audio.
    pub start_frame: u64,
    /// Length of the placeholder silence.
    pub frames: u64,
}

/// A chapter for listening to while parts are still missing.
#[derive(Debug, Clone, PartialEq)]
pub struct Preview {
    pub audio: AudioBuffer,
    /// Missing parts, in plot order; each is a stretch of silence in `audio`.
    pub gaps: Vec<Gap>,
    /// Parts whose audio is outdated (used as it is).
    pub stale: Vec<String>,
}

/// As [`assemble_chapter`], but a part without usable audio becomes a marked gap of
/// `gap_frames(node)` frames instead of an error, and an outdated part is used and listed.
/// The result is for listening only: the export gate keeps refusing such a book.
pub fn assemble_preview(
    plan: &RenderPlan,
    chapter: &ChapterPlan,
    store: &SegmentStore,
    policy: &TrimPolicy,
    format: (u32, u16),
    with_gap: bool,
    gap_frames: &dyn Fn(&crate::render_plan::SpeechNode) -> u64,
) -> Result<Preview, BookError> {
    use crate::versions::Disposition;
    let (rate, channels) = format;
    let mut audio: Vec<AudioBuffer> = Vec::new();
    let mut order: Vec<Result<usize, u64>> = Vec::new();
    let mut missing: Vec<(usize, String)> = Vec::new();
    let mut stale = Vec::new();
    for id in &chapter.nodes {
        let node = plan.node(id).ok_or(BookError::Invalid("plan"))?;
        match &node.kind {
            NodeKind::Marker(_) => {}
            NodeKind::Silence(s) => {
                if s.reason == SilenceReason::ChapterGap && !with_gap {
                    continue;
                }
                order.push(Err(silence_frames(u64::from(s.ms), rate)));
            }
            NodeKind::Speech(s) => match store.classify(s) {
                Disposition::Missing => {
                    missing.push((order.len(), s.segment.clone()));
                    order.push(Err(gap_frames(s)));
                }
                state => {
                    if matches!(state, Disposition::Stale { .. }) {
                        stale.push(s.segment.clone());
                    }
                    let v = store
                        .record(&s.segment)
                        .and_then(|r| r.selected_version())
                        .ok_or(BookError::Invalid("segment missing"))?;
                    audio.push(conform(store.read(v)?, format)?);
                    order.push(Ok(audio.len() - 1));
                }
            },
        }
    }
    let parts: Vec<Part<'_>> = order
        .iter()
        .map(|o| match o {
            Ok(i) => Part::Speech(&audio[*i]),
            Err(frames) => Part::Silence(*frames),
        })
        .collect();
    let chapter = assemble(&parts, rate, channels, policy)?;
    let gaps = missing
        .into_iter()
        .map(|(i, segment)| Gap {
            segment,
            start_frame: chapter.part_starts[i],
            frames: match order[i] {
                Err(f) => f,
                Ok(_) => 0,
            },
        })
        .collect();
    Ok(Preview {
        audio: chapter.audio,
        gaps,
        stale,
    })
}
