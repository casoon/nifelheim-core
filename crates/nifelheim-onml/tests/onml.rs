//! Fixture, roundtrip, security and limit tests for ONML 1.0 (VAML-01/02/04, VTEST-01).

use std::{fs, path::PathBuf};

use nifelheim_onml::{
    Block, Document, ErrorCode, Inline, LegacyKind, analyze, parse, parse_bytes, resolve_document,
    to_ssml, write,
};

fn dir(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name)
}

fn read(kind: &str, name: &str) -> String {
    fs::read_to_string(dir(kind).join(name)).unwrap()
}

fn valid_files() -> Vec<String> {
    let mut v: Vec<_> = fs::read_dir(dir("valid"))
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    v.sort();
    v
}

fn codes(input: &str) -> Vec<(&'static str, u32, u32)> {
    let (_, d) = analyze(input);
    d.iter()
        .map(|x| (x.code.as_str(), x.line, x.column))
        .collect()
}

fn doc(name: &str) -> Document {
    parse(&read("valid", name)).unwrap_or_else(|d| panic!("{name}: {d:?}"))
}

fn say_text(d: &Document, id: &str) -> String {
    fn find<'a>(blocks: &'a [Block], id: &str) -> Option<&'a Vec<Inline>> {
        for b in blocks {
            match b {
                Block::Say(s) if s.id == id => return Some(&s.content),
                Block::Scene(s) => {
                    if let Some(c) = find(&s.blocks, id) {
                        return Some(c);
                    }
                }
                _ => {}
            }
        }
        None
    }
    let content = d.chapters.iter().find_map(|c| find(&c.blocks, id)).unwrap();
    nifelheim_onml::plain_text(content)
}

// --- positive fixtures ---------------------------------------------------------------------

#[test]
fn all_valid_fixtures_parse_and_roundtrip() {
    let files = valid_files();
    assert!(files.len() >= 3);
    for f in files {
        let first = doc(&f);
        let written = write(&first);
        let second = parse(&written).unwrap_or_else(|d| panic!("{f}: reparse failed: {d:?}"));
        assert_eq!(first, second, "{f}: AST differs after roundtrip");
        assert_eq!(written, write(&second), "{f}: writer is not deterministic");
    }
}

#[test]
fn spec_example_keeps_text_order_and_silent_elements() {
    let d = doc("beispiel.onml");
    assert_eq!(d.lang, "de-DE");
    assert_eq!(d.roles.len(), 3);
    let ch = &d.chapters[0];
    assert!(
        matches!(ch.blocks[0], Block::Skip(ref s) if s.kind == "toc" && s.text.starts_with("Inhalt"))
    );
    assert!(matches!(ch.blocks[1], Block::Heading(ref h) if h.speak));
    assert!(matches!(ch.blocks[2], Block::Pause(ref p) if p.ms == 1800));
    let Block::Scene(scene) = &ch.blocks[3] else {
        panic!("scene expected")
    };
    assert!(matches!(scene.blocks[0], Block::Direction(_)));
    assert_eq!(
        say_text(&d, "s03"),
        "Was ist Erkenntnis, wenn sie uns nicht näher zu uns selbst führt?"
    );
    let again = parse(&write(&d)).unwrap();
    assert_eq!(say_text(&again, "s05"), "Ich suche mehr als bloße Worte!");
    assert!(write(&d).contains("<em level=\"strong\">mehr</em>"));
}

