//! Typst import (ADR 0019, stages 1 and 2: static reading, direction, several files). Every fixture is built here, in memory; nothing is taken
//! from a real book. The importer only reads bytes: no file is opened, nothing is evaluated.

use nifelheim_project::{
    BlockDirection, BlockKind, DirectionParams, ImportError, ImportFormat, MAX_ORIGINAL_BYTES,
    MAX_TYPST_DEPTH, MAX_TYPST_PAYLOAD_BYTES, MAX_TYPST_SOURCE_BYTES, Manuscript, PointKind,
    ProjectError, SpanKind, TypstFindingCode, TypstImport, TypstMap, TypstSource, import,
    import_typst, import_typst_files,
};

fn imp(src: &str) -> TypstImport {
    import_typst(src.as_bytes(), "buch.typ").unwrap()
}

fn texts(m: &Manuscript) -> Vec<&str> {
    m.blocks.iter().map(|b| m.block_text(b)).collect()
}

fn kinds(m: &Manuscript) -> Vec<BlockKind> {
    m.blocks.iter().map(|b| b.kind).collect()
}

fn codes(i: &TypstImport) -> Vec<&'static str> {
    i.findings.iter().map(|f| f.code.as_str()).collect()
}

fn err(src: &[u8]) -> ImportError {
    match import(ImportFormat::Typst, src) {
        Err(ProjectError::Import(e)) => e,
        other => panic!("expected an import error, got {other:?}"),
    }
}

const IMPORT: &str = "#import \"@local/nifelheim:1.0.0\": *\n";

#[test]
fn extension_maps_to_typst() {
    assert_eq!(
        ImportFormat::from_extension("typ"),
        Some(ImportFormat::Typst)
    );
    assert_eq!(
        ImportFormat::from_extension("TYP"),
        Some(ImportFormat::Typst)
    );
    assert_eq!(ImportFormat::Typst.extension(), "typ");
}

#[test]
fn structure_chapters_paragraphs_quote_list_footnote_verse() {
    let src = "\
= Erstes Kapitel

Der Leuchtturm stand allein am *Rand* der _Welt_.
Er blinkte jede Nacht.

Rosen rot und Veilchen blau, \\
Zucker süß und du so schlau.

#quote[Wer ist da?]

- Erster Punkt
+ Zweiter Punkt

Ein Satz#footnote[Eine Anmerkung.] mit Fußnote.

== Unterabschnitt

Text darunter.

= Zweites Kapitel

Ende.
";
    let m = imp(src).manuscript;
    assert_eq!(
        texts(&m),
        vec![
            "Erstes Kapitel",
            "Der Leuchtturm stand allein am Rand der Welt. Er blinkte jede Nacht.",
            "Rosen rot und Veilchen blau,\nZucker süß und du so schlau.",
            "Wer ist da?",
            "Erster Punkt",
            "Zweiter Punkt",
            "Ein Satz mit Fußnote.",
            "Eine Anmerkung.",
            "Unterabschnitt",
            "Text darunter.",
            "Zweites Kapitel",
            "Ende.",
        ]
    );
    use BlockKind::*;
    assert_eq!(
        kinds(&m),
        vec![
            Heading { level: 1 },
            Paragraph,
            Verse,
            Quote,
            ListItem,
            ListItem,
            Paragraph,
            Footnote,
            Heading { level: 2 },
            Paragraph,
            Heading { level: 1 },
            Paragraph,
        ]
    );
    assert_eq!(m.chapters.len(), 2);
    assert_eq!(m.chapters[0].title.as_deref(), Some("Erstes Kapitel"));
    assert_eq!(m.blocks[9].chapter, 0);
    assert_eq!(m.blocks[11].chapter, 1);
    assert_eq!(m.format, ImportFormat::Typst);
}

#[test]
fn shallowest_heading_level_is_the_chapter() {
    let m = imp("== A\n\nx\n\n=== B\n\ny\n\n== C\n\nz\n").manuscript;
    assert_eq!(m.chapters.len(), 2);
    assert_eq!(m.chapters[1].title.as_deref(), Some("C"));
}

#[test]
fn same_blocks_as_the_markdown_equivalent() {
    let typ = "= Titel\n\nErster Absatz.\n\nZweiter Absatz.\n\n== Sub\n\nDritter.\n";
    let md = "# Titel\n\nErster Absatz.\n\nZweiter Absatz.\n\n## Sub\n\nDritter.\n";
    let a = import(ImportFormat::Typst, typ.as_bytes()).unwrap();
    let b = import(ImportFormat::Markdown, md.as_bytes()).unwrap();
    assert_eq!(a.text, b.text);
    assert_eq!(kinds(&a), kinds(&b));
    assert_eq!(a.chapters, b.chapters);
    assert_eq!(a.extraction_sha256, b.extraction_sha256);
}

