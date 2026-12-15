//! Casting evaluation: resolves every spoken segment, binds it to a voice, evaluates the
//! model capabilities and returns the plan with findings and review hints. Pure function of
//! its input; nothing is rendered here (that is the job of the render plan).
//!
//! Findings block the release and carry codes and ids only, never manuscript text (NFR-08).
//! Review hints are visible but do not block.

use std::collections::{BTreeMap, BTreeSet};

use nifelheim_domain::{DirectionParam, DirectionSupport, VoiceId};
use nifelheim_onml::{Block, DEFAULT_STYLE, Document};
use nifelheim_project::sha256_hex;
use serde::{Deserialize, Serialize};

use crate::{
    audibility::muted_summary,
    capability::{Unsupported, default_of, locked_styles, style_cue, unsupported_for, value_of},
    casting::{Casting, Mode, Target, UnsupportedStyle, model_key},
    resolve::segments_audible,
};

/// What kind of voice a profile is; decides which model capability it needs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VoiceFlavor {
    /// Cloned from a reference recording: needs a model that clones.
    Clone,
    /// Described: needs a model that designs voices.
    Design,
}

/// A voice as the core sees it: kind, rights state and a revision of everything that shapes
/// the sound (references, transcript, description).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VoiceStatus {
    pub flavor: VoiceFlavor,
    /// Code of the production lock (`voice_for_production`), `None` if usable.
    pub blocked: Option<String>,
    pub revision: String,
}

pub struct PlanInput<'a> {
    pub doc: &'a Document,
    pub casting: &'a Casting,
    /// Status of the bound voices; a voice that is not in the map does not exist.
    pub voices: &'a BTreeMap<VoiceId, VoiceStatus>,
    /// Support per model revision (`id@revision`, see [`model_key`]) of every model the casting
    /// uses; a revision that is not in the map is unknown.
    pub supports: &'a BTreeMap<String, DirectionSupport>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Code {
    // Findings (block the release).
    UnknownRole,
    SingleVoiceUnset,
    RoleUnbound,
    VoiceMissing,
    VoiceBlocked,
    VoiceModelIncompatible,
    ModelUnset,
    ModelUnknown,
    StyleUnsupported,
    ParamUnsupported,
    // Review hints (visible, not blocking).
    SourceSkipped,
    FallbackApplied,
    MutedSource,
    AmbiguousVoice,
    NoProposal,
    PinnedConflict,
}

impl Code {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::UnknownRole => "unknown_role",
            Self::SingleVoiceUnset => "single_voice_unset",
            Self::RoleUnbound => "role_unbound",
            Self::VoiceMissing => "voice_missing",
            Self::VoiceBlocked => "voice_blocked",
            Self::VoiceModelIncompatible => "voice_model_incompatible",
            Self::ModelUnset => "model_unset",
            Self::ModelUnknown => "model_unknown",
            Self::StyleUnsupported => "style_unsupported",
            Self::ParamUnsupported => "param_unsupported",
            Self::SourceSkipped => "source_skipped",
            Self::FallbackApplied => "fallback_applied",
            Self::MutedSource => "muted_source",
            Self::AmbiguousVoice => "ambiguous_voice",
            Self::NoProposal => "no_proposal",
            Self::PinnedConflict => "pinned_conflict",
        }
    }
}

/// A finding or review hint. Only ids, codes and counts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Entry {
    pub code: Code,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub element: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub voice: Option<VoiceId>,
    /// Style id, parameter name, lock code or similar token; never manuscript text.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub count: Option<usize>,
}

impl Entry {
    fn new(code: Code) -> Self {
        Self {
            code,
            role: None,
            element: None,
            voice: None,
            detail: None,
            count: None,
        }
    }

    fn role(mut self, role: &str) -> Self {
        self.role = Some(role.to_owned());
        self
    }

    fn element(mut self, id: &str) -> Self {
        self.element = Some(id.to_owned());
        self
    }

    fn voice(mut self, voice: VoiceId) -> Self {
        self.voice = Some(voice);
        self
    }

    fn detail(mut self, detail: impl Into<String>) -> Self {
        self.detail = Some(detail.into());
        self
    }
}

/// A controlled, visible replacement of an unsupported value. The voice never changes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Fallback {
    pub param: DirectionParam,
    pub from: String,
    pub to: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EffectiveStyle {
    pub style: String,
    pub intensity: f64,
    pub rate: f64,
    pub pitch: f64,
    pub gain: f64,
}

