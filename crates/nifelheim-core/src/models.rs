//! Model service: catalog with compatibility, install, verify, remove (MOD-01..04, SEC-04/05).

use std::path::{Path, PathBuf};

use nifelheim_engine::Engine;
use nifelheim_models::{
    Compatibility, Downloader, Manifest, ModelError, check_compatibility, sha256_file,
};

use crate::{Core, CoreError, Event, event::EventBus};

/// Catalog entry with the current compatibility verdict.
#[derive(Debug, Clone)]
pub struct ModelEntry {
    pub manifest: Manifest,
    /// Measured peak RAM against the memory available right now, plus the license policy.
    pub compatibility: Compatibility,
    /// All files exist with the expected size (hashes are checked by `verify_model`).
    pub installed: bool,
}

/// How `import_model_from_hf_cache` places files into the model cache.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImportMode {
    /// Hard link (no extra disk space); falls back to a copy if linking is impossible,
    /// e.g. across volumes.
    HardLink,
    /// Always copy.
    Copy,
}

/// What an import did, per file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportReport {
    pub model_id: String,
    pub files_linked: u32,
    pub files_copied: u32,
    /// Files that already were in the cache with the right hash.
    pub files_present: u32,
    /// Size of all files of the model.
    pub bytes: u64,
}

pub(crate) fn model_error_code(e: &ModelError) -> &'static str {
    match e {
        ModelError::Io(_) => "io_error",
        ModelError::Http(_) | ModelError::HttpStatus(_) | ModelError::BadRange => "download_failed",
        ModelError::UnexpectedFile => "unexpected_file",
        ModelError::ChecksumMismatch { .. } => "checksum_mismatch",
        ModelError::SizeMismatch { .. } => "size_mismatch",
        ModelError::UnverifiableFile { .. } => "unverifiable_file",
        ModelError::MissingFile { .. } => "missing_file",
        _ => "invalid_manifest",
    }
}

