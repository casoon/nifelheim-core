//! Series tags in M4A/M4B (ADR 0022). The ffmpeg `ipod` muxer drops unknown keys, so after the
//! export the atoms are added to `moov/udta/meta/ilst` here: `©mvn` (movement name), `©mvi`
//! (movement index), optionally `©mvc` (movement count) and the free-form atoms
//! `----:com.apple.iTunes:series` and `...:series-part`.
//!
//! Only the top-level box headers and `moov` are held in memory; every other box (`mdat`) is
//! copied as a stream. If `moov` grows, the chunk offsets (`stco`/`co64`) that point behind it
//! are shifted. Any structural doubt (truncation, size overflow, 64-bit or open-ended `moov`,
//! fragments, nesting too deep) ends in an error before the target is touched.

use std::{
    fs::File,
    io::{self, BufReader, BufWriter, Read, Seek, SeekFrom, Write},
    path::Path,
};

use crate::AudioError;

/// Largest `moov` that is read (a 20 hour book is a few MiB).
const MAX_MOOV_BYTES: u64 = 256 << 20;
/// Deepest nesting followed below `moov` (`moov/trak/mdia/minf/stbl` is 4).
const MAX_DEPTH: usize = 8;
const MAX_TOP_LEVEL_BOXES: usize = 4096;
const MAX_CHILDREN: usize = 1 << 16;
/// Longest tag value in bytes (256 characters of four bytes).
pub const MAX_VALUE_BYTES: usize = 1024;
const MEAN: &[u8] = b"com.apple.iTunes";
const FREEFORM: [u8; 4] = *b"----";
const MVN: [u8; 4] = [0xA9, b'm', b'v', b'n'];
const MVI: [u8; 4] = [0xA9, b'm', b'v', b'i'];
const MVC: [u8; 4] = [0xA9, b'm', b'v', b'c'];
const FLAG_UTF8: u32 = 1;
const FLAG_INT: u32 = 21;

/// The series of a book as the atoms carry it.
#[derive(Debug, Clone, Copy)]
pub struct SeriesTags<'a> {
    pub name: &'a str,
    pub index: Option<u32>,
    /// Number of books in the series; only written if known, never guessed.
    pub count: Option<u32>,
}

fn bad(what: &'static str) -> AudioError {
    AudioError::Invalid(what)
}

/// Adds the series atoms to the MP4 at `path`: a complete new file is staged beside it and
/// renamed over it, so a failure leaves the original unchanged.
pub fn add_series_tags(path: &Path, tags: &SeriesTags) -> Result<(), AudioError> {
    let mut staged = tempfile::NamedTempFile::new_in(crate::export::parent_of(path))?;
    embed_series_tags(path, staged.as_file_mut(), tags)?;
    crate::export::publish(staged, path)
}

/// Writes a copy of the MP4 at `src` with the series atoms to `dst`.
pub fn embed_series_tags(src: &Path, dst: &mut File, tags: &SeriesTags) -> Result<(), AudioError> {
    if tags.name.is_empty() || tags.name.len() > MAX_VALUE_BYTES || tags.name.contains('\0') {
        return Err(bad("series name"));
    }
    let mut input = File::open(src)?;
    let len = input.metadata()?.len();
    let top = scan_top_level(&mut input, len)?;
    let moov_at = top
        .iter()
        .position(|b| b.kind == *b"moov")
        .ok_or(bad("mp4 without moov"))?;
    let moov_box = top[moov_at];
    let old_end = moov_box.pos + moov_box.size;
    let mut moov = vec![0u8; usize::try_from(moov_box.size).map_err(|_| bad("mp4 moov size"))?];
    input.seek(SeekFrom::Start(moov_box.pos))?;
    input.read_exact(&mut moov)?;

    let delta = edit_moov(&mut moov, tags)?;
    fix_chunk_offsets(&mut moov, old_end, delta)?;
    let expected = u64::try_from(i128::from(len) + i128::from(delta)).map_err(|_| bad("size"))?;

    let mut out = BufWriter::new(&mut *dst);
    let mut reader = BufReader::with_capacity(1 << 20, input);
    for b in &top {
        if b.pos == moov_box.pos {
            out.write_all(&moov)?;
        } else {
            reader.seek(SeekFrom::Start(b.pos))?;
            let copied = io::copy(&mut (&mut reader).take(b.size), &mut out)?;
            if copied != b.size {
                return Err(bad("mp4 truncated"));
            }
        }
    }
    out.flush()?;
    drop(out);
    if dst.metadata()?.len() != expected {
        return Err(bad("mp4 size mismatch"));
    }
    Ok(())
}