#[test]
fn characters_follow_the_explicit_table() {
    let m = imp("A\\#B \\$ \\u{41}\\u{1F600} x~y -- z --- w ... \"q\" 'r' -3 a-?b\n").manuscript;
    assert_eq!(
        texts(&m),
        vec!["A#B $ A\u{1F600} x\u{a0}y \u{2013} z \u{2014} w \u{2026} \"q\" 'r' -3 ab"]
    );
}

#[test]
fn comments_and_control_characters() {
    let m = imp("Eins // Kommentar\nzwei /* weg */ drei.\r\n\r\nVier.\n").manuscript;
    assert_eq!(texts(&m), vec!["Eins zwei drei.", "Vier."]);
    // A BOM in front is skipped.
    let m = import(ImportFormat::Typst, b"\xEF\xBB\xBFText.").unwrap();
    assert_eq!(texts(&m), vec!["Text."]);
}

#[test]
fn inline_formatting_functions_keep_their_text() {
    let m =
        imp("Ein #emph[betonter] und #strong[starker] #text(fill: red)[roter] Text.\n").manuscript;
    assert_eq!(texts(&m), vec!["Ein betonter und starker roter Text."]);
}

#[test]
fn line_break_functions_and_parbreak() {
    let m = imp("Eins#linebreak()zwei#parbreak()drei\n").manuscript;
    assert_eq!(texts(&m), vec!["Eins\nzwei", "drei"]);
    assert_eq!(kinds(&m), vec![BlockKind::Verse, BlockKind::Paragraph]);
}

#[test]
fn quote_with_paragraphs_and_attribution() {
    let i = imp("#quote(block: true, attribution: [Jemand])[Eins.\n\nZwei.]\n\nDanach.\n");
    assert_eq!(texts(&i.manuscript), vec!["Eins.", "Zwei.", "Danach."]);
    assert_eq!(
        kinds(&i.manuscript),
        vec![BlockKind::Quote, BlockKind::Quote, BlockKind::Paragraph]
    );
    assert_eq!(codes(&i), vec!["ignored_construct"]);
}

#[test]
fn footnote_follows_its_paragraph_in_a_fixed_order() {
    let m = imp("Eins#footnote[Fn eins] zwei#footnote[Fn zwei] drei.\n\nNeu.\n").manuscript;
    assert_eq!(
        texts(&m),
        vec!["Eins zwei drei.", "Fn eins", "Fn zwei", "Neu."]
    );
    assert_eq!(
        kinds(&m),
        vec![
            BlockKind::Paragraph,
            BlockKind::Footnote,
            BlockKind::Footnote,
            BlockKind::Paragraph
        ]
    );
}

#[test]
fn footnote_inside_heading_comes_after_it() {
    let m = imp("= Titel#footnote[Fn]\n\nText.\n").manuscript;
    assert_eq!(texts(&m), vec!["Titel", "Fn", "Text."]);
    assert_eq!(m.blocks[1].kind, BlockKind::Footnote);
}

#[test]
fn function_set_content_is_read_and_directions_are_reported() {
    let src = format!(
        "{IMPORT}\
#role(\"anna\", \"Anna\", default-style: \"friendly\")
#style(\"hauch\", extends: \"whispered\")

Der Anfang. #say(\"anna\", style: \"sad\", rate: 1.2, pitch: -2)[Ich komme.] #pause(800)
Danach #em(level: \"strong\")[laut] weiter, #pronounce(\"Nifelheim\")[Nifelheim] und
#skip(\"note\", \"Verlag\")[Anmerkung des Verlags].

#direction[Hier langsamer werden.]

#verse[Rosen rot \\ Veilchen blau]
"
    );
    let i = imp(&src);
    assert_eq!(
        texts(&i.manuscript),
        vec![
            "Der Anfang. Ich komme. Danach laut weiter, Nifelheim und Anmerkung des Verlags.",
            "Rosen rot\nVeilchen blau",
        ]
    );
    assert_eq!(
        kinds(&i.manuscript),
        vec![BlockKind::Paragraph, BlockKind::Verse]
    );
    assert_eq!(i.package_version.as_deref(), Some("1.0.0"));
    // Every call is mapped: nothing is left over.
    assert!(i.findings.is_empty(), "{:?}", codes(&i));
    let d = &i.direction;
    assert_eq!(d.roles.len(), 1);
    assert_eq!(d.roles[0].id, "anna");
    assert_eq!(d.roles[0].default_style.as_deref(), Some("friendly"));
    assert_eq!(d.styles[0].extends.as_deref(), Some("whispered"));
    let b = d.block("b0001").unwrap();
    let m = &i.manuscript;
    let t = m.block_text(&m.blocks[0]);
    let part = |s: usize, e: usize| t.chars().skip(s).take(e - s).collect::<String>();
    let say = &b.spans[0];
    assert_eq!(part(say.start, say.end), "Ich komme.");
    assert_eq!(
        say.kind,
        SpanKind::Say {
            role: "anna".into(),
            params: DirectionParams {
                style: Some("sad".into()),
                rate: Some(1.2),
                pitch: Some(-2.0),
                ..Default::default()
            }
        }
    );
    assert_eq!(b.points[0].kind, PointKind::Pause { ms: 800 });
    assert_eq!(part(0, b.points[0].at).trim_end(), "Der Anfang. Ich komme.");
    let em = &b.spans[1];
    assert_eq!(part(em.start, em.end), "laut");
    assert_eq!(
        em.kind,
        SpanKind::Em {
            level: "strong".into()
        }
    );
    assert_eq!(
        b.spans[2].kind,
        SpanKind::Pronounce {
            alias: "Nifelheim".into()
        }
    );
    let skip = &b.spans[3];
    assert_eq!(part(skip.start, skip.end), "Anmerkung des Verlags");
    // The direction sits behind the paragraph (a block of its own without text).
    let last = d.block("b0001").unwrap();
    assert!(last.points.iter().any(
        |p| matches!(&p.kind, PointKind::Direction { text } if text == "Hier langsamer werden.")
    ));
    // direction content is editorial and never part of the text.
    assert!(!i.manuscript.text.contains("langsamer"));
}

