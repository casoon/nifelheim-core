//! Changes to a video project. Each accepted change is a revision of the project and, for a
//! change to a place, of that segment; a place changed by hand is fixed (`pinned`): an
//! automatic run proposes there instead of overwriting (operating-modes.md). A change touches the
//! segment it names and no other: neighbours keep their fingerprints (`VID-02`, `VID-03`).

use std::collections::BTreeMap;

use nifelheim_transcribe::is_language_code;

use crate::{
    Mode, Proposal, Segment, Selection, SpeakerProfile, Track, VideoError, VideoProject, codes,
    model::{MAX_SEGMENT_CHARS, MAX_SEGMENTS, valid_id, valid_speaker},
    text::spoken_text,
};

fn check_text(text: &str) -> Result<(), VideoError> {
    if spoken_text(text).is_empty() {
        return Err(VideoError::invalid(codes::TEXT_EMPTY));
    }
    if text.chars().count() > MAX_SEGMENT_CHARS || text.chars().any(|c| c.is_control() && c != '\n')
    {
        return Err(VideoError::invalid(codes::TEXT_TOO_LONG));
    }
    Ok(())
}

/// What an automatic assignment of a script did.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Reconcile {
    pub added: Vec<String>,
    pub updated: Vec<String>,
    pub removed: Vec<String>,
    /// Places fixed by hand that differ from the script: they wait for an adoption.
    pub proposed: Vec<String>,
}

impl VideoProject {
    pub(crate) fn changed(&mut self) {
        self.revision += 1;
        self.refresh_review();
    }

    /// Creates a track from script segments (import). The speakers of the segments get empty
    /// profiles. Fails if the language already has a track.
    pub fn add_source_track(
        &mut self,
        language: &str,
        segments: Vec<Segment>,
    ) -> Result<(), VideoError> {
        if !is_language_code(language) {
            return Err(VideoError::invalid(codes::INVALID_LANGUAGE));
        }
        if self.tracks.iter().any(|t| t.language == language) {
            return Err(VideoError::invalid(codes::TRACK_EXISTS));
        }
        if segments.len() > MAX_SEGMENTS {
            return Err(VideoError::invalid(codes::SCRIPT_TOO_LARGE));
        }
        let speakers = segments
            .iter()
            .map(|s| (s.speaker.clone(), SpeakerProfile::default()))
            .collect();
        self.tracks.push(Track {
            language: language.to_owned(),
            speakers,
            segments,
        });
        if let Some(f) = self.validate_track(language)?.first() {
            self.tracks.pop();
            return Err(VideoError::invalid(f.code));
        }
        self.changed();
        Ok(())
    }

    /// A target language with the scenes and times of `from` and its own texts (`DUB-04`):
    /// every segment of `from` needs a text in `texts`, by segment id. Speakers keep their
    /// names; their profiles are the target language's own (`profiles`, else empty).
    pub fn add_track(
        &mut self,
        language: &str,
        from: &str,
        texts: &BTreeMap<String, String>,
        profiles: BTreeMap<String, SpeakerProfile>,
    ) -> Result<(), VideoError> {
        if !is_language_code(language) {
            return Err(VideoError::invalid(codes::INVALID_LANGUAGE));
        }
        if self.tracks.iter().any(|t| t.language == language) {
            return Err(VideoError::invalid(codes::TRACK_EXISTS));
        }
        let source = self.track(from)?;
        if texts.len() != source.segments.len()
            || source.segments.iter().any(|s| !texts.contains_key(&s.id))
        {
            return Err(VideoError::invalid(codes::SCRIPT_INVALID));
        }
        let mut segments = Vec::new();
        for s in &source.segments {
            let text = &texts[&s.id];
            check_text(text)?;
            segments.push(Segment {
                id: s.id.clone(),
                scene_id: s.scene_id.clone(),
                speaker: s.speaker.clone(),
                text: text.clone(),
                start_ms: s.start_ms,
                target_end_ms: s.target_end_ms,
                pinned: false,
                revision: 0,
                retime: None,
                take: None,
            });
        }
        let speakers = source
            .speakers
            .keys()
            .map(|n| (n.clone(), profiles.get(n).cloned().unwrap_or_default()))
            .collect();
        self.tracks.push(Track {
            language: language.to_owned(),
            speakers,
            segments,
        });
        self.changed();
        Ok(())
    }