/// Direction handed to a model with an inline style cue: an ONML standard style and its
/// intensity (0 to 1).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StyleCue {
    pub style: String,
    pub intensity: f64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Fingerprint {
    /// Text, resolved style, voice and model revision: a change renders the segment again.
    pub speech: String,
    /// Pauses around the segment: a change only renews the montage of the transition.
    pub transition: String,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct CastSegment {
    pub id: String,
    pub role: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub voice: Option<VoiceId>,
    /// The style the resolution produced, before any fallback.
    pub requested_style: String,
    /// What is rendered: the requested values or the reported fallback.
    pub style: EffectiveStyle,
    /// What the model is given as its style cue, if it takes one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub style_cue: Option<StyleCue>,
    pub fallbacks: Vec<Fallback>,
    pub pause_after_ms: u32,
    pub lead_in_ms: u32,
    pub fingerprint: Fingerprint,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct CastPlan {
    pub segments: Vec<CastSegment>,
    /// Blocking.
    pub findings: Vec<Entry>,
    /// Visible, not blocking.
    pub review: Vec<Entry>,
    /// Standard styles the model revision cannot realize; they stay locked.
    pub locked_styles: Vec<String>,
}

impl CastPlan {
    /// No finding is open.
    pub fn render_ready(&self) -> bool {
        self.findings.is_empty()
    }
}

pub(crate) fn hash(parts: &[&str]) -> String {
    let mut s = String::new();
    for p in parts {
        s.push_str(&p.len().to_string());
        s.push(':');
        s.push_str(p);
    }
    sha256_hex(s.as_bytes())
}

fn bits(v: f64) -> String {
    format!("{:016x}", v.to_bits())
}

fn skips(blocks: &[Block], out: &mut Vec<Entry>) {
    for b in blocks {
        match b {
            Block::Scene(s) => skips(&s.blocks, out),
            Block::Skip(s) => out.push(
                Entry::new(Code::SourceSkipped)
                    .element(&s.id)
                    .detail(&s.kind),
            ),
            _ => {}
        }
    }
}

fn check_voice(
    support: Option<&DirectionSupport>,
    role: Option<&str>,
    voice: VoiceId,
    voices: &BTreeMap<VoiceId, VoiceStatus>,
    findings: &mut Vec<Entry>,
) {
    let with_role = |mut e: Entry| {
        e.role = role.map(str::to_owned);
        e.voice(voice)
    };
    let Some(status) = voices.get(&voice) else {
        findings.push(with_role(Entry::new(Code::VoiceMissing)));
        return;
    };
    if let Some(block) = &status.blocked {
        findings.push(with_role(Entry::new(Code::VoiceBlocked).detail(block)));
    }
    if let Some(support) = support {
        let (ok, flavor) = match status.flavor {
            VoiceFlavor::Clone => (support.voice_cloning, "clone"),
            VoiceFlavor::Design => (support.voice_design, "design"),
        };
        if !ok {
            findings.push(with_role(
                Entry::new(Code::VoiceModelIncompatible).detail(flavor),
            ));
        }
    }
}

/// Builds the cast plan. Deterministic: same input, same output.
pub fn build_plan(input: &PlanInput<'_>) -> CastPlan {
    let PlanInput {
        doc,
        casting,
        voices,
        supports,
    } = *input;
    let support_of = |role: &str| -> Option<&DirectionSupport> {
        casting
            .model_for(role)
            .and_then(|m| supports.get(&model_key(m)))
    };
    let segs = segments_audible(doc, &casting.audibility);
    let mut findings = Vec::new();
    let mut review = Vec::new();

    // Bindings for roles the document does not have.
    let declared: BTreeSet<&str> = doc.roles.iter().map(|r| r.id.as_str()).collect();
    for role in casting.voices.keys() {
        if !declared.contains(role.as_str()) {
            findings.push(Entry::new(Code::UnknownRole).role(role));
        }
    }

    // Models: the work's default and, in the ensemble, one per role. Every role that is spoken
    // needs a model that is known to the catalog.
    let mut used: Vec<&str> = Vec::new();
    for s in &segs {
        if !used.contains(&s.role.as_str()) {
            used.push(&s.role);
        }
    }
    let per_role = casting.mode == Mode::Ensemble && !casting.role_models.is_empty();
    let mut unknown: BTreeSet<String> = BTreeSet::new();
    let mut unset_roles: Vec<&str> = Vec::new();
    for role in &used {
        match casting.model_for(role) {
            None => unset_roles.push(role),
            Some(m) if !supports.contains_key(&model_key(m)) => {
                unknown.insert(model_key(m));
            }
            Some(_) => {}
        }
    }
    if used.is_empty() {
        match &casting.model {
            None => findings.push(Entry::new(Code::ModelUnset)),
            Some(m) if !supports.contains_key(&model_key(m)) => {
                findings.push(Entry::new(Code::ModelUnknown));
            }
            Some(_) => {}
        }
    }
    if per_role {
        for role in unset_roles {
            findings.push(Entry::new(Code::ModelUnset).role(role));
        }
        for key in unknown {
            findings.push(Entry::new(Code::ModelUnknown).detail(key));
        }
    } else {
        if !unset_roles.is_empty() {
            findings.push(Entry::new(Code::ModelUnset));
        }
        if !unknown.is_empty() {
            findings.push(Entry::new(Code::ModelUnknown));
        }
    }

    // Voices: the single voice, or every role of the ensemble, each against its own model.
    match casting.mode {
        Mode::SingleNarrator => match casting.single_voice {
            None if !segs.is_empty() => findings.push(Entry::new(Code::SingleVoiceUnset)),
            Some(v) => {
                let support = casting
                    .model
                    .as_ref()
                    .and_then(|m| supports.get(&model_key(m)));
                check_voice(support, None, v, voices, &mut findings);
            }
            None => {}
        },
        Mode::Ensemble => {
            for role in &used {
                if !casting.voices.contains_key(*role) {
                    findings.push(Entry::new(Code::RoleUnbound).role(role));
                }
            }
            for (role, voice) in &casting.voices {
                if declared.contains(role.as_str()) {
                    check_voice(support_of(role), Some(role), *voice, voices, &mut findings);
                }
            }
        }
    }

    // Capabilities, segment by segment.
    let mut out = Vec::with_capacity(segs.len());
    for (index, seg) in segs.iter().enumerate() {
        let mut style = EffectiveStyle {
            style: seg.resolved.style.clone(),
            intensity: seg.resolved.intensity,
            rate: seg.resolved.rate,
            pitch: seg.resolved.pitch,
            gain: seg.resolved.gain,
        };
        let mut fallbacks = Vec::new();
        let model_revision = casting
            .model_for(&seg.role)
            .map_or_else(String::new, model_key);
        for item in support_of(&seg.role).map_or_else(Vec::new, |s| unsupported_for(doc, seg, s)) {
            let (param, detail, from, to) = match &item {
                Unsupported::Style(s) => (
                    DirectionParam::Style,
                    s.clone(),
                    s.clone(),
                    DEFAULT_STYLE.to_owned(),
                ),
                Unsupported::Param(p) => (
                    *p,
                    p.as_str().to_owned(),
                    value_of(seg, *p).to_string(),
                    default_of(*p).to_string(),
                ),
            };
            let code = match item {
                Unsupported::Style(_) => Code::StyleUnsupported,
                Unsupported::Param(_) => Code::ParamUnsupported,
            };
            match casting.unsupported_style {
                UnsupportedStyle::Review => findings.push(
                    Entry::new(code)
                        .element(&seg.id)
                        .role(&seg.role)
                        .detail(detail),
                ),
                UnsupportedStyle::Fallback => {
                    match param {
                        DirectionParam::Style => style.style = DEFAULT_STYLE.to_owned(),
                        DirectionParam::Intensity => style.intensity = default_of(param),
                        DirectionParam::Rate => style.rate = default_of(param),
                        DirectionParam::Pitch => style.pitch = default_of(param),
                        DirectionParam::Gain => style.gain = default_of(param),
                        // A pause is never replaced; the model-independent montage cannot fail.
                        DirectionParam::Pause => continue,
                    }
                    review.push(
                        Entry::new(Code::FallbackApplied)
                            .element(&seg.id)
                            .role(&seg.role)
                            .detail(detail),
                    );
                    fallbacks.push(Fallback { param, from, to });
                }
            }
        }
        let voice = casting.effective_voice(&seg.role);
        let voice_revision = voice
            .and_then(|v| voices.get(&v))
            .map_or("-", |s| s.revision.as_str());
        let voice_text = voice.map_or_else(|| "-".to_owned(), |v| v.to_string());
        let (b_int, b_rate, b_pitch, b_gain) = (
            bits(style.intensity),
            bits(style.rate),
            bits(style.pitch),
            bits(style.gain),
        );
        let mut parts = vec![
            "speech-v1",
            &seg.signature,
            &style.style,
            &b_int,
            &b_rate,
            &b_pitch,
            &b_gain,
            &voice_text,
            voice_revision,
            &model_revision,
        ];
        // A preset is part of the fingerprint only when one is set, so a casting without
        // presets keeps the fingerprints it had before version 2.
        let preset = casting.preset_for(&seg.role).map(str::to_owned);
        if let Some(p) = &preset {
            parts.push("preset");
            parts.push(p);
        }
        // The cue is part of the fingerprint only when one is sent, so a model without a cue
        // keeps the fingerprints it had and a take rendered without the cue is never reused.
        let cue = style_cue(doc, support_of(&seg.role), &style);
        let cue_bits = cue.as_ref().map(|c| bits(c.intensity));
        if let (Some(c), Some(b)) = (&cue, &cue_bits) {
            parts.push("cue");
            parts.push(&c.style);
            parts.push(b);
        }
        let speech = hash(&parts);
        let transition = hash(&[
            "transition-v1",
            &seg.lead_in_ms.to_string(),
            &seg.pause_after_ms.to_string(),
            if index == 0 { "first" } else { "inner" },
        ]);
        out.push(CastSegment {
            id: seg.id.clone(),
            role: seg.role.clone(),
            voice,
            requested_style: seg.resolved.style.clone(),
            style,
            style_cue: cue,
            fallbacks,
            pause_after_ms: seg.pause_after_ms,
            lead_in_ms: seg.lead_in_ms,
            fingerprint: Fingerprint { speech, transition },
        });
    }

    // Review hints: omissions stay visible (REGIE-03), notes of the automatic runs, muted source.
    for chapter in &doc.chapters {
        skips(&chapter.blocks, &mut review);
    }
    for note in &casting.notes {
        let target: Option<Target> = note.target.parse().ok();
        let mut e = Entry::new(match note.code {
            crate::casting::NoteCode::AmbiguousVoice => Code::AmbiguousVoice,
            crate::casting::NoteCode::NoProposal => Code::NoProposal,
            crate::casting::NoteCode::PinnedConflict => Code::PinnedConflict,
            crate::casting::NoteCode::UnknownRole => Code::UnknownRole,
        })
        .detail(&note.target);
        if let Some(Target::Role(r)) = target {
            e = e.role(&r);
        }
        if !note.candidates.is_empty() {
            e.count = Some(note.candidates.len());
        }
        review.push(e);
    }
    for (class, count) in muted_summary(doc, &casting.audibility) {
        let mut e = Entry::new(Code::MutedSource).detail(class.as_str());
        e.count = Some(count);
        review.push(e);
    }
    let locked = casting
        .model
        .as_ref()
        .and_then(|m| supports.get(&model_key(m)))
        .map_or_else(Vec::new, |s| {
            locked_styles(s).into_iter().map(str::to_owned).collect()
        });
    CastPlan {
        segments: out,
        findings,
        review,
        locked_styles: locked,
    }
}

/// Segments whose rendering is out of date after a change.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Stale {
    /// Text, style, voice or model changed: render again.
    pub speech: Vec<String>,
    /// Only the pauses changed: renew the montage of this segment's transition.
    pub transitions: Vec<String>,
    pub added: Vec<String>,
    pub removed: Vec<String>,
}

impl Stale {
    pub fn is_empty(&self) -> bool {
        self.speech.is_empty()
            && self.transitions.is_empty()
            && self.added.is_empty()
            && self.removed.is_empty()
    }
}

/// Compares two plans by segment id and fingerprint. Only what changed is stale (`REGIE-02`).
pub fn stale_between(old: &[CastSegment], new: &[CastSegment]) -> Stale {
    let by_id: BTreeMap<&str, &CastSegment> = old.iter().map(|s| (s.id.as_str(), s)).collect();
    let mut out = Stale::default();
    for seg in new {
        match by_id.get(seg.id.as_str()) {
            None => out.added.push(seg.id.clone()),
            Some(prev) => {
                if prev.fingerprint.speech != seg.fingerprint.speech {
                    out.speech.push(seg.id.clone());
                }
                if prev.fingerprint.transition != seg.fingerprint.transition {
                    out.transitions.push(seg.id.clone());
                }
            }
        }
    }
    let kept: BTreeSet<&str> = new.iter().map(|s| s.id.as_str()).collect();
    out.removed = old
        .iter()
        .filter(|s| !kept.contains(s.id.as_str()))
        .map(|s| s.id.clone())
        .collect();
    out
}