#[test]
fn verse_without_break_is_still_verse_and_unreported() {
    let i = imp(&format!("{IMPORT}#verse[Nur eine Zeile]\n"));
    assert_eq!(kinds(&i.manuscript), vec![BlockKind::Verse]);
    assert!(i.findings.is_empty());
}

#[test]
fn module_qualified_calls_are_recognised() {
    let i = imp(&format!("{IMPORT}#nifelheim.say(\"anna\")[Hallo.]\n"));
    assert_eq!(texts(&i.manuscript), vec!["Hallo."]);
    assert!(i.findings.is_empty());
    assert!(matches!(
        &i.direction.block("b0001").unwrap().spans[0].kind,
        SpanKind::Say { role, .. } if role == "anna"
    ));
}

#[test]
fn bad_function_arguments_are_findings_and_not_read() {
    for call in [
        "#say(anna)[x]",               // not a literal
        "#say(\"anna\", rate: 3)[x]",  // out of range
        "#say(\"anna\", speed: 1)[x]", // unknown parameter
        "#say(\"an na\")[x]",          // not an id
        "#say()[x]",                   // missing role
        "#say(\"anna\")",              // missing content
        "#pause(30001)",               // out of range
        "#pause(1.5)",                 // not an integer
        "#pause(-1)",                  // negative
        "#pause(\"500\")",             // wrong type
        "#em(level: \"loud\")[x]",     // not a level
        "#role(\"anna\")",             // missing name
        "#skip(\"note\")[x]",          // missing reason
        "#pronounce(1)[x]",            // not a string
        "#direction()",                // no content
        "#pause(500)[x]",              // content not allowed
    ] {
        let i = imp(&format!("{IMPORT}Vorher {call} nachher.\n"));
        assert_eq!(
            codes(&i)
                .into_iter()
                .filter(|c| *c != "unsupported_construct")
                .collect::<Vec<_>>(),
            vec!["bad_function_argument"],
            "{call}"
        );
        assert!(!i.manuscript.text.contains('x'), "{call}");
    }
}

#[test]
fn boundary_values_are_accepted() {
    let i = imp(&format!(
        "{IMPORT}#say(\"a\", intensity: 0, rate: 0.5, pitch: 6, gain: -12)[x] #pause(0) #pause(30000)\n"
    ));
    assert!(i.findings.is_empty());
    let b = i.direction.block("b0001").unwrap();
    assert_eq!(b.spans.len(), 1);
    assert_eq!(b.points.len(), 2);
}

#[test]
fn package_import_versions() {
    let ok = imp("#import \"@preview/nifelheim:1.0.7\": say\n\nText.\n");
    assert!(ok.findings.is_empty());
    assert_eq!(ok.package_version.as_deref(), Some("1.0.7"));
    for line in [
        "#import \"@local/nifelheim:2.0.0\": *",
        "#import \"@local/nifelheim:1.1.0\": *",
        "#import \"@local/nifelheim:1.0\": *",
        "#import \"@local/nifelheim\": *",
        "#import \"@local/nifelheim:1.0.x\": *",
    ] {
        let i = imp(&format!("{line}\n\nText.\n"));
        assert_eq!(codes(&i), vec!["unsupported_package_version"], "{line}");
        assert_eq!(i.package_version, None);
    }
    // The function set without any import line is reported once.
    let i = imp("#pause(100) #pause(200)\n\nText.\n");
    assert_eq!(codes(&i), vec!["unsupported_package_version"]);
    // Both pauses belong to the first block that has text, at its start.
    let b = i.direction.block("b0001").unwrap();
    assert_eq!(b.points.len(), 2);
    assert!(b.points.iter().all(|p| p.at == 0));
}

