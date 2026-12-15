//! DOCX import. Every fixture is built here, in memory; nothing is taken from a real book.

mod common;

use common::*;
use nifelheim_project::{BlockKind, ImportError, ImportFormat, Manuscript, ProjectError, import};

const NS: &str = "xmlns:w=\"http://schemas.openxmlformats.org/wordprocessingml/2006/main\" \
xmlns:mc=\"http://schemas.openxmlformats.org/markup-compatibility/2006\"";

fn part(root: &str, body: &str) -> String {
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?><w:{root} {NS}>{body}</w:{root}>"
    )
}

fn run(t: &str) -> String {
    format!("<w:r><w:t xml:space=\"preserve\">{t}</w:t></w:r>")
}

fn para(style: Option<&str>, inner: &str) -> String {
    let ppr = style.map_or(String::new(), |s| {
        format!("<w:pPr><w:pStyle w:val=\"{s}\"/></w:pPr>")
    });
    format!("<w:p>{ppr}{inner}</w:p>")
}

fn p(style: &str, t: &str) -> String {
    para(Some(style), &run(t))
}

fn plain(t: &str) -> String {
    para(None, &run(t))
}

fn docx_of(body: &str) -> Vec<u8> {
    docx_with(body, None)
}

fn docx_with(body: &str, footnotes: Option<&str>) -> Vec<u8> {
    let doc = part("document", &format!("<w:body>{body}</w:body>"));
    let mut entries: Vec<(&str, Vec<u8>)> = vec![
        (
            "[Content_Types].xml",
            b"<?xml version=\"1.0\"?><Types/>".to_vec(),
        ),
        ("word/document.xml", doc.into_bytes()),
    ];
    if let Some(f) = footnotes {
        entries.push(("word/footnotes.xml", part("footnotes", f).into_bytes()));
    }
    let refs: Vec<(&str, &[u8])> = entries.iter().map(|(n, d)| (*n, d.as_slice())).collect();
    zip_of(&refs)
}

fn texts(m: &Manuscript) -> Vec<&str> {
    m.blocks.iter().map(|b| m.block_text(b)).collect()
}

fn kinds(m: &Manuscript) -> Vec<BlockKind> {
    m.blocks.iter().map(|b| b.kind).collect()
}

fn err(bytes: &[u8]) -> ImportError {
    match import(ImportFormat::Docx, bytes).unwrap_err() {
        ProjectError::Import(e) => e,
        other => panic!("unexpected {other:?}"),
    }
}

#[test]
fn headings_become_chapters_at_the_shallowest_level() {
    let body = [
        p("Heading1", "Erstes Kapitel"),
        plain("Der Turm stand allein."),
        p("Heading2", "Abschnitt"),
        plain("Mehr Text."),
        p("berschrift1", "Zweites Kapitel"),
        plain("Ende."),
    ]
    .concat();
    let m = import(ImportFormat::Docx, &docx_of(&body)).unwrap();
    assert_eq!(
        kinds(&m),
        [
            BlockKind::Heading { level: 1 },
            BlockKind::Paragraph,
            BlockKind::Heading { level: 2 },
            BlockKind::Paragraph,
            BlockKind::Heading { level: 1 },
            BlockKind::Paragraph,
        ]
    );
    assert_eq!(m.chapters.len(), 2);
    assert_eq!(m.chapters[0].title.as_deref(), Some("Erstes Kapitel"));
    assert_eq!(m.chapters[1].title.as_deref(), Some("Zweites Kapitel"));
    assert_eq!(
        m.original_sha256,
        nifelheim_project::sha256_hex(&docx_of(&body))
    );
}

#[test]
fn without_headings_there_is_one_chapter_and_a_title_is_a_heading() {
    let m = import(ImportFormat::Docx, &docx_of(&plain("Nur Text."))).unwrap();
    assert_eq!(m.chapters.len(), 1);
    let body = [p("Title", "Buchtitel"), plain("Text.")].concat();
    let m = import(ImportFormat::Docx, &docx_of(&body)).unwrap();
    assert_eq!(kinds(&m)[0], BlockKind::Heading { level: 1 });
}