#[test]
fn extended_fixtures_keep_their_features() {
    let styles = doc("styles_extends.onml");
    assert_eq!(styles.styles.len(), 3);
    assert_eq!(styles.styles[1].extends.as_deref(), Some("calm"));
    let segs = resolve_document(&styles);
    let s02 = segs
        .iter()
        .find(|s| s.id == "s02")
        .unwrap()
        .resolved
        .clone();
    assert_eq!(
        (
            s02.style.as_str(),
            s02.intensity,
            s02.rate,
            s02.pitch,
            s02.gain
        ),
        ("dry", 1.0, 1.25, 2.5, -3.0)
    );
    // Order: chapter style < scene style < role default style < segment style.
    let s01 = segs
        .iter()
        .find(|s| s.id == "s01")
        .unwrap()
        .resolved
        .clone();
    assert_eq!(s01.style, "calm"); // role narrator default-style beats scene style
    let s04 = segs
        .iter()
        .find(|s| s.id == "s04")
        .unwrap()
        .resolved
        .clone();
    assert_eq!(
        (s04.style.as_str(), s04.gain, s04.rate),
        ("whispered", -12.0, 2.0)
    );

    let inline = doc("inline_markup.onml");
    let out = write(&inline);
    for needle in [
        "<pronounce as=\"Ibuprofen\">C13H18O2</pronounce>",
        "<pause ms=\"500\"/>",
        "<em level=\"reduced\">",
        "<em level=\"none\">",
        "<heading id=\"h01\" speak=\"false\" src=\"b0002\">",
        "<skip id=\"t01\" type=\"toc\" reason=\"navigation\" src=\"b0001\">Inhalt: Kapitel Eins</skip>",
        "<direction id=\"d01\" src=\"b0003\">Der Vorhang hebt sich &lt;langsam&gt;.</direction>",
        "Fünf &lt; sechs &amp; sieben AB.",
    ] {
        assert!(out.contains(needle), "missing {needle}\n{out}");
    }
    assert!(!out.contains("Kommentare"), "comments are dropped");
    // Verse keeps its line structure (including the stanza break) and trims line edges.
    assert!(out.contains("<verse>Ein Reim auf Zeit,\nein zweiter auf Leid,\n\n<em level=\"strong\">und</em> der dritte auf Streit.</verse>"), "{out}");
}

#[test]
fn heading_speak_false_is_not_resolved_as_spoken() {
    let d = doc("inline_markup.onml");
    let ids: Vec<_> = resolve_document(&d).into_iter().map(|s| s.id).collect();
    assert!(ids.contains(&"h02".to_owned()));
    assert!(!ids.contains(&"h01".to_owned()));
    assert!(!ids.contains(&"t01".to_owned()));
    assert!(!ids.contains(&"d01".to_owned()));
}

// --- negative and security fixtures --------------------------------------------------------

