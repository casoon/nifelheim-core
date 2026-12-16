//! Import of a model from a local Hugging Face hub cache: no network, hash-checked.

mod common;

use std::{os::unix::fs::MetadataExt, path::Path};

use common::*;
use nifelheim_core::{Core, CoreError, ImportMode};
use nifelheim_engine::MockEngine;
use nifelheim_models::{CommercialStatus, Manifest, ModelError};

/// Builds `<hub>/models--mock--tts/snapshots/<rev>/weights.bin -> ../../blobs/<hash>` like the
/// real hub layout and returns the blob path.
fn fake_hub(hub: &Path, manifest: &Manifest, content: &[u8]) -> std::path::PathBuf {
    let snap = hub
        .join("models--mock--tts/snapshots")
        .join(&manifest.revision);
    std::fs::create_dir_all(&snap).unwrap();
    let blobs = hub.join("models--mock--tts/blobs");
    std::fs::create_dir_all(&blobs).unwrap();
    let blob = blobs.join("0123abcd");
    std::fs::write(&blob, content).unwrap();
    std::os::unix::fs::symlink("../../blobs/0123abcd", snap.join("weights.bin")).unwrap();
    // Files outside the manifest are ignored.
    std::fs::write(blobs.join("readme"), b"x").unwrap();
    std::os::unix::fs::symlink("../../blobs/readme", snap.join("README.md")).unwrap();
    blob
}

async fn open_empty(data: &Path, manifest: Manifest) -> Core<MockEngine> {
    let cfg = config(data, manifest, &Probe::new(8_000));
    Core::open(cfg, MockEngine::default()).await.unwrap()
}

async fn manifest() -> Manifest {
    let scratch = tempfile::tempdir().unwrap();
    install_mock_model(scratch.path(), CommercialStatus::Allowed).await
}

#[tokio::test]
async fn hard_links_verified_files_without_network() {
    let (hub, data) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let m = manifest().await;
    let blob = fake_hub(hub.path(), &m, WEIGHTS);
    let core = open_empty(data.path(), m.clone()).await;

    let report = core
        .import_model_from_hf_cache(MODEL_ID, hub.path(), ImportMode::HardLink)
        .await
        .unwrap();
    assert_eq!(
        (
            report.files_linked,
            report.files_copied,
            report.files_present
        ),
        (1, 0, 0)
    );
    assert_eq!(report.bytes, WEIGHTS.len() as u64);
    core.verify_model(MODEL_ID).await.unwrap();
    let placed = data
        .path()
        .join("models/mock--tts")
        .join(&m.revision)
        .join("weights.bin");
    assert_eq!(
        std::fs::metadata(&placed).unwrap().ino(),
        std::fs::metadata(&blob).unwrap().ino()
    );
    assert!(core.list_models().await[0].installed);

    // Second run changes nothing.
    let again = core
        .import_model_from_hf_cache(MODEL_ID, hub.path(), ImportMode::HardLink)
        .await
        .unwrap();
    assert_eq!((again.files_linked, again.files_present), (0, 1));
}

#[tokio::test]
async fn copy_mode_makes_an_independent_file() {
    let (hub, data) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let m = manifest().await;
    let blob = fake_hub(hub.path(), &m, WEIGHTS);
    let core = open_empty(data.path(), m.clone()).await;
    let report = core
        .import_model_from_hf_cache(MODEL_ID, hub.path(), ImportMode::Copy)
        .await
        .unwrap();
    assert_eq!((report.files_linked, report.files_copied), (0, 1));
    let placed = data
        .path()
        .join("models/mock--tts")
        .join(&m.revision)
        .join("weights.bin");
    assert_ne!(
        std::fs::metadata(&placed).unwrap().ino(),
        std::fs::metadata(&blob).unwrap().ino()
    );
    core.verify_model(MODEL_ID).await.unwrap();
}

