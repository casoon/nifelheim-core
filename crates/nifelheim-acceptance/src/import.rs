//! Szenario CONV-01: Import und Quellvergleich laufen ohne Netzwerk (synthetisches Manuskript).

use std::path::Path;

use crate::{Error, Result, offline};

const MANUSKRIPT: &str =
    "# Kapitel 1\n\nGuten Tag, dies ist ein erfundener Absatz.\n\nEin zweiter Absatz folgt hier.\n";

/// Importiert und prüft unter gesperrtem Netzwerk; Rückgabe: Exit-Codes (Import, Check).
pub fn run(cli: &Path) -> Result<()> {
    offline::self_test()?;
    let dir = tempfile::tempdir()?;
    let src = dir.path().join("buch.md");
    let onml = dir.path().join("buch.onml");
    let map = dir.path().join("buch.map.json");
    std::fs::write(&src, MANUSKRIPT)?;
    let data = dir.path().join("data");
    let step = |args: Vec<&std::ffi::OsStr>| -> Result<()> {
        let out = offline::command(cli, args)?
            .env("NIFELHEIM_DATA_DIR", &data)
            .output()?;
        if out.status.success() {
            Ok(())
        } else {
            Err(Error::Command(format!("Exit {:?}", out.status.code())))
        }
    };
    let s = |x: &'static str| std::ffi::OsStr::new(x);
    step(vec![
        s("onml"),
        s("import"),
        src.as_os_str(),
        s("--out"),
        onml.as_os_str(),
        s("--map"),
        map.as_os_str(),
    ])?;
    step(vec![
        s("onml"),
        s("check"),
        onml.as_os_str(),
        s("--source"),
        src.as_os_str(),
        s("--map"),
        map.as_os_str(),
    ])?;
    // Eine verfälschte Fassung muss gemeldet werden (Exit 3), nicht durchgehen.
    let text = std::fs::read_to_string(&onml)?.replace("erfundener", "anderer");
    std::fs::write(&onml, text)?;
    let bad = offline::command(
        cli,
        [
            s("onml"),
            s("check"),
            onml.as_os_str(),
            s("--source"),
            src.as_os_str(),
            s("--map"),
            map.as_os_str(),
        ],
    )?
    .env("NIFELHEIM_DATA_DIR", &data)
    .output()?;
    if bad.status.code() != Some(3) {
        return Err(Error::Command(format!(
            "verfälschter Text nicht gemeldet (Exit {:?})",
            bad.status.code()
        )));
    }
    Ok(())
}
