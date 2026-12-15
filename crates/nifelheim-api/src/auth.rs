//! Token and loopback rules of the gateway (SEC-02).
//!
//! The token is 32 random bytes from the operating system, kept in a file readable by its
//! owner only. It is compared in constant time, never logged and never part of an error.

use std::{
    fs,
    io::{Read, Write},
    net::SocketAddr,
    path::Path,
};

use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

use crate::dto::ApiError;

const TOKEN_BYTES: usize = 32;

/// The shared secret of the local gateway. `Debug` is redacted.
#[derive(Clone)]
pub struct Token(String);

impl std::fmt::Debug for Token {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Token(<redacted>)")
    }
}

fn io_error() -> ApiError {
    ApiError::failure("io_error", "the token file cannot be used")
}

fn is_token(s: &str) -> bool {
    s.len() == TOKEN_BYTES * 2 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Longest token file that is read (a token is 64 characters plus a newline).
pub const TOKEN_FILE_MAX: u64 = 256;

/// What [`Token::load_or_create_checked`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TokenSource {
    /// The file did not exist; a new token was written.
    Created,
    /// The file held a token and had safe permissions.
    Existing,
    /// The file was accessible to group or others: permissions set to `0600`, token replaced.
    Rotated,
}

enum WriteError {
    Exists,
    Io,
}

/// Reads at most [`TOKEN_FILE_MAX`] bytes; more is not a token file.
fn read_limited(path: &Path) -> Result<String, ApiError> {
    let mut bytes = Vec::new();
    fs::File::open(path)
        .and_then(|f| f.take(TOKEN_FILE_MAX + 1).read_to_end(&mut bytes))
        .map_err(|_| io_error())?;
    if bytes.len() as u64 > TOKEN_FILE_MAX {
        return Err(ApiError::invalid(
            "invalid_token_file",
            "the token file does not hold a token",
        ));
    }
    String::from_utf8(bytes).map_err(|_| {
        ApiError::invalid("invalid_token_file", "the token file does not hold a token")
    })
}

/// Writes `token` to a mode-0600 temp file next to `path` and moves it into place: over an
/// existing file if `replace`, else only if `path` does not exist.
fn write_new(path: &Path, token: &Token, replace: bool) -> Result<(), WriteError> {
    let dir = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    // `NamedTempFile` is created with mode 0600.
    let mut file = tempfile::NamedTempFile::new_in(dir).map_err(|_| WriteError::Io)?;
    file.write_all(token.0.as_bytes())
        .map_err(|_| WriteError::Io)?;
    file.as_file().sync_all().map_err(|_| WriteError::Io)?;
    if replace {
        file.persist(path).map_err(|_| WriteError::Io)?;
    } else {
        file.persist_noclobber(path).map_err(|e| {
            if e.error.kind() == std::io::ErrorKind::AlreadyExists {
                WriteError::Exists
            } else {
                WriteError::Io
            }
        })?;
    }
    restrict(path).map_err(|_| WriteError::Io)
}

impl Token {
    /// A fresh random token.
    pub fn generate() -> Result<Self, ApiError> {
        let mut bytes = [0u8; TOKEN_BYTES];
        getrandom::fill(&mut bytes).map_err(|_| ApiError::failure("random", "no randomness"))?;
        Ok(Self(bytes.iter().map(|b| format!("{b:02x}")).collect()))
    }

    /// The token of `path`; creates the file (mode `0600`) with a fresh token if it is missing.
    /// An existing file keeps its token unless it was readable by group or others: then the
    /// mode is set to `0600` and the token is rotated (see [`Token::load_or_create_checked`]).
    pub fn load_or_create(path: &Path) -> Result<Self, ApiError> {
        let (token, source) = Self::load_or_create_checked(path)?;
        if source == TokenSource::Rotated {
            tracing::warn!("token file was accessible to others: permissions fixed, token rotated");
        }
        Ok(token)
    }

