//! Correcting the manuscript of a running production: preview, adoption of
//! changes, released parts only on explicit request, new blocks, history, source map moved to
//! the new extraction. Synthetic text.

mod common;

use std::{collections::BTreeSet, time::Duration};

use common::open;
use nifelheim_audio::{AudioBuffer, Samples};
use nifelheim_audiobook::SegmentStore;
use nifelheim_core::manuscript::{DraftOptions, ImportFormat, draft_document};
use nifelheim_onml as onml;

const OLD: &str = "# Kapitel Eins\n\nDas Haus stand am See.\n\nEs war kalt und still im Haus.\n\nNiemand kam vorbei.\n\n# Kapitel Zwei\n\nAm Morgen schien die Sonne.\n\nDer Tag begann ruhig.";
const NEW: &str = "# Kapitel Eins\n\nDas Haus stand am grossen See.\n\nEs war kalt und sehr still im Haus.\n\nNiemand kam vorbei.\n\nDann kam der Regen.\n\n# Kapitel Zwei\n\nDer Tag begann ruhig.\n\n# Kapitel Drei\n\nEin neuer Anfang.";

fn audio(frames: usize) -> AudioBuffer {
    AudioBuffer {
        sample_rate: 24_000,
        channels: 1,
        samples: Samples::Pcm16(vec![1000; frames]),
    }
}

fn ids(doc: &onml::Document) -> Vec<(String, String)> {
    fn walk(blocks: &[onml::Block], out: &mut Vec<(String, String)>) {
        for b in blocks {
            match b {
                onml::Block::Heading(h) => {
                    out.push((h.id.clone(), h.src.clone().unwrap_or_default()))
                }
                onml::Block::Say(s) => out.push((s.id.clone(), s.src.clone().unwrap_or_default())),
                onml::Block::Scene(s) => walk(&s.blocks, out),
                _ => {}
            }
        }
    }
    let mut out = Vec::new();
    for c in &doc.chapters {
        walk(&c.blocks, &mut out);
    }
    out
}

fn text_of(doc: &onml::Document, id: &str) -> Option<String> {
    nifelheim_core::manuscript::segments(doc)
        .into_iter()
        .find(|s| s.element == id)
        .map(|s| s.text)
}