/// (file, code of the first finding, line). The first finding is the one a user fixes first.
const INVALID: &[(&str, &str, u32)] = &[
    ("billion_laughs.onml", "dtd_forbidden", 2),
    ("control_char.onml", "invalid_char", 9),
    ("control_char_attr.onml", "invalid_char", 9),
    (
        "declaration_not_first.onml",
        "processing_instruction_forbidden",
        2,
    ),
    ("dtd_external.onml", "dtd_forbidden", 2),
    ("dtd_internal.onml", "dtd_forbidden", 2),
    ("duplicate_attribute.onml", "duplicate_attribute", 9),
    ("duplicate_id.onml", "duplicate_id", 10),
    ("duplicate_id_role_vs_chapter.onml", "duplicate_id", 8),
    ("empty_document.onml", "empty_document", 2),
    ("empty_pronounce_alias.onml", "empty_content", 9),
    ("empty_say.onml", "empty_content", 9),
    ("encoding_latin1.onml", "unsupported_encoding", 1),
    ("entity_in_attribute.onml", "entity_forbidden", 9),
    ("entity_invalid_char_ref.onml", "entity_forbidden", 9),
    ("entity_undeclared.onml", "entity_forbidden", 9),
    ("invalid_em_level.onml", "invalid_value", 9),
    ("invalid_id.onml", "invalid_id", 9),
    ("invalid_id_non_ascii.onml", "invalid_id", 9),
    ("invalid_lang.onml", "invalid_value", 2),
    ("invalid_number.onml", "invalid_value", 9),
    ("invalid_number_exponent.onml", "invalid_value", 9),
    ("invalid_pause_fraction.onml", "invalid_value", 9),
    ("invalid_speak.onml", "invalid_value", 9),
    ("missing_attribute_id.onml", "missing_attribute", 9),
    ("missing_attribute_pause_ms.onml", "missing_attribute", 9),
    ("missing_attribute_role.onml", "missing_attribute", 9),
    ("missing_meta_title.onml", "missing_element", 3),
    ("missing_narrator.onml", "missing_narrator_role", 2),
    ("missing_roles.onml", "missing_element", 2),
    ("namespace_missing.onml", "wrong_namespace", 2),
    ("namespace_next_major.onml", "unsupported_version", 2),
    ("namespace_old_name.onml", "wrong_namespace", 2),
    ("nested_scene.onml", "nested_scene", 10),
    (
        "processing_instruction.onml",
        "processing_instruction_forbidden",
        2,
    ),
    (
        "processing_instruction_inline.onml",
        "processing_instruction_forbidden",
        9,
    ),
    ("range_gain.onml", "out_of_range", 9),
    ("range_inline_pause.onml", "out_of_range", 9),
    ("range_intensity.onml", "out_of_range", 9),
    ("range_pause_high.onml", "out_of_range", 9),
    ("range_pause_negative.onml", "out_of_range", 9),
    ("range_pitch.onml", "out_of_range", 9),
    ("range_rate_high.onml", "out_of_range", 9),
    ("range_rate_low.onml", "out_of_range", 9),
    ("reserved_style_id.onml", "reserved_style_id", 8),
    ("style_cycle.onml", "style_cycle", 8),
    ("style_self_cycle.onml", "style_cycle", 8),
    ("trailing_content.onml", "xml_syntax", 13),
    ("trailing_text.onml", "unexpected_text", 12),
    ("unexpected_element.onml", "unexpected_element", 9),
    ("unexpected_element_in_say.onml", "unexpected_element", 9),
    ("unexpected_text_in_chapter.onml", "unexpected_text", 8),
    ("unexpected_verse_in_em.onml", "unexpected_element", 9),
    ("unknown_attribute.onml", "unknown_attribute", 9),
    ("unknown_extends.onml", "unknown_style", 8),
    ("unknown_heading_role.onml", "unknown_role", 9),
    ("unknown_role.onml", "unknown_role", 9),
    ("unknown_role_default_style.onml", "unknown_style", 5),
    ("unknown_scene_style.onml", "unknown_style", 9),
    ("unknown_style.onml", "unknown_style", 9),
    ("version_garbled.onml", "invalid_value", 2),
    ("version_missing.onml", "missing_attribute", 2),
    ("version_unknown_1_1.onml", "unsupported_version", 2),
    ("version_unknown_2_0.onml", "unsupported_version", 2),
    ("wrong_order.onml", "unexpected_element", 4),
    ("wrong_root.onml", "wrong_root", 2),
    ("xinclude_element.onml", "xinclude_forbidden", 9),
    ("xinclude_prefix_on_root.onml", "xinclude_forbidden", 2),
    ("xinclude_undeclared_prefix.onml", "xinclude_forbidden", 9),
    ("xml_mismatched.onml", "xml_syntax", 9),
    ("xml_not_xml.onml", "unexpected_text", 1),
    ("xml_unclosed.onml", "xml_syntax", 12),
    ("xxe_file.onml", "dtd_forbidden", 2),
    ("xxe_parameter_entity.onml", "dtd_forbidden", 2),
];

#[test]
fn every_invalid_fixture_is_rejected_deterministically() {
    for (file, code, line) in INVALID {
        let input = read("invalid", file);
        let first = codes(&input);
        assert_eq!(first, codes(&input), "{file}: not deterministic");
        let got = first.first().unwrap_or_else(|| panic!("{file}: accepted"));
        assert_eq!((got.0, got.1), (*code, *line), "{file}: {first:?}");
        assert!(parse(&input).is_err(), "{file}");
    }
}

#[test]
fn invalid_fixtures_are_all_listed() {
    let mut on_disk: Vec<_> = fs::read_dir(dir("invalid"))
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    on_disk.sort();
    let mut listed: Vec<_> = INVALID.iter().map(|(f, ..)| (*f).to_owned()).collect();
    listed.sort();
    listed.dedup();
    assert_eq!(on_disk, listed);
}

