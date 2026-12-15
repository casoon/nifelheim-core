//! Pure domain types and rules for nifelheim. No I/O, no dependency on other nifelheim crates.

mod direction;
mod error;
mod id;
mod job;
mod model;
mod path;

pub use direction::{DirectionParam, DirectionSupport};
pub use error::{Capability, DomainError, ErrorClass};
pub use id::{AssetId, IdParseError, JobId, ProjectId, SegmentId, VoiceId};
pub use job::JobState;
pub use model::{ModelRef, ModelVariant, VoiceProfile};
pub use path::{PathError, SafePath};