#[test]
fn quotes_and_lists() {
    let item = |t: &str, num: &str| {
        para(
            Some("ListParagraph"),
            &format!(
                "<w:pPr><w:numPr><w:ilvl w:val=\"0\"/><w:numId w:val=\"{num}\"/></w:numPr></w:pPr>{}",
                run(t)
            ),
        )
    };
    let body = [
        p("Quote", "Wer wartet, wird gefunden."),
        p("IntenseQuote", "Ein starkes Zitat."),
        item("Erster Punkt", "3"),
        item("Zweiter Punkt", "3"),
        // numId 0 switches the numbering off.
        item("Kein Punkt", "0"),
        // Without numbering a list paragraph style alone is just a paragraph.
        p("ListParagraph", "Eingerückt"),
    ]
    .concat();
    let m = import(ImportFormat::Docx, &docx_of(&body)).unwrap();
    assert_eq!(
        kinds(&m),
        [
            BlockKind::Quote,
            BlockKind::Quote,
            BlockKind::ListItem,
            BlockKind::ListItem,
            BlockKind::Paragraph,
            BlockKind::Paragraph,
        ]
    );
}

#[test]
fn runs_are_joined_and_breaks_handled() {
    let body = [
        // Inline formatting splits the text into many runs; the paragraph stays whole.
        para(
            None,
            "<w:r><w:rPr><w:b/></w:rPr><w:t>Ein </w:t></w:r><w:r><w:rPr><w:i/></w:rPr><w:t>kursives</w:t></w:r>\
             <w:r><w:t xml:space=\"preserve\"> Wort&amp;</w:t></w:r><w:r><w:tab/><w:t>Tab</w:t></w:r>\
             <w:r><w:br w:type=\"page\"/><w:t>Seite</w:t></w:r>",
        ),
        // Line breaks inside a paragraph are verse lines; breaks at the ends are not.
        para(
            None,
            &format!(
                "<w:r><w:br/></w:r>{}<w:r><w:br/></w:r>{}<w:r><w:cr/></w:r>{}<w:r><w:br/></w:r>",
                run("Zeile eins"),
                run("Zeile zwei"),
                run("Zeile drei"),
            ),
        ),
        // Empty paragraphs and paragraphs of blanks are ignored.
        "<w:p/>".to_owned(),
        para(None, ""),
        para(None, &run("   ")),
        plain("Schluss."),
    ]
    .concat();
    let m = import(ImportFormat::Docx, &docx_of(&body)).unwrap();
    assert_eq!(
        texts(&m),
        [
            "Ein kursives Wort& Tab Seite",
            "Zeile eins\nZeile zwei\nZeile drei",
            "Schluss."
        ]
    );
    assert_eq!(
        kinds(&m),
        [BlockKind::Paragraph, BlockKind::Verse, BlockKind::Paragraph]
    );
}

#[test]
fn deleted_text_is_dropped_and_inserted_text_kept() {
    let body = [
        para(
            None,
            &format!(
                "{}<w:del w:id=\"1\" w:author=\"x\"><w:r><w:delText>gestrichen </w:delText></w:r>\
                 <w:r><w:t>auch gestrichen </w:t></w:r></w:del>\
                 <w:ins w:id=\"2\" w:author=\"x\"><w:r><w:t>neu </w:t></w:r></w:ins>\
                 <w:moveFrom w:id=\"3\"><w:r><w:t>verschoben </w:t></w:r></w:moveFrom>\
                 <w:moveTo w:id=\"4\"><w:r><w:t>hierher </w:t></w:r></w:moveTo>{}",
                run("Alt "),
                run("Ende"),
            ),
        ),
        // The old paragraph style inside a change record does not win.
        para(
            None,
            &format!(
                "<w:pPr><w:pStyle w:val=\"Heading1\"/><w:pPrChange w:id=\"5\"><w:pPr><w:pStyle w:val=\"Quote\"/></w:pPr></w:pPrChange></w:pPr>{}",
                run("Überschrift")
            ),
        ),
    ]
    .concat();
    let m = import(ImportFormat::Docx, &docx_of(&body)).unwrap();
    assert_eq!(texts(&m), ["Alt neu hierher Ende", "Überschrift"]);
    assert_eq!(m.blocks[1].kind, BlockKind::Heading { level: 1 });
}

