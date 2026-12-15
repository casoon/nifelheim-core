mod common;

use common::*;
use nifelheim_project::{BlockKind, ImportError, ImportFormat, Manuscript, ProjectError, import};

fn texts(m: &Manuscript) -> Vec<&str> {
    m.blocks.iter().map(|b| m.block_text(b)).collect()
}

fn kinds(m: &Manuscript) -> Vec<BlockKind> {
    m.blocks.iter().map(|b| b.kind).collect()
}

#[test]
fn txt_blocks_chapters_and_verse() {
    let src = "\u{feff}Kapitel 1\r\n\r\nEs war einmal ein sehr langer Satz, der über die erlaubte Zeilenlänge der Verse hinausgeht,\r\nund deshalb als Prosa zusammengezogen wird.\r\n\r\nRosen rot\r\nVeilchen blau\r\n\r\n\r\nChapter 2\r\n\r\nEnde.";
    let m = import(ImportFormat::Txt, src.as_bytes()).unwrap();
    assert_eq!(
        kinds(&m),
        [
            BlockKind::Heading { level: 1 },
            BlockKind::Paragraph,
            BlockKind::Verse,
            BlockKind::Heading { level: 1 },
            BlockKind::Paragraph
        ]
    );
    assert_eq!(texts(&m)[2], "Rosen rot\nVeilchen blau");
    assert!(texts(&m)[1].contains("hinausgeht, und deshalb"));
    assert_eq!(m.chapters.len(), 2);
    assert_eq!(m.chapters[1].title.as_deref(), Some("Chapter 2"));
    assert_eq!(m.blocks[0].id, "b0001");
    assert!(!m.text.contains('\r'));
}

#[test]
fn txt_rejects_invalid_utf8_and_empty() {
    let e = import(ImportFormat::Txt, &[0x66, 0xff, 0xfe]).unwrap_err();
    assert_eq!(e, ProjectError::Import(ImportError::InvalidEncoding));
    let e = import(ImportFormat::Txt, b" \n\n \t\n").unwrap_err();
    assert_eq!(e, ProjectError::Import(ImportError::Empty));
}

#[test]
fn offsets_count_codepoints_not_bytes_or_graphemes() {
    let src = "Ein Test \u{1F600} mit e\u{301} und \u{1D11E}.";
    let m = import(ImportFormat::Txt, src.as_bytes()).unwrap();
    let b = &m.blocks[0];
    assert_eq!(b.len(), src.chars().count());
    assert_ne!(b.len(), src.len());
    // The combining mark is its own codepoint, the astral characters are one each.
    let at = src.chars().position(|c| c == '\u{1F600}').unwrap();
    assert_eq!(m.slice(b, at, at + 1), Some("\u{1F600}"));
    let at = src.chars().position(|c| c == '\u{301}').unwrap();
    assert_eq!(m.slice(b, at, at + 1), Some("\u{301}"));
    assert_eq!(m.slice(b, at - 1, at + 1), Some("e\u{301}"));
    assert_eq!(m.slice(b, 0, b.len() + 1), None);
    assert_eq!(m.slice(b, 3, 3), None);
}

#[test]
fn block_offsets_index_the_frozen_text() {
    let m = import(ImportFormat::Markdown, REFERENCE_MD.as_bytes()).unwrap();
    let chars: Vec<char> = m.text.chars().collect();
    for b in &m.blocks {
        let s: String = chars[b.start..b.end].iter().collect();
        assert_eq!(s, m.block_text(b));
    }
    assert_eq!(
        m.extraction_sha256,
        nifelheim_project::sha256_hex(m.text.as_bytes())
    );
}

