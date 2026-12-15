mod common;

use common::*;
use nifelheim_project::{
    FindingCode, ImportFormat, Manuscript, ProjectError, Report, Segment, SegmentKind, SourceMap,
    check, import,
};

fn reference() -> Manuscript {
    import(ImportFormat::Markdown, REFERENCE_MD.as_bytes()).unwrap()
}

fn codes(r: &Report) -> Vec<FindingCode> {
    r.findings.iter().map(|f| f.code).collect()
}

fn seg(element: &str, block: &str, text: &str) -> Segment {
    Segment {
        element: element.into(),
        kind: SegmentKind::Say,
        src: Some(block.into()),
        text: text.into(),
        skip_type: None,
    }
}

#[test]
fn complete_reconstruction_has_no_findings() {
    let m = reference();
    let (map, segs) = annotate(&m);
    map.validate(&m).unwrap();
    let r = check(&m, &map, &segs).unwrap();
    assert!(r.is_complete(), "{:?}", r.findings);
    assert_eq!(r.segments_checked, m.blocks.len());
    assert!(r.review_items.is_empty());
}

#[test]
fn works_for_txt_markdown_and_epub_alike() {
    let txt = import(
        ImportFormat::Txt,
        "Kapitel 1\n\nErster Absatz.\n\nZeile a\nZeile b".as_bytes(),
    )
    .unwrap();
    let epub = import(
        ImportFormat::Epub,
        &epub_of(&[(
            "a.xhtml",
            xhtml("<h1>Kapitel 1</h1><p>Erster Absatz.</p><p>Zeile a<br/>Zeile b</p>"),
        )]),
    )
    .unwrap();
    assert_eq!(txt.text, epub.text);
    for m in [txt, epub] {
        let (map, segs) = annotate(&m);
        assert!(check(&m, &map, &segs).unwrap().is_complete());
    }
}

#[test]
fn deleted_words_are_detected() {
    let m = reference();
    let (map, mut segs) = annotate(&m);
    let i = segs.iter().position(|s| s.text.contains("allein")).unwrap();
    segs[i].text = segs[i].text.replacen("allein ", "", 1);
    let r = check(&m, &map, &segs).unwrap();
    assert_eq!(codes(&r), [FindingCode::TextMismatch]);
    assert_eq!(
        r.findings[0].element.as_deref(),
        Some(segs[i].element.as_str())
    );
    assert!(r.findings[0].at.is_some());
}

#[test]
fn deleted_passage_is_reported_with_block_and_range() {
    let m = reference();
    let (mut map, mut segs) = annotate(&m);
    let gone = segs.remove(4);
    map.entries.retain(|e| e.element != gone.element);
    let r = check(&m, &map, &segs).unwrap();
    assert_eq!(codes(&r), [FindingCode::UncoveredSource]);
    let f = &r.findings[0];
    assert_eq!(f.block.as_deref(), gone.src.as_deref());
    assert_eq!(
        (f.start, f.end),
        (
            Some(0),
            Some(m.block(&f.block.clone().unwrap()).unwrap().len())
        )
    );
}

#[test]
fn doubled_sentence_is_detected() {
    let m = reference();
    let (mut map, mut segs) = annotate(&m);
    let dup = segs[5].clone();
    let mut dup = Segment {
        element: "dup".into(),
        ..dup
    };
    dup.text = segs[5].text.clone();
    map.push(
        "dup",
        dup.src.as_deref().unwrap(),
        0,
        m.block(dup.src.as_deref().unwrap()).unwrap().len(),
    );
    segs.insert(6, dup);
    let r = check(&m, &map, &segs).unwrap();
    assert_eq!(codes(&r), [FindingCode::DuplicateRange]);
    assert_eq!(r.findings[0].element.as_deref(), Some("dup"));
}

#[test]
fn doubled_sentence_without_anchor_is_an_invented_passage() {
    let m = reference();
    let (map, mut segs) = annotate(&m);
    let text = segs[5].text.clone();
    segs.insert(
        6,
        Segment {
            element: "dup".into(),
            kind: SegmentKind::Say,
            src: None,
            text,
            skip_type: None,
        },
    );
    let r = check(&m, &map, &segs).unwrap();
    assert_eq!(codes(&r), [FindingCode::MissingSource]);
}