#[test]
fn style_cycle_reports_every_member_and_nothing_else() {
    let c = codes(&read("invalid", "style_cycle.onml"));
    assert_eq!(c.iter().filter(|x| x.0 == "style_cycle").count(), 3);
    assert_eq!(c.len(), 3);
}

#[test]
fn diagnostics_never_echo_user_text() {
    // Secret-looking payloads in every kind of position must not appear in any output.
    const SECRET: &str = "GEHEIMTEXT";
    let attacks = [
        format!("<say id=\"s1\" role=\"{SECRET}\">x</say>"),
        format!("<say id=\"{SECRET}-ä\" role=\"narrator\">x</say>"),
        format!("<{SECRET} id=\"s1\"/>"),
        format!("<say id=\"s1\" role=\"narrator\" {SECRET}=\"1\">x</say>"),
        format!("<say id=\"s1\" role=\"narrator\" style=\"{SECRET}\">x</say>"),
        format!("<say id=\"s1\" role=\"narrator\" rate=\"{SECRET}\">x</say>"),
        format!("<say id=\"s1\" role=\"narrator\">&{SECRET};</say>"),
    ];
    for body in attacks {
        let input = format!(
            "<?xml version=\"1.0\"?>\n<book xmlns=\"urn:opennarration:onml:1\" version=\"1.0\" lang=\"de\">\n<meta><title>T</title></meta>\n<roles><role id=\"narrator\" name=\"N\"/></roles>\n<body><chapter id=\"c\" title=\"C\">{body}</chapter></body></book>"
        );
        let (_, diags) = analyze(&input);
        assert!(!diags.is_empty(), "{body}");
        for d in &diags {
            let rendered = format!("{d} {:?} {}", d, d.to_json());
            assert!(
                !rendered.contains(SECRET),
                "echoed user text for {body}: {rendered}"
            );
        }
    }
}

#[test]
fn element_id_is_reported_for_semantic_errors() {
    let (_, d) = analyze(&read("invalid", "unknown_role.onml"));
    assert_eq!(d[0].element, Some("say"));
    assert_eq!(d[0].element_id.as_deref(), Some("s01"));
    assert_eq!(d[0].attribute, Some("role"));
    let j = d[0].to_json().to_string();
    assert!(j.contains("\"code\":\"unknown_role\""), "{j}");
    assert!(j.contains("\"line\":9"), "{j}");
    assert!(j.contains("\"element_id\":\"s01\""), "{j}");
}

// --- limits --------------------------------------------------------------------------------

fn wrap(body: &str) -> String {
    format!(
        "<?xml version=\"1.0\"?>\n<book xmlns=\"urn:opennarration:onml:1\" version=\"1.0\" lang=\"de\">\n<meta><title>T</title></meta>\n<roles><role id=\"narrator\" name=\"N\"/></roles>\n<body><chapter id=\"c\" title=\"C\">{body}</chapter></body></book>"
    )
}

#[test]
fn nesting_depth_is_limited() {
    let n = 5000;
    let body = format!(
        "<say id=\"s\" role=\"narrator\">{}x{}</say>",
        "<em level=\"strong\">".repeat(n),
        "</em>".repeat(n)
    );
    let (doc, d) = analyze(&wrap(&body));
    assert!(doc.is_none());
    assert_eq!(d.last().unwrap().code, ErrorCode::DepthExceeded);
    // Nesting just below the limit works.
    let ok = format!(
        "<say id=\"s\" role=\"narrator\">{}x{}</say>",
        "<em level=\"strong\">".repeat(20),
        "</em>".repeat(20)
    );
    assert!(parse(&wrap(&ok)).is_ok());
}

#[test]
fn input_size_is_limited() {
    let big = vec![b' '; nifelheim_onml::MAX_INPUT_BYTES + 1];
    let err = parse_bytes(&big).unwrap_err();
    assert_eq!(err[0].code, ErrorCode::InputTooLarge);
}

#[test]
fn invalid_utf8_is_rejected() {
    let err = parse_bytes(&[0xff, 0xfe, b'<', 0]).unwrap_err();
    assert_eq!(err[0].code, ErrorCode::InvalidEncoding);
}

