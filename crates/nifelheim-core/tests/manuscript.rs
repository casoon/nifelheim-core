mod common;

use std::time::Duration;

use common::*;
use nifelheim_core::{
    CoreError,
    manuscript::{
        CharacterBible, CharacterRole, DraftOptions, FindingCode, ImportFormat, SegmentKind,
        check_document, draft_document, segments,
    },
};
use nifelheim_onml::{Block, Inline, analyze, parse, write};

/// Invented reference manuscript with table of contents, footnote, verse, dialogue, direction.
const REFERENCE: &str = "\
# Inhalt

- Erstes Kapitel
- Zweites Kapitel

# Erstes Kapitel

Der Leuchtturm stand allein am Rand der Welt.[^1]

[^1]: Eine erfundene Fußnote.

Rosen rot und Veilchen blau,  
Zucker süß und du so schlau.

# Zweites Kapitel

„Wer ist da?“, rief der Wächter.

„Niemand“, sagte die Stimme.

*Der Wächter öffnet die Tür.*
";

fn chapter_blocks(doc: &mut nifelheim_onml::Document) -> &mut Vec<Block> {
    &mut doc.chapters[2].blocks
}

#[tokio::test]
async fn import_into_a_project_archives_freezes_and_reloads() {
    let dir = tempfile::tempdir().unwrap();
    let f = open(dir.path(), Duration::ZERO, |_| {}).await;
    let project = f.core.create_project("Buch").await.unwrap();

    let m = f
        .core
        .import_manuscript(
            project.id,
            ImportFormat::Markdown,
            REFERENCE.as_bytes().to_vec(),
        )
        .await
        .unwrap();
    let again = f.core.manuscript(project.id).await.unwrap();
    assert_eq!(m, again);
    f.core.verify_manuscript(project.id).await.unwrap();

    let root = f.core.open_project(project.id).await.unwrap().root;
    assert_eq!(
        std::fs::read(root.join("manuscript/original.md")).unwrap(),
        REFERENCE.as_bytes()
    );
    // The archive neither replaces project.json nor leaves temp files behind.
    assert!(root.join("project.json").is_file());
    assert!(temp_files(dir.path()).is_empty());

    let e = f
        .core
        .import_manuscript(project.id, ImportFormat::Txt, b"zweiter Import".to_vec())
        .await
        .unwrap_err();
    assert!(matches!(e, CoreError::Manuscript("already imported")));
}

#[tokio::test]
async fn import_works_in_a_migrated_v2_project() {
    let dir = tempfile::tempdir().unwrap();
    let f = open(dir.path(), Duration::ZERO, |_| {}).await;
    let legacy = dir.path().join("projects/legacy");
    std::fs::create_dir_all(&legacy).unwrap();
    // A v1 file is migrated to v2 on registration, as before the extraction of the crate.
    std::fs::write(
        legacy.join("project.json"),
        r#"{"schema_version":1,"title":"Altes Projekt","created_at_ms":42}"#,
    )
    .unwrap();
    let record = f.core.register_project_dir("legacy").await.unwrap();
    let m = f
        .core
        .import_manuscript(
            record.id,
            ImportFormat::Txt,
            "Kapitel 1\n\nText.".as_bytes().to_vec(),
        )
        .await
        .unwrap();
    let p = f.core.open_project(record.id).await.unwrap();
    assert_eq!(p.file.name, "Altes Projekt");
    assert_eq!(
        p.file.schema_version,
        nifelheim_core::PROJECT_SCHEMA_VERSION
    );
    assert_eq!(f.core.manuscript(record.id).await.unwrap(), m);
}

#[tokio::test]
async fn bad_imports_have_stable_codes_and_no_text() {
    let dir = tempfile::tempdir().unwrap();
    let f = open(dir.path(), Duration::ZERO, |_| {}).await;
    let project = f.core.create_project("Buch").await.unwrap();
    let e = f
        .core
        .import_manuscript(project.id, ImportFormat::Txt, vec![0xff, 0xfe, 0x00])
        .await
        .unwrap_err();
    assert_eq!(e.code(), "import_invalid_encoding");
    let e = f
        .core
        .import_manuscript(project.id, ImportFormat::Epub, b"GEHEIM".to_vec())
        .await
        .unwrap_err();
    assert_eq!(e.code(), "import_invalid_epub");
    assert!(!e.to_string().contains("GEHEIM"));
    // A failed import leaves nothing behind: the next one works.
    f.core
        .import_manuscript(project.id, ImportFormat::Txt, b"Text.".to_vec())
        .await
        .unwrap();
}

