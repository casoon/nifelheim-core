//! The time map of an export (`timemap.json`, ADR 0018, stage 1): where every speech segment,
//! pause and chapter lies in the book master, in master frames.
//!
//! Frames are authoritative: the master is exact PCM, so the map is bit-exact against it.
//! Milliseconds are derived and for display only. The map is bound to the content by the PCM
//! hash of the master (domain tag `nifelheim-pcm-v1`), not to a container. The serialization is
//! canonical (fixed field order, no maps, one trailing newline): the same input gives the same
//! bytes. Findings carry codes and positions, never manuscript text.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

use nifelheim_audio::{PEAK_WINDOW_MS, WavSummary, peak_window_count};
use nifelheim_onml::Document;
use nifelheim_project::sha256_hex;

use crate::{
    montage::TimedNode,
    render_plan::{NodeKind, RenderPlan, SilenceReason},
    versions::SegmentStore,
};

pub const TIMEMAP_FORMAT: &str = "nifelheim-timemap";
pub const TIMEMAP_VERSION: u32 = 1;
/// File name in the export directory.
pub const TIMEMAP_FILE: &str = "timemap.json";
/// `delaySource` while the encoder delay has not been measured on the file.
pub const DELAY_NOT_MEASURED: &str = "not_measured";
/// `delaySource` once the delay was measured on the encoded file (`nifelheim_audio::measure_encoded`).
pub const DELAY_MEASURED: &str = "measured";

/// Largest accepted distance between a stored and a recomputed peak value (rounding of other
/// implementations); the export itself writes the exact value.
const PEAK_TOLERANCE: u8 = 1;

/// Milliseconds of `frames` at `rate`, rounded half up (display only).
///
/// Computed in `u128`; a result beyond `u64::MAX` saturates, a rate of 0 counts as 1.
pub fn frames_to_ms(frames: u64, rate: u32) -> u64 {
    let rate = u128::from(rate.max(1));
    let ms = (u128::from(frames) * 1000 + rate / 2) / rate;
    u64::try_from(ms).unwrap_or(u64::MAX)
}

/// Largest frame position a map may carry: beyond it the millisecond display would saturate.
const MAX_FRAMES: u64 = u64::MAX / 1000;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceRef {
    /// SHA-256 of the canonical ONML text of the document (`nifelheim_onml::write`).
    pub sha256: String,
    pub namespace: String,
}