    /// Like [`Token::load_or_create`], and says what happened. The file must be a regular file
    /// (no symlink, FIFO, directory) of at most [`TOKEN_FILE_MAX`] bytes. A file with mode bits
    /// for group or others (`mode & 0o077`) may have been read by others: it is set to `0600`
    /// and the token is replaced ([`TokenSource::Rotated`]). A new file is written to a temp
    /// file and renamed, so a concurrent reader never sees it empty.
    pub fn load_or_create_checked(path: &Path) -> Result<(Self, TokenSource), ApiError> {
        // One retry: another process may create the file between our check and our rename.
        for _ in 0..2 {
            match fs::symlink_metadata(path) {
                Ok(meta) => return Self::load_existing(path, &meta),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    let token = Self::generate()?;
                    match write_new(path, &token, false) {
                        Ok(()) => return Ok((token, TokenSource::Created)),
                        Err(WriteError::Exists) => {}
                        Err(WriteError::Io) => return Err(io_error()),
                    }
                }
                Err(_) => return Err(io_error()),
            }
        }
        Err(io_error())
    }

    fn load_existing(path: &Path, meta: &fs::Metadata) -> Result<(Self, TokenSource), ApiError> {
        let invalid =
            || ApiError::invalid("invalid_token_file", "the token file does not hold a token");
        if !meta.is_file() {
            return Err(invalid());
        }
        let token = Self::parse(&read_limited(path)?).ok_or_else(invalid)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if meta.permissions().mode() & 0o077 != 0 {
                fs::set_permissions(path, fs::Permissions::from_mode(0o600))
                    .map_err(|_| io_error())?;
                return Ok((Self::rotate(path)?, TokenSource::Rotated));
            }
        }
        restrict(path)?;
        Ok((token, TokenSource::Existing))
    }

    fn parse(text: &str) -> Option<Self> {
        let text = text.trim();
        is_token(text).then(|| Self(text.to_ascii_lowercase()))
    }

    /// Replaces the token of `path` by a fresh one (atomically, mode `0600`); the old token is
    /// void for every server that starts afterwards. A running server keeps the token it read
    /// at start until it is restarted.
    pub fn rotate(path: &Path) -> Result<Self, ApiError> {
        let token = Self::generate()?;
        write_new(path, &token, true).map_err(|_| io_error())?;
        Ok(token)
    }

    /// Reads a token a client was given (the file of the gateway).
    pub fn read(path: &Path) -> Result<Self, ApiError> {
        let invalid =
            || ApiError::invalid("invalid_token_file", "the token file does not hold a token");
        if !fs::symlink_metadata(path)
            .map_err(|_| io_error())?
            .is_file()
        {
            return Err(invalid());
        }
        Self::parse(&read_limited(path)?).ok_or_else(invalid)
    }

    /// The secret, for the `Authorization` header of a client. Never log it.
    pub fn secret(&self) -> &str {
        &self.0
    }

    /// Constant-time comparison: both sides are hashed first, so length does not leak either.
    pub fn verify(&self, presented: &str) -> bool {
        let a = Sha256::digest(self.0.as_bytes());
        let b = Sha256::digest(presented.as_bytes());
        a.ct_eq(&b).into()
    }
}

#[cfg(unix)]
fn restrict(path: &Path) -> Result<(), ApiError> {
    use std::os::unix::fs::PermissionsExt;
    let mode = fs::metadata(path)
        .map_err(|_| io_error())?
        .permissions()
        .mode();
    if mode & 0o177 != 0 {
        fs::set_permissions(path, fs::Permissions::from_mode(0o600)).map_err(|_| io_error())?;
    }
    Ok(())
}

#[cfg(not(unix))]
fn restrict(_path: &Path) -> Result<(), ApiError> {
    Ok(())
}

