//! Operating modes across a restart: manual assignments are fixed revisions, a later automatic
//! run leaves them alone, open questions stay on the review list.

use std::collections::BTreeSet;

use nifelheim_audiobook::{
    Audibility, Casting, NoteCode, Proposal, SourceClass, Target, Voicing, load_casting,
    save_casting,
};
use nifelheim_domain::VoiceId;

fn role(r: &str) -> Target {
    Target::Role(r.into())
}

fn roles() -> BTreeSet<String> {
    ["narrator", "anna", "bertram"].map(str::to_owned).into()
}

#[test]
fn manual_pins_and_review_notes_survive_a_restart_and_an_automatic_rerun() {
    let dir = tempfile::tempdir().unwrap();
    let (manual, auto_a, auto_b, other) = (
        VoiceId::new(),
        VoiceId::new(),
        VoiceId::new(),
        VoiceId::new(),
    );

    // Automatik: binds the clear case, collects the unclear one.
    let mut c = Casting::new();
    c.apply_auto(
        &roles(),
        &[
            Proposal {
                target: role("narrator"),
                voices: vec![auto_a],
            },
            Proposal {
                target: role("anna"),
                voices: vec![auto_a, auto_b],
            },
        ],
        &BTreeSet::new(),
    );
    // Bearbeiten: the user resolves the unclear role by hand.
    c.set_manual(&role("bertram"), manual);
    save_casting(dir.path(), &c).unwrap();

    // Restart: everything is read from disk again.
    let mut c = load_casting(dir.path()).unwrap().unwrap();
    assert_eq!(c.voices["bertram"], manual);
    assert_eq!(c.notes.len(), 1);
    assert_eq!(c.notes[0].code, NoteCode::AmbiguousVoice);
    assert_eq!(c.notes[0].target, "role:anna");
    let revision = c.pin_of(&role("bertram")).unwrap().revision;

    // Another automatic run proposes something else for the pinned role and for the unpinned.
    let out = c.apply_auto(
        &roles(),
        &[
            Proposal {
                target: role("bertram"),
                voices: vec![other],
            },
            Proposal {
                target: role("narrator"),
                voices: vec![other],
            },
        ],
        &BTreeSet::new(),
    );
    assert_eq!(out.kept, ["role:bertram"]);
    assert_eq!(out.applied, ["role:narrator"]);
    assert_eq!(c.voices["bertram"], manual);
    assert_eq!(c.voices["narrator"], other);
    save_casting(dir.path(), &c).unwrap();

    // And once more after a restart: the pin and its revision are unchanged, the unresolved
    // question about anna and the new conflict are still on the list.
    let c = load_casting(dir.path()).unwrap().unwrap();
    assert_eq!(c.voices["bertram"], manual);
    assert_eq!(c.pin_of(&role("bertram")).unwrap().revision, revision);
    let notes: Vec<_> = c
        .notes
        .iter()
        .map(|n| (n.target.as_str(), n.code))
        .collect();
    assert_eq!(
        notes,
        [
            ("role:anna", NoteCode::AmbiguousVoice),
            ("role:bertram", NoteCode::PinnedConflict)
        ]
    );
}

#[test]
fn audibility_is_part_of_the_casting_and_persists() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = Casting::new();
    assert_eq!(c.audibility.get(SourceClass::Headings), Voicing::Audible);
    assert_eq!(c.audibility.get(SourceClass::Directions), Voicing::Muted);
    let mut a = Audibility::default();
    a.set(SourceClass::Directions, Voicing::Audible);
    a.set(SourceClass::Headings, Voicing::Muted);
    c.set_audibility(a);
    save_casting(dir.path(), &c).unwrap();
    let back = load_casting(dir.path()).unwrap().unwrap();
    assert_eq!(back.audibility, a);
}