#[test]
fn swapped_paragraphs_are_detected() {
    let m = reference();
    let (map, mut segs) = annotate(&m);
    segs.swap(7, 8);
    let r = check(&m, &map, &segs).unwrap();
    assert_eq!(codes(&r), [FindingCode::OutOfOrder]);
    assert_eq!(r.findings[0].element.as_deref(), Some("e0008"));
}

#[test]
fn invented_additions_are_detected() {
    let m = reference();
    let (map, mut segs) = annotate(&m);
    // An invented sentence appended to an anchored element.
    segs[1].text.push_str(" Und dann erschien ein Drache.");
    // An invented element without any anchor.
    segs.push(Segment {
        element: "extra".into(),
        kind: SegmentKind::Say,
        src: None,
        text: "Ein ganz neuer Absatz.".into(),
        skip_type: None,
    });
    let r = check(&m, &map, &segs).unwrap();
    assert_eq!(
        codes(&r),
        [FindingCode::TextMismatch, FindingCode::MissingSource]
    );
    // An anchor on an unknown block or without map entry is not accepted either.
    let (map, mut segs) = annotate(&m);
    segs.push(seg("x1", "b9999", "Nichts."));
    segs.push(seg("x2", "b0001", "Nichts."));
    let mut map2 = map.clone();
    map2.push("x1", "b9999", 0, 3);
    let r = check(&m, &map2, &segs).unwrap();
    assert_eq!(
        codes(&r),
        [FindingCode::InvalidRange, FindingCode::MissingMapEntry]
    );
}

#[test]
fn src_must_match_the_map() {
    let m = reference();
    let (map, mut segs) = annotate(&m);
    segs[2].src = Some("b0001".into());
    let r = check(&m, &map, &segs).unwrap();
    // The element is not trusted, so its block counts as not covered.
    assert_eq!(
        codes(&r),
        [FindingCode::SourceMismatch, FindingCode::UncoveredSource]
    );
}

#[test]
fn range_outside_the_block_is_invalid() {
    let m = reference();
    let (mut map, segs) = annotate(&m);
    map.entries[0].end += 1;
    assert!(map.validate(&m).is_err());
    let r = check(&m, &map, &segs).unwrap();
    assert_eq!(
        codes(&r),
        [FindingCode::InvalidRange, FindingCode::UncoveredSource]
    );
}

#[test]
fn a_block_can_be_split_over_several_elements() {
    let src = "Erster Satz. Zweiter \u{1F600}Satz, e\u{301}nde.\n\nNächster Absatz.";
    let m = import(ImportFormat::Txt, src.as_bytes()).unwrap();
    let b = &m.blocks[0];
    let chars: Vec<char> = m.block_text(b).chars().collect();
    let cut1 = chars.iter().position(|c| *c == 'Z').unwrap();
    let cut2 = chars.iter().position(|c| *c == '\u{301}').unwrap();
    let part = |s: usize, e: usize| chars[s..e].iter().collect::<String>();
    let mut map = SourceMap::new(&m.extraction_sha256);
    map.push("a", &b.id, 0, cut1);
    map.push("b", &b.id, cut1, cut2);
    // Split between a letter and its combining mark: a codepoint boundary, valid.
    map.push("c", &b.id, cut2, b.len());
    map.push("d", "b0002", 0, m.blocks[1].len());
    let segs = vec![
        seg("a", "b0001", &part(0, cut1)),
        seg("b", "b0001", &part(cut1, cut2)),
        seg("c", "b0001", &part(cut2, chars.len())),
        seg("d", "b0002", "Nächster Absatz."),
    ];
    map.validate(&m).unwrap();
    let r = check(&m, &map, &segs).unwrap();
    assert!(r.is_complete(), "{:?}", r.findings);

    // The astral character is one codepoint wide.
    let at = chars.iter().position(|c| *c == '\u{1F600}').unwrap();
    assert_eq!(m.slice(b, at, at + 1), Some("\u{1F600}"));

    // A gap between two ranges is reported exactly, without its edge whitespace.
    let mut gap = map.clone();
    gap.entries.retain(|e| e.element != "b");
    let segs_gap: Vec<_> = segs.iter().filter(|s| s.element != "b").cloned().collect();
    let r = check(&m, &gap, &segs_gap).unwrap();
    assert_eq!(codes(&r), [FindingCode::UncoveredSource]);
    assert_eq!(r.findings[0].start, Some(cut1));
    assert_eq!(r.findings[0].end, Some(cut2));
}