#[tokio::test]
async fn a_corrected_manuscript_is_previewed_then_adopted_and_released_parts_need_a_decision() {
    let dir = tempfile::tempdir().unwrap();
    let f = open(dir.path(), Duration::ZERO, |_| {}).await;
    let (core, project) = (&f.core, f.project);
    let old = core
        .import_manuscript(project, ImportFormat::Markdown, OLD.as_bytes().to_vec())
        .await
        .unwrap();
    let draft = draft_document(&old, &DraftOptions::default());
    core.save_source_map(project, draft.map.clone())
        .await
        .unwrap();
    let doc = draft.document;
    assert!(
        core.check_manuscript_document(project, doc.clone())
            .await
            .unwrap()
            .is_complete()
    );
    // Opaque, short ids that do not depend on the position.
    let before = ids(&doc);
    assert!(
        before.iter().all(|(id, _)| onml::is_opaque_id(id)),
        "{before:?}"
    );

    // Paragraph 1 is voiced, paragraph 2 voiced and released.
    let (el_a, el_b) = (before[1].0.clone(), before[2].0.clone());
    let root = core.open_project(project).await.unwrap().root;
    {
        let mut store = SegmentStore::open(&root).unwrap();
        store
            .add_version(&el_a, "fp", &audio(24_000), 1, false)
            .unwrap();
        store
            .add_version(&el_b, "fp", &audio(48_000), 1, false)
            .unwrap();
        store.approve(&el_b, 1).unwrap();
    }

    // Preview: nothing changes.
    let out = core
        .manuscript_update(
            project,
            &doc,
            ImportFormat::Markdown,
            NEW.as_bytes().to_vec(),
            None,
            &nifelheim_core::Actor::human("t"),
        )
        .await
        .unwrap();
    let p = &out.preview;
    assert!(!out.applied && out.document.is_none());
    let changed: Vec<&str> = p.changed.iter().map(|c| c.element.as_str()).collect();
    assert_eq!(changed, [el_a.as_str(), el_b.as_str()]);
    assert!(!p.changed[0].approved && p.changed[1].approved);
    assert_eq!(p.changed[0].new_text, "Das Haus stand am grossen See.");
    assert_eq!(p.removed.len(), 1);
    assert_eq!(p.removed[0].old_text, "Am Morgen schien die Sonne.");
    assert_eq!(
        p.added
            .iter()
            .map(|a| (a.text.as_str(), a.new_chapter))
            .collect::<Vec<_>>(),
        [
            ("Dann kam der Regen.", false),
            ("Kapitel Drei", true),
            ("Ein neuer Anfang.", false)
        ]
    );
    assert_eq!(p.approved_affected, std::slice::from_ref(&el_b));
    // 1 s and 2 s of audio become outdated.
    assert_eq!(p.affected_audio_ms, Some(3000));
    assert_eq!(core.manuscript(project).await.unwrap(), old);
    assert!(!root.join("manuscript/history").exists());

    // A released part that changes needs an explicit adoption: nothing is applied.
    let out = core
        .manuscript_update(
            project,
            &doc,
            ImportFormat::Markdown,
            NEW.as_bytes().to_vec(),
            Some(BTreeSet::new()),
            &nifelheim_core::Actor::human("t"),
        )
        .await
        .unwrap();
    assert!(!out.applied);
    assert_eq!(out.refused, std::slice::from_ref(&el_b));
    assert_eq!(core.manuscript(project).await.unwrap(), old);

    // An agent never takes over a released part (ADR 0021), whatever it names.
    let err = core
        .manuscript_update(
            project,
            &doc,
            ImportFormat::Markdown,
            NEW.as_bytes().to_vec(),
            Some(BTreeSet::from([el_b.clone()])),
            &nifelheim_core::Actor::agent("claude"),
        )
        .await
        .unwrap_err();
    assert_eq!(err.code(), "adopt_requires_human");
    assert_eq!(core.manuscript(project).await.unwrap(), old);

    // With the adoption everything is applied.
    let out = core
        .manuscript_update(
            project,
            &doc,
            ImportFormat::Markdown,
            NEW.as_bytes().to_vec(),
            Some(BTreeSet::from([el_b.clone()])),
            &nifelheim_core::Actor::human("t"),
        )
        .await
        .unwrap();
    assert!(out.applied && out.refused.is_empty());
    assert_eq!(
        out.findings, 0,
        "the new document reconstructs the new extraction"
    );
    let new_doc = out.document.unwrap();
    let now = ids(&new_doc);
    // Existing ids stay; the removed one is gone; the new ones are opaque and not reused.
    for (id, _) in &before {
        let kept = now.iter().any(|(n, _)| n == id);
        assert_eq!(kept, *id != p.removed[0].element, "{id}");
    }
    let fresh: Vec<&String> = now
        .iter()
        .map(|(id, _)| id)
        .filter(|id| !before.iter().any(|(b, _)| &b == id))
        .collect();
    assert_eq!(fresh.len(), 3);
    assert!(fresh.iter().all(|id| onml::is_opaque_id(id)));
    assert_eq!(
        text_of(&new_doc, &el_a).as_deref(),
        Some("Das Haus stand am grossen See.")
    );
    assert_eq!(
        text_of(&new_doc, &el_b).as_deref(),
        Some("Es war kalt und sehr still im Haus.")
    );
    // A new chapter for the new heading, the new paragraph after the third one of chapter one.
    assert_eq!(new_doc.chapters.len(), 3);
    assert_eq!(new_doc.chapters[2].title, "Kapitel Drei");
    let order: Vec<String> = ids(&new_doc).into_iter().map(|(id, _)| id).collect();
    assert_eq!(order[4], p.added[0].element, "after 'Niemand kam vorbei.'");

    // The source map moved to the new extraction, the old one is kept in the history.
    let new_m = core.manuscript(project).await.unwrap();
    assert_ne!(new_m.extraction_sha256, old.extraction_sha256);
    let map = core.source_map(project).await.unwrap();
    assert_eq!(map.extraction_sha256, new_m.extraction_sha256);
    assert!(
        core.check_manuscript_document(project, new_doc.clone())
            .await
            .unwrap()
            .is_complete()
    );
    let hist = root.join("manuscript/history").join(out.history.unwrap());
    assert_eq!(
        std::fs::read_to_string(hist.join("extracted.txt")).unwrap(),
        old.text
    );
    assert!(hist.join("manuscript.json").is_file() && hist.join("sourcemap.json").is_file());
    // Every src points to a block of the new extraction.
    assert!(
        ids(&new_doc)
            .iter()
            .all(|(_, src)| new_m.block(src).is_some())
    );
    // The stored audio of the corrected part is still there, to be voiced again by the plan.
    let store = SegmentStore::open(&root).unwrap();
    assert!(store.record(&el_a).is_some());
    // A repeat of the same update is no change.
    let again = core
        .manuscript_update(
            project,
            &new_doc,
            ImportFormat::Markdown,
            NEW.as_bytes().to_vec(),
            Some(BTreeSet::new()),
            &nifelheim_core::Actor::human("t"),
        )
        .await
        .unwrap();
    assert!(!again.applied && again.preview.changed.is_empty() && again.preview.added.is_empty());
}