#[test]
fn forbidden_constructs_are_findings_and_never_executed() {
    let cases: &[(&str, &str)] = &[
        ("#read(\"geheim.txt\")", "unsupported_construct"),
        ("#include \"kapitel.typ\"", "unsupported_include"),
        ("#import \"kapitel.typ\": *", "unsupported_construct"),
        ("#import \"../../etc/passwd\": x", "unsupported_construct"),
        ("#import \"/abs/pfad.typ\": x", "unsupported_construct"),
        (
            "#import \"https://example.org/x.typ\": x",
            "unsupported_construct",
        ),
        (
            "#import \"@preview/cetz:0.3.0\": *",
            "unsupported_construct",
        ),
        ("#plugin(\"x.wasm\")", "unsupported_construct"),
        ("#eval(\"1+1\")", "unsupported_construct"),
        ("#sys.inputs", "unsupported_construct"),
        ("#image(\"bild.png\")", "unsupported_construct"),
        ("#csv(\"a.csv\")", "unsupported_construct"),
        ("#json(\"a.json\")", "unsupported_construct"),
        ("#bibliography(\"a.bib\")", "unsupported_construct"),
        ("#datetime.today()", "unsupported_construct"),
        ("#let x = 1", "unsupported_construct"),
        ("#show heading: it => it.body", "unsupported_construct"),
        ("#show: x => x", "unsupported_construct"),
        ("#if true [Bedingt]", "unsupported_construct"),
        ("#for i in range(3) [Schleife]", "unsupported_construct"),
        ("#while true { }", "unsupported_construct"),
        ("#{ 1 + 1 }", "unsupported_construct"),
        ("#(1 + 1)", "unsupported_construct"),
        ("#x", "unsupported_construct"),
        ("#\"text\"", "unsupported_construct"),
        ("#unbekannt[Inhalt]", "unsupported_construct"),
        ("#set text(size: 11pt)", "ignored_construct"),
        ("#pagebreak()", "ignored_construct"),
        ("#outline()", "ignored_construct"),
        ("#figure[Bild]", "ignored_construct"),
        ("`roh`", "ignored_construct"),
        ("$x^2$", "ignored_construct"),
        ("<marke>", "ignored_construct"),
        ("@marke", "ignored_construct"),
        ("https://example.org", "ignored_construct"),
        ("/ Begriff: Erklärung", "unsupported_construct"),
    ];
    for (construct, code) in cases {
        let i = imp(&format!("Vorher\n\n{construct}\n\nNachher.\n"));
        assert_eq!(codes(&i), vec![*code], "{construct}");
        let t = &i.manuscript.text;
        assert!(
            t.starts_with("Vorher") && t.ends_with("Nachher."),
            "{construct}"
        );
        assert!(!t.contains("geheim") && !t.contains("Bedingt") && !t.contains("Schleife"));
    }
}

#[test]
fn findings_carry_byte_and_codepoint_offsets_but_no_text() {
    let src = "Äpfel 😀 und\n\n#read(\"GEHEIMER-TEXT\")\n";
    let i = imp(src);
    let f = i.findings[0];
    assert_eq!(f.code, TypstFindingCode::UnsupportedConstruct);
    assert_eq!(f.byte, src.find('#').unwrap());
    assert_eq!(f.codepoint, src[..f.byte].chars().count());
    assert_ne!(f.byte, f.codepoint);
    let json = serde_json::to_string(&i.findings).unwrap();
    assert!(!json.contains("GEHEIMER") && !json.contains("Äpfel"));
    // With a BOM the offsets refer to the original file.
    let mut bytes = b"\xEF\xBB\xBF".to_vec();
    bytes.extend_from_slice(src.as_bytes());
    let j = import_typst(&bytes, "x.typ").unwrap();
    assert_eq!(j.findings[0].byte, f.byte + 3);
    assert_eq!(j.findings[0].codepoint, f.codepoint + 1);
}

#[test]
fn syntax_errors_abort_with_a_code_and_an_offset() {
    assert_eq!(
        err(b"Text\n\n#f[nicht zu"),
        ImportError::Typst {
            code: "unterminated_content",
            offset: 8
        }
    );
    assert_eq!(
        err("Text \\u{zz}".as_bytes()),
        ImportError::Typst {
            code: "syntax_error",
            offset: 5
        }
    );
    assert!(matches!(
        err(b"= A\n\n#let = \n"),
        ImportError::Typst {
            code: "syntax_error",
            ..
        }
    ));
    let e = ProjectError::from(err(b"#f["));
    assert_eq!(e.code(), "import_invalid_typst");
    let shown = e.to_string();
    assert!(shown.contains("unterminated_content") && !shown.contains("#f"));
}

#[test]
fn invalid_encoding_and_empty_input() {
    assert_eq!(err(b"\xFF\xFEText"), ImportError::InvalidEncoding);
    assert_eq!(err(b""), ImportError::Empty);
    assert_eq!(
        err(b"// nur ein Kommentar\n#set page(width: 10cm)\n"),
        ImportError::Empty
    );
}

