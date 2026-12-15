//! `nifelheim quality check`: the signal checks on a WAV file.

use nifelheim_audio::decode_wav;
use nifelheim_quality::{Severity, SignalLimits, check_signal};
use serde_json::{Value, json};

use crate::{cli::QualityCommand, ctx::check_user_path, error::CliError, fmt::print_json};

const MAX_WAV_BYTES: u64 = 512 << 20;

pub fn run(command: QualityCommand, json_out: bool) -> Result<(), CliError> {
    let QualityCommand::Check {
        file,
        expected_chars,
    } = command;
    check_user_path(&file, "audio file")?;
    let meta = std::fs::metadata(&file).map_err(|_| CliError::invalid("audio file: unreadable"))?;
    if !meta.is_file() || meta.len() > MAX_WAV_BYTES {
        return Err(CliError::invalid("audio file: not a usable file"));
    }
    let bytes = std::fs::read(&file).map_err(|_| CliError::invalid("audio file: unreadable"))?;
    let buffer =
        decode_wav(&bytes).map_err(|_| CliError::invalid("audio file: not a supported WAV"))?;
    let (measure, findings) = check_signal(&buffer, expected_chars, &SignalLimits::default());
    let passed = findings.iter().all(|f| f.severity != Severity::Error);
    let findings_json: Vec<Value> = findings
        .iter()
        .filter_map(|f| serde_json::to_value(f).ok())
        .collect();
    if json_out {
        print_json(&json!({
            "ok": passed,
            "passed": passed,
            "metrics": measure,
            "findings": findings_json,
        }));
    } else {
        println!(
            "{} ms, {} Hz, {} ch, peak {} dBFS, rms {} dBFS, {} clipped run(s)",
            measure.duration_ms,
            measure.sample_rate,
            measure.channels,
            measure.peak_dbfs.map_or("-".into(), |v| format!("{v:.1}")),
            measure.rms_dbfs.map_or("-".into(), |v| format!("{v:.1}")),
            measure.clipped_runs,
        );
        for f in &findings_json {
            println!("{}", f);
        }
        println!("{}", if passed { "passed" } else { "blocked" });
    }
    if passed {
        Ok(())
    } else {
        Err(CliError::invalid("the audio has blocking findings"))
    }
}
