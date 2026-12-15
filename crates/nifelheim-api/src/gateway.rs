//! The files that let a second process find the running gateway (ADR 0014).
//!
//! `gateway.json` names the URL and the token file, never the token. The service writes it
//! after the listener is bound and removes it on exit; a client uses it only if the gateway
//! answers.

use std::{fs, io::Write, path::Path};

use serde::{Deserialize, Serialize};

use crate::dto::{ApiError, SCHEMA_VERSION};

pub const GATEWAY_FILE: &str = "gateway.json";
pub const TOKEN_FILE: &str = "gateway.token";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GatewayInfo {
    pub schema_version: String,
    /// `http://127.0.0.1:<port>`.
    pub url: String,
    /// File name of the token, relative to the data directory.
    pub token_file: String,
    pub pid: u32,
}

impl GatewayInfo {
    pub fn new(url: String) -> Self {
        Self {
            schema_version: SCHEMA_VERSION.to_owned(),
            url,
            token_file: TOKEN_FILE.to_owned(),
            pid: std::process::id(),
        }
    }
}

fn io_error() -> ApiError {
    ApiError::failure("io_error", "the gateway file cannot be written")
}

/// Writes `gateway.json` atomically.
pub fn write(data_dir: &Path, info: &GatewayInfo) -> Result<(), ApiError> {
    let json = serde_json::to_vec_pretty(info).map_err(|_| io_error())?;
    let mut tmp = tempfile::NamedTempFile::new_in(data_dir).map_err(|_| io_error())?;
    tmp.write_all(&json).map_err(|_| io_error())?;
    tmp.persist(data_dir.join(GATEWAY_FILE))
        .map_err(|_| io_error())?;
    Ok(())
}

/// The gateway file of a data directory, if there is a readable one.
pub fn read(data_dir: &Path) -> Option<GatewayInfo> {
    let bytes = fs::read(data_dir.join(GATEWAY_FILE)).ok()?;
    let info: GatewayInfo = serde_json::from_slice(&bytes).ok()?;
    (info.schema_version == SCHEMA_VERSION && info.token_file == TOKEN_FILE).then_some(info)
}

pub fn remove(data_dir: &Path) {
    let _ = fs::remove_file(data_dir.join(GATEWAY_FILE));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_and_remove() {
        let dir = tempfile::tempdir().unwrap();
        assert!(read(dir.path()).is_none());
        let info = GatewayInfo::new("http://127.0.0.1:5000".into());
        write(dir.path(), &info).unwrap();
        assert_eq!(read(dir.path()), Some(info));
        remove(dir.path());
        assert!(read(dir.path()).is_none());
    }

    #[test]
    fn a_token_never_lands_in_the_file() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), &GatewayInfo::new("http://127.0.0.1:1".into())).unwrap();
        let text = fs::read_to_string(dir.path().join(GATEWAY_FILE)).unwrap();
        assert!(!text.contains("secret") && text.contains(TOKEN_FILE));
    }
}
