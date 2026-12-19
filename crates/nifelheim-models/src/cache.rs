use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{io::Write, time::SystemTime};
use tokio::fs;

#[derive(Serialize, Deserialize, PartialEq, Eq)]
struct FileStamp {
    size: u64,
    modified: SystemTime,
    #[cfg(unix)]
    identity: (u64, u64, i64, i64),
}

#[derive(Serialize, Deserialize)]
struct Receipt {
    manifest_hash: String,
    verified_at: SystemTime,
    files: Vec<FileStamp>,
}

use crate::{
    download::{Downloader, Progress, sha256_file},
    error::ModelError,
    manifest::{Manifest, ManifestFile},
};
use nifelheim_domain::SafePath;

/// Cache layout: `<root>/<source_repo with '/' -> '--'>/<revision>/<file path>`.
/// Partial downloads live next to their target as `<file>.part`.
#[derive(Debug, Clone)]
pub struct ModelCache {
    root: PathBuf,
}

impl ModelCache {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    /// Snapshot directory of a manifest. Components are validated by the manifest.
    pub fn model_dir(&self, m: &Manifest) -> PathBuf {
        self.root
            .join(m.source_repo.replace('/', "--"))
            .join(&m.revision)
    }

    pub fn file_path(&self, m: &Manifest, f: &ManifestFile) -> PathBuf {
        self.local_path(m, &f.path)
    }

    /// Path of a file relative to the model directory (component files under their mount).
    pub fn local_path(&self, m: &Manifest, local: &SafePath) -> PathBuf {
        let mut p = self.model_dir(m);
        p.extend(local.components());
        p
    }

    /// Downloads all files of `m` from `<base_url>/<repo>/resolve/<revision>/<path>`.
    /// Refuses before any network access if a file has no known SHA-256.
    pub async fn install(
        &self,
        m: &Manifest,
        downloader: &Downloader,
        base_url: &str,
        mut progress: impl FnMut(&str, Progress),
    ) -> Result<PathBuf, ModelError> {
        m.validate()?;
        if m.is_remote() {
            return Ok(self.model_dir(m));
        }
        let sources = m.sources();
        if let Some(s) = sources.iter().find(|s| s.file.sha256.is_none()) {
            return Err(ModelError::UnverifiableFile {
                path: s.local.as_str().to_string(),
            });
        }
        for s in &sources {
            let sha = s.file.sha256.as_deref().unwrap_or_default();
            let dest = self.local_path(m, &s.local);
            if file_matches(&dest, sha).await {
                continue;
            }
            let url = format!(
                "{}/{}/resolve/{}/{}",
                base_url.trim_end_matches('/'),
                s.source_repo,
                s.revision,
                s.file.path.as_str()
            );
            downloader
                .fetch(&url, &dest, sha, s.file.size_bytes, |p| {
                    progress(s.local.as_str(), p);
                })
                .await?;
        }
        self.verify(m).await?;
        Ok(self.model_dir(m))
    }

    fn receipt_path(&self, m: &Manifest) -> PathBuf {
        self.model_dir(m)
            .with_file_name(format!(".{}.verified.json", m.revision))
    }

    async fn stamps(&self, m: &Manifest) -> Result<Vec<FileStamp>, ModelError> {
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt;
        let sources = m.sources();
        let mut files = Vec::with_capacity(sources.len());
        for s in &sources {
            let f = s.file;
            let path = s.local.as_str().to_owned();
            if f.sha256.is_none() {
                return Err(ModelError::UnverifiableFile { path });
            }
            let meta = fs::symlink_metadata(self.local_path(m, &s.local))
                .await
                .map_err(|_| ModelError::MissingFile { path: path.clone() })?;
            if !meta.is_file() || f.size_bytes.is_some_and(|size| size != meta.len()) {
                return Err(ModelError::SizeMismatch { path });
            }
            files.push(FileStamp {
                size: meta.len(),
                modified: meta.modified()?,
                #[cfg(unix)]
                identity: (meta.dev(), meta.ino(), meta.ctime(), meta.ctime_nsec()),
            });
        }
        // A runtime can discover optional configuration files by name. Check the
        // directory inventory as well as the expected files' metadata.
        let root = self.model_dir(m);
        let expected: std::collections::HashSet<_> = sources
            .iter()
            .map(|s| self.local_path(m, &s.local))
            .collect();
        let mut dirs = vec![root];
        while let Some(dir) = dirs.pop() {
            if !fs::symlink_metadata(&dir).await?.is_dir() {
                return Err(ModelError::UnexpectedFile);
            }
            let mut entries = fs::read_dir(dir).await?;
            while let Some(entry) = entries.next_entry().await? {
                let path = entry.path();
                if entry.file_type().await?.is_dir()
                    && expected.iter().any(|file| file.starts_with(&path))
                {
                    dirs.push(path);
                } else if !expected.contains(&path) {
                    return Err(ModelError::UnexpectedFile);
                }
            }
        }
        Ok(files)
    }

