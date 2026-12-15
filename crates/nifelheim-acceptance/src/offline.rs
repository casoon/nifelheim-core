//! Kommandos ohne Netzwerk ausführen (macOS `sandbox-exec`).

use std::{
    ffi::OsStr,
    path::Path,
    process::{Command, Output},
};

use crate::{Error, Result};

const SANDBOX_EXEC: &str = "/usr/bin/sandbox-exec";
const PROFILE: &str = "(version 1)(allow default)(deny network*)";

/// Baut das Kommando `sandbox-exec -p <Profil> <programm> <args…>`.
pub fn command<I, S>(program: &Path, args: I) -> Result<Command>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    if !Path::new(SANDBOX_EXEC).exists() {
        return Err(Error::Missing("sandbox-exec"));
    }
    let mut cmd = Command::new(SANDBOX_EXEC);
    cmd.args(["-p", PROFILE]).arg(program).args(args);
    Ok(cmd)
}

pub fn run<I, S>(program: &Path, args: I) -> Result<Output>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    Ok(command(program, args)?.output()?)
}

/// Belegt, dass die Sperre wirkt: Ein Verbindungsversuch unter der Sandbox muss
/// scheitern, derselbe Versuch ohne Sandbox gelingt (lokaler Hörer, kein Internet nötig).
pub fn self_test() -> Result<()> {
    let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
    let port = listener.local_addr()?.port();
    let probe = |sandboxed: bool| -> Result<bool> {
        let script = format!(
            "import socket,sys\ntry:\n    socket.create_connection(('127.0.0.1',{port}),2).close()\nexcept OSError:\n    sys.exit(1)\n"
        );
        let status = if sandboxed {
            command(Path::new("/usr/bin/python3"), ["-c", &script])?.status()?
        } else {
            Command::new("/usr/bin/python3")
                .args(["-c", &script])
                .status()?
        };
        Ok(status.success())
    };
    if !probe(false)? {
        return Err(Error::Command(
            "Kontrollverbindung ohne Sandbox scheitert".into(),
        ));
    }
    if probe(true)? {
        return Err(Error::NotOffline(
            "Verbindung unter Sandbox gelungen".into(),
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn sandbox_blocks_network() {
        if !std::path::Path::new("/usr/bin/sandbox-exec").exists() {
            return;
        }
        super::self_test().unwrap();
    }
}