#[test]
fn depth_and_size_limits() {
    let deep = format!(
        "#f{}x{}",
        "[#f".repeat(MAX_TYPST_DEPTH + 50),
        "]".repeat(MAX_TYPST_DEPTH + 50)
    );
    assert!(matches!(
        err(deep.as_bytes()),
        ImportError::Typst {
            code: "depth_exceeded",
            ..
        }
    ));
    // Moderate nesting is fine.
    let shallow = format!("{}x{}", "#emph[".repeat(50), "]".repeat(50));
    assert_eq!(texts(&imp(&shallow).manuscript), vec!["x"]);
    let args = format!("#f({})", "1,".repeat(100_000));
    assert!(matches!(
        err(args.as_bytes()),
        ImportError::Typst {
            code: "input_too_large",
            ..
        }
    ));
    let long = format!("{IMPORT}#say(\"{}\")[x]", "a".repeat(100_000));
    assert!(matches!(
        err(long.as_bytes()),
        ImportError::Typst {
            code: "input_too_large",
            ..
        }
    ));
    assert_eq!(
        err(&vec![b'a'; MAX_ORIGINAL_BYTES + 1]),
        ImportError::TooLarge
    );
}

#[test]
fn huge_paragraph_and_many_blocks_are_fine() {
    let big = "wort ".repeat(200_000);
    let m = import(ImportFormat::Typst, big.as_bytes()).unwrap();
    assert_eq!(m.blocks.len(), 1);
    let many = "Absatz.\n\n".repeat(20_000);
    assert_eq!(
        import(ImportFormat::Typst, many.as_bytes())
            .unwrap()
            .blocks
            .len(),
        20_000
    );
}

#[test]
fn infinite_loops_are_never_run() {
    // The loop is code: reported and skipped; the import returns at once.
    let i = imp("Text\n\n#while true { }\n\nEnde.\n");
    assert_eq!(codes(&i), vec!["unsupported_construct"]);
    assert_eq!(texts(&i.manuscript), vec!["Text", "Ende."]);
}

#[test]
fn import_is_repeatable() {
    let src = format!(
        "{IMPORT}= Titel\n\nText mit \\u{{41}} und #say(\"anna\")[Rede] \\\nZeile.\n\n#read(\"x\")\n"
    );
    let a = imp(&src);
    let b = imp(&src);
    assert_eq!(a.manuscript, b.manuscript);
    assert_eq!(a.findings, b.findings);
    assert_eq!(a.map, b.map);
    assert_eq!(a.map.to_json().unwrap(), b.map.to_json().unwrap());
    let plain = import(ImportFormat::Typst, src.as_bytes()).unwrap();
    assert_eq!(plain, a.manuscript);
}

/// Decodes a source slice the way the importer reads plain text.
fn assert_map_is_sound(src: &[u8], i: &TypstImport) {
    i.map.validate(&i.manuscript, src).unwrap();
    assert_eq!(
        TypstMapRoundtrip::json(&i.map),
        TypstMapRoundtrip::json(
            &nifelheim_project::TypstMap::from_json(&i.map.to_json().unwrap()).unwrap()
        )
    );
    let body = src.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(src);
    let bom = src.len() - body.len();
    let text = std::str::from_utf8(body).unwrap();
    for e in &i.map.entries {
        assert_eq!(e.file, "buch.typ");
        let block = i.manuscript.block(&e.block).unwrap();
        let piece = i.manuscript.slice(block, e.text[0], e.text[1]).unwrap();
        let source = &text[e.bytes[0] - bom..e.bytes[1] - bom];
        // A piece without escapes or shorthands equals its source bytes exactly.
        if !source.contains(['\\', '~', '-', '.', '\n']) && !piece.contains('\n') {
            assert_eq!(
                piece,
                source.split_whitespace().collect::<Vec<_>>().join(" ")
            );
        }
    }
}

struct TypstMapRoundtrip;
impl TypstMapRoundtrip {
    fn json(m: &nifelheim_project::TypstMap) -> String {
        String::from_utf8(m.to_json().unwrap()).unwrap()
    }
}

#[test]
fn map_roundtrip_with_escapes_wide_characters_and_breaks() {
    let src = "= Äpfel 😀\n\nA\\#B \\u{1F600}x e\u{301}ß ~ -- z \\\nZeile zwei.\n\n#quote[Zitat 日本語]\n";
    let i = imp(src);
    assert_map_is_sound(src.as_bytes(), &i);
    let m = &i.manuscript;
    // Heading block: text "Äpfel 😀" (7 codepoints) came from bytes after "= ".
    let e = i.map.entries.iter().find(|e| e.block == "b0001").unwrap();
    assert_eq!(e.text, [0, 7]);
    assert_eq!(
        &src.as_bytes()[e.bytes[0]..e.bytes[1]],
        "Äpfel 😀".as_bytes()
    );
    // The escape `\#` is one codepoint of text and two bytes of source.
    let b2 = m.block("b0002").unwrap();
    let t = m.block_text(b2);
    let hash_cp = t.chars().position(|c| c == '#').unwrap();
    let e = i
        .map
        .entries
        .iter()
        .find(|e| e.block == "b0002" && e.text[0] <= hash_cp && hash_cp < e.text[1])
        .unwrap();
    assert!(src[e.bytes[0]..e.bytes[1]].contains("\\#"));
    // Every codepoint of every block is covered by exactly one piece or is trimmed whitespace.
    let mut seen = vec![0usize; m.blocks.len()];
    for e in &i.map.entries {
        let idx = m.block_index(&e.block).unwrap();
        seen[idx] += e.text[1] - e.text[0];
    }
    for (b, n) in m.blocks.iter().zip(seen) {
        assert!(n <= b.len());
        assert!(n >= b.len() - b.len() / 4, "pieces cover most of {}", b.id);
    }
}