#[tokio::test]
async fn parts_that_are_not_released_are_replaced_without_asking_and_markup_survives_where_the_text_does()
 {
    let dir = tempfile::tempdir().unwrap();
    let f = open(dir.path(), Duration::ZERO, |_| {}).await;
    let (core, project) = (&f.core, f.project);
    let old = core
        .import_manuscript(project, ImportFormat::Markdown, OLD.as_bytes().to_vec())
        .await
        .unwrap();
    let mut draft = draft_document(&old, &DraftOptions::default());
    // Emphasis in the second paragraph: the correction inserts a word in front of it, the
    // emphasis stays on its word.
    let second = ids(&draft.document)[2].0.clone();
    for b in &mut draft.document.chapters[0].blocks {
        if let onml::Block::Say(s) = b
            && s.id == second
        {
            s.content = vec![
                onml::Inline::Text("Es war kalt und ".into()),
                onml::Inline::Em(onml::Em {
                    level: onml::EmLevel::Moderate,
                    content: vec![onml::Inline::Text("still".into())],
                    pos: onml::Pos::default(),
                }),
                onml::Inline::Text(" im Haus.".into()),
            ];
        }
    }
    core.save_source_map(project, draft.map.clone())
        .await
        .unwrap();
    let out = core
        .manuscript_update(
            project,
            &draft.document,
            ImportFormat::Markdown,
            NEW.as_bytes().to_vec(),
            Some(BTreeSet::new()),
            &nifelheim_core::Actor::human("t"),
        )
        .await
        .unwrap();
    assert!(out.applied && out.refused.is_empty());
    let changed = &out.preview.changed;
    assert_eq!(changed.len(), 2);
    assert!(!changed[1].markup_dropped && !changed[0].markup_dropped);
    assert_eq!(changed[1].markup_kept, 1);
    assert_eq!(out.findings, 0);
    let new_doc = out.document.as_ref().unwrap();
    let say = say_of(new_doc, &second);
    // The inserted word lands on either side of the emphasis boundary (the diff may align the
    // new "s" with either); the emphasis stays on "still" and the text is the new one.
    assert_eq!(
        onml::plain_text(&say.content),
        "Es war kalt und sehr still im Haus."
    );
    assert!(say.content.iter().any(|i| matches!(i, onml::Inline::Em(e)
            if onml::plain_text(&e.content).ends_with("still"))));
    assert!(
        out.preview.affected_audio_ms.is_none(),
        "nothing was voiced"
    );
}