#[test]
fn markdown_structure() {
    let m = import(ImportFormat::Markdown, REFERENCE_MD.as_bytes()).unwrap();
    let t = texts(&m);
    assert_eq!(t[0], "Inhalt");
    assert!(m.blocks[1..6].iter().all(|b| b.kind == BlockKind::ListItem));
    assert_eq!(m.chapters.len(), 6);
    assert_eq!(m.chapters[2].title.as_deref(), Some("Zweites Kapitel"));
    assert!(
        m.blocks.iter().any(|b| b.kind == BlockKind::Footnote
            && m.block_text(b) == "Eine erfundene Fußnote zur Probe.")
    );
    // Reference marker is not part of the text.
    assert!(t.contains(&"Der Leuchtturm stand allein am Rand der Welt."));
    assert!(m.blocks.iter().any(|b| b.kind == BlockKind::Quote));
    let verse = m
        .blocks
        .iter()
        .find(|b| b.kind == BlockKind::Verse)
        .expect("verse");
    assert_eq!(m.block_text(verse).lines().count(), 3);
}

#[test]
fn markdown_ignores_html_and_front_matter() {
    let src = "---\ntitle: geheim\n---\n\n<div>unsichtbar</div>\n\nSichtbar `Code` und **fett**.\n";
    let m = import(ImportFormat::Markdown, src.as_bytes()).unwrap();
    assert_eq!(texts(&m), ["Sichtbar Code und fett."]);
}

#[test]
fn import_is_deterministic_and_hashes_the_original() {
    let a = import(ImportFormat::Markdown, REFERENCE_MD.as_bytes()).unwrap();
    let b = import(ImportFormat::Markdown, REFERENCE_MD.as_bytes()).unwrap();
    assert_eq!(a, b);
    assert_eq!(
        a.original_sha256,
        nifelheim_project::sha256_hex(REFERENCE_MD.as_bytes())
    );
    // A different file with the same text has another original hash but the same extraction.
    let crlf = REFERENCE_MD.replace('\n', "\r\n");
    let c = import(ImportFormat::Markdown, crlf.as_bytes()).unwrap();
    assert_ne!(a.original_sha256, c.original_sha256);
    assert_eq!(a.extraction_sha256, c.extraction_sha256);
}

#[test]
fn epub_structure_entities_verse_and_footnotes() {
    let ch1 = xhtml(
        "<h1>Erstes&nbsp;Kapitel</h1><p>Der Turm&#160;stand &amp; wartete&hellip;<a epub:type=\"noteref\" href=\"#n1\">1</a></p>\
         <p class=\"verse\">Zeile eins<br/>Zeile zwei<br/>Zeile drei</p>\
         <aside epub:type=\"footnote\" id=\"n1\"><p>Fußnote.</p></aside>",
    );
    let ch2 = xhtml(
        "<h2>Zweites</h2><blockquote><p>Zitat.</p></blockquote><ul><li>Punkt</li></ul>\
         <div>Text ohne Absatz</div>",
    );
    let doc = "<?xml version=\"1.0\"?>\n<!DOCTYPE html PUBLIC \"-//W3C//DTD XHTML 1.1//EN\" \"http://www.w3.org/TR/xhtml11/DTD/xhtml11.dtd\">\n<html xmlns=\"http://www.w3.org/1999/xhtml\"><body><p>Alt&mdash;Format</p></body></html>".to_owned();
    let epub = epub_of(&[("ch1.xhtml", ch1), ("ch2.xhtml", ch2), ("ch3.xhtml", doc)]);
    let m = import(ImportFormat::Epub, &epub).unwrap();
    assert_eq!(m.chapters.len(), 3);
    assert_eq!(m.chapters[0].title.as_deref(), Some("Erstes\u{a0}Kapitel"));
    assert_eq!(
        kinds(&m),
        [
            BlockKind::Heading { level: 1 },
            BlockKind::Paragraph,
            BlockKind::Verse,
            BlockKind::Footnote,
            BlockKind::Heading { level: 2 },
            BlockKind::Quote,
            BlockKind::ListItem,
            BlockKind::Paragraph,
            BlockKind::Paragraph,
        ]
    );
    // The note reference marker is skipped; entities are resolved.
    assert_eq!(texts(&m)[1], "Der Turm\u{a0}stand & wartete\u{2026}");
    assert_eq!(texts(&m)[2], "Zeile eins\nZeile zwei\nZeile drei");
    assert_eq!(texts(&m)[8], "Alt\u{2014}Format");
    assert_eq!(m.original_sha256, nifelheim_project::sha256_hex(&epub));
}

