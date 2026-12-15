//! The deterministic render plan (`BOOK-04`, `VTEST-04`): from ONML, casting, pronunciation
//! dictionary and model manifest to nodes of three kinds.
//!
//! * `Speech`: one spoken segment with everything that shapes its sound. Its fingerprint
//!   (extended by the normalized text and the manifest revision) says whether an
//!   existing asset is still valid.
//! * `Silence`: exact PCM silence in milliseconds, converted to frames at montage time
//!   (`nifelheim_audio::silence_frames`). Changing it never touches a speech asset.
//! * `Marker`: the start of a chapter, for chapter marks.
//!
//! The plan is a pure function of its input: the same input gives the same bytes.

use std::collections::{BTreeMap, BTreeSet};

use nifelheim_domain::{DirectionSupport, VoiceId};
use nifelheim_onml::Document;
use serde::{Deserialize, Serialize};

use crate::{
    casting::{Casting, model_key},
    plan::{
        EffectiveStyle, Entry, Fingerprint, PlanInput, StyleCue, VoiceStatus, build_plan, hash,
    },
    resolve::segments_audible,
};

pub const RENDER_PLAN_VERSION: u32 = 1;
/// Silence between two chapters in the book master, in milliseconds.
pub const DEFAULT_CHAPTER_GAP_MS: u32 = 1500;

/// Montage settings that are part of the plan (a change makes a new montage, nothing is
/// rendered again).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MontageOptions {
    pub chapter_gap_ms: u32,
}

impl Default for MontageOptions {
    fn default() -> Self {
        Self {
            chapter_gap_ms: DEFAULT_CHAPTER_GAP_MS,
        }
    }
}