fn say_of<'a>(doc: &'a onml::Document, id: &str) -> &'a onml::Say {
    fn find<'a>(blocks: &'a [onml::Block], id: &str) -> Option<&'a onml::Say> {
        blocks.iter().find_map(|b| match b {
            onml::Block::Say(s) if s.id == id => Some(s),
            onml::Block::Scene(s) => find(&s.blocks, id),
            _ => None,
        })
    }
    doc.chapters
        .iter()
        .find_map(|c| find(&c.blocks, id))
        .expect("say")
}

fn describe(i: &onml::Inline) -> String {
    match i {
        onml::Inline::Text(t) => format!("t:{t}"),
        onml::Inline::Em(e) => format!("em:{}", onml::plain_text(&e.content)),
        onml::Inline::Pronounce(p) => format!("pr:{}={}", p.text, p.alias),
        onml::Inline::Pause(_) => "pause".into(),
        onml::Inline::Verse(v) => format!("verse:{}", onml::plain_text(&v.content)),
    }
}

fn text(t: &str) -> onml::Inline {
    onml::Inline::Text(t.into())
}

fn em(t: &str) -> onml::Inline {
    onml::Inline::Em(onml::Em {
        level: onml::EmLevel::Moderate,
        content: vec![text(t)],
        pos: onml::Pos::default(),
    })
}

fn pr(t: &str, alias: &str) -> onml::Inline {
    onml::Inline::Pronounce(onml::Pronounce {
        alias: alias.into(),
        text: t.into(),
        pos: onml::Pos::default(),
    })
}

/// Sets the content of the element `id` (first chapter).
fn set_content(doc: &mut onml::Document, id: &str, content: Vec<onml::Inline>) {
    for b in &mut doc.chapters[0].blocks {
        if let onml::Block::Say(s) = b
            && s.id == id
        {
            s.content = content.clone();
        }
    }
}

const MARK_OLD: &str =
    "# Eins\n\nDer Doktor kam am Montag und sagte nichts weiter.\n\nAm Ende blieb nur der Wind.";

async fn update_with(
    new_md: &str,
    content: Vec<onml::Inline>,
) -> (nifelheim_core::manuscript_update::UpdateOutcome, String) {
    let dir = tempfile::tempdir().unwrap();
    let f = open(dir.path(), Duration::ZERO, |_| {}).await;
    let (core, project) = (&f.core, f.project);
    let old = core
        .import_manuscript(
            project,
            ImportFormat::Markdown,
            MARK_OLD.as_bytes().to_vec(),
        )
        .await
        .unwrap();
    let mut draft = draft_document(&old, &DraftOptions::default());
    let first = ids(&draft.document)[1].0.clone();
    set_content(&mut draft.document, &first, content);
    core.save_source_map(project, draft.map.clone())
        .await
        .unwrap();
    let out = core
        .manuscript_update(
            project,
            &draft.document,
            ImportFormat::Markdown,
            new_md.as_bytes().to_vec(),
            Some(BTreeSet::new()),
            &nifelheim_core::Actor::human("t"),
        )
        .await
        .unwrap();
    (out, first)
}