#[test]
fn footnotes_follow_their_paragraph_and_separators_are_dropped() {
    let reference = |id: &str| {
        format!(
            "<w:r><w:rPr><w:rStyle w:val=\"FootnoteReference\"/></w:rPr><w:footnoteReference w:id=\"{id}\"/></w:r>"
        )
    };
    let body = [
        para(
            None,
            &format!("{}{}", run("Der Turm stand."), reference("2")),
        ),
        plain("Danach."),
    ]
    .concat();
    let notes = "<w:footnote w:type=\"separator\" w:id=\"-1\"><w:p><w:r><w:separator/></w:r></w:p></w:footnote>\
        <w:footnote w:type=\"continuationSeparator\" w:id=\"0\"><w:p><w:r><w:t>Trenner</w:t></w:r></w:p></w:footnote>\
        <w:footnote w:id=\"2\"><w:p><w:pPr><w:pStyle w:val=\"FootnoteText\"/></w:pPr><w:r><w:footnoteRef/></w:r><w:r><w:t xml:space=\"preserve\"> Eine Fußnote.</w:t></w:r></w:p></w:footnote>\
        <w:footnote w:id=\"3\"><w:p><w:r><w:t>Nie referenziert.</w:t></w:r></w:p></w:footnote>";
    let m = import(ImportFormat::Docx, &docx_with(&body, Some(notes))).unwrap();
    assert_eq!(texts(&m), ["Der Turm stand.", "Eine Fußnote.", "Danach."]);
    assert_eq!(
        kinds(&m),
        [
            BlockKind::Paragraph,
            BlockKind::Footnote,
            BlockKind::Paragraph
        ]
    );
    // Without a footnotes part the reference is dropped.
    let m = import(ImportFormat::Docx, &docx_of(&body)).unwrap();
    assert_eq!(texts(&m), ["Der Turm stand.", "Danach."]);
}

#[test]
fn text_box_fallback_copies_are_not_doubled() {
    let inner = plain("Im Kasten.");
    let body = para(
        None,
        &format!(
            "<w:r><mc:AlternateContent><mc:Choice><w:txbxContent>{inner}</w:txbxContent></mc:Choice>\
             <mc:Fallback><w:txbxContent>{inner}</w:txbxContent></mc:Fallback></mc:AlternateContent></w:r>{}",
            run("Außen.")
        ),
    );
    let m = import(ImportFormat::Docx, &docx_of(&body)).unwrap();
    assert_eq!(texts(&m), ["Im Kasten.", "Außen."]);
}

#[test]
fn broken_archives_fail_with_a_clear_error() {
    assert_eq!(
        err(b"PK nonsense"),
        ImportError::InvalidDocx("not a zip archive")
    );
    assert_eq!(err(b""), ImportError::InvalidDocx("not a zip archive"));
    // A valid ZIP without the document part (an EPUB, say).
    let zip = zip_of(&[("word/styles.xml", b"<w:styles/>")]);
    assert_eq!(err(&zip), ImportError::InvalidDocx("missing document.xml"));
    // Not well-formed XML.
    let zip = zip_of(&[("word/document.xml", b"<w:document><w:body><w:p></w:body>")]);
    assert_eq!(err(&zip), ImportError::MalformedXml);
    // A broken footnotes part is an error, not silently ignored.
    let doc = part("document", "<w:body/>");
    let zip = zip_of(&[
        ("word/document.xml", doc.as_bytes()),
        ("word/footnotes.xml", b"<w:footnotes><w:footnote>"),
    ]);
    assert_eq!(err(&zip), ImportError::MalformedXml);
    // Nothing to read.
    assert_eq!(err(&docx_of("<w:p/>")), ImportError::Empty);
    assert_eq!(
        ProjectError::from(ImportError::InvalidDocx("x")).code(),
        "import_invalid_docx"
    );
}

