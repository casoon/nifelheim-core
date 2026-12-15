//! Dialog production (ADR 0011): a script of roles, lines, explicit pauses, style
//! and volume per line (`DIA-01`, `DIA-03`), a lossless Markdown form (`DIA-04`) and the mix with
//! per-role tracks on one time base (`DIA-05`).
//!
//! A dialog is rendered through the machinery of the audiobook: [`DialogScript::to_document`]
//! turns the script into an ONML document (one chapter, one `say` per line, `pause` blocks),
//! the casting binds roles to voice profiles and the render plan, segment versions, retries and
//! the export gate work unchanged. Because the casting binds a *role* to a profile, changing
//! the profile of one role invalidates exactly the segments of that role (`DIA-02`).
//!
//! Findings and errors carry codes, line numbers and segment ids, never script text (NFR-08).

mod markdown;
mod mix;
mod script;

pub use markdown::{from_markdown, merge_ids, to_markdown};
pub use mix::{DialogMix, Placement, mix_dialog, role_tracks};
pub use script::{
    DIALOG_CHAPTER, DIALOG_FILE, DIALOG_VERSION, DialogCode, DialogError, DialogFinding,
    DialogScript, Item, Line, MAX_DIALOG_BYTES, load_dialog, parse_dialog, save_dialog,
};
