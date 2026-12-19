//! `nifelheim doctor`: checks the installation without loading a model. Every check ends in
//! `ok`, `warn` or `fail`; a warning or failure names the command that fixes it. Exit 1 only if
//! a check fails. Paths of the machine appear here because the output stays on it.

use std::{
    ffi::OsStr,
    fs::{File, OpenOptions, TryLockError},
    path::Path,
    process::{Command, Stdio},
    time::{Duration, Instant},
};

use nifelheim_api::gateway;
use nifelheim_core::terms;
use nifelheim_models::{MemoryProbe, Registry, SysinfoMemoryProbe};
use serde_json::json;

use crate::{
    ctx::Ctx, engine::worker_dir, error::CliError, fmt::print_json, gateway_client::Gateway,
};

use nifelheim_store::{DB_FILE, LOCK_FILE};
const TOOL_TIMEOUT: Duration = Duration::from_secs(10);
/// Importing mlx-audio starts MLX; the first import after an install can be slow.
const WORKER_TIMEOUT: Duration = Duration::from_secs(120);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Ok,
    Warn,
    Fail,
}

impl Status {
    fn name(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Warn => "warn",
            Self::Fail => "fail",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Check {
    pub id: &'static str,
    pub status: Status,
    pub detail: String,
    pub fix: Option<String>,
}

impl Check {
    fn ok(id: &'static str, detail: impl Into<String>) -> Self {
        Self {
            id,
            status: Status::Ok,
            detail: detail.into(),
            fix: None,
        }
    }

    fn problem(
        status: Status,
        id: &'static str,
        detail: impl Into<String>,
        fix: impl Into<String>,
    ) -> Self {
        Self {
            id,
            status,
            detail: detail.into(),
            fix: Some(fix.into()),
        }
    }

    fn warn(id: &'static str, detail: impl Into<String>, fix: impl Into<String>) -> Self {
        Self::problem(Status::Warn, id, detail, fix)
    }

    fn fail(id: &'static str, detail: impl Into<String>, fix: impl Into<String>) -> Self {
        Self::problem(Status::Fail, id, detail, fix)
    }
}

/// Number of failed checks.
pub fn failures(checks: &[Check]) -> usize {
    checks.iter().filter(|c| c.status == Status::Fail).count()
}

struct Output {
    success: bool,
    stdout: String,
    stderr: String,
}

/// Runs a program to the end or kills it after `timeout`. `None` if it cannot be started or
/// does not finish.
fn run_tool(program: impl AsRef<OsStr>, args: &[&OsStr], timeout: Duration) -> Option<Output> {
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .ok()?;
    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if start.elapsed() < timeout => {
                std::thread::sleep(Duration::from_millis(20));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
    let out = child.wait_with_output().ok()?;
    Some(Output {
        success: out.status.success(),
        stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
    })
}

fn tool(program: &str, args: &[&str]) -> Option<Output> {
    let args: Vec<&OsStr> = args.iter().map(OsStr::new).collect();
    run_tool(program, &args, TOOL_TIMEOUT)
}

fn first_line(text: &str) -> String {
    text.lines().next().unwrap_or("").trim().to_owned()
}

fn platform() -> Check {
    if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        Check::ok("platform", "macOS on Apple Silicon")
    } else {
        Check::warn(
            "platform",
            format!(
                "{} on {}: the MLX worker needs macOS on Apple Silicon",
                std::env::consts::OS,
                std::env::consts::ARCH
            ),
            "use `--engine mock` for tests; real speech needs an Apple Silicon Mac",
        )
    }
}

fn uv() -> Check {
    match tool("uv", &["--version"]) {
        Some(o) if o.success => Check::ok("uv", first_line(&o.stdout)),
        _ => Check::fail(
            "uv",
            "uv not found in PATH",
            "brew install uv  (or https://docs.astral.sh/uv/)",
        ),
    }
}

fn python(uv_ok: bool) -> Check {
    if !uv_ok {
        return Check::warn("python", "skipped: uv is missing", "install uv first");
    }
    match tool("uv", &["python", "find", "3.13"]) {
        Some(o) if o.success => Check::ok("python", format!("3.13 at {}", first_line(&o.stdout))),
        _ => Check::fail(
            "python",
            "Python 3.13 not found (the worker needs >=3.13,<3.14)",
            "uv python install 3.13",
        ),
    }
}

fn worker(data_dir: &Path) -> (Check, Option<std::path::PathBuf>) {
    let (dir, source) = match worker_dir(data_dir) {
        Ok(found) => found,
        Err(e) => {
            return (
                Check::fail(
                    "worker_dir",
                    e.message,
                    "export NIFELHEIM_WORKER_DIR=/path/to/workers/mlx-python",
                ),
                None,
            );
        }
    };
    let check = Check::ok(
        "worker_dir",
        format!("{} (found via {})", dir.display(), source.name()),
    );
    (check, Some(dir))
}

fn worker_env(dir: Option<&Path>, uv_ok: bool) -> Check {
    let Some(dir) = dir else {
        return Check::warn(
            "worker_env",
            "skipped: no worker directory",
            "fix worker_dir",
        );
    };
    if !uv_ok {
        return Check::warn("worker_env", "skipped: uv is missing", "install uv first");
    }
    let sync_fix = format!("uv sync --project {}", dir.display());
    // Imports the model library only; no model is loaded. Offline and frozen like the worker.
    let args: Vec<&OsStr> = [
        "run",
        "--offline",
        "--frozen",
        "--project",
        dir.as_os_str().to_str().unwrap_or("."),
        "python",
        "-c",
        "import sys, mlx_audio; print('%d.%d' % sys.version_info[:2])",
    ]
    .map(OsStr::new)
    .to_vec();
    match run_tool("uv", &args, WORKER_TIMEOUT) {
        Some(o) if o.success => {
            let version = first_line(&o.stdout);
            if version == "3.13" {
                Check::ok(
                    "worker_env",
                    format!("mlx-audio importable (Python {version})"),
                )
            } else {
                Check::fail(
                    "worker_env",
                    format!("worker environment uses Python {version}, not 3.13"),
                    format!("uv python install 3.13 && {sync_fix}"),
                )
            }
        }
        Some(o) => Check::fail(
            "worker_env",
            format!("mlx-audio cannot be imported: {}", last_line(&o.stderr)),
            sync_fix,
        ),
        None => Check::fail(
            "worker_env",
            "the worker environment did not answer in time",
            sync_fix,
        ),
    }
}

fn last_line(text: &str) -> String {
    text.lines()
        .rev()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("no output")
        .to_owned()
}

fn media_tool(id: &'static str, program: &str, args: &[&str], needed_for: &str) -> Check {
    match tool(program, args) {
        Some(o) => {
            let line = first_line(&o.stdout);
            Check::ok(
                id,
                if line.is_empty() {
                    format!("{program} found")
                } else {
                    line
                },
            )
        }
        None => Check::warn(
            id,
            format!("{program} not found in PATH ({needed_for})"),
            if id == "whisper_cli" {
                "brew install whisper-cpp"
            } else {
                "brew install ffmpeg"
            },
        ),
    }
}

/// Total RAM against the peak RAM the local catalog models were measured with (remote
/// models need none).
fn ram(registry: &Registry, total_mb: u64, available_mb: u64) -> Check {
    let peaks: Vec<u64> = registry
        .list()
        .iter()
        .filter(|m| !m.is_remote())
        .map(|m| u64::from(m.peak_ram_mb))
        .collect();
    let fitting = peaks.iter().filter(|p| **p <= total_mb).count();
    let detail = format!(
        "{} GiB total, {} GiB available; {fitting} of {} catalog models fit",
        total_mb / 1024,
        available_mb / 1024,
        peaks.len()
    );
    if peaks.is_empty() || fitting == peaks.len() {
        Check::ok("ram", detail)
    } else if fitting == 0 {
        Check::fail(
            "ram",
            detail,
            "no catalog model fits this machine's RAM; use a Mac with more memory",
        )
    } else {
        Check::warn(
            "ram",
            detail,
            "`nifelheim models list` shows which models are blocked by RAM",
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LockState {
    Free,
    Held,
}

/// Whether another process holds the exclusive lock of the data directory. Takes and releases
/// it; creates nothing.
fn lock_state(data_dir: &Path) -> LockState {
    let Ok(file) = OpenOptions::new()
        .write(true)
        .open(data_dir.join(LOCK_FILE))
    else {
        return LockState::Free;
    };
    held(&file)
}

fn held(file: &File) -> LockState {
    match file.try_lock() {
        Err(TryLockError::WouldBlock) => LockState::Held,
        _ => LockState::Free,
    }
}

fn data_dir_check(data_dir: &Path) -> Check {
    if !data_dir.exists() {
        return Check::ok(
            "data_dir",
            format!(
                "{} does not exist yet; created on first use",
                data_dir.display()
            ),
        );
    }
    let probe = data_dir.join(".doctor-probe");
    match OpenOptions::new().write(true).create_new(true).open(&probe) {
        Ok(_) => {
            let _ = std::fs::remove_file(&probe);
            Check::ok("data_dir", format!("{} is writable", data_dir.display()))
        }
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            let _ = std::fs::remove_file(&probe);
            Check::ok("data_dir", format!("{} is writable", data_dir.display()))
        }
        Err(_) => Check::fail(
            "data_dir",
            format!("{} is not writable", data_dir.display()),
            format!("chmod u+w {0}  (or pass --data-dir)", data_dir.display()),
        ),
    }
}

async fn gateway_and_lock(data_dir: &Path) -> (Check, Check, LockState) {
    let state = lock_state(data_dir);
    let info = gateway::read(data_dir);
    let running = match &info {
        Some(_) => Gateway::discover(data_dir).await.is_some(),
        None => false,
    };
    let gateway_check = match (&info, running) {
        (Some(i), true) => Check::ok("gateway", format!("running at {} (pid {})", i.url, i.pid)),
        (Some(i), false) => Check::warn(
            "gateway",
            format!(
                "gateway.json names {} (pid {}) but it does not answer",
                i.url, i.pid
            ),
            format!(
                "restart `nifelheim serve --rest`, or remove {}",
                data_dir.join(gateway::GATEWAY_FILE).display()
            ),
        ),
        (None, _) => Check::ok("gateway", "no gateway running"),
    };
    let lock_check = match (state, running) {
        (LockState::Free, _) => Check::ok("lock", "data directory is not locked"),
        (LockState::Held, true) => Check::ok(
            "lock",
            "held by the running gateway; commands go through it",
        ),
        (LockState::Held, false) => Check::warn(
            "lock",
            "another process holds the data directory",
            "stop the other nifelheim process (`nifelheim jobs list` shows jobs), then retry",
        ),
    };
    (gateway_check, lock_check, state)
}

fn terms_check(data_dir: &Path) -> Check {
    match terms::status(data_dir) {
        Ok(s) if s.accepted => {
            Check::ok("terms", format!("version {} accepted", s.current_version))
        }
        Ok(s) => Check::warn(
            "terms",
            format!(
                "version {} not accepted; voices and exports are blocked",
                s.current_version
            ),
            "nifelheim terms show && nifelheim terms accept",
        ),
        Err(_) => Check::warn(
            "terms",
            "the terms log cannot be read",
            "check the permissions of the data directory",
        ),
    }
}

async fn models_check(ctx: &Ctx, lock: LockState) -> Check {
    let example = ctx
        .registry
        .list()
        .first()
        .map_or("<id>".to_owned(), |m| m.id.clone());
    let install_fix =
        format!("nifelheim models install {example}  (`nifelheim models list` shows all)");
    if lock == LockState::Held {
        return Check::warn(
            "models",
            "skipped: the data directory is locked",
            "stop the other process",
        );
    }
    if !ctx.data_dir.join(DB_FILE).is_file() {
        return Check::warn("models", "no model installed", install_fix);
    }
    let session = match ctx.open_idle().await {
        Ok(s) => s,
        Err(e) => {
            return Check::warn(
                "models",
                format!("not readable: {}", e.code),
                "nifelheim models list",
            );
        }
    };
    let entries = session.core.list_models().await;
    session.shutdown().await;
    let installed: Vec<&str> = entries
        .iter()
        .filter(|e| e.installed)
        .map(|e| e.manifest.id.as_str())
        .collect();
    if installed.is_empty() {
        Check::warn("models", "no model installed", install_fix)
    } else {
        Check::ok(
            "models",
            format!(
                "{} of {} installed: {}",
                installed.len(),
                entries.len(),
                installed.join(", ")
            ),
        )
    }
}

async fn collect(ctx: &Ctx) -> Vec<Check> {
    let mut checks = vec![platform()];
    let uv_check = uv();
    let uv_ok = uv_check.status == Status::Ok;
    checks.push(uv_check);
    checks.push(python(uv_ok));
    let (worker_check, dir) = worker(&ctx.data_dir);
    checks.push(worker_check);
    checks.push(worker_env(dir.as_deref(), uv_ok));
    checks.push(media_tool(
        "ffmpeg",
        "ffmpeg",
        &["-version"],
        "MP3, M4B and video export",
    ));
    checks.push(media_tool(
        "ffprobe",
        "ffprobe",
        &["-version"],
        "video and audio probing",
    ));
    checks.push(media_tool(
        "whisper_cli",
        "whisper-cli",
        &["--help"],
        "transcription and the ASR quality check",
    ));
    let probe = SysinfoMemoryProbe;
    checks.push(ram(&ctx.registry, probe.total_mb(), probe.available_mb()));
    checks.push(data_dir_check(&ctx.data_dir));
    let (gateway_check, lock_check, lock) = gateway_and_lock(&ctx.data_dir).await;
    checks.push(gateway_check);
    checks.push(lock_check);
    checks.push(terms_check(&ctx.data_dir));
    checks.push(models_check(ctx, lock).await);
    checks
}

fn print_text(checks: &[Check]) {
    for c in checks {
        println!("[{:<4}] {:<11} {}", c.status.name(), c.id, c.detail);
        if let Some(fix) = &c.fix {
            println!("       fix: {fix}");
        }
    }
    let count = |s| checks.iter().filter(|c| c.status == s).count();
    println!(
        "{} ok, {} warnings, {} failed",
        count(Status::Ok),
        count(Status::Warn),
        count(Status::Fail)
    );
}

pub async fn run(ctx: &Ctx) -> Result<(), CliError> {
    let checks = collect(ctx).await;
    let failed = failures(&checks);
    if ctx.json {
        let count = |s| checks.iter().filter(|c| c.status == s).count();
        print_json(&json!({
            "ok": failed == 0,
            "summary": {
                "ok": count(Status::Ok),
                "warn": count(Status::Warn),
                "fail": failed,
            },
            "checks": checks.iter().map(|c| json!({
                "id": c.id,
                "status": c.status.name(),
                "detail": c.detail,
                "fix": c.fix,
            })).collect::<Vec<_>>(),
        }));
    } else {
        print_text(&checks);
    }
    if failed == 0 {
        Ok(())
    } else {
        Err(CliError::failure(
            "doctor_failed",
            format!("{failed} check(s) failed"),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exit_depends_on_failures_only() {
        let ok = Check::ok("a", "x");
        let warn = Check::warn("b", "x", "fix");
        let fail = Check::fail("c", "x", "fix");
        assert_eq!(failures(&[ok.clone(), warn.clone()]), 0);
        assert_eq!(failures(&[ok, warn, fail]), 1);
    }

    #[test]
    fn ram_is_ok_warn_or_fail_by_the_catalog_peaks() {
        let registry = Registry::builtin();
        let peaks: Vec<u64> = registry
            .list()
            .iter()
            .filter(|m| !m.is_remote())
            .map(|m| u64::from(m.peak_ram_mb))
            .collect();
        let (min, max) = (*peaks.iter().min().unwrap(), *peaks.iter().max().unwrap());
        assert_eq!(ram(&registry, max, max).status, Status::Ok);
        if min < max {
            assert_eq!(ram(&registry, min, min).status, Status::Warn);
        }
        assert_eq!(ram(&registry, min - 1, 0).status, Status::Fail);
    }

    #[test]
    fn a_held_lock_is_seen_and_a_free_one_is_not() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(lock_state(dir.path()), LockState::Free);
        let file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .open(dir.path().join(LOCK_FILE))
            .unwrap();
        assert_eq!(lock_state(dir.path()), LockState::Free);
        file.try_lock().unwrap();
        assert_eq!(lock_state(dir.path()), LockState::Held);
        drop(file);
        assert_eq!(lock_state(dir.path()), LockState::Free);
    }

    #[test]
    fn data_dir_check_accepts_a_missing_and_a_writable_directory() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(data_dir_check(&dir.path().join("new")).status, Status::Ok);
        assert_eq!(data_dir_check(dir.path()).status, Status::Ok);
        assert!(!dir.path().join(".doctor-probe").exists());
    }
}