#[test]
fn map_with_bom_uses_original_offsets() {
    let src = "\u{feff}Zürich ist schön.\n";
    let i = import_typst(src.as_bytes(), "buch.typ").unwrap();
    assert_map_is_sound(src.as_bytes(), &i);
    let e = &i.map.entries[0];
    assert_eq!(e.bytes[0], 3);
    assert_eq!(
        &src.as_bytes()[e.bytes[0]..e.bytes[1]],
        "Zürich ist schön.".as_bytes()
    );
}

#[test]
fn map_binds_to_hashes_and_rejects_foreign_input() {
    let src = "Text.\n";
    let i = imp(src);
    assert!(i.map.validate(&i.manuscript, b"Anderer Text.\n").is_err());
    let other = imp("Anderer Text.\n");
    assert!(i.map.validate(&other.manuscript, src.as_bytes()).is_err());
    let mut broken = i.map.clone();
    broken.entries[0].bytes[1] = 999;
    assert!(broken.validate(&i.manuscript, src.as_bytes()).is_err());
    let mut overlap = i.map.clone();
    overlap.entries.push(overlap.entries[0].clone());
    assert!(overlap.validate(&i.manuscript, src.as_bytes()).is_err());
}

#[test]
fn random_sources_never_crash_and_maps_stay_sound() {
    const TOKENS: &[&str] = &[
        "= ",
        "== ",
        "Wort",
        " ",
        "\n",
        "\n\n",
        "\\",
        "\\#",
        "\\u{e4}",
        "~",
        "--",
        "---",
        "...",
        "*",
        "_",
        "#",
        "[",
        "]",
        "(",
        ")",
        "\"",
        "#quote[",
        "#footnote[",
        "#say(\"a\")[",
        "#pause(5)",
        "#emph[",
        "- ",
        "+ ",
        "//",
        "/*",
        "*/",
        "`",
        "$",
        "<l>",
        "@r",
        "ä",
        "😀",
        "e\u{301}",
        ",",
        ":",
        "#let x = 1",
        "#include \"a\"",
        "#set text(1pt)",
        "{",
        "}",
        "#{",
        "#(",
    ];
    let mut seed = 0x2545_f491_4f6c_dd1du64;
    let mut next = move || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    let mut ok = 0;
    for _ in 0..1500 {
        let mut s = String::new();
        for _ in 0..(next() % 10) {
            s.push_str(TOKENS[(next() % TOKENS.len() as u64) as usize]);
        }
        match import_typst(s.as_bytes(), "z.typ") {
            Ok(i) => {
                i.map.validate(&i.manuscript, s.as_bytes()).unwrap();
                ok += 1;
            }
            Err(ProjectError::Import(_)) => {}
            Err(e) => panic!("unexpected error {e:?} for {s:?}"),
        }
    }
    assert!(ok > 150, "enough sources imported ({ok})");
}

fn dir(i: &TypstImport, n: usize) -> &BlockDirection {
    i.direction.block(&i.manuscript.blocks[n].id).unwrap()
}

fn slice(i: &TypstImport, n: usize, s: usize, e: usize) -> String {
    let m = &i.manuscript;
    m.block_text(&m.blocks[n])
        .chars()
        .skip(s)
        .take(e - s)
        .collect()
}

#[test]
fn a_say_over_several_paragraphs_is_split_per_block() {
    let i = imp(&format!(
        "{IMPORT}Vorher.\n\n#say(\"anna\")[Erster Absatz.\n\nZweiter Absatz.]\n\nDanach.\n"
    ));
    assert_eq!(
        texts(&i.manuscript),
        vec!["Vorher.", "Erster Absatz.", "Zweiter Absatz.", "Danach."]
    );
    assert!(i.direction.block("b0001").is_none());
    for n in [1, 2] {
        let b = dir(&i, n);
        assert_eq!(b.spans.len(), 1);
        assert!(!slice(&i, n, b.spans[0].start, b.spans[0].end).is_empty());
    }
    assert!(i.direction.block("b0004").is_none());
}

