//! Line anchors of the source map (ADR 0004, addendum): an anchor points to the line of the
//! original file where the block stands; version 1 maps and manuscripts without lines still load.

mod common;

use common::annotate;
use nifelheim_project::{
    ImportFormat, MANUSCRIPT_DIR, ProjectError, SOURCE_MAP_VERSION, SourceMap, TypstSource, import,
    import_typst_files, load_manuscript, load_source_map, save_manuscript, save_source_map,
};

/// Lines of the original, to check that an anchor shows the text of its block.
fn line_of(original: &str, number: u32) -> &str {
    original.lines().nth(number as usize - 1).unwrap()
}

#[test]
fn text_anchors_point_to_the_first_and_last_source_line() {
    // Blank-line runs, a verse block, a hard-wrapped paragraph and CRLF all count as written.
    let src = "Kapitel 1\r\n\r\n\r\nEs war einmal ein Satz,\r\nder lang genug ist, um umgebrochen\r\nzu werden und doch nicht aufzuhören, weiter zu gehen.\r\n\r\nZeile eins\r\nZeile zwei\r\n";
    let m = import(ImportFormat::Txt, src.as_bytes()).unwrap();
    let lines: Vec<_> = m.blocks.iter().map(|b| b.lines).collect();
    assert_eq!(lines, [Some([1, 1]), Some([4, 6]), Some([8, 9])]);
    for b in &m.blocks {
        let [first, last] = b.lines.unwrap();
        let first_word = m.block_text(b).split_whitespace().next().unwrap();
        assert!(line_of(src, first).starts_with(first_word));
        assert!(last >= first);
    }
}

#[test]
fn markdown_anchors_follow_blocks_not_inline_markup() {
    let src = "---\ntitle: x\n---\n\n# Titel\n\nErster *Absatz*\nüber zwei Zeilen.\n\n- Punkt eins\n- Punkt zwei\n\n> Zitat hier\n";
    let m = import(ImportFormat::Markdown, src.as_bytes()).unwrap();
    let got: Vec<_> = m
        .blocks
        .iter()
        .map(|b| (m.block_text(b).to_owned(), b.lines.unwrap()))
        .collect();
    assert_eq!(
        got,
        [
            ("Titel".to_owned(), [5, 5]),
            ("Erster Absatz über zwei Zeilen.".to_owned(), [7, 8]),
            ("Punkt eins".to_owned(), [10, 10]),
            ("Punkt zwei".to_owned(), [11, 11]),
            ("Zitat hier".to_owned(), [13, 13]),
        ]
    );
}

#[test]
fn typst_anchors_exist_for_one_file_and_not_for_several() {
    let a = "= Kapitel\n\nErster Absatz\nmit Umbruch.\n\nZweiter Absatz.\n";
    let single = nifelheim_project::import_typst(a.as_bytes(), "a.typ").unwrap();
    let got: Vec<_> = single.manuscript.blocks.iter().map(|b| b.lines).collect();
    assert_eq!(got, [Some([1, 1]), Some([3, 4]), Some([6, 6])]);
    let bytes = a.as_bytes();
    let many = import_typst_files(&[
        TypstSource {
            name: "a.typ",
            bytes,
        },
        TypstSource {
            name: "b.typ",
            bytes,
        },
    ])
    .unwrap();
    assert!(many.manuscript.blocks.iter().all(|b| b.lines.is_none()));
    // Formats without user lines carry none either.
    let epub_like = import(ImportFormat::Html, b"<p>Ein Absatz.</p>").unwrap();
    assert!(epub_like.blocks.iter().all(|b| b.lines.is_none()));
}

#[test]
fn the_stored_map_carries_anchors_and_a_version_1_map_migrates() {
    let dir = tempfile::tempdir().unwrap();
    let src = "Erster Absatz.\n\nZweiter Absatz.\n";
    let m = import(ImportFormat::Txt, src.as_bytes()).unwrap();
    save_manuscript(dir.path(), &m, src.as_bytes()).unwrap();
    let (map, _) = annotate(&m);
    assert_eq!(map.version, SOURCE_MAP_VERSION);
    save_source_map(dir.path(), &m, &map).unwrap();
    let file = dir.path().join(MANUSCRIPT_DIR).join("sourcemap.json");
    let stored: serde_json::Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    assert_eq!(stored["version"], 2);
    assert_eq!(stored["entries"][0]["lines"], serde_json::json!([1, 1]));
    assert_eq!(stored["entries"][1]["lines"], serde_json::json!([3, 3]));

    // A version 1 file (written before the anchors) is read and gets its anchors.
    let mut v1 = stored.clone();
    v1["version"] = 1.into();
    for e in v1["entries"].as_array_mut().unwrap() {
        e.as_object_mut().unwrap().remove("lines");
    }
    std::fs::write(&file, serde_json::to_vec(&v1).unwrap()).unwrap();
    let m = load_manuscript(dir.path()).unwrap();
    let back = load_source_map(dir.path(), &m).unwrap();
    assert_eq!(back.version, 2);
    assert_eq!(back.entries[1].lines, Some([3, 3]));
    // The old file is not rewritten by reading; saving writes version 2.
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&std::fs::read(&file).unwrap()).unwrap()["version"],
        1
    );
    save_source_map(dir.path(), &m, &back).unwrap();
    assert_eq!(
        SourceMap::from_json(&std::fs::read(&file).unwrap()).unwrap(),
        back
    );
}

#[test]
fn an_old_manuscript_index_without_lines_loads_and_gives_no_anchors() {
    let dir = tempfile::tempdir().unwrap();
    let src = "Erster Absatz.\n\nZweiter Absatz.\n";
    let m = import(ImportFormat::Txt, src.as_bytes()).unwrap();
    save_manuscript(dir.path(), &m, src.as_bytes()).unwrap();
    let index = dir.path().join(MANUSCRIPT_DIR).join("manuscript.json");
    let mut doc: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&index).unwrap()).unwrap();
    for b in doc["blocks"].as_array_mut().unwrap() {
        b.as_object_mut().unwrap().remove("lines");
    }
    std::fs::write(&index, serde_json::to_vec(&doc).unwrap()).unwrap();
    let old = load_manuscript(dir.path()).unwrap();
    assert!(old.blocks.iter().all(|b| b.lines.is_none()));
    let (mut map, _) = annotate(&old);
    map.anchor_lines(&old);
    assert!(map.entries.iter().all(|e| e.lines.is_none()));
    map.validate(&old).unwrap();
}

#[test]
fn a_wrong_anchor_is_refused() {
    let src = "Erster Absatz.\n\nZweiter Absatz.\n";
    let m = import(ImportFormat::Txt, src.as_bytes()).unwrap();
    let (mut map, _) = annotate(&m);
    map.anchor_lines(&m);
    map.validate(&m).unwrap();
    for bad in [[0, 1], [3, 1], [2, 2]] {
        let mut broken = map.clone();
        broken.entries[0].lines = Some(bad);
        assert_eq!(
            broken.validate(&m),
            Err(ProjectError::SourceMap("line anchor")),
            "{bad:?}"
        );
    }
}