#[test]
fn epub_follows_the_spine_order() {
    let entries: Vec<(&str, Vec<u8>)> = vec![
        ("META-INF/container.xml", CONTAINER.as_bytes().to_vec()),
        (
            "OEBPS/content.opf",
            opf(&[("a", "a.xhtml"), ("b", "b%20x.xhtml")], &["b", "a"]).into_bytes(),
        ),
        (
            "OEBPS/a.xhtml",
            xhtml("<p>Erster im Manifest</p>").into_bytes(),
        ),
        (
            "OEBPS/b x.xhtml",
            xhtml("<p>Erster im Spine</p>").into_bytes(),
        ),
    ];
    let refs: Vec<(&str, &[u8])> = entries.iter().map(|(n, d)| (*n, d.as_slice())).collect();
    let m = import(ImportFormat::Epub, &zip_of(&refs)).unwrap();
    assert_eq!(texts(&m), ["Erster im Spine", "Erster im Manifest"]);
}

#[test]
fn extension_mapping() {
    assert_eq!(
        ImportFormat::from_extension("MD"),
        Some(ImportFormat::Markdown)
    );
    assert_eq!(
        ImportFormat::from_extension("epub"),
        Some(ImportFormat::Epub)
    );
    assert_eq!(ImportFormat::from_extension("pdf"), None);
}

const HTML_BOOK: &str = "<!DOCTYPE html>\n<HTML lang=de><HEAD><TITLE>Geheimer Titel</TITLE>\
<style>p { color: red }</style><script>var x = '<p>Skript</p>';</script>\n\
<BODY>\n<!-- Kommentar <p>weg</p> -->\n\
<h1 id=a>Erstes&nbsp;Kapitel</h1>\n\
<p>Der Turm&#160;stand &amp; wartete&hellip; &unbekannt; AT&T 1 < 2<sup><a epub:type=\"noteref\" href=\"#n1\">1</a></sup>\n\
<p>Zweiter Absatz\nmit Umbruch im Quelltext.\n\
<p class='verse'>Zeile eins<br>Zeile zwei<br />Zeile drei\n\
<blockquote>Zitat ohne p</blockquote>\n\
<ul><li>Punkt eins<li>Punkt zwei</ul>\n\
<h1>Zweites Kapitel</h1>\n\
<p>Ende.</p>\n\
<aside epub:type=footnote id=n1><p>Fußnote.</aside>\n\
<img src=\"http://example.invalid/x.png\"><hr><script>alert(1)";

#[test]
fn html_structure_entities_and_lenient_markup() {
    let m = import(ImportFormat::Html, HTML_BOOK.as_bytes()).unwrap();
    assert_eq!(
        texts(&m),
        [
            "Erstes\u{a0}Kapitel",
            "Der Turm\u{a0}stand & wartete\u{2026} &unbekannt; AT&T 1 < 2",
            "Zweiter Absatz mit Umbruch im Quelltext.",
            "Zeile eins\nZeile zwei\nZeile drei",
            "Zitat ohne p",
            "Punkt eins",
            "Punkt zwei",
            "Zweites Kapitel",
            "Ende.",
            "Fußnote."
        ]
    );
    assert_eq!(
        kinds(&m),
        [
            BlockKind::Heading { level: 1 },
            BlockKind::Paragraph,
            BlockKind::Paragraph,
            BlockKind::Verse,
            BlockKind::Quote,
            BlockKind::ListItem,
            BlockKind::ListItem,
            BlockKind::Heading { level: 1 },
            BlockKind::Paragraph,
            BlockKind::Footnote
        ]
    );
    assert_eq!(m.chapters.len(), 2);
    assert_eq!(m.chapters[1].title.as_deref(), Some("Zweites Kapitel"));
    for hidden in ["Geheimer", "Skript", "weg", "color", "alert"] {
        assert!(!m.text.contains(hidden), "{hidden}");
    }
}