#[derive(Clone, Copy)]
struct TopBox {
    pos: u64,
    size: u64,
    kind: [u8; 4],
}

/// Walks the top-level boxes by their headers; fails if one runs past the end of the file.
fn scan_top_level(file: &mut File, len: u64) -> Result<Vec<TopBox>, AudioError> {
    let mut out: Vec<TopBox> = Vec::new();
    let mut pos = 0u64;
    while pos < len {
        if out.len() >= MAX_TOP_LEVEL_BOXES || len - pos < 8 {
            return Err(bad("mp4 structure"));
        }
        file.seek(SeekFrom::Start(pos))?;
        let mut head = [0u8; 8];
        file.read_exact(&mut head)?;
        let kind = [head[4], head[5], head[6], head[7]];
        let small = u64::from(u32::from_be_bytes([head[0], head[1], head[2], head[3]]));
        let (size, header) = match small {
            0 => (len - pos, 8),
            1 => {
                let mut big = [0u8; 8];
                file.read_exact(&mut big)?;
                (u64::from_be_bytes(big), 16)
            }
            n => (n, 8),
        };
        let moov = kind == *b"moov";
        if size < header
            || size > len - pos
            || (moov && (header != 8 || small == 0 || size > MAX_MOOV_BYTES))
            || kind == *b"moof"
            || kind == *b"sidx"
        {
            return Err(bad("mp4 structure"));
        }
        if out.is_empty() && kind != *b"ftyp" {
            return Err(bad("mp4 without ftyp"));
        }
        if moov && out.iter().any(|b| b.kind == *b"moov") {
            return Err(bad("mp4 with two moov"));
        }
        out.push(TopBox { pos, size, kind });
        pos += size;
    }
    Ok(out)
}

#[derive(Clone, Copy)]
struct Node {
    pos: usize,
    size: usize,
    kind: [u8; 4],
}

impl Node {
    fn end(&self) -> usize {
        self.pos + self.size
    }
    fn payload(&self) -> usize {
        self.pos + 8
    }
}

/// The child boxes in `buf[start..end]` (32-bit sizes only, all inside the range).
fn children(buf: &[u8], start: usize, end: usize) -> Result<Vec<Node>, AudioError> {
    let mut out = Vec::new();
    let mut pos = start;
    while pos < end {
        if out.len() >= MAX_CHILDREN || end - pos < 8 {
            return Err(bad("mp4 structure"));
        }
        let size = u32::from_be_bytes(buf[pos..pos + 4].try_into().expect("4 bytes")) as usize;
        if size < 8 || size > end - pos {
            return Err(bad("mp4 structure"));
        }
        let kind = buf[pos + 4..pos + 8].try_into().expect("4 bytes");
        out.push(Node { pos, size, kind });
        pos += size;
    }
    Ok(out)
}

fn find(nodes: &[Node], kind: &[u8; 4]) -> Option<Node> {
    nodes.iter().copied().find(|n| n.kind == *kind)
}

fn atom(kind: &[u8; 4], payload: &[u8]) -> Result<Vec<u8>, AudioError> {
    let size = u32::try_from(payload.len() + 8).map_err(|_| bad("mp4 atom size"))?;
    let mut out = Vec::with_capacity(payload.len() + 8);
    out.extend_from_slice(&size.to_be_bytes());
    out.extend_from_slice(kind);
    out.extend_from_slice(payload);
    Ok(out)
}

/// `data` atom: version 0, three flag bytes (the data type), locale 0, value.
fn data_atom(flags: u32, value: &[u8]) -> Result<Vec<u8>, AudioError> {
    let mut p = flags.to_be_bytes().to_vec();
    p.extend_from_slice(&[0; 4]);
    p.extend_from_slice(value);
    atom(b"data", &p)
}

fn text_atom(kind: &[u8; 4], text: &str) -> Result<Vec<u8>, AudioError> {
    atom(kind, &data_atom(FLAG_UTF8, text.as_bytes())?)
}

