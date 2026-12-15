//! Hostile EPUBs: archive tricks and XML attacks. Every case must fail with a stable error and
//! without touching the file system.

mod common;

use std::io::Write;

use common::*;
use nifelheim_project::{ImportError, ImportFormat, ProjectError, import};
use zip::{ZipWriter, write::SimpleFileOptions};

fn err(bytes: &[u8]) -> ImportError {
    match import(ImportFormat::Epub, bytes).unwrap_err() {
        ProjectError::Import(e) => e,
        other => panic!("unexpected {other:?}"),
    }
}

fn good_docs() -> Vec<(&'static str, String)> {
    vec![("a.xhtml", xhtml("<p>Text.</p>"))]
}

#[test]
fn valid_epub_is_accepted() {
    assert!(import(ImportFormat::Epub, &epub_of(&good_docs())).is_ok());
}

#[test]
fn not_a_zip() {
    assert!(matches!(err(b"PK nonsense"), ImportError::InvalidEpub(_)));
    assert!(matches!(err(b""), ImportError::InvalidEpub(_)));
}

#[test]
fn path_traversal_in_entry_names_is_rejected() {
    // All replacements have the length of `aa/evil.xhtml`; the writer would refuse them.
    for to in [
        &b"../evil.xhtml"[..],
        b"..\\evil.xhtml",
        b"/a/evil.xhtml",
        b"C:/evil.xhtml",
    ] {
        let bytes = patch(zip_of(&[("aa/evil.xhtml", b"x")]), b"aa/evil.xhtml", to);
        let e = err(&bytes);
        assert!(
            matches!(e, ImportError::UnsafeArchive("entry path")),
            "{to:?} {e:?}"
        );
    }
    // A traversal below a normal directory.
    let bytes = patch(
        zip_of(&[("a/bb/evil.xhtml", b"x")]),
        b"a/bb/evil.xhtml",
        b"a/../evil.xhtml",
    );
    assert!(matches!(
        err(&bytes),
        ImportError::UnsafeArchive("entry path")
    ));
}

#[test]
fn package_reference_that_leaves_the_archive_is_rejected() {
    let entries: Vec<(&str, Vec<u8>)> = vec![
        ("META-INF/container.xml", CONTAINER.as_bytes().to_vec()),
        (
            "OEBPS/content.opf",
            opf(&[("a", "../../outside.xhtml")], &["a"]).into_bytes(),
        ),
    ];
    let refs: Vec<(&str, &[u8])> = entries.iter().map(|(n, d)| (*n, d.as_slice())).collect();
    assert!(matches!(
        err(&zip_of(&refs)),
        ImportError::UnsafeArchive("reference leaves the archive")
    ));
    // Absolute and external references are ignored, not followed.
    let entries: Vec<(&str, Vec<u8>)> = vec![
        ("META-INF/container.xml", CONTAINER.as_bytes().to_vec()),
        (
            "OEBPS/content.opf",
            opf(
                &[("a", "/etc/passwd"), ("b", "http://example.com/x.xhtml")],
                &["a", "b"],
            )
            .into_bytes(),
        ),
    ];
    let refs: Vec<(&str, &[u8])> = entries.iter().map(|(n, d)| (*n, d.as_slice())).collect();
    assert!(matches!(
        err(&zip_of(&refs)),
        ImportError::InvalidEpub("empty spine")
    ));
}

#[test]
fn too_many_entries_are_rejected() {
    let mut zw = ZipWriter::new(std::io::Cursor::new(Vec::new()));
    for i in 0..10_001 {
        zw.start_file(format!("f{i}"), SimpleFileOptions::default())
            .unwrap();
    }
    let bytes = zw.finish().unwrap().into_inner();
    assert!(matches!(err(&bytes), ImportError::Limit("archive entries")));
}

fn epub_with_big_doc(zeros: usize) -> Vec<u8> {
    let big = vec![b' '; zeros];
    let entries: Vec<(&str, Vec<u8>)> = vec![
        ("META-INF/container.xml", CONTAINER.as_bytes().to_vec()),
        (
            "OEBPS/content.opf",
            opf(&[("a", "a.xhtml")], &["a"]).into_bytes(),
        ),
        ("OEBPS/a.xhtml", big),
    ];
    let refs: Vec<(&str, &[u8])> = entries.iter().map(|(n, d)| (*n, d.as_slice())).collect();
    zip_of(&refs)
}

#[test]
fn oversized_entry_is_rejected_before_inflating() {
    let bytes = epub_with_big_doc(17 * 1024 * 1024);
    assert!(bytes.len() < 200 * 1024, "the bomb itself is small");
    assert!(matches!(err(&bytes), ImportError::Limit("entry size")));
}

#[test]
fn extreme_compression_ratio_is_rejected() {
    let bytes = epub_with_big_doc(8 * 1024 * 1024);
    assert!(matches!(
        err(&bytes),
        ImportError::UnsafeArchive("compression ratio")
    ));
}

#[test]
fn symlink_entries_are_rejected() {
    let mut zw = ZipWriter::new(std::io::Cursor::new(Vec::new()));
    zw.start_file("mimetype", opts()).unwrap();
    zw.write_all(b"application/epub+zip").unwrap();
    zw.add_symlink("link", "/etc/passwd", SimpleFileOptions::default())
        .unwrap();
    let bytes = zw.finish().unwrap().into_inner();
    assert!(matches!(
        err(&bytes),
        ImportError::UnsafeArchive("symbolic link entry")
    ));
}

#[test]
fn encrypted_entries_are_rejected() {
    let mut bytes = epub_of(&good_docs());
    // Set the "encrypted" bit in the general purpose flags of the first central directory entry.
    let at = bytes.windows(4).position(|w| w == b"PK\x01\x02").unwrap();
    bytes[at + 8] |= 1;
    assert!(matches!(
        err(&bytes),
        ImportError::UnsafeArchive("encrypted entry")
    ));
}

