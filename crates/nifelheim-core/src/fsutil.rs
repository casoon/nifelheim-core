use std::{
    fs,
    path::{Path, PathBuf},
};

use nifelheim_domain::SafePath;

/// Joins a validated relative path below `root`.
pub(crate) fn resolve(root: &Path, path: &SafePath) -> PathBuf {
    path.components().fold(root.to_path_buf(), |p, c| p.join(c))
}

/// Removes orphaned atomic-write temp files below `dir` (depth-limited, symlinks ignored).
pub(crate) fn cleanup_temp_tree(dir: &Path, depth: u32) {
    let _ = nifelheim_audio::cleanup_orphan_temp_files(dir);
    if depth == 0 {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        if entry.file_type().is_ok_and(|t| t.is_dir()) {
            cleanup_temp_tree(&entry.path(), depth - 1);
        }
    }
}
