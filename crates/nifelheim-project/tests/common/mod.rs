#![allow(dead_code)]
//! Synthetic fixtures only. Nothing here is taken from a real book.

use std::io::{Cursor, Write};

use nifelheim_project::{Manuscript, Segment, SegmentKind, SourceMap};
use zip::{CompressionMethod, ZipWriter, write::SimpleFileOptions};

/// Reference manuscript: five chapters with table of contents, footnote, verse, dialogue and
/// stage direction. Invented text.
pub const REFERENCE_MD: &str = "\
# Inhalt

- Erstes Kapitel
- Zweites Kapitel
- Drittes Kapitel
- Viertes Kapitel
- Fünftes Kapitel

# Erstes Kapitel

Der Leuchtturm stand allein am Rand der Welt.[^1]

[^1]: Eine erfundene Fußnote zur Probe.

# Zweites Kapitel

> Ein Sprichwort der Küste: Wer wartet, wird gefunden.

„Wer ist da?“, rief der Wächter.

„Niemand“, sagte die Stimme.

*Der Wächter öffnet die Tür.*

# Drittes Kapitel

Rosen rot und Veilchen blau,  
Zucker süß und du so schlau,  
Nacht und Nebel, Wind und Tau.

# Viertes Kapitel

Er zählte die Stufen: eins, zwei, drei.

# Fünftes Kapitel

Am Ende blieb nur das Licht.
";

pub fn annotate(m: &Manuscript) -> (SourceMap, Vec<Segment>) {
    let mut map = SourceMap::new(&m.extraction_sha256);
    let mut segs = Vec::new();
    for (i, b) in m.blocks.iter().enumerate() {
        let element = format!("e{:04}", i + 1);
        map.push(&element, &b.id, 0, b.len());
        segs.push(Segment {
            element,
            kind: SegmentKind::Say,
            src: Some(b.id.clone()),
            text: m.block_text(b).to_owned(),
            skip_type: None,
        });
    }
    (map, segs)
}

pub fn opts() -> SimpleFileOptions {
    SimpleFileOptions::default().compression_method(CompressionMethod::Deflated)
}

/// Builds a ZIP. A `~` in a name is replaced by `/` or `\` afterwards (see `patch`).
pub fn zip_of(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut zw = ZipWriter::new(Cursor::new(Vec::new()));
    for (name, data) in entries {
        zw.start_file(*name, opts()).unwrap();
        zw.write_all(data).unwrap();
    }
    zw.finish().unwrap().into_inner()
}

/// Replaces every occurrence of `from` by `to` (same length): used to plant hostile entry
/// names the writer would refuse.
pub fn patch(mut bytes: Vec<u8>, from: &[u8], to: &[u8]) -> Vec<u8> {
    assert_eq!(from.len(), to.len());
    let mut i = 0;
    let mut n = 0;
    while i + from.len() <= bytes.len() {
        if &bytes[i..i + from.len()] == from {
            bytes[i..i + from.len()].copy_from_slice(to);
            i += from.len();
            n += 1;
        } else {
            i += 1;
        }
    }
    assert!(n >= 2, "name must occur in local and central header");
    bytes
}

pub const CONTAINER: &str = r#"<?xml version="1.0"?>
<container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container">
  <rootfiles><rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/></rootfiles>
</container>"#;

pub fn opf(items: &[(&str, &str)], spine: &[&str]) -> String {
    let mut s = String::from(
        "<?xml version=\"1.0\"?><package xmlns=\"http://www.idpf.org/2007/opf\" version=\"3.0\"><metadata/><manifest>",
    );
    for (id, href) in items {
        s.push_str(&format!(
            "<item id=\"{id}\" href=\"{href}\" media-type=\"application/xhtml+xml\"/>"
        ));
    }
    s.push_str("</manifest><spine>");
    for id in spine {
        s.push_str(&format!("<itemref idref=\"{id}\"/>"));
    }
    s.push_str("</spine></package>");
    s
}

pub fn xhtml(body: &str) -> String {
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<html xmlns=\"http://www.w3.org/1999/xhtml\" \
         xmlns:epub=\"http://www.idpf.org/2007/ops\"><head><title>t</title></head><body>{body}</body></html>"
    )
}

/// Minimal valid EPUB with the given content documents (file name, XHTML), all in spine order.
pub fn epub_of(docs: &[(&str, String)]) -> Vec<u8> {
    let items: Vec<(String, String)> = docs
        .iter()
        .enumerate()
        .map(|(i, (name, _))| (format!("d{i}"), (*name).to_owned()))
        .collect();
    let item_refs: Vec<(&str, &str)> = items
        .iter()
        .map(|(a, b)| (a.as_str(), b.as_str()))
        .collect();
    let spine: Vec<&str> = items.iter().map(|(a, _)| a.as_str()).collect();
    let opf = opf(&item_refs, &spine);
    let mut entries: Vec<(String, Vec<u8>)> = vec![
        ("mimetype".into(), b"application/epub+zip".to_vec()),
        (
            "META-INF/container.xml".into(),
            CONTAINER.as_bytes().to_vec(),
        ),
        ("OEBPS/content.opf".into(), opf.into_bytes()),
    ];
    for (name, body) in docs {
        entries.push((format!("OEBPS/{name}"), body.clone().into_bytes()));
    }
    let refs: Vec<(&str, &[u8])> = entries
        .iter()
        .map(|(n, d)| (n.as_str(), d.as_slice()))
        .collect();
    zip_of(&refs)
}
