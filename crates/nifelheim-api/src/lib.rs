//! Local gateway of nifelheim over `nifelheim-core` (ADR 0014): versioned DTOs and the unified
//! error ([`dto`]), the transport-neutral [`service::Service`] that REST and MCP share, the
//! path policy ([`paths`]) and, with the `rest` feature, the Axum router with its loopback and
//! token guard ([`rest`]), the token ([`auth`]) and the gateway file ([`gateway`]).
//!
//! No database and no business logic of its own: rights, model integrity, job states and
//! cancellation are the core's. Nothing here logs or returns manuscript text, audio or paths
//! of the user's machine (NFR-08).

pub mod dto;
pub mod paths;
pub mod service;

#[cfg(feature = "rest")]
pub mod auth;
#[cfg(feature = "rest")]
pub mod gateway;
#[cfg(feature = "rest")]
pub mod limit;
#[cfg(feature = "rest")]
pub mod rest;

pub use dto::{ApiError, ErrorClassName, SCHEMA_VERSION};
pub use nifelheim_core::Actor;
pub use service::{AsrConfig, Service, ServiceOptions};