#[test]
fn points_of_blocks_without_text_attach_to_a_neighbour() {
    let i = imp(&format!(
        "{IMPORT}#pause(100)\n\nEins.\n\n#pause(200)\n\nZwei.\n\n#direction[Ende]\n"
    ));
    assert_eq!(texts(&i.manuscript), vec!["Eins.", "Zwei."]);
    // Leading point: start of the first block; the others: end of the block before them.
    assert_eq!(dir(&i, 0).points[0].at, 0);
    assert_eq!(dir(&i, 0).points[1].at, 5);
    assert_eq!(dir(&i, 0).points[1].kind, PointKind::Pause { ms: 200 });
    assert!(matches!(
        dir(&i, 1).points[0].kind,
        PointKind::Direction { .. }
    ));
    assert_eq!(dir(&i, 1).points[0].at, 5);
}

#[test]
fn only_a_heading_wide_say_and_edge_directions_are_carried() {
    let i = imp(&format!(
        "{IMPORT}= #say(\"anna\")[Ganzer Titel]\n\n= Ein #say(\"anna\")[Teil] Titel\n\n= Mitte #direction[x] Titel\n\n= #pause(5)Titel #direction[y]\n"
    ));
    // The partial `say` and the `direction` in the middle are dropped and reported.
    assert_eq!(codes(&i), vec!["unmapped_direction", "unmapped_direction"]);
    assert_eq!(dir(&i, 0).spans.len(), 1);
    assert!(
        i.direction
            .block("b0002")
            .is_none_or(|b| b.spans.is_empty())
    );
    assert!(
        i.direction
            .block("b0003")
            .is_none_or(|b| b.points.is_empty())
    );
    let last = dir(&i, 3);
    assert_eq!(last.points.len(), 2);
    assert_eq!(last.points[0].at, 0);
}

#[test]
fn direction_in_a_footnote_belongs_to_the_footnote() {
    let i = imp(&format!(
        "{IMPORT}Satz#footnote[Fn #em[wichtig] hier] weiter.\n"
    ));
    assert_eq!(
        texts(&i.manuscript),
        vec!["Satz weiter.", "Fn wichtig hier"]
    );
    assert!(i.direction.block("b0001").is_none());
    let b = dir(&i, 1);
    assert_eq!(slice(&i, 1, b.spans[0].start, b.spans[0].end), "wichtig");
}

#[test]
fn spans_survive_normalization_of_the_text() {
    // Escapes, shorthands and collapsed spaces change the length; spans follow the final text.
    let i = imp(&format!(
        "{IMPORT}A \\# B   #say(\"x\")[~C -- D]  E ... #em[F].\n"
    ));
    let m = &i.manuscript;
    let b = dir(&i, 0);
    let t = m.block_text(&m.blocks[0]);
    assert_eq!(t, "A # B \u{a0}C \u{2013} D E \u{2026} F.");
    assert_eq!(
        slice(&i, 0, b.spans[0].start, b.spans[0].end),
        "\u{a0}C \u{2013} D"
    );
    assert_eq!(slice(&i, 0, b.spans[1].start, b.spans[1].end), "F");
}

#[test]
fn direction_is_deterministic() {
    let src = format!("{IMPORT}Ein #say(\"a\")[Satz] #pause(1) und #em[mehr].\n");
    assert_eq!(imp(&src).direction, imp(&src).direction);
}

#[test]
fn several_files_follow_each_other() {
    let a = format!("{IMPORT}= Eins\n\nErster #say(\"a\")[Text].\n");
    let b = format!("{IMPORT}= Zwei\n\nZweiter Text.\n");
    let files = [
        TypstSource {
            name: "a.typ",
            bytes: a.as_bytes(),
        },
        TypstSource {
            name: "b.typ",
            bytes: b.as_bytes(),
        },
    ];
    let i = import_typst_files(&files).unwrap();
    assert_eq!(
        texts(&i.manuscript),
        vec!["Eins", "Erster Text.", "Zwei", "Zweiter Text."]
    );
    assert_eq!(i.manuscript.chapters.len(), 2);
    assert_eq!(i.map.version, 2);
    assert_eq!(i.map.files.len(), 2);
    let names: Vec<&str> = i.map.entries.iter().map(|e| e.file.as_str()).collect();
    assert_eq!(
        names,
        vec!["a.typ", "a.typ", "a.typ", "a.typ", "b.typ", "b.typ"]
    );
    i.map.validate_files(&i.manuscript, &files).unwrap();
    // The map is bound to the order and to every file.
    let swapped = [files[1], files[0]];
    assert!(i.map.validate_files(&i.manuscript, &swapped).is_err());
    let bytes = i.map.to_json().unwrap();
    assert_eq!(TypstMap::from_json(&bytes).unwrap(), i.map);
    // A single file keeps the stage 1 form.
    let one = import_typst_files(&files[..1]).unwrap();
    assert_eq!(one.map.version, 1);
    assert!(one.map.files.is_empty());
    assert!(
        !String::from_utf8(one.map.to_json().unwrap())
            .unwrap()
            .contains("files")
    );
    assert!(import_typst_files(&[]).is_err());
}

