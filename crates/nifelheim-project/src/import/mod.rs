//! Manuscript importers. Each format yields raw blocks; [`Manuscript::from_raw`] freezes the
//! text, assigns block ids and codepoint offsets. The original bytes are only hashed here;
//! archiving them is the job of `store`.

mod docx;
mod epub;
mod html;
mod markdown;
mod txt;
mod typst;

use crate::{
    error::{ImportError, ProjectError},
    manuscript::{BlockKind, ImportFormat, Manuscript, RawBlock},
    text::sha256_hex,
};

pub use typst::{
    EvalFinding, MAX_TYPST_ARG_NODES, MAX_TYPST_DECLARATIONS, MAX_TYPST_DEPTH,
    MAX_TYPST_EVAL_DUMP_BYTES, MAX_TYPST_FINDINGS, MAX_TYPST_MAP_ENTRIES, MAX_TYPST_NODES,
    MAX_TYPST_PAYLOAD_BYTES, MAX_TYPST_PIECES, MAX_TYPST_SOURCE_BYTES, MAX_TYPST_STRING_BYTES,
    TYPST_EM_LEVELS, TYPST_EVAL_FILE_KIND, TYPST_EVAL_LABEL, TYPST_FUNCTIONS, TYPST_MAP_VERSION,
    TYPST_MAP_VERSION_EVALUATED, TYPST_PACKAGE_MAJOR_MINOR, TYPST_PACKAGE_NAME,
    TYPST_PARAMETER_RANGES, TYPST_PAUSE_MS, TypstFinding, TypstFindingCode, TypstImport, TypstMap,
    TypstMapEntry, TypstMapFile, TypstSource, import_typst, import_typst_evaluated,
    import_typst_files, typst_function_signatures, typst_package_imports,
};

/// Largest accepted manuscript file.
pub const MAX_ORIGINAL_BYTES: usize = 128 * 1024 * 1024;

/// Imports `bytes` as `format`. Pure: no file system access, no network.
pub fn import(format: ImportFormat, bytes: &[u8]) -> Result<Manuscript, ProjectError> {
    if bytes.len() > MAX_ORIGINAL_BYTES {
        return Err(ImportError::TooLarge.into());
    }
    let raw = match format {
        ImportFormat::Txt => txt::parse(bytes)?,
        ImportFormat::Markdown => markdown::parse(bytes)?,
        ImportFormat::Epub => epub::parse(bytes)?,
        ImportFormat::Html => html::parse(bytes)?,
        ImportFormat::Docx => docx::parse(bytes)?,
        ImportFormat::Typst => typst::parse(bytes)?,
    };
    Manuscript::from_raw(format, sha256_hex(bytes), raw)
}

/// A new chapter starts at every heading of the shallowest level that occurs.
pub(crate) fn assign_chapters_by_heading(raw: &mut [RawBlock]) {
    let level = raw
        .iter()
        .filter_map(|b| match b.kind {
            BlockKind::Heading { level } => Some(level),
            _ => None,
        })
        .min();
    let mut chapter = 0;
    for b in raw {
        if matches!(b.kind, BlockKind::Heading { level: l } if Some(l) == level) {
            chapter += 1;
        }
        b.chapter = chapter;
    }
}
