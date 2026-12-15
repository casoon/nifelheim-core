//! Operating modes (`operating-modes.md`): *Bearbeiten* fixes manual assignments as revisions,
//! *Automatik* applies proposals and collects what is unclear. An automatic run never
//! overwrites a pinned assignment; only an explicit adoption does.

use std::collections::BTreeSet;

use nifelheim_domain::VoiceId;
use serde::Serialize;

use crate::{
    casting::{Casting, Note, NoteCode, Pin, Target},
    error::CastingError,
};

/// A suggested casting for one target: zero, one or several candidate voices.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Proposal {
    pub target: Target,
    pub voices: Vec<VoiceId>,
}

/// What an automatic run did. Targets are in the text form of [`Target`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct AutoOutcome {
    /// Bound by the run.
    pub applied: Vec<String>,
    /// A pinned assignment replaced because it was adopted explicitly.
    pub adopted: Vec<String>,
    /// A pinned assignment that was left alone although the proposal differed.
    pub kept: Vec<String>,
    /// Open questions, also stored in the casting for the review list.
    pub notes: Vec<Note>,
}

impl Casting {
    /// *Bearbeiten*: binds `voice` by hand and pins it as a new revision.
    pub fn set_manual(&mut self, target: &Target, voice: VoiceId) {
        self.revision += 1;
        self.bind(target, Some(voice));
        self.pins.insert(
            target.to_string(),
            Pin {
                voice,
                revision: self.revision,
            },
        );
        self.drop_notes(target);
    }

    /// Removes a binding by hand; the pin goes with it.
    pub fn clear_manual(&mut self, target: &Target) -> bool {
        if self.binding(target).is_none() {
            return false;
        }
        self.revision += 1;
        self.bind(target, None);
        self.pins.remove(&target.to_string());
        self.drop_notes(target);
        true
    }

    /// Fixes the current binding of `target` (for example one an automatic run chose). A
    /// target that is pinned to the same voice already stays as it is.
    pub fn pin(&mut self, target: &Target) -> Result<(), CastingError> {
        let voice = self
            .binding(target)
            .ok_or(CastingError::Invalid("nothing to pin"))?;
        if self.pin_of(target).is_some_and(|p| p.voice == voice) {
            return Ok(());
        }
        self.revision += 1;
        self.pins.insert(
            target.to_string(),
            Pin {
                voice,
                revision: self.revision,
            },
        );
        Ok(())
    }

    /// Releases a pin; the binding stays and later automatic runs may change it.
    pub fn unpin(&mut self, target: &Target) -> bool {
        if self.pins.remove(&target.to_string()).is_some() {
            self.revision += 1;
            true
        } else {
            false
        }
    }