    /// Reuse a local full verification only while its manifest and file identities match.
    pub async fn check_for_start(&self, m: &Manifest) -> Result<(), ModelError> {
        m.validate()?;
        if m.is_remote() {
            return Ok(());
        }
        let hash = format!("{:x}", Sha256::digest(serde_json::to_vec(m)?));
        if let Ok(bytes) = fs::read(self.receipt_path(m)).await
            && let Ok(receipt) = serde_json::from_slice::<Receipt>(&bytes)
            && receipt.manifest_hash == hash
            && receipt.files == self.stamps(m).await?
        {
            return Ok(());
        }
        self.verify(m).await
    }

    /// Re-hash all payloads before atomically recording their verified metadata.
    pub async fn verify(&self, m: &Manifest) -> Result<(), ModelError> {
        m.validate()?;
        if m.is_remote() {
            return Ok(());
        }
        let files = self.stamps(m).await?;
        for s in &m.sources() {
            let path = s.local.as_str().to_string();
            let Some(sha) = &s.file.sha256 else {
                return Err(ModelError::UnverifiableFile { path });
            };
            let file = self.local_path(m, &s.local);
            if &sha256_file(&file).await? != sha {
                return Err(ModelError::ChecksumMismatch { path });
            }
        }
        if files != self.stamps(m).await? {
            return Err(std::io::Error::other("model changed during verification").into());
        }
        let receipt = Receipt {
            manifest_hash: format!("{:x}", Sha256::digest(serde_json::to_vec(m)?)),
            verified_at: SystemTime::now(),
            files,
        };
        let path = self.receipt_path(m);
        let mut tmp = tempfile::NamedTempFile::new_in(path.parent().expect("cache directory"))?;
        tmp.write_all(&serde_json::to_vec(&receipt)?)?;
        tmp.persist(path).map_err(|error| error.error)?;
        Ok(())
    }
}

async fn file_matches(path: &Path, sha: &str) -> bool {
    matches!(sha256_file(path).await, Ok(h) if h == sha)
}

#[cfg(test)]
mod tests {
    use sha2::{Digest, Sha256};

    use super::*;
    use crate::{Registry, download::test_server::spawn};

    fn sha(data: &[u8]) -> String {
        Sha256::digest(data)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect()
    }

    /// Builtin manifest with two files whose hashes match `contents`.
    fn manifest(contents: &[&[u8]; 2]) -> Manifest {
        let mut m = Registry::builtin().get("voxcpm2-8bit").unwrap().clone();
        m.files.truncate(2);
        for (f, c) in m.files.iter_mut().zip(contents) {
            f.sha256 = Some(sha(c));
            f.size_bytes = Some(c.len() as u64);
        }
        m
    }

    fn routes(m: &Manifest, contents: &[&[u8]; 2]) -> crate::download::test_server::Routes {
        m.files
            .iter()
            .zip(contents)
            .map(|(f, c)| {
                (
                    format!(
                        "/{}/resolve/{}/{}",
                        m.source_repo,
                        m.revision,
                        f.path.as_str()
                    ),
                    c.to_vec(),
                )
            })
            .collect()
    }

    #[test]
    fn layout() {
        let m = Registry::builtin()
            .get("qwen3-tts-1.7b-base-8bit")
            .unwrap()
            .clone();
        let cache = ModelCache::new("/cache");
        let tok = m
            .files
            .iter()
            .find(|f| f.path.as_str().starts_with("speech_tokenizer/model"))
            .unwrap();
        assert_eq!(
            cache.file_path(&m, tok),
            Path::new("/cache/mlx-community--Qwen3-TTS-12Hz-1.7B-Base-8bit")
                .join(&m.revision)
                .join("speech_tokenizer/model.safetensors")
        );
    }