fn int_atom(kind: &[u8; 4], value: u32) -> Result<Vec<u8>, AudioError> {
    // Apple writes the movement numbers as 16-bit signed integers.
    let bytes = match i16::try_from(value) {
        Ok(v) => v.to_be_bytes().to_vec(),
        Err(_) => i32::try_from(value)
            .map_err(|_| bad("series number"))?
            .to_be_bytes()
            .to_vec(),
    };
    atom(kind, &data_atom(FLAG_INT, &bytes)?)
}

fn freeform_atom(name: &str, text: &str) -> Result<Vec<u8>, AudioError> {
    let full = |s: &[u8]| [&[0u8; 4][..], s].concat();
    let mut p = atom(b"mean", &full(MEAN))?;
    p.extend(atom(b"name", &full(name.as_bytes()))?);
    p.extend(data_atom(FLAG_UTF8, text.as_bytes())?);
    atom(&FREEFORM, &p)
}

fn new_atoms(tags: &SeriesTags) -> Result<Vec<u8>, AudioError> {
    let mut out = text_atom(&MVN, tags.name)?;
    if let Some(i) = tags.index {
        out.extend(int_atom(&MVI, i)?);
    }
    if let Some(c) = tags.count {
        out.extend(int_atom(&MVC, c)?);
    }
    out.extend(freeform_atom("series", tags.name)?);
    if let Some(i) = tags.index {
        out.extend(freeform_atom("series-part", &i.to_string())?);
    }
    Ok(out)
}

/// Whether the `ilst` child is one of the atoms written here (replaced, so a second run does
/// not duplicate them).
fn is_ours(buf: &[u8], n: Node) -> Result<bool, AudioError> {
    if [MVN, MVI, MVC].contains(&n.kind) {
        return Ok(true);
    }
    if n.kind != FREEFORM {
        return Ok(false);
    }
    let kids = children(buf, n.payload(), n.end())?;
    let text = |k: &[u8; 4]| {
        find(&kids, k).and_then(|c| (c.size >= 12).then(|| &buf[c.payload() + 4..c.end()]))
    };
    let (Some(mean), Some(name)) = (text(b"mean"), text(b"name")) else {
        return Ok(false);
    };
    Ok(mean == MEAN
        && (name.eq_ignore_ascii_case(b"series") || name.eq_ignore_ascii_case(b"series-part")))
}

/// Replaces `buf[start..end]` by `with` and adds the difference to the sizes of the boxes at
/// `ancestors` (each must stay a 32-bit size). Returns the difference.
fn splice(
    buf: &mut Vec<u8>,
    ancestors: &[usize],
    start: usize,
    end: usize,
    with: &[u8],
) -> Result<i64, AudioError> {
    let delta = i64::try_from(with.len()).map_err(|_| bad("size"))?
        - i64::try_from(end - start).map_err(|_| bad("size"))?;
    for &pos in ancestors {
        let old = i64::from(u32::from_be_bytes(
            buf[pos..pos + 4].try_into().expect("4 bytes"),
        ));
        let new = u32::try_from(old + delta).map_err(|_| bad("mp4 atom size"))?;
        buf[pos..pos + 4].copy_from_slice(&new.to_be_bytes());
    }
    buf.splice(start..end, with.iter().copied());
    if buf.len() as u64 > MAX_MOOV_BYTES {
        return Err(bad("mp4 moov size"));
    }
    Ok(delta)
}

