//! Typst evaluation mode, the part without a process (ADR 0019 F1, mode 2): the result of
//! `typst eval` is read from JSON built here; nothing is started. Synthetic fixtures only.

use nifelheim_project::{
    BlockKind, ImportError, MAX_TYPST_EVAL_DUMP_BYTES, PointKind, ProjectError, SpanKind,
    TYPST_EVAL_FILE_KIND, TypstFindingCode, TypstSource, import_typst_evaluated,
    import_typst_files, typst_package_imports,
};
use serde_json::{Value, json};

fn text(t: &str) -> Value {
    json!({"func": "text", "text": t})
}

fn seq(children: Vec<Value>) -> Value {
    json!({"func": "sequence", "children": children})
}

fn file(index: usize, body: Value) -> Value {
    json!({"kind": TYPST_EVAL_FILE_KIND, "index": index, "body": body})
}

fn meta(value: Value) -> Value {
    json!({"func": "metadata", "value": value})
}

fn eval(src: &str, dump: &Value) -> Result<nifelheim_project::TypstImport, ProjectError> {
    import_typst_evaluated(
        &[TypstSource {
            name: "buch.typ",
            bytes: src.as_bytes(),
        }],
        dump.to_string().as_bytes(),
    )
}

fn code(e: ProjectError) -> &'static str {
    match e {
        ProjectError::Import(ImportError::Typst { code, .. }) => code,
        other => panic!("unexpected error {other:?}"),
    }
}

const STATIC: &str = "= Titel\n\nEins.\n\nZwei.\n";

#[test]
fn evaluated_text_and_direction() {
    let dump = json!([file(
        0,
        seq(vec![
            json!({"func": "heading", "depth": 1, "body": text("Titel")}),
            json!({"func": "parbreak"}),
            text("Es war"),
            json!({"func": "space"}),
            meta(
                json!({"kind": "say", "role": "anna", "rate": 1.5, "style": null,
                "body": seq(vec![json!({"func": "smartquote", "double": true}), text("Hallo"),
                    json!({"func": "smartquote", "double": true})])})
            ),
            json!({"func": "space"}),
            meta(json!({"kind": "pause", "ms": 400})),
            json!({"func": "space"}),
            meta(json!({"kind": "em", "level": null, "body": text("laut")})),
            text("."),
            json!({"func": "parbreak"}),
            meta(
                json!({"kind": "direction", "body": seq(vec![text("Leise"), json!({"func": "space"}), text("werden")])})
            ),
            json!({"func": "parbreak"}),
            json!({"func": "item", "body": text("Punkt")}),
            json!({"func": "quote", "block": true, "body": text("Zitat")}),
            json!({"func": "footnote", "body": text("Fn")}),
        ])
    )]);
    let i = eval(STATIC, &dump).unwrap();
    let m = &i.manuscript;
    let texts: Vec<&str> = m.blocks.iter().map(|b| m.block_text(b)).collect();
    assert_eq!(
        texts,
        vec!["Titel", "Es war \"Hallo\" laut.", "Punkt", "Zitat", "Fn"]
    );
    assert_eq!(m.blocks[2].kind, BlockKind::ListItem);
    assert_eq!(m.blocks[3].kind, BlockKind::Quote);
    assert!(i.evaluated);
    assert!(i.findings.is_empty() && i.eval_findings.is_empty());
    let d = i.direction.block("b0002").unwrap();
    assert_eq!(d.spans.len(), 2);
    assert!(
        matches!(&d.spans[0].kind, SpanKind::Say { role, params } if role == "anna" && params.rate == Some(1.5))
    );
    assert_eq!(
        d.spans[1].kind,
        SpanKind::Em {
            level: "moderate".into()
        }
    );
    assert_eq!(d.points[0].kind, PointKind::Pause { ms: 400 });
    // The direction in a block of its own is attached to the end of the block before.
    assert!(d.points.iter().any(
        |p| matches!(&p.kind, PointKind::Direction { text } if text == "Leise werden")
            && p.at == 20
    ));
}

