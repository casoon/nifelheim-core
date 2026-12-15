//! Portable project files, manuscript import, source map and text diff (ADR 0004).
//!
//! Depends on `nifelheim-domain` only (ids, `SafePath`) plus format parsers. The ONML AST is
//! not known here: the diff works on neutral [`Segment`]s that `nifelheim-core` derives from an
//! ONML document. No network, no UI, no model. Errors carry codes and offsets, never
//! manuscript text or paths (NFR-08).

mod bible;
mod diff;
mod direction;
mod error;
mod fsutil;
mod import;
mod manuscript;
mod projectfile;
mod sourcemap;
mod store;
mod text;
mod update;

pub use bible::{
    BIBLE_VERSION, BibleError, BibleFinding, BibleFindingCode, Candidate, Character,
    CharacterBible, CharacterRole, Evidence, MAX_BIBLE_BYTES, Relation, SuggestOptions, read_bible,
    suggest_candidates, write_bible,
};
pub use diff::{Finding, FindingCode, Report, ReviewItem, Segment, SegmentKind, check};
pub use direction::{
    BlockDirection, Direction, DirectionParams, DirectionPoint, DirectionSpan, PointKind, RoleDecl,
    SpanKind, StyleDecl,
};
pub use error::{ImportError, ProjectError};
pub use fsutil::{TEMP_SUFFIX, write_atomic};
pub use import::{
    EvalFinding, MAX_ORIGINAL_BYTES, MAX_TYPST_ARG_NODES, MAX_TYPST_DECLARATIONS, MAX_TYPST_DEPTH,
    MAX_TYPST_EVAL_DUMP_BYTES, MAX_TYPST_FINDINGS, MAX_TYPST_MAP_ENTRIES, MAX_TYPST_NODES,
    MAX_TYPST_PAYLOAD_BYTES, MAX_TYPST_PIECES, MAX_TYPST_SOURCE_BYTES, MAX_TYPST_STRING_BYTES,
    TYPST_EM_LEVELS, TYPST_EVAL_FILE_KIND, TYPST_EVAL_LABEL, TYPST_FUNCTIONS, TYPST_MAP_VERSION,
    TYPST_MAP_VERSION_EVALUATED, TYPST_PACKAGE_MAJOR_MINOR, TYPST_PACKAGE_NAME,
    TYPST_PARAMETER_RANGES, TYPST_PAUSE_MS, TypstFinding, TypstFindingCode, TypstImport, TypstMap,
    TypstMapEntry, TypstMapFile, TypstSource, import, import_typst, import_typst_evaluated,
    import_typst_files, typst_function_signatures, typst_package_imports,
};
pub use manuscript::{Block, BlockKind, Chapter, ImportFormat, Manuscript};
pub use projectfile::{
    PROJECT_FILE, PROJECT_SCHEMA_VERSION, ProjectFile, ProjectMigration, load_project_file, now_ms,
    validate_name, write_project_file,
};
pub use sourcemap::{SOURCE_MAP_VERSION, SourceEntry, SourceMap};
pub use store::{
    BIBLE_FILE, EXTRACTED_FILE, MANUSCRIPT_DIR, MANUSCRIPT_INDEX, SOURCE_MAP_FILE, load_bible,
    load_manuscript, load_source_map, save_bible, save_manuscript, save_source_map,
    verify_original,
};
pub use text::{collapse_whitespace, normalize, sha256_hex};
pub use update::{
    BibleCarry, BlockDiff, BlockMatch, carry_bible, diff_blocks, map_range, replace_manuscript,
    text_boundaries,
};
