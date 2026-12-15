use std::path::{Path, PathBuf};

use reqwest::{StatusCode, header};
use sha2::{Digest, Sha256};
use tokio::{
    fs::{self, File, OpenOptions},
    io::{AsyncReadExt, AsyncWriteExt},
};

use crate::error::ModelError;

/// Download progress of one file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Progress {
    pub downloaded_bytes: u64,
    pub total_bytes: Option<u64>,
}

/// Lowercase hex SHA-256 of a file, read in chunks.
pub async fn sha256_file(path: &Path) -> Result<String, ModelError> {
    let mut file = File::open(path).await?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = file.read(&mut buf).await?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hex(&hasher.finalize()))
}

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    bytes.iter().fold(String::new(), |mut s, b| {
        let _ = write!(s, "{b:02x}");
        s
    })
}

fn part_path(dest: &Path) -> PathBuf {
    let mut name = dest.file_name().unwrap_or_default().to_os_string();
    name.push(".part");
    dest.with_file_name(name)
}

/// Resumable HTTP downloader: continues `<dest>.part` via `Range`, verifies size and
/// SHA-256, and only then atomically renames to `dest`.
#[derive(Debug, Clone)]
pub struct Downloader {
    client: reqwest::Client,
}

impl Downloader {
    pub fn new() -> Result<Self, ModelError> {
        Ok(Self {
            client: reqwest::Client::builder().build()?,
        })
    }

    /// Downloads `url` to `dest`. On a transport error the partial file is kept for
    /// resuming; on a checksum or size mismatch it is deleted and `dest` is not created.
    pub async fn fetch(
        &self,
        url: &str,
        dest: &Path,
        sha256: &str,
        size_bytes: Option<u64>,
        mut progress: impl FnMut(Progress),
    ) -> Result<(), ModelError> {
        let part = part_path(dest);
        let name = || {
            dest.file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned()
        };
        if let Some(dir) = dest.parent() {
            fs::create_dir_all(dir).await?;
        }
        let mut restarted = false;
        let (mut file, mut done, mut resp) = loop {
            let existing = fs::metadata(&part).await.map_or(0, |m| m.len());
            let mut req = self.client.get(url);
            if existing > 0 {
                req = req.header(header::RANGE, format!("bytes={existing}-"));
            }
            let resp = req.send().await?;
            match resp.status() {
                StatusCode::PARTIAL_CONTENT if existing > 0 => {
                    let start = resp
                        .headers()
                        .get(header::CONTENT_RANGE)
                        .and_then(|v| v.to_str().ok())
                        .and_then(|v| v.strip_prefix("bytes "))
                        .and_then(|v| v.split('-').next())
                        .and_then(|v| v.parse::<u64>().ok());
                    if start != Some(existing) {
                        return Err(ModelError::BadRange);
                    }
                    let file = OpenOptions::new().append(true).open(&part).await?;
                    break (file, existing, resp);
                }
                StatusCode::OK => break (File::create(&part).await?, 0, resp),
                StatusCode::RANGE_NOT_SATISFIABLE if existing > 0 && !restarted => {
                    fs::remove_file(&part).await?;
                    restarted = true;
                }
                s => return Err(ModelError::HttpStatus(s.as_u16())),
            }
        };
        let total = size_bytes.or_else(|| resp.content_length().map(|l| l + done));
        while let Some(chunk) = resp.chunk().await? {
            file.write_all(&chunk).await?;
            done += chunk.len() as u64;
            progress(Progress {
                downloaded_bytes: done,
                total_bytes: total,
            });
        }
        file.flush().await?;
        file.sync_all().await?;
        drop(file);

        if size_bytes.is_some_and(|s| s != done) {
            fs::remove_file(&part).await?;
            return Err(ModelError::SizeMismatch { path: name() });
        }
        if sha256_file(&part).await? != sha256 {
            fs::remove_file(&part).await?;
            return Err(ModelError::ChecksumMismatch { path: name() });
        }
        fs::rename(&part, dest).await?;
        Ok(())
    }
}