#[test]
fn blocks_with_equal_text_keep_their_byte_span_and_the_rest_is_evaluated() {
    let dump = json!([file(
        0,
        seq(vec![
            json!({"func": "heading", "depth": 1, "body": text("Titel")}),
            json!({"func": "parbreak"}),
            text("Eins."),
            json!({"func": "parbreak"}),
            text("Aus einem Makro."),
            json!({"func": "parbreak"}),
            text("Zwei."),
        ])
    )]);
    let i = eval(STATIC, &dump).unwrap();
    assert_eq!(i.map.version, 2);
    let by_block =
        |id: &str| -> Vec<_> { i.map.entries.iter().filter(|e| e.block == id).collect() };
    // Same text as the static reading: its bytes (`Eins.` is at 9..14 in the source).
    assert_eq!(by_block("b0001")[0].bytes, [2, 7]);
    assert!(!by_block("b0002")[0].evaluated);
    assert_eq!(by_block("b0002")[0].bytes, [9, 14]);
    // Only the evaluation has it: no byte span, locked.
    let macro_entry = by_block("b0003");
    assert_eq!(macro_entry.len(), 1);
    assert!(macro_entry[0].evaluated);
    assert_eq!(macro_entry[0].bytes, [0, 0]);
    assert_eq!(macro_entry[0].text, [0, 16]);
    assert_eq!(by_block("b0004")[0].bytes, [16, 21]);
    // The map is sound: hashes, ranges, no byte span on an evaluated entry.
    let src = [TypstSource {
        name: "buch.typ",
        bytes: STATIC.as_bytes(),
    }];
    i.map.validate_files(&i.manuscript, &src).unwrap();
    let mut forged = i.map.clone();
    forged.entries[2].bytes = [1, 2];
    assert!(forged.validate_files(&i.manuscript, &src).is_err());
    // The same bytes under another name is another source.
    let other = [TypstSource {
        name: "x.typ",
        bytes: STATIC.as_bytes(),
    }];
    assert!(i.map.validate_files(&i.manuscript, &other).is_err());
}

#[test]
fn evaluated_text_equals_the_static_text_without_macros() {
    let dump = json!([file(
        0,
        seq(vec![
            json!({"func": "heading", "depth": 1, "body": text("Titel")}),
            json!({"func": "parbreak"}),
            text("Eins."),
            json!({"func": "parbreak"}),
            text("Zwei."),
        ])
    )]);
    let i = eval(STATIC, &dump).unwrap();
    let s = import_typst_files(&[TypstSource {
        name: "buch.typ",
        bytes: STATIC.as_bytes(),
    }])
    .unwrap();
    assert_eq!(i.manuscript.text, s.manuscript.text);
    assert_eq!(
        i.manuscript.extraction_sha256,
        s.manuscript.extraction_sha256
    );
    assert!(i.map.entries.iter().all(|e| !e.evaluated));
    assert_eq!(
        i.map.entries.iter().map(|e| e.bytes).collect::<Vec<_>>(),
        s.map.entries.iter().map(|e| e.bytes).collect::<Vec<_>>()
    );
}

#[test]
fn findings_name_elements_never_text() {
    let dump = json!([file(
        0,
        seq(vec![
            text("A"),
            json!({"func": "figure", "body": text("GEHEIM")}),
            json!({"func": "raw", "text": "GEHEIM"}),
            json!({"func": "mystery", "body": text("GEHEIM")}),
            meta(json!({"kind": "say", "role": "anna", "rate": 9, "body": text("GEHEIM")})),
            meta(json!({"kind": "say", "role": "anna", "speed": 1, "body": text("GEHEIM")})),
            meta(json!({"kind": "direction", "body": json!({"func": "space"})})),
            meta(json!({"other": "metadata of the document"})),
            json!({"func": "item", "term": text("T"), "description": text("GEHEIM")}),
        ])
    )]);
    let i = eval("A\n", &dump).unwrap();
    assert_eq!(i.manuscript.text, "A");
    let found: Vec<(TypstFindingCode, &str)> = i
        .eval_findings
        .iter()
        .map(|f| (f.code, f.element.as_str()))
        .collect();
    use TypstFindingCode::*;
    assert_eq!(
        found,
        vec![
            (IgnoredConstruct, "figure"),
            (IgnoredConstruct, "raw"),
            (UnsupportedConstruct, "mystery"),
            (BadFunctionArgument, "say"),
            (BadFunctionArgument, "say"),
            (UnsupportedConstruct, "term"),
            (BadFunctionArgument, "direction"),
        ]
    );
    assert!(
        !serde_json::to_string(&i.eval_findings)
            .unwrap()
            .contains("GEHEIM")
    );
}