/// Puts the series atoms into `moov/udta/meta/ilst`, creating the missing levels. Returns the
/// change of the `moov` size.
fn edit_moov(moov: &mut Vec<u8>, tags: &SeriesTags) -> Result<i64, AudioError> {
    let atoms = new_atoms(tags)?;
    let top = children(moov, 8, moov.len())?;
    if find(&top, b"mvex").is_some() {
        return Err(bad("fragmented mp4"));
    }
    let hdlr = || {
        // Handler `mdir` / `appl`, as ffmpeg and iTunes write it.
        let mut p = vec![0u8; 8];
        p.extend_from_slice(b"mdir");
        p.extend_from_slice(b"appl");
        p.extend_from_slice(&[0; 9]);
        atom(b"hdlr", &p)
    };
    let meta_new = |ilst: Vec<u8>| -> Result<Vec<u8>, AudioError> {
        let mut p = vec![0u8; 4];
        p.extend(hdlr()?);
        p.extend(ilst);
        atom(b"meta", &p)
    };
    let Some(udta) = find(&top, b"udta") else {
        let new = atom(b"udta", &meta_new(atom(b"ilst", &atoms)?)?)?;
        let end = moov.len();
        return splice(moov, &[0], end, end, &new);
    };
    let in_udta = children(moov, udta.payload(), udta.end())?;
    let Some(meta) = find(&in_udta, b"meta") else {
        let new = meta_new(atom(b"ilst", &atoms)?)?;
        return splice(moov, &[0, udta.pos], udta.end(), udta.end(), &new);
    };
    // `meta` is a full box: version and flags, then the children.
    if meta.size < 12 || moov[meta.payload()..meta.payload() + 4] != [0; 4] {
        return Err(bad("mp4 meta"));
    }
    let in_meta = children(moov, meta.payload() + 4, meta.end())?;
    let Some(ilst) = find(&in_meta, b"ilst") else {
        if find(&in_meta, b"hdlr").is_none() {
            return Err(bad("mp4 meta without hdlr"));
        }
        let new = atom(b"ilst", &atoms)?;
        return splice(moov, &[0, udta.pos, meta.pos], meta.end(), meta.end(), &new);
    };
    let mut payload = Vec::new();
    for item in children(moov, ilst.payload(), ilst.end())? {
        if !is_ours(moov, item)? {
            payload.extend_from_slice(&moov[item.pos..item.end()]);
        }
    }
    payload.extend_from_slice(&atoms);
    splice(
        moov,
        &[0, udta.pos, meta.pos, ilst.pos],
        ilst.payload(),
        ilst.end(),
        &payload,
    )
}

/// Moves every chunk offset that points behind the old end of `moov` by `delta`.
fn fix_chunk_offsets(moov: &mut [u8], old_end: u64, delta: i64) -> Result<(), AudioError> {
    if delta == 0 {
        return Ok(());
    }
    let end = moov.len();
    walk_offsets(moov, 8, end, 0, old_end, delta)
}

fn walk_offsets(
    buf: &mut [u8],
    start: usize,
    end: usize,
    depth: usize,
    old_end: u64,
    delta: i64,
) -> Result<(), AudioError> {
    if depth > MAX_DEPTH {
        return Err(bad("mp4 nesting"));
    }
    let shift = |value: u64| -> Result<u64, AudioError> {
        if value < old_end {
            return Ok(value);
        }
        u64::try_from(i128::from(value) + i128::from(delta)).map_err(|_| bad("chunk offset"))
    };
    for n in children(buf, start, end)? {
        match &n.kind {
            b"trak" | b"mdia" | b"minf" | b"stbl" => {
                walk_offsets(buf, n.payload(), n.end(), depth + 1, old_end, delta)?;
            }
            kind @ (b"stco" | b"co64") => {
                let wide = kind == b"co64";
                let width = if wide { 8 } else { 4 };
                if n.size < 16 {
                    return Err(bad("mp4 chunk table"));
                }
                let count = u32::from_be_bytes(
                    buf[n.payload() + 4..n.payload() + 8]
                        .try_into()
                        .expect("4 bytes"),
                ) as usize;
                let table = n.payload() + 8;
                if count.checked_mul(width).and_then(|b| b.checked_add(table)) != Some(n.end()) {
                    return Err(bad("mp4 chunk table"));
                }
                for i in 0..count {
                    let at = table + i * width;
                    if wide {
                        let v = u64::from_be_bytes(buf[at..at + 8].try_into().expect("8 bytes"));
                        buf[at..at + 8].copy_from_slice(&shift(v)?.to_be_bytes());
                    } else {
                        let v = u64::from(u32::from_be_bytes(
                            buf[at..at + 4].try_into().expect("4 bytes"),
                        ));
                        let new = u32::try_from(shift(v)?).map_err(|_| bad("chunk offset"))?;
                        buf[at..at + 4].copy_from_slice(&new.to_be_bytes());
                    }
                }
            }
            _ => {}
        }
    }
    Ok(())
}

/// The series atoms read back by walking the same structure (for tests and verification).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SeriesRead {
    pub movement_name: Option<String>,
    pub movement_index: Option<u32>,
    pub movement_count: Option<u32>,
    pub series: Option<String>,
    pub series_part: Option<String>,
}