#[cfg(test)]
pub(crate) mod test_server {
    use std::{collections::HashMap, net::SocketAddr, sync::Arc};

    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpListener,
        sync::Mutex,
    };

    pub type Routes = HashMap<String, Vec<u8>>;
    /// Range headers seen per request (`None` = no Range header).
    pub type RangeLog = Arc<Mutex<Vec<Option<String>>>>;

    /// Minimal HTTP/1.1 server on 127.0.0.1 with `Range: bytes=N-` support.
    pub async fn spawn(routes: Routes) -> (SocketAddr, RangeLog) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let log: RangeLog = Arc::default();
        let (routes, log2) = (Arc::new(routes), log.clone());
        tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    return;
                };
                let (routes, log) = (routes.clone(), log2.clone());
                tokio::spawn(async move {
                    let mut req = Vec::new();
                    let mut buf = [0u8; 1024];
                    while !req.windows(4).any(|w| w == b"\r\n\r\n") {
                        match sock.read(&mut buf).await {
                            Ok(0) | Err(_) => return,
                            Ok(n) => req.extend_from_slice(&buf[..n]),
                        }
                    }
                    let text = String::from_utf8_lossy(&req).into_owned();
                    let path = text.split_whitespace().nth(1).unwrap_or("").to_string();
                    let range = text.lines().find_map(|l| {
                        l.to_ascii_lowercase()
                            .starts_with("range:")
                            .then(|| l.split_once(':').unwrap().1.trim().to_string())
                    });
                    log.lock().await.push(range.clone());
                    let Some(body) = routes.get(&path) else {
                        let _ = sock
                            .write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                            .await;
                        return;
                    };
                    let start = range
                        .as_deref()
                        .and_then(|r| r.strip_prefix("bytes="))
                        .and_then(|r| r.strip_suffix('-'))
                        .and_then(|r| r.parse::<usize>().ok());
                    let head = match start {
                        Some(s) if s >= body.len() => {
                            "HTTP/1.1 416 Range Not Satisfiable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_string()
                        }
                        Some(s) => format!(
                            "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes {s}-{}/{}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            body.len() - 1,
                            body.len(),
                            body.len() - s
                        ),
                        None => format!(
                            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            body.len()
                        ),
                    };
                    let _ = sock.write_all(head.as_bytes()).await;
                    if start.is_none_or(|s| s < body.len()) {
                        let _ = sock.write_all(&body[start.unwrap_or(0)..]).await;
                    }
                    let _ = sock.shutdown().await;
                });
            }
        });
        (addr, log)
    }
}

#[cfg(test)]
mod tests {
    use super::{test_server::spawn, *};

    pub(crate) fn sha(data: &[u8]) -> String {
        hex(&Sha256::digest(data))
    }

    fn body() -> Vec<u8> {
        (0..100_000u32).map(|i| (i % 251) as u8).collect()
    }

    #[tokio::test]
    async fn plain_download_is_verified_and_atomic() {
        let data = body();
        let (addr, _) = spawn([("/f".to_string(), data.clone())].into()).await;
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("sub/f.bin");
        let mut last = None;
        Downloader::new()
            .unwrap()
            .fetch(
                &format!("http://{addr}/f"),
                &dest,
                &sha(&data),
                Some(data.len() as u64),
                |p| {
                    last = Some(p);
                },
            )
            .await
            .unwrap();
        assert_eq!(fs::read(&dest).await.unwrap(), data);
        assert!(!part_path(&dest).exists());
        assert_eq!(last.unwrap().downloaded_bytes, data.len() as u64);
    }

    #[tokio::test]
    async fn resumes_from_partial_file_with_range() {
        let data = body();
        let (addr, log) = spawn([("/f".to_string(), data.clone())].into()).await;
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("f.bin");
        fs::write(part_path(&dest), &data[..40_000]).await.unwrap();
        Downloader::new()
            .unwrap()
            .fetch(
                &format!("http://{addr}/f"),
                &dest,
                &sha(&data),
                None,
                |_| {},
            )
            .await
            .unwrap();
        assert_eq!(fs::read(&dest).await.unwrap(), data);
        assert_eq!(log.lock().await[0].as_deref(), Some("bytes=40000-"));
    }

    #[tokio::test]
    async fn complete_partial_restarts_after_416() {
        let data = body();
        let (addr, log) = spawn([("/f".to_string(), data.clone())].into()).await;
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("f.bin");
        fs::write(part_path(&dest), &data).await.unwrap();
        Downloader::new()
            .unwrap()
            .fetch(
                &format!("http://{addr}/f"),
                &dest,
                &sha(&data),
                None,
                |_| {},
            )
            .await
            .unwrap();
        assert_eq!(fs::read(&dest).await.unwrap(), data);
        assert_eq!(log.lock().await.len(), 2);
    }

    #[tokio::test]
    async fn tampered_content_is_rejected_and_not_installed() {
        let data = body();
        let mut evil = data.clone();
        evil[500] ^= 0xff;
        let (addr, _) = spawn([("/f".to_string(), evil)].into()).await;
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("f.bin");
        let err = Downloader::new()
            .unwrap()
            .fetch(
                &format!("http://{addr}/f"),
                &dest,
                &sha(&data),
                None,
                |_| {},
            )
            .await
            .unwrap_err();
        assert!(matches!(err, ModelError::ChecksumMismatch { .. }));
        assert!(!dest.exists() && !part_path(&dest).exists());
    }

    #[tokio::test]
    async fn wrong_size_and_http_error_are_rejected() {
        let data = body();
        let (addr, _) = spawn([("/f".to_string(), data.clone())].into()).await;
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("f.bin");
        let dl = Downloader::new().unwrap();
        let err = dl
            .fetch(
                &format!("http://{addr}/f"),
                &dest,
                &sha(&data),
                Some(1),
                |_| {},
            )
            .await
            .unwrap_err();
        assert!(matches!(err, ModelError::SizeMismatch { .. }));
        let err = dl
            .fetch(
                &format!("http://{addr}/missing"),
                &dest,
                &sha(&data),
                None,
                |_| {},
            )
            .await
            .unwrap_err();
        assert!(matches!(err, ModelError::HttpStatus(404)));
    }
}