    #[tokio::test]
    async fn install_and_verify_then_detect_tampering() {
        let contents: [&[u8]; 2] = [b"weights-weights", b"{\"cfg\":1}"];
        let m = manifest(&contents);
        let (addr, _) = spawn(routes(&m, &contents)).await;
        let dir = tempfile::tempdir().unwrap();
        let cache = ModelCache::new(dir.path());
        let dl = Downloader::new().unwrap();
        cache
            .install(&m, &dl, &format!("http://{addr}"), |_, _| {})
            .await
            .unwrap();
        let receipt = cache.receipt_path(&m);
        let before = fs::read(&receipt).await.unwrap();
        let reopened = ModelCache::new(dir.path());
        reopened.check_for_start(&m).await.unwrap();
        assert_eq!(fs::read(&receipt).await.unwrap(), before);
        fs::remove_file(&receipt).await.unwrap();
        reopened.check_for_start(&m).await.unwrap();
        assert!(receipt.is_file());
        let extra = cache.model_dir(&m).join("unlisted.json");
        fs::write(&extra, b"{}").await.unwrap();
        assert!(matches!(
            reopened.check_for_start(&m).await,
            Err(ModelError::UnexpectedFile)
        ));
        fs::remove_file(extra).await.unwrap();
        let mut changed = m.clone();
        changed.files[0].sha256 = Some(sha(b"changed manifest"));
        assert!(matches!(
            reopened.check_for_start(&changed).await,
            Err(ModelError::ChecksumMismatch { .. })
        ));

        let victim = cache.file_path(&m, &m.files[0]);
        fs::write(&victim, b"weights-WEIGHTS").await.unwrap();
        assert!(matches!(
            reopened.check_for_start(&m).await,
            Err(ModelError::ChecksumMismatch { .. })
        ));
        fs::remove_file(&victim).await.unwrap();
        assert!(matches!(
            reopened.check_for_start(&m).await,
            Err(ModelError::MissingFile { .. })
        ));
        // Re-install repairs the file.
        cache
            .install(&m, &dl, &format!("http://{addr}"), |_, _| {})
            .await
            .unwrap();
        cache.verify(&m).await.unwrap();
    }

    #[tokio::test]
    async fn component_files_come_from_their_own_repo_and_are_verified() {
        let contents: [&[u8]; 2] = [b"weights-weights", b"{\"cfg\":1}"];
        let mut m = manifest(&contents);
        let tokenizer: &[u8] = b"tokenizer-weights";
        m.components = vec![crate::Component {
            mount: SafePath::new("speech_tokenizer").unwrap(),
            source_repo: "mlx-community/S3TokenizerV3".into(),
            revision: "b143914b3e912278104824da706edc9c2d317c4e".into(),
            files: vec![ManifestFile {
                path: SafePath::new("model.safetensors").unwrap(),
                size_bytes: Some(tokenizer.len() as u64),
                sha256: Some(sha(tokenizer)),
            }],
            license: crate::License {
                spdx: "Apache-2.0".into(),
                notice: String::new(),
            },
        }];
        let mut served = routes(&m, &contents);
        served.insert(
            "/mlx-community/S3TokenizerV3/resolve/b143914b3e912278104824da706edc9c2d317c4e/model.safetensors"
                .into(),
            tokenizer.to_vec(),
        );
        let (addr, _) = spawn(served).await;
        let dir = tempfile::tempdir().unwrap();
        let cache = ModelCache::new(dir.path());
        let model_dir = cache
            .install(
                &m,
                &Downloader::new().unwrap(),
                &format!("http://{addr}"),
                |_, _| {},
            )
            .await
            .unwrap();
        let file = model_dir.join("speech_tokenizer/model.safetensors");
        assert_eq!(fs::read(&file).await.unwrap(), tokenizer);
        cache.check_for_start(&m).await.unwrap();
        fs::write(&file, b"tokenizer-WEIGHTS").await.unwrap();
        assert!(matches!(
            cache.verify(&m).await,
            Err(ModelError::ChecksumMismatch { path }) if path == "speech_tokenizer/model.safetensors"
        ));
    }

    #[tokio::test]
    async fn manipulated_checksum_blocks_installation() {
        let contents: [&[u8]; 2] = [b"weights-weights", b"{\"cfg\":1}"];
        let mut m = manifest(&contents);
        m.files[1].sha256 = Some(sha(b"something else"));
        let (addr, _) = spawn(routes(&m, &contents)).await;
        let dir = tempfile::tempdir().unwrap();
        let cache = ModelCache::new(dir.path());
        let err = cache
            .install(
                &m,
                &Downloader::new().unwrap(),
                &format!("http://{addr}"),
                |_, _| {},
            )
            .await
            .unwrap_err();
        assert!(matches!(err, ModelError::ChecksumMismatch { .. }));
        assert!(cache.verify(&m).await.is_err());
    }

    #[tokio::test]
    async fn unknown_hash_blocks_install_and_verify_without_network() {
        let mut m = Registry::builtin().get("voxcpm2-8bit").unwrap().clone();
        m.files[0].sha256 = None;
        let dir = tempfile::tempdir().unwrap();
        let cache = ModelCache::new(dir.path());
        // Port 9 on localhost: would fail if any request were attempted.
        let err = cache
            .install(
                &m,
                &Downloader::new().unwrap(),
                "http://127.0.0.1:9",
                |_, _| {},
            )
            .await
            .unwrap_err();
        assert!(matches!(err, ModelError::UnverifiableFile { .. }));
        assert!(matches!(
            cache.verify(&m).await,
            Err(ModelError::UnverifiableFile { .. })
        ));
    }
}