    /// Replaces the text of a segment. Start and target end stay (`VID-02`); the segment is
    /// fixed by hand; an earlier retiming is dropped because it was made for the old text.
    pub fn set_text(
        &mut self,
        language: &str,
        segment: &str,
        text: &str,
    ) -> Result<(), VideoError> {
        check_text(text)?;
        let s = self.segment_mut(language, segment)?;
        s.text = text.to_owned();
        s.retime = None;
        s.pinned = true;
        s.revision += 1;
        self.changed();
        Ok(())
    }

    /// Sets start and target end of a segment. The order of the segments must hold; an overlap
    /// with a neighbour is allowed and shows up as a conflict.
    pub fn set_timing(
        &mut self,
        language: &str,
        segment: &str,
        start_ms: u64,
        target_end_ms: u64,
    ) -> Result<(), VideoError> {
        if target_end_ms <= start_ms {
            return Err(VideoError::invalid(codes::INVALID_TIME));
        }
        let t = self.track(language)?;
        let i = t
            .segments
            .iter()
            .position(|s| s.id == segment)
            .ok_or_else(|| VideoError::invalid(codes::UNKNOWN_SEGMENT))?;
        let before = i.checked_sub(1).map(|j| t.segments[j].start_ms);
        let after = t.segments.get(i + 1).map(|s| s.start_ms);
        if before.is_some_and(|b| start_ms < b) || after.is_some_and(|a| start_ms > a) {
            return Err(VideoError::invalid(codes::ORDER));
        }
        let s = self.segment_mut(language, segment)?;
        s.start_ms = start_ms;
        s.target_end_ms = target_end_ms;
        s.pinned = true;
        s.revision += 1;
        self.changed();
        Ok(())
    }

    /// Gives a segment to another speaker of the track.
    pub fn set_speaker(
        &mut self,
        language: &str,
        segment: &str,
        speaker: &str,
    ) -> Result<(), VideoError> {
        if !self.track(language)?.speakers.contains_key(speaker) {
            return Err(VideoError::invalid(codes::UNKNOWN_SPEAKER));
        }
        let s = self.segment_mut(language, segment)?;
        s.speaker = speaker.to_owned();
        s.pinned = true;
        s.revision += 1;
        self.changed();
        Ok(())
    }

    /// Voice and model of a speaker in one language. Only that speaker's speech in that
    /// language becomes stale (`DUB-04`).
    pub fn set_profile(
        &mut self,
        language: &str,
        speaker: &str,
        profile: SpeakerProfile,
    ) -> Result<(), VideoError> {
        if !valid_speaker(speaker) {
            return Err(VideoError::invalid(codes::UNKNOWN_SPEAKER));
        }
        self.track_mut(language)?
            .speakers
            .insert(speaker.to_owned(), profile);
        self.changed();
        Ok(())
    }

    /// The loudness the speaker track is brought to on export, or `None` to leave it as
    /// rendered.
    pub fn set_speaker_loudness(
        &mut self,
        target: Option<nifelheim_audio::LoudnessTarget>,
    ) -> Result<(), VideoError> {
        let mut settings = self.settings.clone();
        settings.speaker_loudness = target;
        settings.check()?;
        self.settings = settings;
        self.revision += 1;
        Ok(())
    }

    /// Gain of the speaker track for the export (`VID-04`).
    pub fn set_mix(&mut self, mix: crate::MixSettings) -> Result<(), VideoError> {
        let mut settings = self.settings.clone();
        settings.mix = mix;
        settings.check()?;
        self.settings = settings;
        self.revision += 1;
        Ok(())
    }

    /// Selects a place; it survives a change of mode and a restart.
    pub fn select(&mut self, language: &str, segment: &str) -> Result<(), VideoError> {
        self.track(language)?
            .segment(segment)
            .ok_or_else(|| VideoError::invalid(codes::UNKNOWN_SEGMENT))?;
        self.selection = Some(Selection {
            track: language.to_owned(),
            segment: segment.to_owned(),
        });
        Ok(())
    }

    /// Switches between automatic and edit. Selection, revisions, proposals and the review list
    /// stay as they are.
    pub fn switch_mode(&mut self, mode: Mode) {
        self.mode = mode;
    }

