//! Small file helpers for the commands that read and write single user files.

use std::{
    io::Write,
    path::{Path, PathBuf},
};

use crate::{ctx::check_user_path, error::CliError};

/// Writes `bytes` to `path` through a temporary file next to it and a rename, so a reader or
/// a crash never sees half a file. Errors name the kind, never the path.
pub fn write_atomic(path: &Path, what: &str, bytes: &[u8]) -> Result<(), CliError> {
    check_user_path(path, what)?;
    let io = |e: std::io::Error| CliError::failure("io_error", format!("{what}: {:?}", e.kind()));
    let dir = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let name = path
        .file_name()
        .ok_or_else(|| CliError::invalid(format!("{what}: invalid path")))?;
    let mut tmp: PathBuf = dir.to_path_buf();
    tmp.push(format!(
        ".{}.{}.tmp",
        name.to_string_lossy(),
        std::process::id()
    ));
    let result = (|| {
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        std::fs::rename(&tmp, path)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result.map_err(io)
}
