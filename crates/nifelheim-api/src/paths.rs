//! Validation of every path that reaches the interface (SEC-03).
//!
//! Requests name files and directories, they never carry audio as Base64. A path is accepted
//! only if, after resolving symlinks, it lies inside one of the allowed roots. Errors never
//! echo the path and never tell whether it exists.

use std::{
    io::Read,
    path::{Component, PathBuf},
};

use crate::dto::ApiError;

const MAX_PATH_BYTES: usize = 4096;

/// The directories the interface may read from (and a video project may live in).
#[derive(Debug, Clone)]
pub struct PathPolicy {
    roots: Vec<PathBuf>,
}

impl PathPolicy {
    /// The first root is the base for relative paths (the data directory).
    pub fn new(roots: impl IntoIterator<Item = PathBuf>) -> Result<Self, ApiError> {
        let roots: Vec<PathBuf> = roots
            .into_iter()
            .map(|r| std::fs::canonicalize(r).map_err(|_| ApiError::invalid_path()))
            .collect::<Result<_, _>>()?;
        if roots.is_empty() {
            return Err(ApiError::invalid_path());
        }
        Ok(Self { roots })
    }

    fn lexical(raw: &str) -> Result<PathBuf, ApiError> {
        if raw.is_empty() || raw.len() > MAX_PATH_BYTES || raw.chars().any(char::is_control) {
            return Err(ApiError::invalid_path());
        }
        let path = PathBuf::from(raw);
        if path.components().any(|c| matches!(c, Component::ParentDir)) {
            return Err(ApiError::invalid_path());
        }
        Ok(path)
    }

    fn resolve(&self, raw: &str) -> Result<PathBuf, ApiError> {
        let path = Self::lexical(raw)?;
        let joined = if path.is_absolute() {
            path
        } else {
            self.roots[0].join(path)
        };
        let real = std::fs::canonicalize(joined).map_err(|_| ApiError::invalid_path())?;
        if self.roots.iter().any(|r| real.starts_with(r)) {
            Ok(real)
        } else {
            Err(ApiError::invalid_path())
        }
    }

    /// A regular file of at most `max_bytes` below an allowed root.
    pub fn file(&self, raw: &str, max_bytes: u64) -> Result<PathBuf, ApiError> {
        let real = self.resolve(raw)?;
        let meta = std::fs::metadata(&real).map_err(|_| ApiError::invalid_path())?;
        if !meta.is_file() || meta.len() > max_bytes {
            return Err(ApiError::invalid_path());
        }
        Ok(real)
    }

    /// An existing directory below an allowed root.
    pub fn dir(&self, raw: &str) -> Result<PathBuf, ApiError> {
        let real = self.resolve(raw)?;
        if real.is_dir() {
            Ok(real)
        } else {
            Err(ApiError::invalid_path())
        }
    }

    /// Reads a validated file (blocking).
    pub fn read(&self, raw: &str, max_bytes: u64) -> Result<Vec<u8>, ApiError> {
        let real = self.file(raw, max_bytes)?;
        let mut buf = Vec::new();
        std::fs::File::open(real)
            .and_then(|f| f.take(max_bytes + 1).read_to_end(&mut buf))
            .map_err(|_| ApiError::invalid_path())?;
        if buf.len() as u64 > max_bytes {
            return Err(ApiError::invalid_path());
        }
        Ok(buf)
    }

    pub fn roots(&self) -> &[PathBuf] {
        &self.roots
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn policy() -> (tempfile::TempDir, tempfile::TempDir, PathPolicy) {
        let inside = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let p = PathPolicy::new([inside.path().to_path_buf()]).unwrap();
        (inside, outside, p)
    }

    #[test]
    fn accepts_absolute_and_relative_files_inside_the_root() {
        let (inside, _out, p) = policy();
        std::fs::write(inside.path().join("a.txt"), b"x").unwrap();
        assert!(p.file("a.txt", 10).is_ok());
        assert!(
            p.file(inside.path().join("a.txt").to_str().unwrap(), 10)
                .is_ok()
        );
    }

    #[test]
    fn rejects_traversal_outside_symlinks_controls_and_size() {
        let (inside, outside, p) = policy();
        std::fs::write(outside.path().join("secret.txt"), b"x").unwrap();
        std::fs::write(inside.path().join("big.bin"), vec![0u8; 100]).unwrap();
        let out = outside.path().join("secret.txt");
        for bad in [
            "../secret.txt",
            "a/../../secret.txt",
            out.to_str().unwrap(),
            "",
            "a\nb",
            "a\0b",
            "/etc/passwd",
        ] {
            assert_eq!(p.file(bad, 10).unwrap_err().code, "invalid_path", "{bad:?}");
        }
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&out, inside.path().join("link")).unwrap();
            assert_eq!(p.file("link", 10).unwrap_err().code, "invalid_path");
        }
        assert_eq!(p.file("big.bin", 10).unwrap_err().code, "invalid_path");
        assert_eq!(p.file("missing", 10).unwrap_err().code, "invalid_path");
        assert_eq!(p.dir("big.bin").unwrap_err().code, "invalid_path");
        assert!(p.dir(".").is_ok());
    }

    #[test]
    fn errors_do_not_echo_the_path() {
        let (_in, _out, p) = policy();
        let e = p.file("/secret/place/xyz.wav", 10).unwrap_err();
        assert!(!e.message.contains("xyz"));
        assert!(!e.message.contains("secret"));
    }
}