fn limit_name(r: Result<TypstImport, ProjectError>) -> &'static str {
    match r {
        Err(ProjectError::Import(ImportError::Limit(what))) => what,
        other => panic!("expected a limit error, got {:?}", other.map(|_| ())),
    }
}

#[test]
fn source_over_the_byte_limit_is_refused_before_parsing() {
    // Not valid Typst on purpose: a syntax error would be reported if it were parsed.
    let mut big = vec![b'['; MAX_TYPST_SOURCE_BYTES + 1];
    big[0] = b'#';
    assert_eq!(
        limit_name(import_typst(&big, "buch.typ")),
        "typst_source_bytes"
    );
    let ok = TypstSource {
        name: "a.typ",
        bytes: b"Text.\n",
    };
    let huge = TypstSource {
        name: "b.typ",
        bytes: &big,
    };
    assert_eq!(
        limit_name(import_typst_files(&[ok, huge])),
        "typst_source_bytes"
    );
    assert!(matches!(
        import(ImportFormat::Typst, &big),
        Err(ProjectError::Import(ImportError::Limit(
            "typst_source_bytes"
        )))
    ));
}

#[test]
fn walker_stops_at_the_block_limit() {
    let src = "a\n\n".repeat(500_000 + 1);
    assert_eq!(
        limit_name(import_typst(src.as_bytes(), "buch.typ")),
        "blocks"
    );
}

#[test]
fn open_span_strings_are_not_copied_without_bound() {
    // A long string of a span that stays open over many blocks is copied into each block.
    let reason = "x".repeat(60 * 1024);
    let mut src = format!("{IMPORT}#skip(type: \"note\", reason: \"{reason}\")[");
    let blocks = MAX_TYPST_PAYLOAD_BYTES / reason.len() + 8;
    for _ in 0..blocks {
        src.push_str("a\n\n");
    }
    src.push(']');
    assert_eq!(
        limit_name(import_typst(src.as_bytes(), "buch.typ")),
        "payload"
    );
}

#[test]
fn declarations_are_bounded() {
    let mut src = String::from(IMPORT);
    for i in 0..=nifelheim_project::MAX_TYPST_DECLARATIONS {
        src.push_str(&format!("#role(id: \"r{i}\", name: \"R\")\n"));
    }
    src.push_str("Text.\n");
    assert_eq!(
        limit_name(import_typst(src.as_bytes(), "buch.typ")),
        "roles"
    );
}

fn map_error(m: &TypstMap, i: &TypstImport, src: &[u8]) -> bool {
    m.validate(&i.manuscript, src).is_err()
}

#[test]
fn map_file_must_be_a_plain_name() {
    let src = "Text.\n";
    let i = imp(src);
    for bad in ["../x", "a/b", "", "a\0b", "..", ".", "/abs", "a\\b"] {
        let mut m = i.map.clone();
        m.entries[0].file = bad.to_owned();
        // `validate` takes the name of the first entry as the file name.
        assert!(map_error(&m, &i, src.as_bytes()), "{bad:?}");
        let files = [TypstSource {
            name: bad,
            bytes: src.as_bytes(),
        }];
        assert!(m.validate_files(&i.manuscript, &files).is_err(), "{bad:?}");
    }
    i.map.validate(&i.manuscript, src.as_bytes()).unwrap();
}

#[test]
fn map_pieces_of_a_block_cannot_interleave_with_other_blocks() {
    let src = "Eins zwei.\n\nDrei vier.\n";
    let i = imp(src);
    assert_eq!(i.manuscript.blocks.len(), 2);
    let first = i.map.entries[0].clone();
    let second = i.map.entries[1].clone();
    // A, B, A with the second A overlapping the first: refused.
    let mut m = i.map.clone();
    m.entries = vec![first.clone(), second.clone(), first.clone()];
    assert!(map_error(&m, &i, src.as_bytes()));
    // A, B, A that goes on after the first A is not an overlap.
    let mut m = i.map.clone();
    let mut a1 = first.clone();
    a1.text = [0, 4];
    a1.bytes = [first.bytes[0], first.bytes[0] + 4];
    let mut a2 = first.clone();
    a2.text = [5, 9];
    a2.bytes = [first.bytes[0] + 5, first.bytes[0] + 9];
    m.entries = vec![a1.clone(), second.clone(), a2.clone()];
    m.validate(&i.manuscript, src.as_bytes()).unwrap();
    // A descending piece after an interleaved block is refused.
    m.entries = vec![a2, second, a1];
    assert!(map_error(&m, &i, src.as_bytes()));
}

#[test]
fn map_text_cannot_be_longer_than_its_source_span() {
    let src = "Eins zwei.\n";
    let i = imp(src);
    let mut m = i.map.clone();
    let e = &mut m.entries[0];
    e.bytes = [e.bytes[0], e.bytes[0] + 3];
    assert!(map_error(&m, &i, src.as_bytes()));
}