/// Reads the series atoms of the MP4 at `path` (only `moov` is read into memory).
pub fn read_series_tags(path: &Path) -> Result<SeriesRead, AudioError> {
    let mut file = File::open(path)?;
    let len = file.metadata()?.len();
    let top = scan_top_level(&mut file, len)?;
    let moov_box = top
        .iter()
        .find(|b| b.kind == *b"moov")
        .ok_or(bad("mp4 without moov"))?;
    let mut moov = vec![0u8; usize::try_from(moov_box.size).map_err(|_| bad("mp4 moov size"))?];
    file.seek(SeekFrom::Start(moov_box.pos))?;
    file.read_exact(&mut moov)?;
    let mut read = SeriesRead::default();
    let top = children(&moov, 8, moov.len())?;
    let Some(udta) = find(&top, b"udta") else {
        return Ok(read);
    };
    let Some(meta) = find(&children(&moov, udta.payload(), udta.end())?, b"meta") else {
        return Ok(read);
    };
    let in_meta = children(&moov, meta.payload() + 4, meta.end())?;
    let Some(ilst) = find(&in_meta, b"ilst") else {
        return Ok(read);
    };
    for item in children(&moov, ilst.payload(), ilst.end())? {
        let kids = children(&moov, item.payload(), item.end())?;
        let data = |n: Node| (n.size >= 16).then(|| &moov[n.payload() + 8..n.end()]);
        let value = |k: &[u8; 4]| find(&kids, k).and_then(data);
        let text = |b: &[u8]| String::from_utf8(b.to_vec()).ok();
        let int = |b: &[u8]| match b.len() {
            2 => Some(u32::from(u16::from_be_bytes([b[0], b[1]]))),
            4 => Some(u32::from_be_bytes([b[0], b[1], b[2], b[3]])),
            _ => None,
        };
        match item.kind {
            MVN => read.movement_name = value(b"data").and_then(text),
            MVI => read.movement_index = value(b"data").and_then(int),
            MVC => read.movement_count = value(b"data").and_then(int),
            FREEFORM => {
                let name = find(&kids, b"name")
                    .filter(|n| n.size >= 12)
                    .map(|n| &moov[n.payload() + 4..n.end()]);
                match name {
                    Some(b"series") => read.series = value(b"data").and_then(text),
                    Some(b"series-part") => read.series_part = value(b"data").and_then(text),
                    _ => {}
                }
            }
            _ => {}
        }
    }
    Ok(read)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tags() -> SeriesTags<'static> {
        SeriesTags {
            name: "Reihe",
            index: Some(2),
            count: None,
        }
    }

    #[test]
    fn atoms_are_laid_out_as_itunes_writes_them() {
        let a = text_atom(&MVN, "Ab").unwrap();
        assert_eq!(&a[4..8], &MVN);
        assert_eq!(&a[8..12], &[0, 0, 0, 18]);
        assert_eq!(&a[12..16], b"data");
        assert_eq!(&a[16..20], &[0, 0, 0, 1]);
        assert_eq!(&a[20..24], &[0; 4]);
        assert_eq!(&a[24..], b"Ab");
        let i = int_atom(&MVI, 3).unwrap();
        assert_eq!(&i[16..20], &[0, 0, 0, 21]);
        assert_eq!(&i[24..], &[0, 3]);
        let f = freeform_atom("series", "x").unwrap();
        assert_eq!(&f[4..8], b"----");
        assert_eq!(&f[12..16], b"mean");
        assert!(f.windows(6).any(|w| w == b"series"));
    }

    #[test]
    fn broken_input_is_rejected_before_anything_is_written() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("a.m4a");
        for bytes in [
            &b""[..],
            b"not an mp4 at all",
            // ftyp, then a box that claims more than the file has.
            b"\0\0\0\x10ftypM4A \0\0\0\0\0\0\x01\0moov",
        ] {
            std::fs::write(&p, bytes).unwrap();
            assert!(add_series_tags(&p, &tags()).is_err());
            assert_eq!(std::fs::read(&p).unwrap(), bytes);
        }
        let empty = SeriesTags { name: "", ..tags() };
        assert!(add_series_tags(&p, &empty).is_err());
    }
}