#[test]
fn oversized_input_is_rejected() {
    // Whole file above the manuscript limit.
    let big = vec![0u8; nifelheim_project::MAX_ORIGINAL_BYTES + 1];
    assert_eq!(err(&big), ImportError::TooLarge);
    // Document part above the entry limit (declared and real size).
    let huge = format!("<w:document>{}</w:document>", " ".repeat(17 * 1024 * 1024));
    let zip = zip_of(&[("word/document.xml", huge.as_bytes())]);
    assert_eq!(err(&zip), ImportError::Limit("entry size"));
    // Too many entries.
    let names: Vec<String> = (0..10_001).map(|i| format!("f{i}")).collect();
    let entries: Vec<(&str, &[u8])> = names.iter().map(|n| (n.as_str(), &b""[..])).collect();
    assert_eq!(
        err(&zip_of(&entries)),
        ImportError::Limit("archive entries")
    );
    // Runaway nesting.
    let deep = format!("{}{}", "<w:x>".repeat(1000), "</w:x>".repeat(1000));
    let zip = zip_of(&[("word/document.xml", part("document", &deep).as_bytes())]);
    assert_eq!(err(&zip), ImportError::Limit("xml depth"));
}

#[test]
fn hostile_xml_and_entry_names_are_rejected() {
    let evil = "<?xml version=\"1.0\"?><!DOCTYPE d [<!ENTITY xxe SYSTEM \"file:///etc/passwd\">]>\
        <w:document xmlns:w=\"x\"><w:body><w:p><w:r><w:t>&xxe;</w:t></w:r></w:p></w:body></w:document>";
    let zip = zip_of(&[("word/document.xml", evil.as_bytes())]);
    assert!(matches!(err(&zip), ImportError::UnsafeXml(_)));
    // An undeclared entity is not expanded.
    let doc = part(
        "document",
        "<w:body><w:p><w:r><w:t>&unbekannt;</w:t></w:r></w:p></w:body>",
    );
    let zip = zip_of(&[("word/document.xml", doc.as_bytes())]);
    assert_eq!(err(&zip), ImportError::UnsafeXml("undeclared entity"));
    // Path traversal in an entry name (same length, patched in after writing).
    let zip = zip_of(&[
        (
            "word/document.xml",
            part("document", "<w:body/>").as_bytes(),
        ),
        ("word/evil.xml", b"x"),
    ]);
    let zip = patch(zip, b"word/evil.xml", b"../xxxx/e.xml");
    assert_eq!(err(&zip), ImportError::UnsafeArchive("entry path"));
}

#[test]
fn import_is_repeatable_with_the_same_source_map() {
    let body = [
        p("Heading1", "Kapitel"),
        plain("Erster Absatz."),
        p("Quote", "Zitat."),
    ]
    .concat();
    let bytes = docx_of(&body);
    let a = import(ImportFormat::Docx, &bytes).unwrap();
    let b = import(ImportFormat::Docx, &bytes).unwrap();
    assert_eq!(a, b);
    let (map_a, segs_a) = annotate(&a);
    let (map_b, segs_b) = annotate(&b);
    assert_eq!(map_a, map_b);
    assert_eq!(segs_a.len(), segs_b.len());
    assert_eq!(a.extraction_sha256, b.extraction_sha256);
}

#[test]
fn extension_mapping() {
    assert_eq!(
        ImportFormat::from_extension("DOCX"),
        Some(ImportFormat::Docx)
    );
    assert_eq!(ImportFormat::from_extension("doc"), None);
    assert_eq!(ImportFormat::Docx.extension(), "docx");
}

