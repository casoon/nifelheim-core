//! Atomic file replacement shared by project files and manuscript archives.

use std::{
    fs::{self, File, OpenOptions},
    io::Write,
    path::Path,
};

use nifelheim_domain::AssetId;

use crate::error::ProjectError;

/// Suffix of temp files; matches `nifelheim_audio::cleanup_orphan_temp_files`.
pub const TEMP_SUFFIX: &str = ".nifelheim-tmp";

/// Temp file in the same directory, fsync, rename, directory fsync.
pub fn write_atomic(target: &Path, bytes: &[u8]) -> Result<(), ProjectError> {
    let name = target
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or(ProjectError::InvalidInput("target name"))?;
    let dir = target.parent().unwrap_or_else(|| Path::new("."));
    let tmp = dir.join(format!(".{name}.{}{TEMP_SUFFIX}", AssetId::new()));
    let result = (|| -> std::io::Result<()> {
        let mut f = OpenOptions::new().write(true).create_new(true).open(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        drop(f);
        fs::rename(&tmp, target)?;
        #[cfg(unix)]
        File::open(dir)?.sync_all()?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    Ok(result?)
}
