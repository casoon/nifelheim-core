//! Small formatting helpers shared by the commands.

use std::io::IsTerminal;

use nifelheim_domain::JobState;
use serde_json::{Value, json};

pub const GIB: f64 = (1u64 << 30) as f64;
pub const MIB: f64 = (1u64 << 20) as f64;

pub fn gib(bytes: u64) -> String {
    format!("{:.1}", bytes as f64 / GIB)
}

pub fn stderr_is_tty() -> bool {
    std::io::stderr().is_terminal()
}

pub fn print_json(value: &Value) {
    println!("{value}");
}

/// (`name`, `retryable`) of a job state for output.
pub fn state_parts(state: JobState) -> (&'static str, Option<bool>) {
    match state {
        JobState::Queued => ("queued", None),
        JobState::Running => ("running", None),
        JobState::Paused => ("paused", None),
        JobState::Cancelling => ("cancelling", None),
        JobState::Cancelled => ("cancelled", None),
        JobState::Failed { retryable } => ("failed", Some(retryable)),
        JobState::Completed => ("completed", None),
    }
}

pub fn state_json(state: JobState) -> Value {
    let (name, retryable) = state_parts(state);
    json!({"state": name, "retryable": retryable})
}

pub fn state_text(state: JobState) -> String {
    match state_parts(state) {
        (name, Some(true)) => format!("{name} (retryable)"),
        (name, _) => name.to_owned(),
    }
}

pub fn seconds(ms: u64) -> String {
    format!("{:.1}s", ms as f64 / 1000.0)
}
