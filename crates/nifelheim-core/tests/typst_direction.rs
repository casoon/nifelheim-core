//! Direction from a Typst manuscript in the ONML draft (ADR 0019, stage 2a). Synthetic
//! fixtures only.

use nifelheim_core::manuscript::{
    DraftOptions, check_document, draft_document, draft_document_with_direction, segments,
};
use nifelheim_onml::{Block, Inline, analyze_bytes, write};
use nifelheim_project::{TypstImport, import_typst};

const IMPORT: &str = "#import \"@local/nifelheim:1.0.0\": *\n";

fn draft(src: &str) -> (TypstImport, nifelheim_core::manuscript::Draft) {
    let t = import_typst(format!("{IMPORT}{src}").as_bytes(), "buch.typ").unwrap();
    let d = draft_document_with_direction(&t.manuscript, &DraftOptions::default(), &t.direction);
    (t, d)
}

/// The document is valid ONML, survives write and parse, and reconstructs the source.
fn assert_sound(t: &TypstImport, d: &nifelheim_core::manuscript::Draft) {
    let xml = write(&d.document);
    let (back, diags) = analyze_bytes(xml.as_bytes());
    assert!(diags.is_empty(), "{diags:?}\n{xml}");
    assert_eq!(back.as_ref(), Some(&d.document));
    d.map.validate(&t.manuscript).unwrap();
    let report = check_document(&t.manuscript, &d.map, &d.document).unwrap();
    assert!(report.is_complete(), "{:?}\n{xml}", report.findings);
}

fn blocks(d: &nifelheim_core::manuscript::Draft, chapter: usize) -> &[Block] {
    &d.document.chapters[chapter].blocks
}

fn inline_text(content: &[Inline]) -> String {
    nifelheim_onml::plain_text(content)
}

#[test]
fn say_pause_em_pronounce_skip_and_direction_become_elements() {
    let (t, d) = draft(
        "\
#role(\"anna\", \"Anna\", default-style: \"friendly\")
#style(\"hauch\", extends: \"whispered\")

= Kapitel

Der Anfang. #say(\"anna\", style: \"hauch\", rate: 1.2, pitch: -2)[Ich komme #em(level: \"strong\")[sofort].] #pause(800) Danach
#pronounce(\"nifelheim\")[Niflheim] und #skip(\"note\", \"Verlag\")[Anmerkung des Verlags] fertig.

#direction[Hier langsamer werden.]
",
    );
    assert_sound(&t, &d);
    assert_eq!(d.document.roles.len(), 2);
    assert_eq!(d.document.roles[1].id, "anna");
    assert_eq!(d.document.styles[0].extends.as_deref(), Some("whispered"));
    let b = blocks(&d, 0);
    // heading, narrator, anna, pause, narrator (with pronounce), skip, narrator, direction
    let kinds: Vec<&str> = b
        .iter()
        .map(|x| match x {
            Block::Heading(_) => "heading",
            Block::Say(_) => "say",
            Block::Skip(_) => "skip",
            Block::Direction(_) => "direction",
            Block::Pause(_) => "pause",
            Block::Scene(_) => "scene",
        })
        .collect();
    assert_eq!(
        kinds,
        [
            "heading",
            "say",
            "say",
            "pause",
            "say",
            "skip",
            "say",
            "direction"
        ]
    );
    let Block::Say(anna) = &b[2] else { panic!() };
    assert_eq!(anna.role, "anna");
    assert_eq!(anna.params.style.as_deref(), Some("hauch"));
    assert_eq!(anna.params.rate, Some(1.2));
    assert_eq!(anna.params.pitch, Some(-2.0));
    assert!(
        matches!(&anna.content[1], Inline::Em(e) if e.level == nifelheim_onml::EmLevel::Strong)
    );
    assert_eq!(inline_text(&anna.content), "Ich komme sofort.");
    let Block::Pause(p) = &b[3] else { panic!() };
    assert_eq!(p.ms, 800);
    let Block::Say(after) = &b[4] else { panic!() };
    assert_eq!(after.role, "narrator");
    assert!(matches!(&after.content[0], Inline::Text(t) if t == "Danach "));
    assert!(
        matches!(&after.content[1], Inline::Pronounce(p) if p.alias == "nifelheim" && p.text == "Niflheim")
    );
    let Block::Skip(skip) = &b[5] else { panic!() };
    assert_eq!(
        (skip.kind.as_str(), skip.reason.as_str()),
        ("note", "Verlag")
    );
    assert_eq!(skip.text, "Anmerkung des Verlags");
    let Block::Direction(dir) = &b[7] else {
        panic!()
    };
    assert_eq!(dir.text, "Hier langsamer werden.");
    // A direction is editorial: no src, no source map entry. Text elements carry src.
    assert!(dir.src.is_none());
    assert!(d.map.entries.iter().all(|e| e.element != dir.id));
    for x in &b[1..7] {
        match x {
            Block::Say(s) => assert_eq!(s.src.as_deref(), Some("b0002")),
            Block::Skip(s) => assert_eq!(s.src.as_deref(), Some("b0002")),
            _ => {}
        }
    }
    // The skip is a review item with its source location.
    let report = check_document(&t.manuscript, &d.map, &d.document).unwrap();
    assert_eq!(report.review_items.len(), 1);
    assert_eq!(report.review_items[0].block, "b0002");
}