#[tokio::test]
async fn markup_stays_around_text_that_stays_and_goes_with_text_that_goes() {
    let marked = || {
        vec![
            text("Der "),
            pr("Doktor", "Dokter"),
            text(" kam am "),
            em("Montag"),
            text(" und sagte nichts weiter."),
        ]
    };
    // A word elsewhere in the sentence changes: emphasis and pronunciation stay.
    let (out, id) = update_with(
        "# Eins\n\nDer Doktor kam am Montag und sagte gar nichts weiter.\n\nAm Ende blieb nur der Wind.",
        marked(),
    )
    .await;
    assert!(out.applied);
    assert!(!out.preview.changed[0].markup_dropped);
    assert_eq!(out.preview.changed[0].markup_kept, 2);
    let say = say_of(out.document.as_ref().unwrap(), &id);
    assert_eq!(
        say.content.iter().map(describe).collect::<Vec<_>>(),
        [
            "t:Der ",
            "pr:Doktor=Dokter",
            "t: kam am ",
            "em:Montag",
            "t: und sagte gar nichts weiter."
        ]
    );
    assert_eq!(out.findings, 0);

    // The emphasised word itself is corrected inside: the emphasis stays, with the new word.
    let (out, id) = update_with(
        "# Eins\n\nDer Doktor kam am Montags und sagte nichts weiter.\n\nAm Ende blieb nur der Wind.",
        marked(),
    )
    .await;
    let say = say_of(out.document.as_ref().unwrap(), &id);
    assert!(say.content.iter().any(|i| describe(i) == "em:Montags"));
    assert!(!out.preview.changed[0].markup_dropped);

    // The pronounced word is replaced: its alias is gone and the preview says so; the rest stays.
    let (out, id) = update_with(
        "# Eins\n\nDer Arzt kam am Montag und sagte nichts weiter.\n\nAm Ende blieb nur der Wind.",
        marked(),
    )
    .await;
    assert!(out.preview.changed[0].markup_dropped);
    assert_eq!(out.preview.changed[0].markup_kept, 1);
    let say = say_of(out.document.as_ref().unwrap(), &id);
    assert_eq!(
        say.content.iter().map(describe).collect::<Vec<_>>(),
        [
            "t:Der Arzt kam am ",
            "em:Montag",
            "t: und sagte nichts weiter."
        ]
    );

    // A pause between two sentences survives a correction before it.
    let (out, id) = update_with(
        "# Eins\n\nDer Doktor kam am Montag. Er sagte nichts weiter.\n\nAm Ende blieb nur der Wind.",
        vec![
            text("Der Doktor kam am Montag"),
            onml::Inline::Pause(onml::Pause {
                ms: 400,
                pos: onml::Pos::default(),
            }),
            text(" und sagte nichts weiter."),
        ],
    )
    .await;
    let say = say_of(out.document.as_ref().unwrap(), &id);
    assert!(
        say.content.iter().any(|i| describe(i) == "pause"),
        "{:?}",
        say.content
    );
}

#[tokio::test]
async fn the_preview_estimates_the_new_voicing_from_the_pace_of_what_is_voiced() {
    let dir = tempfile::tempdir().unwrap();
    let f = open(dir.path(), Duration::ZERO, |_| {}).await;
    let (core, project) = (&f.core, f.project);
    let old = core
        .import_manuscript(project, ImportFormat::Markdown, OLD.as_bytes().to_vec())
        .await
        .unwrap();
    let draft = draft_document(&old, &DraftOptions::default());
    core.save_source_map(project, draft.map.clone())
        .await
        .unwrap();
    let run = |doc: onml::Document| async move {
        core.manuscript_update(
            project,
            &doc,
            ImportFormat::Markdown,
            NEW.as_bytes().to_vec(),
            None,
            &nifelheim_core::Actor::human("t"),
        )
        .await
        .unwrap()
        .preview
    };
    // Nothing voiced: no pace, no estimate, nothing made up.
    let p = run(draft.document.clone()).await;
    assert_eq!(p.estimated_revoice_ms, None);
    assert_eq!(p.estimate_basis_chars, 0);
    assert!(p.changed.iter().all(|c| c.estimated_ms.is_none()));

    // 1 s for 22 characters and 2 s for 30 characters are voiced.
    let before = ids(&draft.document);
    let root = core.open_project(project).await.unwrap().root;
    {
        let mut store = SegmentStore::open(&root).unwrap();
        store
            .add_version(&before[1].0, "fp", &audio(24_000), 1, false)
            .unwrap();
        store
            .add_version(&before[2].0, "fp", &audio(48_000), 1, false)
            .unwrap();
    }
    let p = run(draft.document.clone()).await;
    assert_eq!(p.estimate_basis_chars, 52);
    let at = |text: &str| 3000 * text.chars().count() as u64 / 52;
    assert_eq!(
        p.changed[0].estimated_ms,
        Some(at("Das Haus stand am grossen See."))
    );
    let added: u64 = p.added.iter().map(|a| at(&a.text)).sum();
    assert!(p.added.iter().all(|a| a.estimated_ms == Some(at(&a.text))));
    let changed: u64 = p.changed.iter().map(|c| at(&c.new_text)).sum();
    assert_eq!(p.estimated_revoice_ms, Some(changed + added));
    // The outdated audio is still the measured one.
    assert_eq!(p.affected_audio_ms, Some(3000));
}