    /// Assigns a script to a track (automatic run): ids are the keys. Places that are not fixed
    /// by hand take the script; places fixed by hand stay and get a proposal if the script
    /// differs. Segments missing from the script are removed unless fixed by hand. A track that
    /// does not exist yet is created.
    pub fn assign_script(
        &mut self,
        language: &str,
        script: Vec<Segment>,
    ) -> Result<Reconcile, VideoError> {
        if self.tracks.iter().all(|t| t.language != language) {
            self.add_source_track(language, script)?;
            let t = self.track(language)?;
            return Ok(Reconcile {
                added: t.segments.iter().map(|s| s.id.clone()).collect(),
                ..Reconcile::default()
            });
        }
        let mut next = self.clone();
        let mut r = Reconcile::default();
        let t = next.track_mut(language)?;
        for new in &script {
            if !valid_speaker(&new.speaker) {
                return Err(VideoError::invalid(codes::UNKNOWN_SPEAKER));
            }
            t.speakers.entry(new.speaker.clone()).or_default();
        }
        let ids: Vec<&str> = script.iter().map(|s| s.id.as_str()).collect();
        let mut proposals = Vec::new();
        t.segments.retain(|old| {
            let keep = ids.contains(&old.id.as_str()) || old.pinned;
            if !keep {
                r.removed.push(old.id.clone());
            }
            keep
        });
        for new in script {
            match t.segments.iter_mut().find(|s| s.id == new.id) {
                None => {
                    r.added.push(new.id.clone());
                    t.segments.push(new);
                }
                Some(old) => {
                    let same = old.text == new.text
                        && old.start_ms == new.start_ms
                        && old.target_end_ms == new.target_end_ms
                        && old.speaker == new.speaker
                        && old.scene_id == new.scene_id;
                    if same {
                        continue;
                    }
                    if old.pinned {
                        proposals.push(Proposal {
                            track: language.to_owned(),
                            segment: old.id.clone(),
                            scene_id: new.scene_id,
                            speaker: new.speaker,
                            text: new.text,
                            start_ms: new.start_ms,
                            target_end_ms: new.target_end_ms,
                        });
                        r.proposed.push(old.id.clone());
                    } else {
                        if old.text != new.text {
                            old.retime = None;
                        }
                        old.text = new.text;
                        old.start_ms = new.start_ms;
                        old.target_end_ms = new.target_end_ms;
                        old.speaker = new.speaker;
                        old.scene_id = new.scene_id;
                        r.updated.push(old.id.clone());
                    }
                }
            }
        }
        t.segments.sort_by_key(|s| s.start_ms);
        if let Some(f) = next.validate_track(language)?.first() {
            return Err(VideoError::invalid(f.code));
        }
        next.proposals
            .retain(|p| !(p.track == language && proposals.iter().any(|n| n.segment == p.segment)));
        next.proposals.extend(proposals);
        *self = next;
        self.changed();
        Ok(r)
    }

    /// Takes the proposal of a place fixed by hand: the explicit adoption.
    pub fn adopt_proposal(&mut self, language: &str, segment: &str) -> Result<(), VideoError> {
        let i = self
            .proposals
            .iter()
            .position(|p| p.track == language && p.segment == segment)
            .ok_or_else(|| VideoError::invalid(codes::UNKNOWN_PROPOSAL))?;
        let p = self.proposals[i].clone();
        check_text(&p.text)?;
        if !valid_id(&p.scene_id) || p.target_end_ms <= p.start_ms {
            return Err(VideoError::invalid(codes::INVALID_TIME));
        }
        let t = self.track_mut(language)?;
        t.speakers.entry(p.speaker.clone()).or_default();
        let s = t
            .segments
            .iter_mut()
            .find(|s| s.id == segment)
            .ok_or_else(|| VideoError::invalid(codes::UNKNOWN_SEGMENT))?;
        if s.text != p.text {
            s.retime = None;
        }
        s.text = p.text;
        s.speaker = p.speaker;
        s.scene_id = p.scene_id;
        s.start_ms = p.start_ms;
        s.target_end_ms = p.target_end_ms;
        s.revision += 1;
        self.proposals.remove(i);
        self.changed();
        Ok(())
    }

    /// Drops a proposal; the place keeps its active version.
    pub fn discard_proposal(&mut self, language: &str, segment: &str) -> Result<(), VideoError> {
        let i = self
            .proposals
            .iter()
            .position(|p| p.track == language && p.segment == segment)
            .ok_or_else(|| VideoError::invalid(codes::UNKNOWN_PROPOSAL))?;
        self.proposals.remove(i);
        self.revision += 1;
        Ok(())
    }
}