#[tokio::test]
async fn draft_document_is_valid_roundtrips_and_reconstructs_the_source() {
    let dir = tempfile::tempdir().unwrap();
    let f = open(dir.path(), Duration::ZERO, |_| {}).await;
    let project = f.core.create_project("Buch").await.unwrap();
    let m = f
        .core
        .import_manuscript(
            project.id,
            ImportFormat::Markdown,
            REFERENCE.as_bytes().to_vec(),
        )
        .await
        .unwrap();

    let draft = draft_document(&m, &DraftOptions::default());
    let xml = write(&draft.document);
    // The draft is a valid ONML 1.0 document.
    let (parsed, diags) = analyze(&xml);
    assert!(diags.is_empty(), "{diags:?}");
    let parsed = parsed.unwrap();
    // Deterministic.
    assert_eq!(
        xml,
        write(&draft_document(&m, &DraftOptions::default()).document)
    );
    // Every text element carries `src` = block id; chapters follow the source.
    let segs = segments(&parsed);
    assert_eq!(segs.len(), m.blocks.len());
    assert!(segs.iter().all(|s| s.src.is_some()));
    assert_eq!(parsed.chapters.len(), m.chapters.len());

    f.core
        .save_source_map(project.id, draft.map.clone())
        .await
        .unwrap();
    assert_eq!(f.core.source_map(project.id).await.unwrap(), draft.map);
    let report = f
        .core
        .check_manuscript_document(project.id, parsed)
        .await
        .unwrap();
    assert!(report.is_complete(), "{:?}", report.findings);
}

#[tokio::test]
async fn simulated_edits_block_the_release() {
    let dir = tempfile::tempdir().unwrap();
    let f = open(dir.path(), Duration::ZERO, |_| {}).await;
    let project = f.core.create_project("Buch").await.unwrap();
    let m = f
        .core
        .import_manuscript(
            project.id,
            ImportFormat::Markdown,
            REFERENCE.as_bytes().to_vec(),
        )
        .await
        .unwrap();
    let draft = draft_document(&m, &DraftOptions::default());
    f.core
        .save_source_map(project.id, draft.map.clone())
        .await
        .unwrap();
    let base = parse(&write(&draft.document)).unwrap();

    let find = |doc: &nifelheim_onml::Document, needle: &str| -> usize {
        chapter_blocks_ref(doc)
            .iter()
            .position(|b| matches!(b, Block::Say(s) if text_of(&s.content).contains(needle)))
            .unwrap()
    };
    let check = |doc: nifelheim_onml::Document| {
        let (m, map) = (m.clone(), draft.map.clone());
        move || check_document(&m, &map, &doc).unwrap()
    };

    // Deleted words.
    let mut doc = base.clone();
    let i = find(&doc, "Wer ist da");
    if let Block::Say(s) = &mut chapter_blocks(&mut doc)[i] {
        s.content = vec![Inline::Text("„Wer da?“, rief der Wächter.".into())];
    }
    let r = check(doc)();
    assert_eq!(r.findings.len(), 1);
    assert_eq!(r.findings[0].code, FindingCode::TextMismatch);

    // Deleted paragraph.
    let mut doc = base.clone();
    let i = find(&doc, "Niemand");
    chapter_blocks(&mut doc).remove(i);
    let r = check(doc)();
    assert_eq!(r.findings.len(), 1);
    assert_eq!(r.findings[0].code, FindingCode::UncoveredSource);
    assert!(r.findings[0].block.is_some() && r.findings[0].start == Some(0));

    // Doubled paragraph (same element anchored twice is a duplicate range).
    let mut doc = base.clone();
    let i = find(&doc, "Niemand");
    let mut dup = chapter_blocks(&mut doc)[i].clone();
    if let Block::Say(s) = &mut dup {
        s.id = "doppelt".into();
    }
    chapter_blocks(&mut doc).insert(i + 1, dup);
    let (m2, mut map2) = (m.clone(), draft.map.clone());
    let src = map2
        .entries
        .iter()
        .find(|e| {
            e.element != "x" && {
                m2.block(&e.block)
                    .is_some_and(|b| m2.block_text(b).contains("Niemand"))
            }
        })
        .unwrap()
        .clone();
    map2.push("doppelt", &src.block, src.start, src.end);
    let r = check_document(&m2, &map2, &doc).unwrap();
    assert_eq!(r.findings.len(), 1);
    assert_eq!(r.findings[0].code, FindingCode::DuplicateRange);

    // Swapped paragraphs.
    let mut doc = base.clone();
    let i = find(&doc, "Wer ist da");
    chapter_blocks(&mut doc).swap(i, i + 1);
    let r = check(doc)();
    assert_eq!(r.findings.len(), 1);
    assert_eq!(r.findings[0].code, FindingCode::OutOfOrder);

    // Invented passage without anchor, and an anchored element with invented words.
    let mut doc = base.clone();
    let i = find(&doc, "Niemand");
    let mut invented = chapter_blocks(&mut doc)[i].clone();
    if let Block::Say(s) = &mut invented {
        s.id = "erfunden".into();
        s.src = None;
        s.content = vec![Inline::Text("Und dann kam der Drache.".into())];
    }
    chapter_blocks(&mut doc).insert(i + 1, invented);
    if let Block::Say(s) = &mut chapter_blocks(&mut doc)[i] {
        s.content.push(Inline::Text(" Er lachte.".into()));
    }
    let r = check(doc)();
    let codes: Vec<_> = r.findings.iter().map(|f| f.code).collect();
    assert_eq!(
        codes,
        [FindingCode::TextMismatch, FindingCode::MissingSource]
    );
}