#[tokio::test]
async fn the_character_bible_moves_with_the_manuscript() {
    use nifelheim_project::{CharacterBible, CharacterRole};
    let dir = tempfile::tempdir().unwrap();
    let f = open(dir.path(), Duration::ZERO, |_| {}).await;
    let (core, project) = (&f.core, f.project);
    let old = core
        .import_manuscript(project, ImportFormat::Markdown, OLD.as_bytes().to_vec())
        .await
        .unwrap();
    let draft = draft_document(&old, &DraftOptions::default());
    core.save_source_map(project, draft.map.clone())
        .await
        .unwrap();
    // Block 1: "Das Haus stand am See." (See = 18..21); block 5 is removed by the update.
    let mut bible = CharacterBible::new(&old.extraction_sha256);
    let figure = bible
        .add_character("Haus", CharacterRole::Character)
        .unwrap();
    bible
        .add_evidence(&figure, &old, &old.blocks[1].id, 18, Some(21))
        .unwrap();
    bible
        .add_evidence(&figure, &old, &old.blocks[5].id, 0, Some(2))
        .unwrap();
    core.save_character_bible(project, bible).await.unwrap();

    let out = core
        .manuscript_update(
            project,
            &draft.document,
            ImportFormat::Markdown,
            NEW.as_bytes().to_vec(),
            None,
            &nifelheim_core::Actor::human("t"),
        )
        .await
        .unwrap();
    let carry = out.preview.bible.clone().expect("a bible is there");
    assert_eq!((carry.moved, carry.dropped.len()), (1, 1));
    assert_eq!(carry.dropped[0], (figure.clone(), old.blocks[5].id.clone()));
    assert!(!out.bible_carried, "a preview changes nothing");
    assert_eq!(
        core.character_bible(project)
            .await
            .unwrap()
            .unwrap()
            .extraction_sha256,
        old.extraction_sha256
    );

    let out = core
        .manuscript_update(
            project,
            &draft.document,
            ImportFormat::Markdown,
            NEW.as_bytes().to_vec(),
            Some(BTreeSet::new()),
            &nifelheim_core::Actor::human("t"),
        )
        .await
        .unwrap();
    assert!(out.applied && out.bible_carried);
    let new_m = core.manuscript(project).await.unwrap();
    let moved = core.character_bible(project).await.unwrap().unwrap();
    assert_eq!(moved.extraction_sha256, new_m.extraction_sha256);
    assert!(moved.validate(&new_m).is_empty());
    let ev = &moved.characters[0].evidence;
    assert_eq!(ev.len(), 1);
    let block = new_m.block(&ev[0].block).unwrap();
    let anchored: String = new_m
        .block_text(block)
        .chars()
        .skip(ev[0].start)
        .take(ev[0].end - ev[0].start)
        .collect();
    assert_eq!(anchored, "See", "the anchor follows the corrected sentence");
    // The old bible stays in the history of the old extraction.
    let hist = core
        .open_project(project)
        .await
        .unwrap()
        .root
        .join("manuscript/history")
        .join(out.history.unwrap());
    assert!(hist.join("characters.json").is_file());
}
