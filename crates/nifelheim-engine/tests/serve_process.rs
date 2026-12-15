//! `ProcessEngine` against a `MockEngine` served by the `mock_worker` binary over real pipes.

use nifelheim_engine::{ProcessEngine, WorkerConfig, run_contract_suite};

#[tokio::test]
async fn process_engine_passes_contract_against_served_mock() {
    let engine = ProcessEngine::spawn(WorkerConfig::new(env!("CARGO_BIN_EXE_mock_worker")))
        .await
        .expect("spawn mock worker");
    assert_eq!(engine.worker_name(), "mock-worker");
    assert_eq!(
        engine.protocol_version(),
        nifelheim_engine::PROTOCOL_VERSION
    );
    run_contract_suite(&engine).await.expect("contract suite");
    engine.shutdown().await.expect("shutdown");
}