#[test]
fn many_attributes_are_limited() {
    let attrs: String = (0..100).map(|i| format!(" a{i}=\"1\"")).collect();
    let body = format!("<say id=\"s\" role=\"narrator\"{attrs}>x</say>");
    let (_, d) = analyze(&wrap(&body));
    assert_eq!(d.last().unwrap().code, ErrorCode::TooManyNodes);
}

#[test]
fn bom_is_accepted() {
    let input = format!("\u{feff}{}", read("valid", "beispiel.onml"));
    assert!(parse(&input).is_ok());
}

#[test]
fn entities_amplification_is_impossible() {
    // Only the five predefined entities and char refs resolve; the text stays linear.
    let body = format!(
        "<say id=\"s\" role=\"narrator\">{}</say>",
        "&amp;".repeat(100_000)
    );
    let d = parse(&wrap(&body)).unwrap();
    assert_eq!(say_text(&d, "s").len(), 100_000);
}

// --- SSML ----------------------------------------------------------------------------------

#[test]
fn ssml_export_maps_subset_and_reports_losses() {
    let d = doc("styles_extends.onml");
    let e = to_ssml(&d);
    assert!(e.ssml.starts_with("<?xml"));
    assert!(e.ssml.contains("xml:lang=\"de-DE\""));
    assert!(
        e.ssml.contains(
            "<prosody rate=\"125%\" pitch=\"+2.5st\" volume=\"-3dB\">Komm näher, Kind.</prosody>"
        ),
        "{}",
        e.ssml
    );
    // The result must be well-formed XML with the SSML root.
    assert!(quick_check_wellformed(&e.ssml));
    let codes: Vec<_> = e.report.entries.iter().map(|x| x.code).collect();
    for c in [
        "role_dropped",
        "style_dropped",
        "intensity_dropped",
        "scene_dropped",
        "style_definitions_dropped",
        "role_definitions_dropped",
        "metadata_dropped",
        "chapter_title_dropped",
    ] {
        assert!(codes.contains(&c), "{c} missing in {codes:?}");
    }
    let json = e.report.to_json().to_string();
    assert!(json.contains("\"code\":\"scene_dropped\""));
    assert!(json.contains("\"ids\":[\"sc01\"]"));
    let text = e.report.to_text();
    assert!(text.contains("[dropped] scene_dropped"));
}

#[test]
fn ssml_export_inline_markup_and_unspoken_elements() {
    let d = doc("inline_markup.onml");
    let e = to_ssml(&d);
    for needle in [
        "<emphasis level=\"strong\">Nie</emphasis>",
        "<sub alias=\"Ibuprofen\">C13H18O2</sub>",
        "<break time=\"500ms\"/>",
        "<break time=\"0ms\"/>",
        "<break time=\"30000ms\"/>",
        "Fünf &lt; sechs &amp; sieben AB.",
    ] {
        assert!(e.ssml.contains(needle), "{needle}\n{}", e.ssml);
    }
    assert!(!e.ssml.contains("Inhalt"), "skip text must not be spoken");
    assert!(!e.ssml.contains("Vorhang"), "direction must not be spoken");
    assert!(!e.ssml.contains("Zwischenüberschrift"));
    let kinds: Vec<_> = e.report.entries.iter().map(|x| (x.code, x.count)).collect();
    assert!(kinds.contains(&("skip_omitted", 1)), "{kinds:?}");
    assert!(kinds.contains(&("direction_omitted", 1)));
    assert!(kinds.contains(&("silent_heading_omitted", 1)));
    assert!(kinds.contains(&("verse_boundaries_approximated", 1)));
    assert!(quick_check_wellformed(&e.ssml));
}

#[test]
fn ssml_export_of_plain_document_has_only_unavoidable_losses() {
    let e = to_ssml(&doc("beispiel.onml"));
    let intensity = e
        .report
        .entries
        .iter()
        .find(|x| x.code == "intensity_dropped")
        .unwrap();
    assert_eq!(intensity.count, 2);
    assert!(
        e.ssml.contains("<s>Tief lag die Nacht über der Stadt.</s>"),
        "{}",
        e.ssml
    );
    assert!(e.ssml.contains("<break time=\"1800ms\"/>"));
}