fn epub_with_container(container: &str) -> Vec<u8> {
    let opf = opf(&[("a", "a.xhtml")], &["a"]);
    let doc = xhtml("<p>Text.</p>");
    zip_of(&[
        ("META-INF/container.xml", container.as_bytes()),
        ("OEBPS/content.opf", opf.as_bytes()),
        ("OEBPS/a.xhtml", doc.as_bytes()),
    ])
}

#[test]
fn dtd_in_container_and_package_is_rejected() {
    let hostile = format!(
        "<?xml version=\"1.0\"?><!DOCTYPE c [<!ENTITY xxe SYSTEM \"file:///etc/passwd\">]>{}",
        CONTAINER.trim_start_matches("<?xml version=\"1.0\"?>")
    );
    assert!(matches!(
        err(&epub_with_container(&hostile)),
        ImportError::UnsafeXml("document type declaration")
    ));
    let plain = format!("<!DOCTYPE container>{CONTAINER}");
    assert!(matches!(
        err(&epub_with_container(&plain)),
        ImportError::UnsafeXml(_)
    ));
}

#[test]
fn entity_declarations_in_content_are_rejected() {
    let doc = "<?xml version=\"1.0\"?>\n<!DOCTYPE html [\n<!ENTITY xxe SYSTEM \"file:///etc/passwd\">\n]>\n<html xmlns=\"http://www.w3.org/1999/xhtml\"><body><p>&xxe;</p></body></html>";
    let bytes = epub_of(&[("a.xhtml", doc.to_owned())]);
    assert!(matches!(
        err(&bytes),
        ImportError::UnsafeXml("entity declaration")
    ));
    // Billion-laughs style declaration without SYSTEM.
    let doc = "<!DOCTYPE html [<!ENTITY a \"aaaa\"><!ENTITY b \"&a;&a;&a;&a;\">]><html><body><p>&b;</p></body></html>";
    let bytes = epub_of(&[("a.xhtml", doc.to_owned())]);
    assert!(matches!(
        err(&bytes),
        ImportError::UnsafeXml("entity declaration")
    ));
}

#[test]
fn undeclared_entities_are_never_resolved() {
    let bytes = epub_of(&[("a.xhtml", xhtml("<p>&xxe;</p>"))]);
    assert!(matches!(
        err(&bytes),
        ImportError::UnsafeXml("undeclared entity")
    ));
}

#[test]
fn external_references_are_not_opened() {
    // XInclude, external images and stylesheets are plain elements for the importer.
    let doc = xhtml(
        "<p>Text.</p><xi:include xmlns:xi=\"http://www.w3.org/2001/XInclude\" href=\"file:///etc/passwd\"/>\
         <img src=\"file:///etc/passwd\"/>",
    );
    let m = import(ImportFormat::Epub, &epub_of(&[("a.xhtml", doc)])).unwrap();
    assert_eq!(m.text, "Text.");
}

#[test]
fn malformed_xml_and_deep_nesting_are_rejected() {
    let bytes = epub_of(&[("a.xhtml", "<html><body><p>offen</body></html>".to_owned())]);
    assert_eq!(err(&bytes), ImportError::MalformedXml);
    let deep = format!("{}x{}", "<div>".repeat(300), "</div>".repeat(300));
    let bytes = epub_of(&[("a.xhtml", xhtml(&deep))]);
    assert_eq!(err(&bytes), ImportError::Limit("xml depth"));
}

#[test]
fn missing_parts_are_reported() {
    let bytes = zip_of(&[("mimetype", b"application/epub+zip")]);
    assert_eq!(err(&bytes), ImportError::InvalidEpub("missing entry"));
}

#[test]
fn errors_never_contain_text_or_names() {
    let secret = "GEHEIMNAME";
    let bytes = epub_of(&[("a.xhtml", xhtml(&format!("<p>&{secret};</p>")))]);
    let e = import(ImportFormat::Epub, &bytes).unwrap_err();
    assert!(!format!("{e} {e:?}").contains(secret));
}

#[test]
fn element_with_huge_attribute_list_is_processed_in_linear_time() {
    // RUSTSEC-2026-0194: quadratic duplicate-attribute check in quick-xml < 0.41.
    let attrs: String = (0..100_000).map(|i| format!(" a{i}=\"1\"")).collect();
    let bytes = epub_of(&[("a.xhtml", xhtml(&format!("<p{attrs}>Text.</p>")))]);
    let started = std::time::Instant::now();
    let _ = import(ImportFormat::Epub, &bytes);
    assert!(started.elapsed() < std::time::Duration::from_secs(5));
}

#[test]
fn many_namespace_declarations_do_not_exhaust_memory() {
    // RUSTSEC-2026-0195: unbounded namespace declarations are only a problem for `NsReader`;
    // the importer reads with the plain reader, so the declarations are just attributes.
    let decls: String = (0..50_000)
        .map(|i| format!(" xmlns:p{i}=\"urn:x{i}\""))
        .collect();
    let bytes = epub_of(&[("a.xhtml", xhtml(&format!("<p{decls}>Text.</p>")))]);
    let started = std::time::Instant::now();
    let _ = import(ImportFormat::Epub, &bytes);
    assert!(started.elapsed() < std::time::Duration::from_secs(5));
}

#[test]
fn too_many_paragraphs_stop_the_epub_import_early() {
    let body = "<p>a</p>".repeat(500_001);
    let e = err(&epub_of(&[("c1.xhtml", xhtml(&body))]));
    assert!(matches!(e, ImportError::Limit(_)), "{e:?}");
}