#[test]
fn repeated_footnote_references_emit_the_note_once() {
    let note = "n".repeat(200 * 1024);
    let notes = format!(
        "<w:footnote w:id=\"1\">{}</w:footnote>",
        para(None, &run(&note))
    );
    let refs = "<w:r><w:footnoteReference w:id=\"1\"/></w:r>".repeat(3000);
    let body = para(None, &format!("{}{refs}", run("Text")));
    let m = import(ImportFormat::Docx, &docx_with(&body, Some(&notes))).unwrap();
    let n = m
        .blocks
        .iter()
        .filter(|b| b.kind == BlockKind::Footnote)
        .count();
    assert_eq!(n, 1);
}

#[test]
fn too_many_blocks_stop_the_docx_import_early() {
    let body = plain("x").repeat(500_001);
    let e = import(ImportFormat::Docx, &docx_of(&body)).unwrap_err();
    assert!(
        matches!(e, ProjectError::Import(ImportError::Limit(_))),
        "{e:?}"
    );
}

fn style(id: &str, name: &str, based_on: Option<&str>, ppr: &str) -> String {
    let parent = based_on.map_or(String::new(), |b| format!("<w:basedOn w:val=\"{b}\"/>"));
    format!(
        "<w:style w:type=\"paragraph\" w:styleId=\"{id}\"><w:name w:val=\"{name}\"/>{parent}\
         <w:pPr>{ppr}</w:pPr></w:style>"
    )
}

fn docx_styled(body: &str, styles: &str) -> Vec<u8> {
    let doc = part("document", &format!("<w:body>{body}</w:body>"));
    zip_of(&[
        ("word/document.xml", doc.as_bytes()),
        ("word/styles.xml", part("styles", styles).as_bytes()),
    ])
}

#[test]
fn derived_and_named_styles_are_read_from_styles_xml() {
    let styles = [
        // Derived from a built-in heading id that styles.xml does not even define.
        style("Titel1", "Titel 1", Some("Heading1"), ""),
        // Two steps down the chain; the nearest meaning wins.
        style("Kapitel", "Kapitel", Some("Zwischen"), ""),
        style("Zwischen", "Zwischen", Some("Heading2"), ""),
        // Arbitrary ids, found by display name (English and German).
        style("Style12", "heading 3", None, ""),
        style("Style13", "Überschrift 1", None, ""),
        style("Style14", "Intensives Zitat", None, ""),
        style("Style15", "Gedicht", None, ""),
        // A derived quote and a derived verse style.
        style("Motto", "Motto", Some("Quote"), ""),
        style("Strophe", "Strophe", Some("Verse"), ""),
        // Outline level of the style itself.
        style("Teil", "Teil", None, "<w:outlineLvl w:val=\"1\"/>"),
        // Explicit body text beats the heading it is derived from.
        style(
            "Fliess",
            "Fliess",
            Some("Heading1"),
            "<w:outlineLvl w:val=\"9\"/>",
        ),
        // A character style with a heading name is no paragraph style.
        "<w:style w:type=\"character\" w:styleId=\"Zeichen\"><w:name w:val=\"heading 1\"/></w:style>"
            .to_owned(),
    ]
    .concat();
    let body = [
        p("Titel1", "A"),
        p("Kapitel", "B"),
        p("Style12", "C"),
        p("Style13", "D"),
        p("Style14", "E"),
        p("Style15", "F"),
        p("Motto", "G"),
        p("Strophe", "H"),
        p("Teil", "I"),
        p("Fliess", "J"),
        p("Zeichen", "K"),
        p("Unbekannt", "L"),
    ]
    .concat();
    let m = import(ImportFormat::Docx, &docx_styled(&body, &styles)).unwrap();
    assert_eq!(
        kinds(&m),
        [
            BlockKind::Heading { level: 1 },
            BlockKind::Heading { level: 2 },
            BlockKind::Heading { level: 3 },
            BlockKind::Heading { level: 1 },
            BlockKind::Quote,
            BlockKind::Verse,
            BlockKind::Quote,
            BlockKind::Verse,
            BlockKind::Heading { level: 2 },
            BlockKind::Paragraph,
            BlockKind::Paragraph,
            BlockKind::Paragraph,
        ]
    );
    assert_eq!(texts(&m)[0], "A");
}

