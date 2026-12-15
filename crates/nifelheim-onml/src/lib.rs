//! ONML 1.0 (`urn:opennarration:onml:1`): parser, typed AST, deterministic writer, validator,
//! parameter resolution, machine-readable schema and SSML export.
//!
//! No audio, UI or model dependency. Errors are structured ([`Diagnostic`]) and never contain
//! user text.

mod ast;
mod error;
mod ids;
mod json;
mod parse;
mod resolve;
mod schema;
mod ssml;
mod validate;
mod version;
mod write;

pub use ast::*;
pub use error::{Diagnostic, ErrorCode, diagnostics_json};
pub use ids::{all_ids, id_from_bits, is_opaque_id, new_id, new_id_with};
pub use json::Json;
pub use parse::{
    MAX_ATTRIBUTES, MAX_DEPTH, MAX_INPUT_BYTES, MAX_NODES, analyze, analyze_bytes, is_valid_id,
    parse, parse_bytes,
};
pub use resolve::{Resolved, ResolvedSegment, Source, resolve_document, resolve_params};
pub use schema::{
    AttrSpec, DEFAULT_STYLE, ElementSpec, MAX_ID_LEN, PAUSE_MS_MAX, ParamRange, StandardStyle,
    elements, em_levels, is_standard_style, parameter_ranges, schema_json, standard_styles,
};
pub use ssml::{LossEntry, LossKind, LossReport, SsmlExport, to_ssml};
pub use validate::validate;
pub use version::{
    CURRENT as CURRENT_VERSION, LEGACY_NFML_NAMESPACE, LEGACY_OAML_NAMESPACE, LegacyKind,
    NAMESPACE, Version, can_migrate, migrate,
};
pub use write::write;