#[tokio::test]
async fn tampered_blob_is_rejected_and_leaves_nothing() {
    let (hub, data) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let m = manifest().await;
    // Same size, different content.
    let mut bad = WEIGHTS.to_vec();
    bad[0] ^= 0xff;
    fake_hub(hub.path(), &m, &bad);
    let core = open_empty(data.path(), m.clone()).await;
    for mode in [ImportMode::HardLink, ImportMode::Copy] {
        let err = core
            .import_model_from_hf_cache(MODEL_ID, hub.path(), mode)
            .await
            .unwrap_err();
        assert!(matches!(
            err,
            CoreError::Model(ModelError::ChecksumMismatch { .. })
        ));
        assert_eq!(err.code(), "checksum_mismatch");
    }
    let dir = data.path().join("models/mock--tts").join(&m.revision);
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
    assert!(!core.list_models().await[0].installed);
}

#[tokio::test]
async fn wrong_size_missing_snapshot_and_unknown_model() {
    let (hub, data) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let m = manifest().await;
    let core = open_empty(data.path(), m.clone()).await;
    let missing = core
        .import_model_from_hf_cache(MODEL_ID, hub.path(), ImportMode::HardLink)
        .await
        .unwrap_err();
    assert!(matches!(missing, CoreError::NotFound(_)));

    fake_hub(hub.path(), &m, b"short");
    let err = core
        .import_model_from_hf_cache(MODEL_ID, hub.path(), ImportMode::HardLink)
        .await
        .unwrap_err();
    assert!(matches!(
        err,
        CoreError::Model(ModelError::SizeMismatch { .. })
    ));
    let err = core
        .import_model_from_hf_cache("nope", hub.path(), ImportMode::HardLink)
        .await
        .unwrap_err();
    assert!(matches!(err, CoreError::Model(ModelError::UnknownModel)));
}

#[tokio::test]
async fn component_files_come_from_their_own_snapshot() {
    use nifelheim_domain::SafePath;
    use nifelheim_models::{Component, License, ManifestFile, sha256_file};

    let (hub, data) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let mut m = manifest().await;
    fake_hub(hub.path(), &m, WEIGHTS);
    let revision = "b143914b3e912278104824da706edc9c2d317c4e";
    let tokenizer = b"tokenizer weights";
    let snap = hub
        .path()
        .join("models--mock--tokenizer/snapshots")
        .join(revision);
    std::fs::create_dir_all(&snap).unwrap();
    std::fs::write(snap.join("model.safetensors"), tokenizer).unwrap();
    m.components = vec![Component {
        mount: SafePath::new("speech_tokenizer").unwrap(),
        source_repo: "mock/tokenizer".into(),
        revision: revision.into(),
        files: vec![ManifestFile {
            path: SafePath::new("model.safetensors").unwrap(),
            size_bytes: Some(tokenizer.len() as u64),
            sha256: Some(sha256_file(&snap.join("model.safetensors")).await.unwrap()),
        }],
        license: License {
            spdx: "Apache-2.0".into(),
            notice: String::new(),
        },
    }];
    let core = open_empty(data.path(), m.clone()).await;
    let report = core
        .import_model_from_hf_cache(MODEL_ID, hub.path(), ImportMode::Copy)
        .await
        .unwrap();
    assert_eq!(report.files_copied, 2);
    core.verify_model(MODEL_ID).await.unwrap();
    let placed = data
        .path()
        .join("models/mock--tts")
        .join(&m.revision)
        .join("speech_tokenizer/model.safetensors");
    assert_eq!(std::fs::read(placed).unwrap(), tokenizer);

    // Without the component's snapshot nothing is imported.
    std::fs::remove_dir_all(hub.path().join("models--mock--tokenizer")).unwrap();
    let data2 = tempfile::tempdir().unwrap();
    let core = open_empty(data2.path(), m).await;
    let err = core
        .import_model_from_hf_cache(MODEL_ID, hub.path(), ImportMode::Copy)
        .await
        .unwrap_err();
    assert!(matches!(err, CoreError::NotFound(_)));
}