#[test]
fn without_direction_the_draft_is_the_old_draft() {
    let t = import_typst(b"= A\n\nEins.\n\nZwei.\n", "buch.typ").unwrap();
    let plain = draft_document(&t.manuscript, &DraftOptions::default());
    let with = draft_document_with_direction(&t.manuscript, &DraftOptions::default(), &t.direction);
    assert_eq!(write(&plain.document), write(&with.document));
    assert_eq!(plain.map, with.map);
}

#[test]
fn the_first_element_of_a_block_keeps_its_id() {
    let (t, d) = draft("A #say(\"narrator\")[B] C.\n");
    let plain = draft_document(&t.manuscript, &DraftOptions::default());
    let id =
        |d: &nifelheim_core::manuscript::Draft, n: usize| match &d.document.chapters[0].blocks[n] {
            Block::Say(s) => s.id.clone(),
            _ => panic!(),
        };
    assert_eq!(id(&plain, 0), id(&d, 0));
    // The parts of one block get different ids and different map ranges.
    let ids: std::collections::BTreeSet<String> =
        d.map.entries.iter().map(|e| e.element.clone()).collect();
    assert_eq!(d.map.entries.len(), 3);
    assert_eq!(ids.len(), 3);
    let ranges: Vec<(usize, usize)> = d.map.entries.iter().map(|e| (e.start, e.end)).collect();
    assert_eq!(ranges, vec![(0, 1), (2, 3), (4, 6)]);
}

#[test]
fn verse_blocks_keep_their_verse_with_direction_inside() {
    let (t, d) = draft("Rosen rot \\\nVeilchen #em[blau], \\\nund #pause(300) du.\n");
    assert_sound(&t, &d);
    let Block::Say(s) = &blocks(&d, 0)[0] else {
        panic!()
    };
    let Inline::Verse(v) = &s.content[0] else {
        panic!("{:?}", s.content)
    };
    assert!(v.content.iter().any(|i| matches!(i, Inline::Em(_))));
    assert!(
        v.content
            .iter()
            .any(|i| matches!(i, Inline::Pause(p) if p.ms == 300))
    );
}

#[test]
fn a_say_over_a_heading_sets_its_role_and_a_skip_replaces_it() {
    let (t, d) = draft(
        "= #say(\"narrator\", style: \"solemn\")[Prolog]\n\nText.\n\n= #skip(\"note\", \"x\")[Kolumnentitel]\n\nMehr.\n",
    );
    assert_sound(&t, &d);
    let Block::Heading(h) = &blocks(&d, 0)[0] else {
        panic!()
    };
    assert_eq!(h.role.as_deref(), Some("narrator"));
    assert_eq!(h.params.style.as_deref(), Some("solemn"));
    assert!(matches!(&blocks(&d, 1)[0], Block::Skip(s) if s.text == "Kolumnentitel"));
}

#[test]
fn pauses_and_directions_between_blocks() {
    let (t, d) =
        draft("#pause(100)\n\nEins.\n\n#pause(200)\n\nZwei. #direction[mitten]\n\n#pause(5)\n");
    assert_sound(&t, &d);
    let b = blocks(&d, 0);
    let ms: Vec<i64> = b
        .iter()
        .filter_map(|x| match x {
            Block::Pause(p) => Some(p.ms),
            _ => None,
        })
        .collect();
    assert_eq!(ms, vec![100, 200, 5]);
    assert!(matches!(b[0], Block::Pause(_)));
    assert!(matches!(b.last().unwrap(), Block::Pause(p) if p.ms == 5));
}

#[test]
fn a_declared_narrator_replaces_the_default_one() {
    let (t, d) =
        draft("#role(\"narrator\", \"Erzähler\", description: \"Stimme des Buchs\")\n\nText.\n");
    assert_sound(&t, &d);
    assert_eq!(d.document.roles.len(), 1);
    assert_eq!(d.document.roles[0].name, "Erzähler");
}

#[test]
fn unknown_roles_and_styles_are_the_validators_business() {
    let (_, d) = draft("Ein #say(\"geist\", style: \"gruselig\")[Satz].\n");
    let xml = write(&d.document);
    let (_, diags) = analyze_bytes(xml.as_bytes());
    let codes: Vec<&str> = diags.iter().map(|x| x.code.as_str()).collect();
    assert!(codes.contains(&"unknown_role"), "{codes:?}");
    assert!(codes.contains(&"unknown_style"), "{codes:?}");
}

#[test]
fn spans_in_a_quote_and_a_footnote_follow_their_blocks() {
    let (t, d) =
        draft("#quote[Er #say(\"anna\")[sprach]].\n\nText#footnote[Fn #pause(10) hier] ende.\n");
    let xml = write(&d.document);
    let (_, diags) = analyze_bytes(xml.as_bytes());
    // `anna` is not declared here; everything else is fine.
    assert!(
        diags.iter().all(|x| x.code.as_str() == "unknown_role"),
        "{diags:?}"
    );
    let mut with_role = d.document.clone();
    with_role.roles.push(nifelheim_onml::Role {
        id: "anna".into(),
        name: "Anna".into(),
        description: None,
        default_style: None,
        pos: Default::default(),
    });
    assert!(analyze_bytes(write(&with_role).as_bytes()).1.is_empty());
    let report = check_document(&t.manuscript, &d.map, &with_role).unwrap();
    assert!(report.is_complete(), "{:?}", report.findings);
    assert!(segments(&with_role).len() >= 5);
}