#[tokio::test]
async fn skips_directions_and_inline_markup_follow_the_text_rules() {
    let dir = tempfile::tempdir().unwrap();
    let f = open(dir.path(), Duration::ZERO, |_| {}).await;
    let project = f.core.create_project("Buch").await.unwrap();
    let m = f
        .core
        .import_manuscript(
            project.id,
            ImportFormat::Markdown,
            REFERENCE.as_bytes().to_vec(),
        )
        .await
        .unwrap();
    let draft = draft_document(&m, &DraftOptions::default());
    let mut doc = parse(&write(&draft.document)).unwrap();

    // The table of contents becomes an intentional omission; emphasis and a pronunciation
    // keep the spoken text identical; an editorial direction has no anchor.
    let toc_chapter = &mut doc.chapters[0];
    for b in &mut toc_chapter.blocks {
        if let Block::Say(s) = b {
            let id = s.id.clone();
            let text = text_of(&s.content);
            *b = Block::Skip(nifelheim_onml::Skip {
                id,
                kind: "toc".into(),
                reason: "navigation".into(),
                src: s.src.clone(),
                text,
                pos: Default::default(),
            });
        }
    }
    let i = doc.chapters[1]
        .blocks
        .iter()
        .position(|b| matches!(b, Block::Say(s) if text_of(&s.content).contains("Leuchtturm")))
        .unwrap();
    if let Block::Say(s) = &mut doc.chapters[1].blocks[i] {
        s.content = vec![
            Inline::Text("Der ".into()),
            Inline::Em(nifelheim_onml::Em {
                level: nifelheim_onml::EmLevel::Moderate,
                content: vec![Inline::Text("Leuchtturm".into())],
                pos: Default::default(),
            }),
            Inline::Text(" stand ".into()),
            Inline::Pronounce(nifelheim_onml::Pronounce {
                alias: "allein".into(),
                text: "allein".into(),
                pos: Default::default(),
            }),
            Inline::Text(" am Rand der Welt.".into()),
        ];
    }
    doc.chapters[1].blocks.insert(
        0,
        Block::Direction(nifelheim_onml::Direction {
            id: "regie1".into(),
            src: None,
            text: "Wind weht.".into(),
            pos: Default::default(),
        }),
    );
    let r = check_document(&m, &draft.map, &doc).unwrap();
    assert!(r.is_complete(), "{:?}", r.findings);
    assert_eq!(
        r.review_items.len(),
        2,
        "two list items of the table of contents"
    );
    assert!(segments(&doc).iter().any(|s| s.kind == SegmentKind::Skip));
}

fn chapter_blocks_ref(doc: &nifelheim_onml::Document) -> &Vec<Block> {
    &doc.chapters[2].blocks
}

fn text_of(content: &[Inline]) -> String {
    content
        .iter()
        .map(|i| match i {
            Inline::Text(t) => t.clone(),
            Inline::Verse(v) => text_of(&v.content),
            _ => String::new(),
        })
        .collect()
}

#[tokio::test]
async fn character_bible_is_stored_in_the_project_and_bound_to_the_extraction() {
    let dir = tempfile::tempdir().unwrap();
    let f = open(dir.path(), Duration::ZERO, |_| {}).await;
    let project = f.core.create_project("Buch").await.unwrap();
    let m = f
        .core
        .import_manuscript(
            project.id,
            ImportFormat::Markdown,
            REFERENCE.as_bytes().to_vec(),
        )
        .await
        .unwrap();
    assert_eq!(f.core.character_bible(project.id).await.unwrap(), None);

    let mut bible = CharacterBible::new(&m.extraction_sha256);
    bible
        .add_character("Wächter", CharacterRole::Character)
        .unwrap();
    bible.add_evidence("Wächter", &m, "b0007", 0, None).unwrap();
    assert!(bible.validate(&m).is_empty());
    f.core
        .save_character_bible(project.id, bible.clone())
        .await
        .unwrap();
    assert_eq!(
        f.core.character_bible(project.id).await.unwrap(),
        Some(bible)
    );
    assert!(temp_files(dir.path()).is_empty());

    let foreign = CharacterBible::new("0".repeat(64));
    let e = f
        .core
        .save_character_bible(project.id, foreign)
        .await
        .unwrap_err();
    assert!(matches!(
        e,
        CoreError::Manuscript("extraction hash mismatch")
    ));
}
