//! The mix of a dialog and the optional single tracks per role (`DIA-05`).
//!
//! The mix follows the plan order: trimmed speech assets, each with the volume of its line, and
//! exact PCM silence for the pauses. Every role track has the length of the mix and holds the
//! role's lines at exactly the offsets they have in the mix, silence elsewhere, so the tracks
//! can be laid on top of each other in a DAW and add up to the mix.

use std::collections::BTreeMap;

use nifelheim_audio::{AudioBuffer, Samples, TrimPolicy, silence_frames, trim_range};

use crate::{
    dialog::DialogScript,
    error::BookError,
    plan::hash,
    render_plan::{NodeKind, RenderPlan},
    versions::SegmentStore,
};

/// Where one line sits in the mix.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct Placement {
    pub segment: String,
    pub role: String,
    pub start_frame: u64,
    pub frames: u64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct DialogMix {
    /// 32-bit float, the format of the first speech asset.
    pub audio: AudioBuffer,
    pub placements: Vec<Placement>,
    /// Identity of the mix: the montage of the plan and the volume of every line. A volume
    /// change changes this and nothing else (no speech asset is rendered again).
    pub mix_id: String,
}

fn to_f32(s: &Samples) -> Vec<f32> {
    match s {
        Samples::Pcm16(v) => v.iter().map(|x| f32::from(*x) / 32768.0).collect(),
        Samples::Float32(v) => v.clone(),
    }
}

/// Mixes the dialog from the selected versions of its segments. `format` is (rate, channels);
/// every asset must have it. A segment without a version is `Invalid("segment missing")`.
pub fn mix_dialog(
    plan: &RenderPlan,
    script: &DialogScript,
    store: &SegmentStore,
    policy: &TrimPolicy,
    format: (u32, u16),
) -> Result<DialogMix, BookError> {
    let (rate, channels) = format;
    let ch = usize::from(channels);
    if rate == 0 || !(1..=2).contains(&channels) {
        return Err(BookError::Invalid("mix format"));
    }
    let mut out: Vec<f32> = Vec::new();
    let mut placements = Vec::new();
    let mut gains: Vec<String> = Vec::new();
    for chapter in &plan.chapters {
        for id in &chapter.nodes {
            let node = plan.node(id).ok_or(BookError::Invalid("plan"))?;
            match &node.kind {
                NodeKind::Marker(_) => {}
                NodeKind::Silence(s) => {
                    let frames = usize::try_from(silence_frames(u64::from(s.ms), rate))
                        .map_err(|_| BookError::Invalid("silence"))?;
                    out.resize(out.len() + frames * ch, 0.0);
                }
                NodeKind::Speech(s) => {
                    let v = store
                        .record(&s.segment)
                        .and_then(|r| r.selected_version())
                        .ok_or(BookError::Invalid("segment missing"))?;
                    let asset = store.read(v)?;
                    if asset.sample_rate != rate || asset.channels != channels {
                        return Err(BookError::Invalid("speech asset format differs"));
                    }
                    let gain_db = script.line(&s.segment).and_then(|l| l.gain_db);
                    gains.push(format!("{}={:?}", s.segment, gain_db.map(f64::to_bits)));
                    let factor = gain_db.map_or(1.0, |g| 10f64.powf(g / 20.0));
                    // Trim on the unscaled asset: the volume must not change what is cut.
                    let (start, end, _) = trim_range(&asset, policy);
                    let samples = to_f32(&asset.samples);
                    let slice = &samples[start as usize * ch..end as usize * ch];
                    placements.push(Placement {
                        segment: s.segment.clone(),
                        role: s.role.clone(),
                        start_frame: (out.len() / ch) as u64,
                        frames: end - start,
                    });
                    out.extend(slice.iter().map(|x| (f64::from(*x) * factor) as f32));
                }
            }
        }
    }
    let mut parts = vec!["mix-v1", plan.montage_id.as_str()];
    parts.extend(gains.iter().map(String::as_str));
    Ok(DialogMix {
        audio: AudioBuffer {
            sample_rate: rate,
            channels,
            samples: Samples::Float32(out),
        },
        placements,
        mix_id: hash(&parts),
    })
}

/// One track per role, each as long as the mix, with the role's lines at their offsets and
/// zeros elsewhere (`DIA-05`). Summing all tracks gives the mix sample for sample.
pub fn role_tracks(mix: &DialogMix) -> BTreeMap<String, AudioBuffer> {
    let ch = usize::from(mix.audio.channels);
    let Samples::Float32(all) = &mix.audio.samples else {
        return BTreeMap::new();
    };
    let mut tracks: BTreeMap<String, Vec<f32>> = BTreeMap::new();
    for p in &mix.placements {
        let track = tracks
            .entry(p.role.clone())
            .or_insert_with(|| vec![0.0; all.len()]);
        let (a, b) = (
            p.start_frame as usize * ch,
            (p.start_frame + p.frames) as usize * ch,
        );
        track[a..b].copy_from_slice(&all[a..b]);
    }
    tracks
        .into_iter()
        .map(|(role, samples)| {
            (
                role,
                AudioBuffer {
                    sample_rate: mix.audio.sample_rate,
                    channels: mix.audio.channels,
                    samples: Samples::Float32(samples),
                },
            )
        })
        .collect()
}
