//! Test helper: serves a `MockEngine` over stdin/stdout using the worker protocol.

use std::sync::Arc;

use nifelheim_engine::{MockEngine, serve};

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let engine = Arc::new(MockEngine::default());
    if serve(
        engine,
        "mock-worker",
        tokio::io::stdin(),
        tokio::io::stdout(),
    )
    .await
    .is_err()
    {
        std::process::exit(1);
    }
}
