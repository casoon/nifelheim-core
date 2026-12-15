//! Szenario TTS-04: Rendern und Exportieren in WAV, MP3, M4A, offline, mit Medienprüfung.

use std::path::{Path, PathBuf};

use crate::{
    Error, Result,
    media::{self, Expect},
    offline,
};

pub const TEXT: &str =
    "Guten Tag, dies ist ein kurzer Test.\n\nDer zweite Satz folgt hier. Und noch ein dritter.";

#[derive(Debug)]
pub struct Line {
    pub format: &'static str,
    pub job_s: f64,
    pub file_s: f64,
    pub problems: Vec<String>,
}

/// Der `nifelheim`-CLI liegt neben diesem Binary, sofern nicht `NIFELHEIM_BIN` gesetzt ist.
pub fn cli_path() -> Result<PathBuf> {
    if let Some(p) = std::env::var_os("NIFELHEIM_BIN") {
        return Ok(p.into());
    }
    let sibling = std::env::current_exe()?.with_file_name("nifelheim");
    sibling
        .exists()
        .then_some(sibling)
        .ok_or(Error::Missing("nifelheim (cargo build -p nifelheim-cli)"))
}

fn json_field(body: &[u8], key: &str) -> Result<f64> {
    let v: serde_json::Value =
        serde_json::from_slice(body).map_err(|e| Error::Parse(e.to_string()))?;
    v[key]
        .as_f64()
        .ok_or_else(|| Error::Parse(format!("{key} fehlt")))
}

pub fn run(cli: &Path, model: &str) -> Result<Vec<Line>> {
    offline::self_test()?;
    let data = tempfile::tempdir()?;
    let env = ("NIFELHEIM_DATA_DIR", data.path());
    let imp = std::process::Command::new(cli)
        .env(env.0, env.1)
        .args(["models", "import-hf-cache", model])
        .output()?;
    if !imp.status.success() {
        return Err(Error::Command(
            String::from_utf8_lossy(&imp.stderr).into_owned(),
        ));
    }
    let mut lines = Vec::new();
    for format in ["wav", "mp3", "m4a"] {
        let out = data.path().join(format!("out.{format}"));
        let mut cmd = offline::command(cli, ["speak", "--model", model, "--json", "--out"])?;
        let res = cmd.arg(&out).arg(TEXT).env(env.0, env.1).output()?;
        if !res.status.success() {
            return Err(Error::Command(format!(
                "speak {format}: {}",
                String::from_utf8_lossy(&res.stdout)
            )));
        }
        let job_s = json_field(&res.stdout, "audio_ms")? / 1000.0;
        let probe = media::probe(&out)?;
        let problems = media::check(
            &probe,
            &Expect {
                duration_s: job_s,
                tolerance_s: 0.1,
                channels: 1,
                sample_rate: Some(48_000),
            },
        );
        lines.push(Line {
            format: match format {
                "wav" => "wav",
                "mp3" => "mp3",
                _ => "m4a",
            },
            job_s,
            file_s: probe.duration_s,
            problems,
        });
    }
    Ok(lines)
}