/// Only loopback addresses may be bound (`127.0.0.0/8`, `::1`).
pub fn validate_bind(addr: SocketAddr) -> Result<(), ApiError> {
    if addr.ip().is_loopback() {
        Ok(())
    } else {
        Err(ApiError::invalid(
            "bind_not_loopback",
            "the gateway binds to a loopback address only",
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generated_tokens_are_64_hex_chars_and_differ() {
        let (a, b) = (Token::generate().unwrap(), Token::generate().unwrap());
        assert!(is_token(a.secret()));
        assert_ne!(a.secret(), b.secret());
    }

    #[test]
    fn verify_accepts_only_the_exact_token() {
        let t = Token::generate().unwrap();
        assert!(t.verify(t.secret()));
        assert!(!t.verify(""));
        assert!(!t.verify(&t.secret()[..63]));
        assert!(!t.verify(&format!("{}0", t.secret())));
        assert!(!t.verify(&t.secret().to_uppercase()));
    }

    #[test]
    fn debug_never_shows_the_secret() {
        let t = Token::generate().unwrap();
        assert!(!format!("{t:?}").contains(t.secret()));
    }

    #[cfg(unix)]
    #[test]
    fn token_file_is_created_0600_and_reused_and_tightened() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("gateway.token");
        let a = Token::load_or_create(&path).unwrap();
        let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&path), 0o600);
        let (b, source) = Token::load_or_create_checked(&path).unwrap();
        assert_eq!((a.secret(), source), (b.secret(), TokenSource::Existing));
        // A file open to others may have been read: tightened and rotated.
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        let (c, source) = Token::load_or_create_checked(&path).unwrap();
        assert_eq!(source, TokenSource::Rotated);
        assert_ne!(a.secret(), c.secret());
        assert_eq!(mode(&path), 0o600);
        assert_eq!(Token::read(&path).unwrap().secret(), c.secret());
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[cfg(unix)]
    #[test]
    fn a_symlink_a_fifo_and_an_oversized_file_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().join("real.token");
        let t = Token::load_or_create(&real).unwrap();
        let link = dir.path().join("link.token");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        assert_eq!(
            Token::load_or_create(&link).unwrap_err().code,
            "invalid_token_file"
        );
        assert_eq!(Token::read(&link).unwrap_err().code, "invalid_token_file");
        let fifo = dir.path().join("fifo.token");
        assert!(
            std::process::Command::new("mkfifo")
                .arg(&fifo)
                .status()
                .unwrap()
                .success()
        );
        assert_eq!(
            Token::load_or_create(&fifo).unwrap_err().code,
            "invalid_token_file"
        );
        let big = dir.path().join("big.token");
        fs::write(&big, "a".repeat(10_000)).unwrap();
        assert_eq!(
            Token::load_or_create(&big).unwrap_err().code,
            "invalid_token_file"
        );
        assert_eq!(Token::read(&real).unwrap().secret(), t.secret());
    }

    #[cfg(unix)]
    #[test]
    fn rotate_replaces_the_token_keeps_0600_and_creates_a_missing_file() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("gateway.token");
        let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;
        let fresh = Token::rotate(&path).unwrap();
        assert_eq!(mode(&path), 0o600);
        let old = Token::load_or_create(&path).unwrap();
        assert_eq!(old.secret(), fresh.secret());
        let new = Token::rotate(&path).unwrap();
        assert_eq!(mode(&path), 0o600);
        assert_ne!(old.secret(), new.secret());
        let read = Token::read(&path).unwrap();
        assert!(read.verify(new.secret()) && !read.verify(old.secret()));
        // Nothing but the token file is left behind.
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn a_file_that_is_not_a_token_is_refused_and_kept() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("gateway.token");
        fs::write(&path, "not a token").unwrap();
        let e = Token::load_or_create(&path).unwrap_err();
        assert_eq!(e.code, "invalid_token_file");
        assert_eq!(fs::read_to_string(&path).unwrap(), "not a token");
    }

    #[test]
    fn only_loopback_may_be_bound() {
        for ok in ["127.0.0.1:0", "127.0.0.5:80", "[::1]:9"] {
            validate_bind(ok.parse().unwrap()).unwrap();
        }
        for bad in [
            "0.0.0.0:80",
            "[::]:80",
            "192.168.1.5:80",
            "10.0.0.1:1",
            "8.8.8.8:53",
        ] {
            assert_eq!(
                validate_bind(bad.parse().unwrap()).unwrap_err().code,
                "bind_not_loopback",
                "{bad}"
            );
        }
    }
}
