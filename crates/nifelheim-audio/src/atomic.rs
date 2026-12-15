use std::{
    fs::{self, File, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
};

use nifelheim_domain::AssetId;

const TEMP_PREFIX: &str = ".";
const TEMP_SUFFIX: &str = ".nifelheim-tmp";

/// Point at which a write is aborted; used to simulate a crash in tests.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Abort {
    Never,
    /// Temp file is written and synced, but never renamed (process "dies").
    BeforeRename,
}

fn temp_path_for(target: &Path) -> io::Result<PathBuf> {
    let name = target
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "invalid target name"))?;
    let dir = target.parent().unwrap_or_else(|| Path::new("."));
    Ok(dir.join(format!(
        "{TEMP_PREFIX}{name}.{}{TEMP_SUFFIX}",
        AssetId::new()
    )))
}

fn sync_dir(dir: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        File::open(dir)?.sync_all()
    }
    #[cfg(not(unix))]
    {
        let _ = dir;
        Ok(())
    }
}

/// Writes `bytes` to `target` atomically: temp file in the same directory, fsync,
/// rename, directory fsync. A reader sees either the old file or the complete new one.
pub(crate) fn write_atomic(target: &Path, bytes: &[u8], abort: Abort) -> io::Result<()> {
    let tmp = temp_path_for(target)?;
    let result = (|| {
        let mut f = OpenOptions::new().write(true).create_new(true).open(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        drop(f);
        if abort == Abort::BeforeRename {
            return Err(io::Error::other("simulated abort"));
        }
        fs::rename(&tmp, target)?;
        sync_dir(target.parent().unwrap_or_else(|| Path::new(".")))
    })();
    // A simulated crash must leave the temp file behind, like a killed process would.
    if result.is_err() && abort == Abort::Never {
        let _ = fs::remove_file(&tmp);
    }
    result
}

/// Removes orphaned temp files left behind by interrupted writes in `dir` (non-recursive).
///
/// Only files created by this crate's atomic writer are touched. The caller must ensure
/// no write into `dir` is in flight. Returns the number of removed files.
pub fn cleanup_orphan_temp_files(dir: &Path) -> io::Result<usize> {
    let mut removed = 0;
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        if name.starts_with(TEMP_PREFIX)
            && name.ends_with(TEMP_SUFFIX)
            && entry.file_type()?.is_file()
        {
            fs::remove_file(entry.path())?;
            removed += 1;
        }
    }
    Ok(removed)
}