pub struct RenderInput<'a> {
    pub doc: &'a Document,
    pub casting: &'a Casting,
    /// Status of the bound voices (as for [`PlanInput`]).
    pub voices: &'a BTreeMap<VoiceId, VoiceStatus>,
    /// Support per model revision (`id@revision`) of every model the casting uses.
    pub supports: &'a BTreeMap<String, DirectionSupport>,
    /// Applies the pronunciation dictionary to the spoken text. Identity without one.
    pub normalize: &'a dyn Fn(&str) -> String,
    /// Revision of the model manifest (its file hashes) per model revision (`id@revision`): a
    /// different model build renders again. A model without an entry counts as empty.
    pub manifest_revisions: &'a BTreeMap<String, String>,
    pub montage: MontageOptions,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SpeechNode {
    pub segment: String,
    pub chapter: String,
    pub role: String,
    /// Original text of the element. User text: never logged, never in findings.
    pub original_text: String,
    /// Normalized text that is spoken: aliases and dictionary applied.
    pub speech_text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub voice: Option<VoiceId>,
    pub voice_revision: String,
    /// `id@revision` of the model of this segment's role, empty if none is set.
    pub model_revision: String,
    /// Preset of that model, if the role has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preset: Option<String>,
    pub style: EffectiveStyle,
    /// The standard style and intensity handed to a model with an inline style cue.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub style_cue: Option<StyleCue>,
    /// Source anchor of the element (`src`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub src: Option<String>,
    /// `speech`: valid asset or render again; `transition`: pauses around the segment.
    pub fingerprint: Fingerprint,
    /// The fingerprint of the cast plan this one extends.
    pub cast_fingerprint: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SilenceReason {
    /// Pause before the first segment of the book.
    LeadIn,
    /// `pause` blocks after a segment.
    Pause,
    /// Between two chapters; left out of per-chapter files.
    ChapterGap,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SilenceNode {
    pub ms: u32,
    pub reason: SilenceReason,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MarkerNode {
    pub chapter: String,
    pub title: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum NodeKind {
    Speech(Box<SpeechNode>),
    Silence(SilenceNode),
    Marker(MarkerNode),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Node {
    /// `speech:<segment>`, `silence:<segment>:lead|after`, `silence:<chapter>:gap`,
    /// `marker:<chapter>`.
    pub id: String,
    /// Nodes that must exist before this one can be placed: a silence needs the format of the
    /// speech before it, a marker needs the first speech of its chapter.
    pub deps: Vec<String>,
    #[serde(flatten)]
    pub kind: NodeKind,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChapterPlan {
    pub id: String,
    pub title: String,
    /// Node ids in playing order: marker, speech and silence, then the gap to the next
    /// chapter (except after the last one).
    pub nodes: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RenderPlan {
    pub version: u32,
    /// `id@revision` of the work's default model; empty if none is set.
    pub model: String,
    /// Every model revision the speech nodes use, sorted (one entry unless roles differ).
    #[serde(default)]
    pub models: Vec<String>,
    pub manifest_revision: String,
    pub chapters: Vec<ChapterPlan>,
    pub nodes: Vec<Node>,
    /// Identity of everything that is rendered: the speech fingerprints.
    pub speech_id: String,
    /// Identity of the whole plan including pauses, gaps and chapter structure.
    pub montage_id: String,
    /// Blocking findings of the casting check.
    #[serde(skip_deserializing)]
    pub findings: Vec<Entry>,
    /// Review hints of the casting check.
    #[serde(skip_deserializing)]
    pub review: Vec<Entry>,
}

impl RenderPlan {
    /// No casting finding is open: the plan may be rendered.
    pub fn ready(&self) -> bool {
        self.findings.is_empty()
    }

    pub fn node(&self, id: &str) -> Option<&Node> {
        self.nodes.iter().find(|n| n.id == id)
    }

    pub fn speech_nodes(&self) -> impl Iterator<Item = &SpeechNode> {
        self.nodes.iter().filter_map(|n| match &n.kind {
            NodeKind::Speech(s) => Some(s.as_ref()),
            _ => None,
        })
    }

    /// Dependency order (Kahn, ties by document order). `None` if the graph has a cycle or a
    /// dangling edge; plans from [`build_render_plan`] never do.
    pub fn order(&self) -> Option<Vec<&Node>> {
        let index: BTreeMap<&str, usize> = self
            .nodes
            .iter()
            .enumerate()
            .map(|(i, n)| (n.id.as_str(), i))
            .collect();
        let mut waiting: Vec<usize> = Vec::with_capacity(self.nodes.len());
        for n in &self.nodes {
            if n.deps.iter().any(|d| !index.contains_key(d.as_str())) {
                return None;
            }
            waiting.push(n.deps.len());
        }
        let mut done = vec![false; self.nodes.len()];
        let mut out = Vec::with_capacity(self.nodes.len());
        while out.len() < self.nodes.len() {
            let next = (0..self.nodes.len()).find(|i| {
                !done[*i] && self.nodes[*i].deps.iter().all(|d| done[index[d.as_str()]])
            })?;
            done[next] = true;
            out.push(&self.nodes[next]);
        }
        Some(out)
    }
}

fn silence_id(segment: &str, what: &str) -> String {
    format!("silence:{segment}:{what}")
}

/// Builds the plan. Deterministic.
pub fn build_render_plan(input: &RenderInput<'_>) -> RenderPlan {
    let cast = build_plan(&PlanInput {
        doc: input.doc,
        casting: input.casting,
        voices: input.voices,
        supports: input.supports,
    });
    let segs = segments_audible(input.doc, &input.casting.audibility);
    debug_assert_eq!(segs.len(), cast.segments.len());
    let model = input
        .casting
        .model
        .as_ref()
        .map_or_else(String::new, model_key);
    let mut models: BTreeSet<String> = BTreeSet::new();
    let by_chapter: BTreeMap<&str, Vec<usize>> =
        segs.iter()
            .enumerate()
            .fold(BTreeMap::new(), |mut m, (i, s)| {
                m.entry(s.chapter.as_str()).or_default().push(i);
                m
            });

    let mut nodes: Vec<Node> = Vec::new();
    let mut chapters = Vec::new();
    let chapter_count = input.doc.chapters.len();
    for (ci, chapter) in input.doc.chapters.iter().enumerate() {
        let mut ids = Vec::new();
        let first_speech = by_chapter
            .get(chapter.id.as_str())
            .and_then(|v| v.first())
            .map(|i| format!("speech:{}", segs[*i].id));
        let marker = format!("marker:{}", chapter.id);
        nodes.push(Node {
            id: marker.clone(),
            deps: first_speech.into_iter().collect(),
            kind: NodeKind::Marker(MarkerNode {
                chapter: chapter.id.clone(),
                title: chapter.title.clone(),
            }),
        });
        ids.push(marker);
        let mut last_speech: Option<String> = None;
        for &i in by_chapter.get(chapter.id.as_str()).into_iter().flatten() {
            let (seg, cs) = (&segs[i], &cast.segments[i]);
            if seg.lead_in_ms > 0 {
                let id = silence_id(&seg.id, "lead");
                nodes.push(Node {
                    id: id.clone(),
                    deps: vec![],
                    kind: NodeKind::Silence(SilenceNode {
                        ms: seg.lead_in_ms,
                        reason: SilenceReason::LeadIn,
                    }),
                });
                ids.push(id);
            }
            let speech_text = (input.normalize)(&seg.text);
            let voice_revision = cs
                .voice
                .and_then(|v| input.voices.get(&v))
                .map_or_else(|| "-".to_owned(), |s| s.revision.clone());
            let role_model = input
                .casting
                .model_for(&seg.role)
                .map_or_else(String::new, model_key);
            let manifest_revision = input
                .manifest_revisions
                .get(&role_model)
                .map_or("", String::as_str);
            let speech = hash(&[
                "render-v1",
                &cs.fingerprint.speech,
                &speech_text,
                manifest_revision,
            ]);
            if !role_model.is_empty() {
                models.insert(role_model.clone());
            }
            let id = format!("speech:{}", seg.id);
            nodes.push(Node {
                id: id.clone(),
                deps: vec![],
                kind: NodeKind::Speech(Box::new(SpeechNode {
                    segment: seg.id.clone(),
                    chapter: chapter.id.clone(),
                    role: seg.role.clone(),
                    original_text: seg.original.clone(),
                    speech_text,
                    voice: cs.voice,
                    voice_revision,
                    model_revision: role_model,
                    preset: input.casting.preset_for(&seg.role).map(str::to_owned),
                    style: cs.style.clone(),
                    style_cue: cs.style_cue.clone(),
                    src: seg.src.clone(),
                    fingerprint: Fingerprint {
                        speech,
                        transition: cs.fingerprint.transition.clone(),
                    },
                    cast_fingerprint: cs.fingerprint.speech.clone(),
                })),
            });
            ids.push(id.clone());
            last_speech = Some(id.clone());
            if seg.pause_after_ms > 0 {
                let sid = silence_id(&seg.id, "after");
                nodes.push(Node {
                    id: sid.clone(),
                    deps: vec![id],
                    kind: NodeKind::Silence(SilenceNode {
                        ms: seg.pause_after_ms,
                        reason: SilenceReason::Pause,
                    }),
                });
                ids.push(sid);
            }
        }
        if ci + 1 < chapter_count && input.montage.chapter_gap_ms > 0 {
            let gid = silence_id(&chapter.id, "gap");
            nodes.push(Node {
                id: gid.clone(),
                deps: last_speech.into_iter().collect(),
                kind: NodeKind::Silence(SilenceNode {
                    ms: input.montage.chapter_gap_ms,
                    reason: SilenceReason::ChapterGap,
                }),
            });
            ids.push(gid);
        }
        chapters.push(ChapterPlan {
            id: chapter.id.clone(),
            title: chapter.title.clone(),
            nodes: ids,
        });
    }

    let speech_id = {
        let mut parts: Vec<&str> = vec!["speech-id-v1"];
        parts.extend(nodes.iter().filter_map(|n| match &n.kind {
            NodeKind::Speech(s) => Some(s.fingerprint.speech.as_str()),
            _ => None,
        }));
        hash(&parts)
    };
    let montage_id = {
        let mut owned: Vec<String> = vec!["montage-id-v1".into(), model.clone()];
        for c in &chapters {
            owned.push(format!("chapter:{}:{}", c.id, c.title));
            for id in &c.nodes {
                let n = nodes.iter().find(|n| &n.id == id).expect("node of chapter");
                owned.push(match &n.kind {
                    NodeKind::Speech(s) => format!("{id}={}", s.fingerprint.speech),
                    NodeKind::Silence(s) => format!("{id}={}:{:?}", s.ms, s.reason),
                    NodeKind::Marker(m) => format!("{id}={}", m.title),
                });
            }
        }
        let refs: Vec<&str> = owned.iter().map(String::as_str).collect();
        hash(&refs)
    };
    RenderPlan {
        version: RENDER_PLAN_VERSION,
        manifest_revision: input
            .manifest_revisions
            .get(&model)
            .cloned()
            .unwrap_or_default(),
        model,
        models: models.into_iter().collect(),
        chapters,
        nodes,
        speech_id,
        montage_id,
        findings: cast.findings,
        review: cast.review,
    }
}

/// What changed between two plans.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct PlanDiff {
    /// Speech nodes that must be rendered again (text, voice, style, model changed).
    pub speech: Vec<String>,
    pub added: Vec<String>,
    pub removed: Vec<String>,
    /// Silence nodes whose length or existence changed: only the montage is renewed.
    pub silence: Vec<String>,
    /// The montage differs (pauses, chapter structure, any speech change).
    pub montage_changed: bool,
}

pub fn diff_plans(old: &RenderPlan, new: &RenderPlan) -> PlanDiff {
    let fp = |p: &RenderPlan| -> BTreeMap<String, String> {
        p.speech_nodes()
            .map(|s| (s.segment.clone(), s.fingerprint.speech.clone()))
            .collect()
    };
    let sil = |p: &RenderPlan| -> BTreeMap<String, u32> {
        p.nodes
            .iter()
            .filter_map(|n| match &n.kind {
                NodeKind::Silence(s) => Some((n.id.clone(), s.ms)),
                _ => None,
            })
            .collect()
    };
    let (a, b) = (fp(old), fp(new));
    let mut d = PlanDiff {
        montage_changed: old.montage_id != new.montage_id,
        ..PlanDiff::default()
    };
    for (id, f) in &b {
        match a.get(id) {
            None => d.added.push(id.clone()),
            Some(prev) if prev != f => d.speech.push(id.clone()),
            _ => {}
        }
    }
    d.removed = a
        .keys()
        .filter(|id| !b.contains_key(*id))
        .cloned()
        .collect();
    let (sa, sb) = (sil(old), sil(new));
    let ids: BTreeSet<&String> = sa.keys().chain(sb.keys()).collect();
    d.silence = ids
        .into_iter()
        .filter(|id| sa.get(*id) != sb.get(*id))
        .cloned()
        .collect();
    d
}