impl SourceRef {
    pub fn of(doc: &Document) -> Self {
        Self {
            sha256: sha256_hex(nifelheim_onml::write(doc).as_bytes()),
            namespace: nifelheim_onml::NAMESPACE.to_owned(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MasterRef {
    /// PCM hash of the mastered book (`AudioBuffer::pcm_sha256` over the whole master).
    pub pcm_sha256: String,
    pub sample_rate: u32,
    pub channels: u16,
    pub frames: u64,
    pub duration_ms: u64,
}

/// Peak envelope of the master: `values[i]` is the highest absolute sample (all channels) of
/// the i-th window of `window_ms` (the last window may be shorter), linear on 0..=255 where
/// 255 is full scale. No dB.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Peaks {
    pub window_ms: u32,
    /// Rate of the master.
    pub sample_rate: u32,
    pub values: Vec<u8>,
}

impl Peaks {
    pub fn new(sample_rate: u32, values: Vec<u8>) -> Self {
        Self {
            window_ms: PEAK_WINDOW_MS,
            sample_rate,
            values,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EncoderInfo {
    pub name: String,
    /// Version line of `ffmpeg -version`, if it could be read.
    pub ffmpeg: Option<String>,
    /// Whether `-bitexact` was set (the export sets it for M4A, M4B and FLAC).
    pub bitexact: bool,
    /// Encoder delay (priming) in output frames. `None` until it is measured on the file; a
    /// viewer must not assume a value.
    pub delay_frames: Option<u64>,
    /// `not_measured` or `measured`.
    pub delay_source: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OutputRef {
    /// File name in the export directory.
    pub file: String,
    pub kind: String,
    pub sha256: String,
    pub sample_rate: u32,
    pub encoder: EncoderInfo,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChapterEntry {
    pub id: String,
    pub title: String,
    pub start_frame: u64,
    /// Exclusive; includes the gap to the next chapter.
    pub end_frame: u64,
    pub start_ms: u64,
    pub end_ms: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SilenceKind {
    /// Pause before a segment (`before`).
    LeadIn,
    /// Pause after a segment (`after`).
    Pause,
    /// Gap after a chapter.
    ChapterGap,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub enum Item {
    Speech {
        /// Opaque segment id (ADR 0017); the viewer maps it to the document by `onml.sha256`.
        id: String,
        chapter: String,
        role: String,
        start_frame: u64,
        end_frame: u64,
        /// PCM hash of the stored segment asset (before trimming and gain).
        segment_pcm_sha256: String,
    },
    Silence {
        reason: SilenceKind,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        after: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        before: Option<String>,
        chapter: String,
        start_frame: u64,
        end_frame: u64,
    },
}

impl Item {
    pub fn range(&self) -> (u64, u64) {
        match self {
            Self::Speech {
                start_frame,
                end_frame,
                ..
            }
            | Self::Silence {
                start_frame,
                end_frame,
                ..
            } => (*start_frame, *end_frame),
        }
    }

    fn chapter(&self) -> &str {
        match self {
            Self::Speech { chapter, .. } | Self::Silence { chapter, .. } => chapter,
        }
    }

    /// The gap after a chapter.
    pub fn chapter_gap(chapter: &str, start_frame: u64, end_frame: u64) -> Self {
        Self::Silence {
            reason: SilenceKind::ChapterGap,
            after: None,
            before: None,
            chapter: chapter.to_owned(),
            start_frame,
            end_frame,
        }
    }
}

/// The items of one chapter: `nodes` are the plan nodes with their ranges in the chapter
/// audio, `offset` is the chapter's first frame in the master. Zero-length silences have no
/// item. Fails (`None`) if a node is not in the plan or a speech segment has no selected
/// version.
pub fn chapter_items(
    plan: &RenderPlan,
    store: &SegmentStore,
    chapter: &str,
    offset: u64,
    nodes: &[TimedNode],
) -> Option<Vec<Item>> {
    let mut items = Vec::with_capacity(nodes.len());
    for t in nodes {
        let (start_frame, end_frame) = (offset + t.start_frame, offset + t.end_frame);
        match &plan.node(&t.node)?.kind {
            NodeKind::Speech(s) => {
                let v = store.record(&s.segment)?.selected_version()?;
                items.push(Item::Speech {
                    id: s.segment.clone(),
                    chapter: chapter.to_owned(),
                    role: s.role.clone(),
                    start_frame,
                    end_frame,
                    segment_pcm_sha256: store.content_hash(v).ok()?,
                });
            }
            NodeKind::Silence(s) if start_frame < end_frame => {
                let segment = |suffix: &str| {
                    t.node
                        .strip_prefix("silence:")
                        .and_then(|r| r.strip_suffix(suffix))
                        .map(str::to_owned)
                };
                let (after, before) = match s.reason {
                    SilenceReason::Pause => (segment(":after"), None),
                    SilenceReason::LeadIn => (None, segment(":lead")),
                    SilenceReason::ChapterGap => (None, None),
                };
                items.push(Item::Silence {
                    reason: match s.reason {
                        SilenceReason::Pause => SilenceKind::Pause,
                        SilenceReason::LeadIn => SilenceKind::LeadIn,
                        SilenceReason::ChapterGap => SilenceKind::ChapterGap,
                    },
                    after,
                    before,
                    chapter: chapter.to_owned(),
                    start_frame,
                    end_frame,
                });
            }
            _ => {}
        }
    }
    Some(items)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Timemap {
    pub format: String,
    pub version: u32,
    /// The disclosure that the voice is AI generated, as the export wrote it into the tags;
    /// absent if a person switched it off.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ai_disclosure: Option<String>,
    pub onml: SourceRef,
    pub master: MasterRef,
    pub outputs: Vec<OutputRef>,
    pub chapters: Vec<ChapterEntry>,
    pub items: Vec<Item>,
    /// Peak envelope of the master; optional and additive (version 1).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peaks: Option<Peaks>,
}

/// A chapter as the export lays it down: `end_frame` includes the gap after it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChapterSpan {
    pub id: String,
    pub title: String,
    pub start_frame: u64,
    pub end_frame: u64,
}

impl Timemap {
    /// Assembles the map. `chapters` and `items` are in master order.
    pub fn new(
        onml: SourceRef,
        master_pcm_sha256: String,
        sample_rate: u32,
        channels: u16,
        outputs: Vec<OutputRef>,
        chapters: &[ChapterSpan],
        items: Vec<Item>,
    ) -> Self {
        let frames = chapters.last().map_or(0, |c| c.end_frame);
        Self {
            format: TIMEMAP_FORMAT.to_owned(),
            version: TIMEMAP_VERSION,
            ai_disclosure: None,
            onml,
            master: MasterRef {
                pcm_sha256: master_pcm_sha256,
                sample_rate,
                channels,
                frames,
                duration_ms: frames_to_ms(frames, sample_rate),
            },
            outputs,
            chapters: chapters
                .iter()
                .map(|c| ChapterEntry {
                    id: c.id.clone(),
                    title: c.title.clone(),
                    start_frame: c.start_frame,
                    end_frame: c.end_frame,
                    start_ms: frames_to_ms(c.start_frame, sample_rate),
                    end_ms: frames_to_ms(c.end_frame, sample_rate),
                })
                .collect(),
            items,
            peaks: None,
        }
    }

    /// The canonical bytes: indented JSON in the field order of the types, one trailing
    /// newline.
    pub fn to_canonical_json(&self) -> Vec<u8> {
        let mut json = serde_json::to_vec_pretty(self).expect("plain data");
        json.push(b'\n');
        json
    }

    /// Reads a map. An unknown format or major version is refused.
    pub fn from_json(bytes: &[u8]) -> Result<Self, TimemapFinding> {
        let map: Self = serde_json::from_slice(bytes)
            .map_err(|_| TimemapFinding::new("timemap_unreadable", None))?;
        if map.format != TIMEMAP_FORMAT {
            return Err(TimemapFinding::new("timemap_format", None));
        }
        if map.version != TIMEMAP_VERSION {
            return Err(TimemapFinding::new("timemap_version", None));
        }
        Ok(map)
    }

    /// Structural checks that need no audio: chapters start at 0, are adjacent and monotone;
    /// items start at 0, are adjacent (no gap, no overlap), lie inside their chapter, and both
    /// end at `master.frames`; the derived milliseconds follow the frames.
    pub fn check(&self) -> Vec<TimemapFinding> {
        let mut out = Vec::new();
        let mut add =
            |code: &'static str, at: Option<usize>| out.push(TimemapFinding::new(code, at));
        if self.format != TIMEMAP_FORMAT {
            add("timemap_format", None);
        }
        if self.version != TIMEMAP_VERSION {
            add("timemap_version", None);
        }
        let m = &self.master;
        if m.sample_rate == 0 || !(1..=2).contains(&m.channels) {
            add("master_format", None);
            return out;
        }
        if m.duration_ms != frames_to_ms(m.frames, m.sample_rate) {
            add("master_duration", None);
        }
        if m.frames > MAX_FRAMES {
            add("frames_out_of_range", None);
        }
        let mut by_id: HashMap<&str, &ChapterEntry> = HashMap::with_capacity(self.chapters.len());
        let mut at = 0u64;
        for (i, c) in self.chapters.iter().enumerate() {
            if by_id.contains_key(c.id.as_str()) {
                add("chapter_duplicate_id", Some(i));
            } else {
                by_id.insert(c.id.as_str(), c);
            }
            if c.start_frame > MAX_FRAMES || c.end_frame > MAX_FRAMES {
                add("frames_out_of_range", Some(i));
            }
            if c.start_frame != at {
                add(
                    if c.start_frame < at {
                        "chapter_overlap"
                    } else {
                        "chapter_gap"
                    },
                    Some(i),
                );
            }
            if c.end_frame < c.start_frame {
                add("chapter_negative", Some(i));
            }
            if c.start_ms != frames_to_ms(c.start_frame, m.sample_rate)
                || c.end_ms != frames_to_ms(c.end_frame, m.sample_rate)
            {
                add("chapter_ms", Some(i));
            }
            at = c.end_frame;
        }
        if at != m.frames {
            add("chapters_total", None);
        }
        let mut at = 0u64;
        for (i, item) in self.items.iter().enumerate() {
            let (start, end) = item.range();
            if start > MAX_FRAMES || end > MAX_FRAMES {
                add("frames_out_of_range", Some(i));
            }
            if start != at {
                add(
                    if start < at {
                        "item_overlap"
                    } else {
                        "item_gap"
                    },
                    Some(i),
                );
            }
            if end < start {
                add("item_negative", Some(i));
            }
            // The first chapter of an ID wins; duplicates are reported above.
            match by_id.get(item.chapter()) {
                Some(c) if c.start_frame <= start && end <= c.end_frame => {}
                Some(_) => add("item_outside_chapter", Some(i)),
                None => add("item_chapter_unknown", Some(i)),
            }
            at = end;
        }
        if at != m.frames {
            add("items_total", None);
        }
        if let Some(p) = &self.peaks
            && (p.window_ms != PEAK_WINDOW_MS
                || p.sample_rate != m.sample_rate
                || p.values.len() as u64 != peak_window_count(m.frames, m.sample_rate))
        {
            add("peaks_differ", None);
        }
        out
    }

    /// Compares the stored envelope with `computed` (recomputed from the master with
    /// `nifelheim_audio::peak_envelope_wav`). No `peaks` field: no finding. A length or
    /// parameter mismatch is reported by [`Timemap::check`]; here values that differ by more
    /// than the tolerance give `peaks_differ` (once).
    pub fn verify_peaks(&self, computed: &[u8]) -> Vec<TimemapFinding> {
        let Some(p) = &self.peaks else {
            return Vec::new();
        };
        let differs = p.values.len() != computed.len()
            || p.values
                .iter()
                .zip(computed)
                .any(|(a, b)| a.abs_diff(*b) > PEAK_TOLERANCE);
        if differs && self.check().iter().all(|f| f.code != "peaks_differ") {
            vec![TimemapFinding::new("peaks_differ", None)]
        } else {
            Vec::new()
        }
    }

    /// [`Timemap::check`] plus the comparison with the master WAV: format, length in frames
    /// and PCM hash. Empty means the map is consistent with the master.
    pub fn verify_master(&self, master: &WavSummary) -> Vec<TimemapFinding> {
        let mut out = self.check();
        let m = &self.master;
        if (master.sample_rate, master.channels) != (m.sample_rate, m.channels) {
            out.push(TimemapFinding::new("master_format_differs", None));
        }
        if master.frames != m.frames {
            out.push(TimemapFinding::new("master_frames_differ", None));
        }
        if master.pcm_sha256 != m.pcm_sha256 {
            out.push(TimemapFinding::new("master_hash_differs", None));
        }
        out
    }
}

/// One failed check: a stable code and, where it applies, the index of the chapter or item.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TimemapFinding {
    pub code: &'static str,
    pub at: Option<usize>,
}

impl TimemapFinding {
    pub fn new(code: &'static str, at: Option<usize>) -> Self {
        Self { code, at }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn speech(id: &str, chapter: &str, start: u64, end: u64) -> Item {
        Item::Speech {
            id: id.to_owned(),
            chapter: chapter.to_owned(),
            role: "narrator".to_owned(),
            start_frame: start,
            end_frame: end,
            segment_pcm_sha256: "ab".repeat(32),
        }
    }

    fn sample() -> Timemap {
        let items = vec![
            speech("s1", "c1", 0, 100),
            Item::Silence {
                reason: SilenceKind::Pause,
                after: Some("s1".to_owned()),
                before: None,
                chapter: "c1".to_owned(),
                start_frame: 100,
                end_frame: 160,
            },
            Item::chapter_gap("c1", 160, 200),
            speech("s2", "c2", 200, 260),
        ];
        let chapters = [
            ChapterSpan {
                id: "c1".into(),
                title: "One".into(),
                start_frame: 0,
                end_frame: 200,
            },
            ChapterSpan {
                id: "c2".into(),
                title: "Two".into(),
                start_frame: 200,
                end_frame: 260,
            },
        ];
        Timemap::new(
            SourceRef {
                sha256: "00".repeat(32),
                namespace: "urn:opennarration:onml:1".into(),
            },
            "cd".repeat(32),
            24_000,
            1,
            vec![],
            &chapters,
            items,
        )
    }

    #[test]
    fn a_consistent_map_has_no_findings_and_roundtrips_canonically() {
        let map = sample();
        assert_eq!(map.master.frames, 260);
        assert!(map.check().is_empty());
        let bytes = map.to_canonical_json();
        assert!(bytes.ends_with(b"}\n"));
        let back = Timemap::from_json(&bytes).unwrap();
        assert_eq!(back, map);
        assert_eq!(back.to_canonical_json(), bytes);
        let text = String::from_utf8(bytes).unwrap();
        assert!(text.contains("\"startFrame\": 0"));
        assert!(text.contains("\"kind\": \"speech\""));
        assert!(text.contains("\"reason\": \"chapter_gap\""));
        // Field order is the declaration order, not alphabetical.
        assert!(text.find("\"format\"") < text.find("\"onml\""));
        assert!(text.find("\"onml\"") < text.find("\"master\""));
    }

    #[test]
    fn huge_frames_are_a_finding_not_a_panic() {
        assert_eq!(frames_to_ms(u64::MAX, 1), u64::MAX);
        assert_eq!(frames_to_ms(5, 0), 5000);
        let json = String::from_utf8(sample().to_canonical_json())
            .unwrap()
            .replace("\"frames\": 260", "\"frames\": 18446744073709551615");
        let m = Timemap::from_json(json.as_bytes()).unwrap();
        assert_eq!(m.master.frames, u64::MAX);
        assert!(codes(&m).contains(&"frames_out_of_range"));
        let mut m = sample();
        m.chapters[1].end_frame = u64::MAX;
        m.items[3] = speech("s2", "c2", 200, u64::MAX);
        assert!(codes(&m).contains(&"frames_out_of_range"));
    }

    #[test]
    fn duplicate_chapter_ids_are_found() {
        let mut m = sample();
        m.chapters[1].id = "c1".into();
        assert!(codes(&m).contains(&"chapter_duplicate_id"));
    }

    #[test]
    fn many_chapters_check_in_linear_time() {
        let n = 20_000u64;
        let chapters: Vec<ChapterSpan> = (0..n)
            .map(|i| ChapterSpan {
                id: format!("c{i}"),
                title: String::new(),
                start_frame: i * 10,
                end_frame: (i + 1) * 10,
            })
            .collect();
        let items: Vec<Item> = (0..n)
            .map(|i| speech(&format!("s{i}"), &format!("c{i}"), i * 10, (i + 1) * 10))
            .collect();
        let m = Timemap::new(
            SourceRef {
                sha256: "00".repeat(32),
                namespace: "urn:opennarration:onml:1".into(),
            },
            "cd".repeat(32),
            24_000,
            1,
            vec![],
            &chapters,
            items,
        );
        let t = std::time::Instant::now();
        assert!(m.check().is_empty());
        assert!(t.elapsed().as_secs() < 5);
    }

    fn codes(map: &Timemap) -> Vec<&'static str> {
        map.check().iter().map(|f| f.code).collect()
    }

    #[test]
    fn gaps_overlaps_and_wrong_totals_are_found() {
        let mut m = sample();
        m.items[1] = Item::Silence {
            reason: SilenceKind::Pause,
            after: Some("s1".into()),
            before: None,
            chapter: "c1".into(),
            start_frame: 110, // gap after the speech
            end_frame: 160,
        };
        assert_eq!(codes(&m), vec!["item_gap"]);

        let mut m = sample();
        m.items[1] = Item::Silence {
            reason: SilenceKind::Pause,
            after: Some("s1".into()),
            before: None,
            chapter: "c1".into(),
            start_frame: 90, // overlaps the speech
            end_frame: 160,
        };
        assert_eq!(codes(&m), vec!["item_overlap"]);

        let mut m = sample();
        m.items.pop();
        assert_eq!(codes(&m), vec!["items_total"]);

        let mut m = sample();
        m.master.frames = 300;
        m.master.duration_ms = frames_to_ms(300, 24_000);
        let c = codes(&m);
        assert!(c.contains(&"chapters_total") && c.contains(&"items_total"));
    }

    #[test]
    fn chapter_boundaries_must_be_monotone_and_adjacent() {
        let mut m = sample();
        m.chapters[1].start_frame = 190;
        m.chapters[1].start_ms = frames_to_ms(190, 24_000);
        assert!(codes(&m).contains(&"chapter_overlap"));

        let mut m = sample();
        m.chapters[1].start_frame = 210;
        m.chapters[1].start_ms = frames_to_ms(210, 24_000);
        assert!(codes(&m).contains(&"chapter_gap"));

        let mut m = sample();
        m.chapters[0].end_frame = 150; // an item sticks out of its chapter
        m.chapters[0].end_ms = frames_to_ms(150, 24_000);
        let c = codes(&m);
        assert!(c.contains(&"item_outside_chapter") && c.contains(&"chapter_gap"));

        let mut m = sample();
        m.items[3] = speech("s2", "nope", 200, 260);
        assert_eq!(codes(&m), vec!["item_chapter_unknown"]);
    }

    #[test]
    fn derived_milliseconds_and_unknown_versions_are_checked() {
        let mut m = sample();
        m.master.duration_ms += 1;
        assert_eq!(codes(&m), vec!["master_duration"]);
        let mut m = sample();
        m.chapters[0].end_ms += 1;
        assert_eq!(codes(&m), vec!["chapter_ms"]);

        let mut json: serde_json::Value =
            serde_json::from_slice(&sample().to_canonical_json()).unwrap();
        json["version"] = 2.into();
        let e = Timemap::from_json(&serde_json::to_vec(&json).unwrap()).unwrap_err();
        assert_eq!(e.code, "timemap_version");
        json["version"] = 1.into();
        json["format"] = "other".into();
        let e = Timemap::from_json(&serde_json::to_vec(&json).unwrap()).unwrap_err();
        assert_eq!(e.code, "timemap_format");
        assert_eq!(
            Timemap::from_json(b"{").unwrap_err().code,
            "timemap_unreadable"
        );
    }

    /// The schema file names exactly the properties the types serialize (no drift).
    #[test]
    fn the_schema_lists_the_serialized_properties() {
        let schema: serde_json::Value = serde_json::from_str(include_str!(
            "../../../docs/schema/nifelheim-timemap-1.schema.json"
        ))
        .unwrap();
        let mut map = sample();
        map.outputs.push(OutputRef {
            file: "book.m4a".into(),
            kind: "m4a".into(),
            sha256: "ab".repeat(32),
            sample_rate: 48_000,
            encoder: EncoderInfo {
                name: "aac".into(),
                ffmpeg: None,
                bitexact: false,
                delay_frames: None,
                delay_source: DELAY_NOT_MEASURED.into(),
            },
        });
        let value: serde_json::Value = serde_json::from_slice(&map.to_canonical_json()).unwrap();
        let keys = |v: &serde_json::Value| -> Vec<String> {
            let mut k: Vec<String> = v.as_object().unwrap().keys().cloned().collect();
            k.sort();
            k
        };
        let required = |schema: &serde_json::Value| -> Vec<String> {
            let mut r: Vec<String> = schema["required"]
                .as_array()
                .unwrap()
                .iter()
                .map(|s| s.as_str().unwrap().to_owned())
                .collect();
            r.sort();
            r
        };
        assert_eq!(keys(&value), required(&schema));
        let props = &schema["properties"];
        // The optional disclosure is serialized under the name the schema lists.
        let mut disclosed = map.clone();
        disclosed.ai_disclosure = Some("x".into());
        let with: serde_json::Value =
            serde_json::from_slice(&disclosed.to_canonical_json()).unwrap();
        assert!(props.get("aiDisclosure").is_some() && with.get("aiDisclosure").is_some());
        // The optional peak envelope likewise.
        let mut peaked = map.clone();
        peaked.peaks = Some(Peaks::new(24_000, vec![0, 255]));
        let with: serde_json::Value = serde_json::from_slice(&peaked.to_canonical_json()).unwrap();
        assert_eq!(keys(&props["peaks"]["properties"]), keys(&with["peaks"]),);
        assert_eq!(required(&props["peaks"]), keys(&with["peaks"]));
        assert_eq!(keys(&props["master"]["properties"]), keys(&value["master"]));
        assert_eq!(required(&props["master"]), keys(&value["master"]));
        let output = &props["outputs"]["items"];
        assert_eq!(required(output), keys(&value["outputs"][0]));
        assert_eq!(
            required(&output["properties"]["encoder"]),
            keys(&value["outputs"][0]["encoder"])
        );
        assert_eq!(
            required(&props["chapters"]["items"]),
            keys(&value["chapters"][0])
        );
        let one_of = &props["items"]["items"]["oneOf"];
        assert_eq!(required(&one_of[0]), keys(&value["items"][0]));
        // The silence with `after` has every property of the schema but `before`.
        let mut silence = keys(&value["items"][1]);
        silence.push("before".to_owned());
        silence.sort();
        assert_eq!(keys(&one_of[1]["properties"]), silence);
    }

    #[test]
    fn peaks_are_optional_checked_for_length_and_compared_with_the_recomputation() {
        // 260 frames at 24 kHz: one window of 1200 frames.
        let mut m = sample();
        assert!(
            !String::from_utf8(m.to_canonical_json())
                .unwrap()
                .contains("peaks")
        );
        assert!(m.verify_peaks(&[1, 2, 3]).is_empty());
        m.peaks = Some(Peaks::new(24_000, vec![100]));
        assert!(m.check().is_empty());
        let bytes = m.to_canonical_json();
        assert_eq!(Timemap::from_json(&bytes).unwrap(), m);
        assert!(
            String::from_utf8(bytes)
                .unwrap()
                .contains("\"windowMs\": 50")
        );
        assert!(m.verify_peaks(&[100]).is_empty());
        assert!(m.verify_peaks(&[101]).is_empty());
        assert_eq!(codes_of(&m.verify_peaks(&[103])), vec!["peaks_differ"]);
        assert_eq!(codes_of(&m.verify_peaks(&[100, 0])), vec!["peaks_differ"]);
        // Wrong length, window or rate are structural findings.
        for bad in [
            Peaks::new(24_000, vec![1, 2]),
            Peaks::new(24_000, vec![]),
            Peaks::new(48_000, vec![1]),
            Peaks {
                window_ms: 20,
                ..Peaks::new(24_000, vec![1])
            },
        ] {
            let mut m = sample();
            m.peaks = Some(bad);
            assert_eq!(codes(&m), vec!["peaks_differ"]);
        }
    }

    fn codes_of(f: &[TimemapFinding]) -> Vec<&'static str> {
        f.iter().map(|f| f.code).collect()
    }

    #[test]
    fn unknown_fields_are_tolerated_for_additive_changes() {
        let mut json: serde_json::Value =
            serde_json::from_slice(&sample().to_canonical_json()).unwrap();
        json["extra"] = true.into();
        json["master"]["extra"] = 1.into();
        assert!(Timemap::from_json(&serde_json::to_vec(&json).unwrap()).is_ok());
    }

    #[test]
    fn the_master_comparison_covers_format_length_and_hash() {
        let m = sample();
        let ok = WavSummary {
            sample_rate: 24_000,
            channels: 1,
            frames: 260,
            pcm_sha256: "cd".repeat(32),
        };
        assert!(m.verify_master(&ok).is_empty());
        let bad = WavSummary {
            frames: 261,
            pcm_sha256: "ee".repeat(32),
            sample_rate: 48_000,
            ..ok
        };
        let c: Vec<_> = m.verify_master(&bad).iter().map(|f| f.code).collect();
        assert_eq!(
            c,
            vec![
                "master_format_differs",
                "master_frames_differ",
                "master_hash_differs"
            ]
        );
    }
}
