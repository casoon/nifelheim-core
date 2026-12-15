//! Engine abstraction for nifelheim: the `Engine` trait, capability matrix, versioned worker
//! protocol (line-delimited JSON over stdin/stdout), cooperative cancellation, external worker
//! process control, a deterministic `MockEngine` and a reusable contract test suite.
//!
//! Privacy rule (NFR-08): no user text or audio data appears in errors or `Debug` output.

mod cancel;
mod capability;
mod contract;
mod convert;
mod direction;
mod engine;
mod error;
mod mock;
mod process;
mod protocol;
mod serve;

pub use cancel::CancellationToken;
pub use capability::{CapabilityEntry, CapabilityMatrix};
pub use contract::{ContractFailure, run_contract_suite};
pub use convert::{
    ConversionSupport, ConvertRequest, GuardedConverter, UnsupportedConverter, VC_UNSUPPORTED,
    VERIFIED_VC_MODELS, VoiceConverter,
};
pub use direction::{DirectionEntry, DirectionMatrix, direction_support};
pub use engine::{Engine, ProgressSender};
pub use error::EngineError;
pub use mock::{MockConfig, MockEngine};
pub use process::{ModelDirResolver, ProcessEngine, WorkerConfig};
pub use protocol::{
    AudioMeta, FIXED_VOICE_PROTOCOL_VERSION, GenerateOutput, GenerateRequest, HealthReport,
    HostMessage, MAX_LINE_BYTES, MIN_PROTOCOL_VERSION, MODEL_DIR_PROTOCOL_VERSION,
    PROTOCOL_VERSION, Progress, ProtocolError, STYLE_PROTOCOL_VERSION,
    VOICE_REFERENCE_PROTOCOL_VERSION, WorkerMessage, decode_line, encode_line, ensure_within,
};
pub use serve::serve;