#[test]
fn several_files_are_read_in_order() {
    let a = "= A\n\nEins.\n";
    let b = "= B\n\nZwei.\n";
    let dump = json!([
        file(
            0,
            seq(vec![
                json!({"func": "heading", "depth": 1, "body": text("A")}),
                json!({"func": "parbreak"}),
                text("Eins.")
            ])
        ),
        file(
            1,
            seq(vec![
                json!({"func": "heading", "depth": 1, "body": text("B")}),
                json!({"func": "parbreak"}),
                text("Zwei.")
            ])
        ),
    ]);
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
    let i = import_typst_evaluated(&files, dump.to_string().as_bytes()).unwrap();
    assert_eq!(i.manuscript.chapters.len(), 2);
    let names: Vec<&str> = i.map.entries.iter().map(|e| e.file.as_str()).collect();
    assert_eq!(names, vec!["a.typ", "a.typ", "b.typ", "b.typ"]);
    i.map.validate_files(&i.manuscript, &files).unwrap();
}

#[test]
fn malformed_results_are_refused() {
    let ok = file(0, text("A"));
    for dump in [
        json!({}),
        json!([]),
        json!([ok.clone(), ok.clone()]),
        json!([file(1, text("A"))]),
        json!([{"kind": "other", "index": 0, "body": text("A")}]),
        json!(["x"]),
    ] {
        assert_eq!(
            code(eval("A\n", &dump).unwrap_err()),
            "eval_invalid_output",
            "{dump}"
        );
    }
    let e = import_typst_evaluated(
        &[TypstSource {
            name: "buch.typ",
            bytes: b"A\n",
        }],
        b"not json",
    )
    .unwrap_err();
    assert_eq!(code(e), "eval_invalid_output");
    // The static reading comes first: a syntax error in the source stops the import.
    let e = eval("#f[nicht zu", &json!([ok])).unwrap_err();
    assert_eq!(code(e), "unterminated_content");
}

#[test]
fn deep_nesting_is_refused() {
    let mut node = text("A");
    for _ in 0..300 {
        node = seq(vec![node]);
    }
    let e = eval("A\n", &json!([file(0, node)])).unwrap_err();
    assert_eq!(code(e), "eval_invalid_output");
}

#[test]
fn package_imports_are_listed_and_everything_else_is_refused() {
    let v = |s: &str| typst_package_imports(s.as_bytes());
    assert_eq!(
        v("#import \"@local/nifelheim:1.0.3\": *\n").unwrap(),
        vec!["1.0.3"]
    );
    assert_eq!(
        v("#import \"@local/nifelheim:1.0.3\": *\n#import \"@local/nifelheim:1.0.4\": say\n")
            .unwrap(),
        vec!["1.0.3", "1.0.4"]
    );
    assert!(v("Nur Text.\n").unwrap().is_empty());
    assert!(v("#import \"kapitel.typ\": *\n").unwrap().is_empty());
    for src in [
        "#import \"@preview/cetz:0.3.0\": *\n",
        "#import \"@preview/nifelheim:1.0.0\": *\n",
        "#import \"@local/anderes:1.0.0\": *\n",
        "#import \"@local/nifelheim:2.0.0\": *\n",
        "#import \"@local/nifelheim\": *\n",
        "#let x = { import \"@preview/a:1.0.0\": b; 1 }\n",
        "#[ #import \"@preview/a:1.0.0\": b ]\n",
    ] {
        let e = v(src).unwrap_err();
        assert_eq!(code(e), "unsupported_package", "{src}");
    }
    let e = v("#import \"@preview/a:1.0.0\": b\n").unwrap_err();
    assert!(matches!(
        e,
        ProjectError::Import(ImportError::Typst { offset: 1, .. })
    ));
}

#[test]
fn dump_over_the_byte_limit_is_refused() {
    let dump = vec![b' '; MAX_TYPST_EVAL_DUMP_BYTES + 1];
    let r = import_typst_evaluated(
        &[TypstSource {
            name: "buch.typ",
            bytes: STATIC.as_bytes(),
        }],
        &dump,
    );
    assert!(matches!(
        r,
        Err(ProjectError::Import(ImportError::Limit(
            "typst_eval_dump_bytes"
        )))
    ));
}
