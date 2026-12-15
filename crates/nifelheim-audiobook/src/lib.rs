//! Casting, style resolution and capability evaluation for audiobook production
//! (ADR 0007).
//!
//! `casting.json` binds roles to voice profiles, separate from the `.onml`. Switching between
//! single narrator and ensemble changes bindings only. [`build_plan`] resolves every spoken
//! segment, binds it, checks it against the capabilities of the model revision and returns
//! findings, review hints and fingerprints for selective invalidation. No audio, UI or model
//! here. The crate also holds the deterministic [`RenderPlan`] (speech, silence and marker nodes),
//! persistent segment versions with release states ([`SegmentStore`]), the resumable
//! [`run`] loop with quality retries and the export gate ([`export_blockers`]). Findings carry
//! codes and ids, never manuscript text (NFR-08).

mod audibility;
mod capability;
mod casting;
pub mod convert;
pub mod dialog;
mod error;
mod gate;
mod locks;
mod modes;
mod montage;
mod parts;
mod plan;
mod production;
mod render_plan;
mod resolve;
mod runner;
mod sortkey;
mod store;
mod timemap;
mod versions;

pub use audibility::{Audibility, SourceClass, Voicing, class_of, muted_summary};
pub use capability::{Unsupported, locked_styles, style_cue, unsupported_for};
pub use casting::{
    CASTING_FILE, CASTING_VERSION, Casting, MAX_CASTING_BYTES, Mode, Note, NoteCode, Pin,
    RoleModel, Target, UnsupportedStyle, model_key,
};
pub use error::{BookError, CastingError};
pub use gate::{
    Blocker, BlockerCode, SegmentStatus, export_blockers, export_blockers_with, status,
};
pub use locks::{
    LOCKS_FILE, LOCKS_VERSION, LockState, LockStore, Unlock, lock_state, selected_hash,
};
pub use modes::{AutoOutcome, Proposal};
pub use montage::{
    DEFAULT_OUTPUT_SAMPLE_RATE, Gap, OUTPUT_SAMPLE_RATES, Preview, SoundPlan, TimedChapter,
    TimedNode, assemble_chapter, assemble_chapter_timed, assemble_preview, book_format,
    measure_groups, output_format, resampled_segments,
};
pub use parts::{
    PARTS_FILE, PARTS_VERSION, PartEntry, PartsFile, PartsFinding, PartsFormat, build_parts,
    check_parts, export_parts, file_name,
};
pub use plan::{
    CastPlan, CastSegment, Code, EffectiveStyle, Entry, Fallback, Fingerprint, PlanInput, Stale,
    StyleCue, VoiceFlavor, VoiceStatus, build_plan, stale_between,
};
pub use production::{
    Approval, ApproveOutcome, ApproveScope, CheckFinding, Counts, Group, PRODUCTION_FILE,
    PRODUCTION_VERSION, PartState, PartStatus, Pass, PassState, PassStatus, ProductionStatus,
    ProductionStore, Progress, Refusal, Selector, SyncReport, approve, check_production,
    default_passes, part_state, part_statuses, pass_nodes, production_status, weight,
};
pub use render_plan::{
    ChapterPlan, DEFAULT_CHAPTER_GAP_MS, MarkerNode, MontageOptions, Node, NodeKind, PlanDiff,
    RENDER_PLAN_VERSION, RenderInput, RenderPlan, SilenceNode, SilenceReason, SpeechNode,
    build_render_plan, diff_plans,
};
pub use resolve::{
    SpeechSegment, base_standard_style, segments, segments_audible, style_needs_prompt,
};
pub use runner::{Checker, Rendered, RunOptions, RunReport, Synth, SynthError, run, run_nodes};
pub use sortkey::{between as key_between, is_valid_key, spread as key_spread};
pub use store::{Migration, casting_path, load_casting, parse_casting, save_casting};
pub use timemap::{
    ChapterEntry, ChapterSpan, DELAY_MEASURED, DELAY_NOT_MEASURED, EncoderInfo, Item, MasterRef,
    OutputRef, Peaks, SilenceKind, SourceRef, TIMEMAP_FILE, TIMEMAP_FORMAT, TIMEMAP_VERSION,
    Timemap, TimemapFinding, chapter_items, frames_to_ms,
};
pub use versions::{
    Disposition, OverrideRecord, ReleaseState, STATE_DIR, STATE_FILE, STATE_VERSION, SegmentRecord,
    SegmentStore, Version,
};
