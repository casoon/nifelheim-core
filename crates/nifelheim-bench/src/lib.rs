//! Reproducible benchmark suites over `nifelheim-core` (ADR 0016).
//!
//! Measures and computes only with what was measured. A value that could not be measured is
//! `null`; nothing is estimated or filled in. With a fake engine the report says
//! `synthetic: true`.

mod runner;
mod stats;
mod suite;

pub use runner::{
    Environment, ErrorInfo, Memory, ModelReport, Quality, QualityFinding, Report, RunInfo,
    RunReport, run,
};
pub use stats::Stats;
pub use suite::{SCHEMA_VERSION as SUITE_SCHEMA_VERSION, Suite};

use nifelheim_core::CoreError;
use nifelheim_domain::ErrorClass;

#[derive(Debug, thiserror::Error)]
pub enum BenchError {
    #[error("invalid suite: {0}")]
    InvalidSuite(&'static str),
    #[error(transparent)]
    Core(#[from] CoreError),
}

impl BenchError {
    pub fn class(&self) -> ErrorClass {
        match self {
            Self::InvalidSuite(_) => ErrorClass::InvalidInput,
            Self::Core(e) => e.class(),
        }
    }

    pub fn code(&self) -> String {
        match self {
            Self::InvalidSuite(_) => "invalid_suite".into(),
            Self::Core(e) => e.code(),
        }
    }
}