/// Every tag of the SSML output must be well-formed.
fn quick_check_wellformed(xml: &str) -> bool {
    let mut reader = quick_xml::Reader::from_str(xml);
    loop {
        match reader.read_event() {
            Ok(quick_xml::events::Event::Eof) => return true,
            Ok(_) => {}
            Err(_) => return false,
        }
    }
}

#[test]
fn start_tag_with_huge_attribute_list_fails_fast() {
    // RUSTSEC-2026-0194: quick-xml checked duplicate attribute names in quadratic time. The
    // parser stops at MAX_ATTRIBUTES, so a tag with 200 000 distinct attributes is rejected
    // without scanning them all.
    let attrs: String = (0..200_000).map(|i| format!(" a{i}=\"1\"")).collect();
    let body = format!("<say id=\"s\" role=\"narrator\"{attrs}>x</say>");
    let started = std::time::Instant::now();
    let (doc, d) = analyze(&wrap(&body));
    assert!(doc.is_none());
    assert_eq!(d.last().unwrap().code, ErrorCode::TooManyNodes);
    assert!(started.elapsed() < std::time::Duration::from_secs(5));
}

#[test]
fn namespace_declarations_are_not_expanded() {
    // RUSTSEC-2026-0195 concerns `NsReader`; the parser uses the plain reader and treats
    // `xmlns:*` as ordinary attributes, so many declarations hit the attribute limit.
    let decls: String = (0..50_000)
        .map(|i| format!(" xmlns:p{i}=\"urn:x{i}\""))
        .collect();
    let body = format!("<say id=\"s\" role=\"narrator\"{decls}>x</say>");
    let (doc, d) = analyze(&wrap(&body));
    assert!(doc.is_none());
    assert_eq!(d.last().unwrap().code, ErrorCode::TooManyNodes);
}

// --- legacy namespaces (NFML 1.0 `urn:nifelheim:nfml:1`, OAML 1.0 `urn:ordliva:oaml:1`) ------

const LEGACY: [(&str, LegacyKind, &str, &str); 2] = [
    (
        "beispiel.nfml",
        LegacyKind::Nfml,
        "urn:nifelheim:nfml:1",
        "urn:nifelheim:nfml:2",
    ),
    (
        "beispiel.oaml",
        LegacyKind::Oaml,
        "urn:ordliva:oaml:1",
        "urn:ordliva:oaml:2",
    ),
];

#[test]
fn legacy_namespace_is_read_as_onml_and_flagged() {
    for (file, kind, _, _) in LEGACY {
        let old = fs::read_to_string(dir("legacy").join(file)).unwrap();
        let legacy = parse(&old).unwrap();
        assert_eq!(legacy.legacy.0, Some(kind), "{file}");
        let current = doc("beispiel.onml");
        assert_eq!(current.legacy.0, None);
        assert_eq!(legacy, current, "same content, only the namespace differs");
    }
    assert_eq!(LegacyKind::Nfml.warning_code(), "legacy_nfml");
    assert_eq!(LegacyKind::Oaml.warning_code(), "legacy_oaml");
}

#[test]
fn migration_roundtrip_writes_only_onml_and_keeps_the_content() {
    for (file, _, _, _) in LEGACY {
        let old = fs::read_to_string(dir("legacy").join(file)).unwrap();
        let legacy = parse(&old).unwrap();
        let written = write(&legacy);
        assert!(written.contains("urn:opennarration:onml:1"));
        assert!(!written.contains("ordliva") && !written.contains("nfml"));
        let back = parse(&written).unwrap();
        assert_eq!(back.legacy.0, None);
        assert_eq!(back, legacy);
        assert_eq!(written, write(&doc("beispiel.onml")));
    }
}

#[test]
fn legacy_namespace_of_another_major_is_unsupported() {
    for (file, _, v1, v2) in LEGACY {
        let old = fs::read_to_string(dir("legacy").join(file)).unwrap();
        let bumped = old.replace(v1, v2);
        assert_eq!(codes(&bumped)[0].0, "unsupported_version", "{file}");
    }
}
