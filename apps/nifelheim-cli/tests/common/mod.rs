//! Helpers shared by the end-to-end tests of the binary.

use std::{path::Path, time::Duration};

use nifelheim_core::{Core, CoreConfig, CoreError};
use nifelheim_engine::MockEngine;

/// The terms of use are accepted once per data directory (ADR 0024).
#[allow(dead_code)]
pub fn accept_terms(data: &std::path::Path) {
    if !data.join("terms.jsonl").exists() {
        nifelheim_core::terms::accept(
            data,
            &nifelheim_core::Actor::human("test"),
            nifelheim_core::terms::TermsLang::De,
        )
        .unwrap();
    }
}

/// Opens a core on `data` for test setup (idle, no resource stream).
///
/// A child process that another test thread of this process just forked still holds a copy of
/// the store lock file until its `exec` closes it, so a core that was dropped a moment ago can
/// report `Locked` for a few milliseconds. Only that is retried; every other error panics.
pub async fn open_core(data: &Path) -> Core<MockEngine> {
    let mut attempts = 0;
    loop {
        let mut config = CoreConfig::new(data);
        config.resource_interval = None;
        match Core::open(config, MockEngine::default()).await {
            Ok(core) => {
                core.terms_accept(
                    &nifelheim_core::Actor::human("test"),
                    nifelheim_core::terms::TermsLang::De,
                )
                .unwrap();
                return core;
            }
            Err(CoreError::Locked) if attempts < 200 => {
                attempts += 1;
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
            Err(e) => panic!("cannot open the core: {e}"),
        }
    }
}
