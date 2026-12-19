//! Model manifests, registry, cache layout, resumable verified downloads,
//! compatibility checks and resource snapshots for nifelheim.
//!
//! No model is ever downloaded implicitly; all network access goes through
//! [`Downloader`] with an explicit base URL.

mod cache;
mod compat;
mod download;
mod error;
mod manifest;
mod registry;
mod resources;

pub use cache::ModelCache;
pub use compat::{
    CompatReason, Compatibility, FixedMemoryProbe, LicenseMode, MemoryProbe, SysinfoMemoryProbe,
    check_compatibility,
};
pub use download::{Downloader, Progress, sha256_file};
pub use error::ModelError;
pub use manifest::{
    CommercialStatus, Component, FixedVoice, FixedVoiceProvenance, License, Manifest, ManifestFile,
    REMOTE_PROVIDERS, RemoteModel, RuntimeRequirement, SCHEMA_VERSION, SourceFile,
    valid_fixed_voice_id,
};
pub use registry::Registry;
pub use resources::{ResourceSampler, ResourceSnapshot};