#[test]
fn verse_line_breaks_compare_as_whitespace() {
    let m = import(
        ImportFormat::Txt,
        "Rosen rot\nVeilchen blau\nZucker süß".as_bytes(),
    )
    .unwrap();
    let b = &m.blocks[0];
    assert_eq!(b.kind, nifelheim_project::BlockKind::Verse);
    let lines: Vec<&str> = m.block_text(b).lines().collect();
    let mut map = SourceMap::new(&m.extraction_sha256);
    let mut segs = Vec::new();
    let mut at = 0;
    for (i, l) in lines.iter().enumerate() {
        let len = l.chars().count();
        map.push(&format!("v{i}"), &b.id, at, at + len);
        segs.push(seg(&format!("v{i}"), &b.id, l));
        at += len + 1;
    }
    assert!(check(&m, &map, &segs).unwrap().is_complete());
    // The same verse as one element with a line break inside (ONML `verse` keeps `\n`).
    let (map, segs) = annotate(&m);
    assert!(check(&m, &map, &segs).unwrap().is_complete());
}

#[test]
fn skips_are_covered_and_listed_for_review() {
    let m = reference();
    let (map, mut segs) = annotate(&m);
    segs[0].kind = SegmentKind::Skip;
    segs[0].skip_type = Some("toc".into());
    let r = check(&m, &map, &segs).unwrap();
    assert!(r.is_complete());
    assert_eq!(r.review_items.len(), 1);
    assert_eq!(r.review_items[0].block, "b0001");
    assert_eq!(r.review_items[0].skip_type.as_deref(), Some("toc"));
}

#[test]
fn directions_without_anchor_are_editorial() {
    let m = reference();
    let (map, mut segs) = annotate(&m);
    segs.push(Segment {
        element: "d1".into(),
        kind: SegmentKind::Direction,
        src: None,
        text: "Wind weht.".into(),
        skip_type: None,
    });
    let r = check(&m, &map, &segs).unwrap();
    assert!(r.is_complete());
    assert_eq!(r.segments_checked, m.blocks.len());
}

#[test]
fn a_map_of_another_extraction_is_refused() {
    let m = reference();
    let other = import(ImportFormat::Txt, b"Etwas anderes.").unwrap();
    let (map, segs) = annotate(&other);
    assert!(matches!(
        check(&m, &map, &segs),
        Err(ProjectError::SourceMap("extraction hash mismatch"))
    ));
    let (mut map, segs) = annotate(&m);
    map.push("e0001", "b0001", 0, 1);
    assert!(matches!(
        check(&m, &map, &segs),
        Err(ProjectError::SourceMap("duplicate element"))
    ));
}

#[test]
fn reports_carry_no_manuscript_text() {
    let m = import(
        ImportFormat::Txt,
        "Geheimwort eins.\n\nGeheimwort zwei.".as_bytes(),
    )
    .unwrap();
    let (map, mut segs) = annotate(&m);
    segs[0].text = "Geheimwort verändert.".into();
    segs.remove(1);
    let r = check(&m, &map, &segs).unwrap();
    let json = serde_json::to_string(&r).unwrap();
    assert!(!json.contains("Geheimwort"), "{json}");
    assert!(json.contains("text_mismatch") && json.contains("uncovered_source"));
}

#[test]
fn source_map_json_roundtrip() {
    let m = reference();
    let (map, _) = annotate(&m);
    let back = SourceMap::from_json(&map.to_json().unwrap()).unwrap();
    assert_eq!(map, back);
    assert!(
        SourceMap::from_json(b"{\"version\":3,\"extraction_sha256\":\"x\",\"entries\":[]}")
            .is_err()
    );
    assert!(SourceMap::from_json(b"nope").is_err());
}