impl<E: Engine + 'static> Core<E> {
    /// Lists the catalog with compatibility against the currently available RAM.
    pub async fn list_models(&self) -> Vec<ModelEntry> {
        let inner = &self.inner;
        let mut out = Vec::new();
        for m in inner.registry.list() {
            out.push(ModelEntry {
                compatibility: check_compatibility(
                    m,
                    &*inner.config.memory_probe,
                    inner.config.license_mode,
                ),
                installed: inner.is_installed(m).await,
                manifest: m.clone(),
            });
        }
        out
    }

    /// Downloads and verifies a model. Blocked models are refused before any network access.
    pub async fn install_model(&self, model_id: &str) -> Result<(), CoreError> {
        let inner = &self.inner;
        let manifest = inner.registry.get(model_id)?.clone();
        if let Compatibility::Blocked(reason) = check_compatibility(
            &manifest,
            &*inner.config.memory_probe,
            inner.config.license_mode,
        ) {
            return Err(CoreError::ModelBlocked(reason));
        }
        inner.bus.emit(Event::ModelInstallStarted {
            model_id: manifest.id.clone(),
        });
        let bus: EventBus = inner.bus.clone();
        let id = manifest.id.clone();
        let result = async {
            let downloader = Downloader::new()?;
            inner
                .cache
                .install(
                    &manifest,
                    &downloader,
                    &inner.config.model_base_url,
                    |file, p| {
                        bus.emit(Event::ModelInstallProgress {
                            model_id: id.clone(),
                            file: file.to_owned(),
                            downloaded_bytes: p.downloaded_bytes,
                            total_bytes: p.total_bytes,
                        });
                    },
                )
                .await
        }
        .await;
        match result {
            Ok(_) => {
                inner.bus.emit(Event::ModelInstallFinished {
                    model_id: manifest.id.clone(),
                });
                tracing::info!(model_id = %manifest.id, "model installed");
                Ok(())
            }
            Err(e) => {
                inner.bus.emit(Event::ModelInstallFailed {
                    model_id: manifest.id.clone(),
                    code: model_error_code(&e).to_owned(),
                });
                tracing::warn!(model_id = %manifest.id, code = model_error_code(&e), "model install failed");
                Err(e.into())
            }
        }
    }

    /// Takes over a model that already lies in a local Hugging Face hub cache
    /// (`<hub_dir>/models--<org>--<name>/snapshots/<pinned revision>/`) without any network
    /// access. Every file is hashed against the manifest (SEC-04/05) before it becomes visible in
    /// the model cache; a mismatch aborts and leaves nothing behind. Only the files named in the
    /// manifest are taken over, component files (a second repository, e.g. a speech tokenizer)
    /// from their own snapshot.
    ///
    /// `CoreError::NotFound` if a pinned revision is not in the hub cache.
    pub async fn import_model_from_hf_cache(
        &self,
        model_id: &str,
        hub_dir: &Path,
        mode: ImportMode,
    ) -> Result<ImportReport, CoreError> {
        let inner = &self.inner;
        let manifest = inner.registry.get(model_id)?.clone();
        manifest.validate()?;
        for s in manifest.sources() {
            if !tokio::fs::metadata(hf_snapshot(hub_dir, s.source_repo, s.revision))
                .await
                .is_ok_and(|m| m.is_dir())
            {
                return Err(CoreError::NotFound("hf cache snapshot"));
            }
        }
        inner.bus.emit(Event::ModelInstallStarted {
            model_id: manifest.id.clone(),
        });
        let result = self.import_files(&manifest, hub_dir, mode).await;
        match &result {
            Ok(_) => {
                inner.bus.emit(Event::ModelInstallFinished {
                    model_id: manifest.id.clone(),
                });
                tracing::info!(model_id = %manifest.id, "model imported from hf cache");
            }
            Err(e) => {
                inner.bus.emit(Event::ModelInstallFailed {
                    model_id: manifest.id.clone(),
                    code: e.code(),
                });
                tracing::warn!(model_id = %manifest.id, code = e.code(), "model import failed");
            }
        }
        result
    }

    async fn import_files(
        &self,
        manifest: &Manifest,
        hub_dir: &Path,
        mode: ImportMode,
    ) -> Result<ImportReport, CoreError> {
        let inner = &self.inner;
        let mut report = ImportReport {
            model_id: manifest.id.clone(),
            files_linked: 0,
            files_copied: 0,
            files_present: 0,
            bytes: 0,
        };
        for s in manifest.sources() {
            let f = s.file;
            let path = s.local.as_str().to_owned();
            let Some(sha) = f.sha256.as_deref() else {
                return Err(ModelError::UnverifiableFile { path }.into());
            };
            let mut src = hf_snapshot(hub_dir, s.source_repo, s.revision);
            src.extend(f.path.components());
            // Hub snapshots hold symlinks into `blobs/`; work on the real file.
            let src = tokio::fs::canonicalize(&src)
                .await
                .map_err(|_| ModelError::MissingFile { path: path.clone() })?;
            let meta = tokio::fs::metadata(&src).await?;
            if !meta.is_file() {
                return Err(ModelError::MissingFile { path }.into());
            }
            if f.size_bytes.is_some_and(|s| s != meta.len()) {
                return Err(ModelError::SizeMismatch { path }.into());
            }
            report.bytes += meta.len();

            let dest = inner.cache.local_path(manifest, &s.local);
            if matches!(sha256_file(&dest).await, Ok(h) if h == sha) {
                report.files_present += 1;
                continue;
            }
            if let Some(dir) = dest.parent() {
                tokio::fs::create_dir_all(dir).await?;
            }
            let mut tmp_name = dest.file_name().unwrap_or_default().to_os_string();
            tmp_name.push(".import-tmp");
            let tmp = dest.with_file_name(tmp_name);
            let _ = tokio::fs::remove_file(&tmp).await;
            let linked =
                mode == ImportMode::HardLink && tokio::fs::hard_link(&src, &tmp).await.is_ok();
            if !linked {
                tokio::fs::copy(&src, &tmp).await?;
            }
            // Hash what actually sits in the cache, then make it visible atomically.
            let actual = sha256_file(&tmp).await;
            if !matches!(&actual, Ok(h) if h == sha) {
                let _ = tokio::fs::remove_file(&tmp).await;
                return Err(match actual {
                    Ok(_) => ModelError::ChecksumMismatch { path },
                    Err(e) => e,
                }
                .into());
            }
            tokio::fs::rename(&tmp, &dest).await?;
            if linked {
                report.files_linked += 1;
            } else {
                report.files_copied += 1;
            }
            inner.bus.emit(Event::ModelInstallProgress {
                model_id: manifest.id.clone(),
                file: path,
                downloaded_bytes: meta.len(),
                total_bytes: Some(meta.len()),
            });
        }
        inner.cache.verify(manifest).await?;
        Ok(report)
    }

    /// Re-hashes every model file (SEC-04/05).
    pub async fn verify_model(&self, model_id: &str) -> Result<(), CoreError> {
        let inner = &self.inner;
        let manifest = inner.registry.get(model_id)?.clone();
        let result = inner.cache.verify(&manifest).await;
        inner.bus.emit(Event::ModelVerified {
            model_id: manifest.id.clone(),
            ok: result.is_ok(),
        });
        Ok(result?)
    }

    /// Deletes the installed files of a model. Refused while a job is running.
    pub async fn remove_model(&self, model_id: &str) -> Result<(), CoreError> {
        let inner = &self.inner;
        let manifest = inner.registry.get(model_id)?.clone();
        if inner.has_active_job() {
            return Err(CoreError::Busy);
        }
        match tokio::fs::remove_dir_all(inner.cache.model_dir(&manifest)).await {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
        inner.bus.emit(Event::ModelRemoved {
            model_id: manifest.id.clone(),
        });
        tracing::info!(model_id = %manifest.id, "model removed");
        Ok(())
    }
}

/// `<hub_dir>/models--<org>--<name>/snapshots/<revision>` of a Hugging Face hub cache.
fn hf_snapshot(hub_dir: &Path, repo: &str, revision: &str) -> PathBuf {
    hub_dir
        .join(format!("models--{}", repo.replace('/', "--")))
        .join("snapshots")
        .join(revision)
}
