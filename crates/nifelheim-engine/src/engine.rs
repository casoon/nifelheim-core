use std::future::Future;

use nifelheim_domain::{JobId, ModelRef};
use tokio::sync::mpsc::UnboundedSender;

use crate::{
    CancellationToken, CapabilityMatrix, EngineError, GenerateOutput, GenerateRequest,
    HealthReport, Progress,
};

/// Optional channel for progress events of a `generate` call.
pub type ProgressSender = Option<UnboundedSender<Progress>>;

/// Backend-independent engine contract (see `run_contract_suite`).
///
/// Semantics:
/// - `generate` requires the model to be loaded (`InvalidInput` otherwise), the capability to be
///   supported by the model variant (`UnsupportedCapability`) and non-empty text (`InvalidInput`).
/// - Cancellation (via the token or `cancel(job)`) ends `generate` with `ErrorClass::Cancelled`.
/// - `cancel` of an unknown or finished job is a no-op that succeeds.
/// - The returned audio path lies strictly inside `request.output_dir`.
pub trait Engine: Send + Sync {
    /// Capability matrix per model and variant.
    fn capabilities(&self) -> CapabilityMatrix;

    fn load(&self, model: &ModelRef) -> impl Future<Output = Result<(), EngineError>> + Send;

    fn unload(&self, model: &ModelRef) -> impl Future<Output = Result<(), EngineError>> + Send;

    fn generate(
        &self,
        request: GenerateRequest,
        cancel: CancellationToken,
        progress: ProgressSender,
    ) -> impl Future<Output = Result<GenerateOutput, EngineError>> + Send;

    /// Requests cancellation of a running job.
    fn cancel(&self, job: JobId) -> impl Future<Output = Result<(), EngineError>> + Send;

    fn health(&self) -> impl Future<Output = Result<HealthReport, EngineError>> + Send;
}

impl<E: Engine> Engine for std::sync::Arc<E> {
    fn capabilities(&self) -> CapabilityMatrix {
        self.as_ref().capabilities()
    }
    async fn load(&self, model: &ModelRef) -> Result<(), EngineError> {
        self.as_ref().load(model).await
    }
    async fn unload(&self, model: &ModelRef) -> Result<(), EngineError> {
        self.as_ref().unload(model).await
    }
    async fn generate(
        &self,
        request: GenerateRequest,
        cancel: CancellationToken,
        progress: ProgressSender,
    ) -> Result<GenerateOutput, EngineError> {
        self.as_ref().generate(request, cancel, progress).await
    }
    async fn cancel(&self, job: JobId) -> Result<(), EngineError> {
        self.as_ref().cancel(job).await
    }
    async fn health(&self) -> Result<HealthReport, EngineError> {
        self.as_ref().health().await
    }
}