#[test]
fn style_chains_with_cycles_or_excess_length_end_as_plain_paragraphs() {
    let mut styles = style("A", "A", Some("B"), "") + &style("B", "B", Some("A"), "");
    // A chain longer than the walk (the heading sits at its far end).
    for i in 0..40 {
        styles += &style(
            &format!("S{i}"),
            &format!("S{i}"),
            Some(&format!("S{}", i + 1)),
            "",
        );
    }
    styles += &style("S40", "S40", Some("Heading1"), "");
    let body = [p("A", "x"), p("S0", "y"), p("S30", "z")].concat();
    let m = import(ImportFormat::Docx, &docx_styled(&body, &styles)).unwrap();
    assert_eq!(
        kinds(&m),
        [
            BlockKind::Paragraph,
            BlockKind::Paragraph,
            BlockKind::Heading { level: 1 }
        ]
    );
}

#[test]
fn numbered_paragraph_in_a_quote_style_stays_a_quote_and_plain_numbering_a_list_item() {
    let styles = style("Motto", "Motto", Some("Quote"), "");
    let numbered = |s: &str| {
        para(
            Some(s),
            &format!(
                "<w:pPr><w:numPr><w:numId w:val=\"2\"/></w:numPr></w:pPr>{}",
                run("t")
            ),
        )
    };
    let body = [numbered("Motto"), numbered("Liste")].concat();
    let m = import(ImportFormat::Docx, &docx_styled(&body, &styles)).unwrap();
    assert_eq!(kinds(&m), [BlockKind::Quote, BlockKind::ListItem]);
}

#[test]
fn styles_xml_is_optional_but_hostile_or_broken_styles_are_rejected() {
    // Without styles.xml the ids decide, as before.
    let m = import(ImportFormat::Docx, &docx_of(&p("Heading2", "x"))).unwrap();
    assert_eq!(kinds(&m), [BlockKind::Heading { level: 2 }]);
    let doc = part("document", "<w:body/>");
    let with = |styles: &[u8]| {
        zip_of(&[
            ("word/document.xml", doc.as_bytes()),
            ("word/styles.xml", styles),
        ])
    };
    // DOCTYPE and entity declarations.
    let evil = "<?xml version=\"1.0\"?><!DOCTYPE s [<!ENTITY xxe SYSTEM \"file:///etc/passwd\">]>\
        <w:styles xmlns:w=\"x\"/>";
    assert!(matches!(
        err(&with(evil.as_bytes())),
        ImportError::UnsafeXml(_)
    ));
    // Malformed XML.
    assert_eq!(
        err(&with(b"<w:styles><w:style></w:styles>")),
        ImportError::MalformedXml
    );
    // Part above the entry limit.
    let huge = format!("<w:styles>{}</w:styles>", " ".repeat(17 * 1024 * 1024));
    assert_eq!(
        err(&with(huge.as_bytes())),
        ImportError::Limit("entry size")
    );
    // Runaway nesting.
    let deep = format!("{}{}", "<w:x>".repeat(1000), "</w:x>".repeat(1000));
    assert_eq!(
        err(&with(part("styles", &deep).as_bytes())),
        ImportError::Limit("xml depth")
    );
    // Too many styles.
    let many: String = (0..100_001)
        .map(|i| format!("<w:style w:type=\"paragraph\" w:styleId=\"S{i}\"/>"))
        .collect();
    assert_eq!(
        err(&with(part("styles", &many).as_bytes())),
        ImportError::Limit("styles")
    );
}