#[test]
fn html_without_headings_is_one_chapter_and_is_deterministic() {
    let src = "<p>Nur ein Absatz.</p><p>Und noch einer.</p>";
    let a = import(ImportFormat::Html, src.as_bytes()).unwrap();
    assert_eq!(a.chapters.len(), 1);
    assert_eq!(texts(&a), ["Nur ein Absatz.", "Und noch einer."]);
    assert_eq!(a, import(ImportFormat::Html, src.as_bytes()).unwrap());
    assert_eq!(
        a.original_sha256,
        nifelheim_project::sha256_hex(src.as_bytes())
    );
    // Bare text without any tag is accepted as well; BOM is ignored.
    let m = import(ImportFormat::Html, "\u{feff}Nackter Text".as_bytes()).unwrap();
    assert_eq!(texts(&m), ["Nackter Text"]);
}

#[test]
fn html_matches_markdown_extraction_for_the_same_text() {
    let md = import(ImportFormat::Markdown, b"# Titel\n\nEin Absatz.\n").unwrap();
    let html = import(
        ImportFormat::Html,
        b"<html><body><h1>Titel</h1><p>Ein Absatz.</p></body></html>",
    )
    .unwrap();
    assert_eq!(md.text, html.text);
    assert_eq!(md.extraction_sha256, html.extraction_sha256);
    assert_ne!(md.original_sha256, html.original_sha256);
}

#[test]
fn html_never_expands_entities_or_loads_resources() {
    let src = "<!DOCTYPE html [<!ENTITY xxe SYSTEM \"file:///etc/passwd\">]>\
               <p>&xxe; und <!--#include file=\"/etc/passwd\" --><iframe src=\"file:///etc/passwd\"></iframe>\
               <object data=\"x\">Objekt</object> bleibt.</p>";
    let m = import(ImportFormat::Html, src.as_bytes()).unwrap();
    assert_eq!(texts(&m), ["&xxe; und bleibt."]);
}

#[test]
fn html_rejects_invalid_utf8_empty_and_runaway_nesting() {
    let e = import(ImportFormat::Html, &[b'<', b'p', b'>', 0xff]).unwrap_err();
    assert_eq!(e, ProjectError::Import(ImportError::InvalidEncoding));
    let e = import(
        ImportFormat::Html,
        b"<html><head><title>x</title></head><body></body></html>",
    )
    .unwrap_err();
    assert_eq!(e, ProjectError::Import(ImportError::Empty));
    let deep = "<div>".repeat(1000);
    let e = import(ImportFormat::Html, deep.as_bytes()).unwrap_err();
    assert_eq!(e, ProjectError::Import(ImportError::Limit("xml depth")));
    // Truncated tags and attributes do not panic.
    for s in [
        "<p",
        "<p class=\"x",
        "</",
        "<!--",
        "<p>&#",
        "<p>&#x110000;&#0;Ende",
        "<a href=>x",
    ] {
        let _ = import(ImportFormat::Html, s.as_bytes());
    }
}

#[test]
fn html_extension_mapping() {
    for e in ["html", "HTM", "xhtml"] {
        assert_eq!(ImportFormat::from_extension(e), Some(ImportFormat::Html));
    }
    assert_eq!(ImportFormat::Html.extension(), "html");
}

#[test]
fn inline_elements_do_not_split_paragraphs() {
    let body = "<p>ein <em>kursives</em> Wort und <b>fett</b>, <span>Spanne</span>.</p>";
    let want = "ein kursives Wort und fett, Spanne.";
    let m = import(ImportFormat::Html, body.as_bytes()).unwrap();
    assert_eq!(texts(&m), [want]);
    let epub = epub_of(&[("c.xhtml", xhtml(body))]);
    let m = import(ImportFormat::Epub, &epub).unwrap();
    assert_eq!(texts(&m), [want]);
}