    /// *Automatik*: applies `proposals` to everything that is not pinned.
    ///
    /// - exactly one candidate: bound (or, for a pinned target in `adopt`, adopted as a new
    ///   revision),
    /// - several candidates, none, or a role the document lacks (`roles`): nothing is bound,
    ///   a [`Note`] lands in the review list,
    /// - a pinned target whose proposal differs and is not in `adopt`: the pin stays and a
    ///   `pinned_conflict` note records the proposal.
    ///
    /// Notes of the targets this run covers are replaced; notes of other targets stay.
    pub fn apply_auto(
        &mut self,
        roles: &BTreeSet<String>,
        proposals: &[Proposal],
        adopt: &BTreeSet<Target>,
    ) -> AutoOutcome {
        let before = (self.single_voice, self.voices.clone(), self.notes.clone());
        let revision_before = self.revision;
        let mut out = AutoOutcome::default();
        for p in proposals {
            self.drop_notes(&p.target);
        }
        for p in proposals {
            let key = p.target.to_string();
            let mut candidates = p.voices.clone();
            candidates.sort();
            candidates.dedup();
            let note = |code, candidates: Vec<VoiceId>| Note {
                code,
                target: key.clone(),
                candidates,
            };
            let new_note = match (&p.target, candidates.as_slice()) {
                (Target::Role(r), _) if !roles.contains(r) => {
                    Some(note(NoteCode::UnknownRole, vec![]))
                }
                (_, []) => Some(note(NoteCode::NoProposal, vec![])),
                (_, [voice]) => {
                    let voice = *voice;
                    let pinned = self.pin_of(&p.target).is_some();
                    if self.binding(&p.target) == Some(voice) {
                        None
                    } else if pinned && !adopt.contains(&p.target) {
                        out.kept.push(key.clone());
                        Some(note(NoteCode::PinnedConflict, vec![voice]))
                    } else {
                        self.bind(&p.target, Some(voice));
                        if pinned {
                            self.revision += 1;
                            self.pins.insert(
                                key.clone(),
                                Pin {
                                    voice,
                                    revision: self.revision,
                                },
                            );
                            out.adopted.push(key.clone());
                        } else {
                            out.applied.push(key.clone());
                        }
                        None
                    }
                }
                (_, many) => Some(note(NoteCode::AmbiguousVoice, many.to_vec())),
            };
            if let Some(n) = new_note {
                out.notes.push(n.clone());
                self.notes.push(n);
            }
        }
        self.notes
            .sort_by(|a, b| (&a.target, a.code.as_str()).cmp(&(&b.target, b.code.as_str())));
        // Adoptions bumped the revision already; plain bindings and notes do it here.
        let changed = before != (self.single_voice, self.voices.clone(), self.notes.clone());
        if changed && self.revision == revision_before {
            self.revision += 1;
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn roles() -> BTreeSet<String> {
        ["narrator", "anna", "bertram"].map(str::to_owned).into()
    }

    fn role(r: &str) -> Target {
        Target::Role(r.into())
    }

    fn prop(t: Target, v: &[VoiceId]) -> Proposal {
        Proposal {
            target: t,
            voices: v.to_vec(),
        }
    }

    #[test]
    fn auto_binds_unpinned_targets_and_collects_the_unclear() {
        let (a, b, c) = (VoiceId::new(), VoiceId::new(), VoiceId::new());
        let mut cast = Casting::new();
        let out = cast.apply_auto(
            &roles(),
            &[
                prop(role("narrator"), &[a]),
                prop(role("anna"), &[b, c]),
                prop(role("bertram"), &[]),
                prop(role("ghost"), &[a]),
            ],
            &BTreeSet::new(),
        );
        assert_eq!(out.applied, ["role:narrator"]);
        assert_eq!(cast.voices.get("narrator"), Some(&a));
        assert!(!cast.voices.contains_key("anna"));
        let codes: Vec<_> = out
            .notes
            .iter()
            .map(|n| (n.target.as_str(), n.code))
            .collect();
        assert_eq!(
            codes,
            [
                ("role:anna", NoteCode::AmbiguousVoice),
                ("role:bertram", NoteCode::NoProposal),
                ("role:ghost", NoteCode::UnknownRole),
            ]
        );
        assert_eq!(out.notes[0].candidates.len(), 2);
        assert_eq!(cast.notes.len(), 3);
        // Auto bindings are not pins.
        assert!(cast.pins.is_empty());
        assert_eq!(cast.revision, 1);
    }

    #[test]
    fn manual_assignment_is_pinned_and_survives_a_rerun_of_auto() {
        let (manual, proposed) = (VoiceId::new(), VoiceId::new());
        let mut cast = Casting::new();
        cast.set_manual(&role("anna"), manual);
        let pin_revision = cast.pin_of(&role("anna")).unwrap().revision;
        let out = cast.apply_auto(
            &roles(),
            &[prop(role("anna"), &[proposed])],
            &BTreeSet::new(),
        );
        assert_eq!(cast.voices["anna"], manual);
        assert_eq!(out.kept, ["role:anna"]);
        assert_eq!(out.notes[0].code, NoteCode::PinnedConflict);
        assert_eq!(cast.pin_of(&role("anna")).unwrap().revision, pin_revision);
        cast.validate_shape().unwrap();
    }

    #[test]
    fn explicit_adoption_overwrites_the_pin_as_a_new_revision() {
        let (manual, proposed) = (VoiceId::new(), VoiceId::new());
        let mut cast = Casting::new();
        cast.set_manual(&role("anna"), manual);
        let old = cast.pin_of(&role("anna")).unwrap().revision;
        let out = cast.apply_auto(
            &roles(),
            &[prop(role("anna"), &[proposed])],
            &BTreeSet::from([role("anna")]),
        );
        assert_eq!(out.adopted, ["role:anna"]);
        assert_eq!(cast.voices["anna"], proposed);
        let pin = cast.pin_of(&role("anna")).unwrap();
        assert_eq!(pin.voice, proposed);
        assert!(pin.revision > old);
        assert!(cast.notes.is_empty());
        cast.validate_shape().unwrap();
    }

    #[test]
    fn pin_and_unpin_the_current_binding() {
        let (first, second) = (VoiceId::new(), VoiceId::new());
        let mut cast = Casting::new();
        assert!(cast.pin(&role("anna")).is_err());
        cast.apply_auto(&roles(), &[prop(role("anna"), &[first])], &BTreeSet::new());
        cast.pin(&role("anna")).unwrap();
        let revision = cast.revision;
        cast.pin(&role("anna")).unwrap();
        assert_eq!(cast.revision, revision, "pinning twice changes nothing");
        cast.apply_auto(&roles(), &[prop(role("anna"), &[second])], &BTreeSet::new());
        assert_eq!(cast.voices["anna"], first);
        assert!(cast.unpin(&role("anna")));
        assert!(!cast.unpin(&role("anna")));
        cast.apply_auto(&roles(), &[prop(role("anna"), &[second])], &BTreeSet::new());
        assert_eq!(cast.voices["anna"], second);
    }

    #[test]
    fn a_rerun_replaces_old_notes_of_its_targets_only() {
        let (a, b) = (VoiceId::new(), VoiceId::new());
        let mut cast = Casting::new();
        cast.apply_auto(
            &roles(),
            &[prop(role("anna"), &[a, b]), prop(role("bertram"), &[])],
            &BTreeSet::new(),
        );
        assert_eq!(cast.notes.len(), 2);
        cast.apply_auto(&roles(), &[prop(role("anna"), &[a])], &BTreeSet::new());
        assert_eq!(cast.notes.len(), 1);
        assert_eq!(cast.notes[0].target, "role:bertram");
        cast.set_manual(&role("bertram"), b);
        assert!(cast.notes.is_empty());
    }

    #[test]
    fn identical_run_is_stable() {
        let a = VoiceId::new();
        let mut cast = Casting::new();
        let p = [prop(Target::Single, &[a])];
        cast.apply_auto(&roles(), &p, &BTreeSet::new());
        let after_first = cast.clone();
        let out = cast.apply_auto(&roles(), &p, &BTreeSet::new());
        assert_eq!(cast, after_first);
        assert!(out.applied.is_empty() && out.notes.is_empty());
    }

    #[test]
    fn clear_removes_binding_and_pin() {
        let mut cast = Casting::new();
        cast.set_manual(&Target::Single, VoiceId::new());
        assert!(cast.clear_manual(&Target::Single));
        assert!(!cast.clear_manual(&Target::Single));
        assert!(cast.pins.is_empty() && cast.single_voice.is_none());
    }
}
