//! Typst evaluation mode (ADR 0019 F1, mode 2; stage 2b): runs `typst eval` under a sandbox and
//! reads its result with `nifelheim_project::import_typst_evaluated`.
//!
//! `nifelheim-project` never starts a program (F6); the process call lives here, next to the
//! other adapters of the core. It only runs on an explicit call (`nifelheim onml import
//! --evaluate`), only on macOS and never without the sandbox:
//!
//! - `sandbox-exec` with a profile that denies the network, lets the process read only the
//!   project root (`--root`), a private temporary folder and the system libraries, and write only
//!   into that temporary folder (the same mechanism as `nifelheim-acceptance::offline`, with a
//!   narrower profile);
//! - an empty environment, no `--input`, no system fonts, a package folder that holds only the
//!   evaluation variant of the package `nifelheim` and an empty package cache (no `@preview`
//!   package is ever loaded; a document that imports one is refused before the run);
//! - a time limit, a limit on the output and on the resident memory (polled; the process group
//!   is killed when a limit is hit);
//! - a minimum version of `typst` (the one the conformance tests ran with).
//!
//! If `typst` or `sandbox-exec` is missing, the evaluation is unavailable. There is no fallback
//! without the sandbox. No manuscript text is ever part of an error.

use std::{
    ffi::OsString,
    io::{Read, Write},
    os::unix::{fs::DirBuilderExt, process::CommandExt},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use nifelheim_project::{
    ProjectError, TYPST_EVAL_FILE_KIND, TYPST_EVAL_LABEL, TypstImport, TypstSource,
    import_typst_evaluated, typst_package_imports,
};
use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System};

const SANDBOX_EXEC: &str = "/usr/bin/sandbox-exec";
const KILL: &str = "/bin/kill";

/// Oldest `typst` the importer is tested with (conformance tests of the evaluation mode).
pub const MIN_TYPST_VERSION: (u32, u32, u32) = (0, 15, 1);
/// Newest `typst` the importer is tested with; a newer one runs with a warning.
pub const TESTED_TYPST_VERSION: (u32, u32, u32) = (0, 15, 1);
/// Time limit of one `typst` run.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30);
/// Largest accepted output of `typst eval`.
pub const DEFAULT_MAX_OUTPUT_BYTES: usize = 64 * 1024 * 1024;
/// Largest resident memory of the `typst` process.
pub const DEFAULT_MAX_MEMORY_BYTES: u64 = 2 * 1024 * 1024 * 1024;

/// The evaluation variant of the package function set and its manifest (generated from the ONML
/// schema; a test of the CLI checks that they are current).
const PACKAGE_EVAL_SOURCE: &str =
    include_str!("../../../packages/typst/nifelheim/1.0.0/nifelheim-eval.typ");
const PACKAGE_TOML: &str = include_str!("../../../packages/typst/nifelheim/1.0.0/typst.toml");
const PACKAGE_TOML_VERSION: &str = "1.0.0";

#[derive(Debug, thiserror::Error)]
pub enum TypstEvalError {
    /// `typst` or `sandbox-exec` is missing, or the platform is not macOS.
    #[error("evaluation unavailable: {0}")]
    Unavailable(&'static str),
    #[error("unsupported typst version (needs {}.{}.{} or newer)", MIN_TYPST_VERSION.0, MIN_TYPST_VERSION.1, MIN_TYPST_VERSION.2)]
    UnsupportedVersion,
    #[error("typst evaluation exceeded the time limit")]
    Timeout,
    #[error("typst output exceeds the size limit")]
    OutputTooLarge,
    #[error("typst exceeded the memory limit")]
    MemoryLimit,
    /// `typst` ended with an error (its message can contain manuscript text and is not shown).
    #[error("typst evaluation failed")]
    Failed,
    #[error("invalid input: {0}")]
    Input(&'static str),
    #[error(transparent)]
    Import(#[from] ProjectError),
    #[error("i/o error: {0:?}")]
    Io(std::io::ErrorKind),
}

impl TypstEvalError {
    /// Short machine-readable code.
    pub fn code(&self) -> &'static str {
        match self {
            Self::Unavailable(_) => "eval_unavailable",
            Self::UnsupportedVersion => "unsupported_typst_version",
            Self::Timeout => "eval_timeout",
            Self::OutputTooLarge => "eval_output_too_large",
            Self::MemoryLimit => "eval_memory_limit",
            Self::Failed => "eval_failed",
            Self::Input(_) => "invalid_input",
            Self::Import(e) => e.code(),
            Self::Io(_) => "io_error",
        }
    }
}

impl From<std::io::Error> for TypstEvalError {
    fn from(e: std::io::Error) -> Self {
        Self::Io(e.kind())
    }
}

/// Limits and location of the `typst` binary.
#[derive(Debug, Clone)]
pub struct EvalOptions {
    /// Path of `typst`; default: the first `typst` on `PATH`.
    pub typst: Option<PathBuf>,
    pub timeout: Duration,
    pub max_output_bytes: usize,
    pub max_memory_bytes: u64,
}

impl Default for EvalOptions {
    fn default() -> Self {
        Self {
            typst: None,
            timeout: DEFAULT_TIMEOUT,
            max_output_bytes: DEFAULT_MAX_OUTPUT_BYTES,
            max_memory_bytes: DEFAULT_MAX_MEMORY_BYTES,
        }
    }
}

/// A file of the manuscript: the label for the map (relative to the root), the path on disk
/// and the bytes the static reading and the hashes use.
#[derive(Debug, Clone, Copy)]
pub struct EvalFile<'a> {
    pub name: &'a str,
    pub path: &'a Path,
    pub bytes: &'a [u8],
}

/// Result of an evaluated import.
#[derive(Debug, Clone)]
pub struct EvaluatedImport {
    pub import: TypstImport,
    /// Version line of `typst`, e.g. `0.15.1`.
    pub typst_version: String,
    /// `typst` is newer than the newest version the tests ran with.
    pub newer_than_tested: bool,
}

/// True if the evaluation can run here: macOS, `sandbox-exec` present and a `typst` binary.
pub fn is_available(options: &EvalOptions) -> bool {
    availability(options).is_ok()
}

fn availability(options: &EvalOptions) -> Result<PathBuf, TypstEvalError> {
    if !cfg!(target_os = "macos") {
        return Err(TypstEvalError::Unavailable(
            "the evaluation mode runs on macOS only",
        ));
    }
    if !Path::new(SANDBOX_EXEC).exists() {
        return Err(TypstEvalError::Unavailable("sandbox-exec not found"));
    }
    find_typst(options)
}

fn find_typst(options: &EvalOptions) -> Result<PathBuf, TypstEvalError> {
    let missing = || TypstEvalError::Unavailable("typst not found");
    let candidate = match &options.typst {
        Some(p) => p.clone(),
        None => std::env::var_os("PATH")
            .into_iter()
            .flat_map(|p| std::env::split_paths(&p).collect::<Vec<_>>())
            .map(|d| d.join("typst"))
            .find(|p| p.is_file())
            .ok_or_else(missing)?,
    };
    let real = candidate.canonicalize().map_err(|_| missing())?;
    real.is_file().then_some(real).ok_or_else(missing)
}

/// `(major, minor, patch)` of the output of `typst --version` (`typst 0.15.1 (abc)`).
pub fn parse_typst_version(output: &str) -> Option<(u32, u32, u32)> {
    let version = output.split_whitespace().nth(1)?;
    let mut parts = version.split(['.', '-', '+']);
    let mut next = || parts.next()?.parse::<u32>().ok();
    Some((next()?, next()?, next()?))
}

/// Whether a version may run: `Ok(newer_than_tested)`; older versions are refused.
pub fn check_typst_version(version: (u32, u32, u32)) -> Result<bool, TypstEvalError> {
    if version < MIN_TYPST_VERSION {
        return Err(TypstEvalError::UnsupportedVersion);
    }
    Ok(version > TESTED_TYPST_VERSION)
}

/// A path that can stand inside a quoted string of the sandbox profile and of the wrapper file.
fn safe_text(s: &str) -> bool {
    !s.chars().any(|c| c == '"' || c == '\\' || c.is_control())
}

/// The sandbox profile: everything is allowed except the network, writing outside `tmp` and
/// reading outside `root`, `tmp`, the `typst` binary and the system libraries. `root`, `tmp`
/// and `typst` are canonical paths.
pub fn sandbox_profile(root: &Path, tmp: &Path, typst: &Path) -> Result<String, TypstEvalError> {
    let quote = |p: &Path| -> Result<String, TypstEvalError> {
        let s = p
            .to_str()
            .filter(|s| safe_text(s))
            .ok_or(TypstEvalError::Input("path cannot be used in the sandbox"))?;
        Ok(format!("\"{s}\""))
    };
    let (root, tmp, typst) = (quote(root)?, quote(tmp)?, quote(typst)?);
    Ok(format!(
        "(version 1)\
(allow default)\
(deny network*)\
(deny file-write*)\
(allow file-write* (subpath {tmp}) (literal \"/dev/null\"))\
(deny file-read-data)\
(allow file-read-data (literal \"/\") (literal {typst}) (subpath {root}) (subpath {tmp}) \
(subpath \"/usr/lib\") (subpath \"/System\") (subpath \"/Library\") (subpath \"/dev\") \
(subpath \"/private/var/db\"))"
    ))
}

/// The arguments of `typst eval` (the wrapper comes on stdin). `root`, `packages` and `cache`
/// are canonical paths.
pub fn eval_arguments(root: &Path, packages: &Path, cache: &Path) -> Vec<OsString> {
    let expr = format!("query(<{TYPST_EVAL_LABEL}>).map(e => e.value)");
    let mut args: Vec<OsString> = ["eval", expr.as_str(), "--in", "-", "--root"]
        .map(OsString::from)
        .into();
    args.push(root.into());
    args.push("--package-path".into());
    args.push(packages.into());
    args.push("--package-cache-path".into());
    args.push(cache.into());
    for a in [
        "--ignore-system-fonts",
        "--format",
        "json",
        "--creation-timestamp",
        "0",
        "--diagnostic-format",
        "short",
    ] {
        args.push(a.into());
    }
    args
}

/// The wrapper document: it includes each file and returns its content in a `metadata` element
/// with the label. Paths are relative to the root (`/name.typ` is root-absolute in Typst).
pub fn wrapper_source(files: &[&str]) -> Result<String, TypstEvalError> {
    let mut out = String::new();
    for (i, f) in files.iter().enumerate() {
        if !safe_text(f) || f.starts_with('/') || f.split('/').any(|c| c.is_empty() || c == "..") {
            return Err(TypstEvalError::Input("file name cannot be included"));
        }
        out.push_str(&format!(
            "#let f{i} = include \"/{f}\"\n#metadata((kind: \"{TYPST_EVAL_FILE_KIND}\", index: {i}, body: f{i})) <{TYPST_EVAL_LABEL}>\n"
        ));
    }
    Ok(out)
}

/// A private temporary folder (mode 0700, empty at the start) that is removed at the end.
struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Result<Self, TypstEvalError> {
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let path = std::env::temp_dir().join(format!(
            "nifelheim-typst-{}-{nanos}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::DirBuilder::new().mode(0o700).create(&path)?;
        Ok(Self(path.canonicalize()?))
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Limits of a supervised process.
#[derive(Debug, Clone, Copy)]
pub struct Limits {
    pub timeout: Duration,
    pub max_output_bytes: usize,
    pub max_memory_bytes: u64,
}

/// Output of a supervised process.
#[derive(Debug)]
pub struct Captured {
    pub success: bool,
    pub stdout: Vec<u8>,
}

/// Reads at most `limit` bytes; sets `exceeded` and stops when there is more.
fn read_capped(mut from: impl Read, limit: usize, exceeded: &AtomicBool) -> Vec<u8> {
    let mut out = Vec::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        match from.read(&mut buf) {
            Ok(0) | Err(_) => return out,
            Ok(n) => {
                if out.len() + n > limit {
                    exceeded.store(true, Ordering::Relaxed);
                    return out;
                }
                out.extend_from_slice(&buf[..n]);
            }
        }
    }
}

fn kill_group(pid: u32) {
    // The group leader is the child (`process_group(0)`); `-pid` addresses the whole group.
    let _ = Command::new(KILL)
        .args(["-KILL", "--", &format!("-{pid}")])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

/// Runs `cmd` with `stdin`, an empty environment and the limits; kills its process group when a
/// limit is hit. The command is started as the leader of its own process group.
pub fn supervise(
    mut cmd: Command,
    stdin: &[u8],
    limits: &Limits,
) -> Result<Captured, TypstEvalError> {
    cmd.env_clear()
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0);
    let mut child = cmd.spawn()?;
    let pid = child.id();
    let exceeded = Arc::new(AtomicBool::new(false));
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let feeder = child.stdin.take().map(|mut pipe| {
        let data = stdin.to_vec();
        std::thread::spawn(move || {
            let _ = pipe.write_all(&data);
        })
    });
    let out_flag = Arc::clone(&exceeded);
    let max = limits.max_output_bytes;
    let reader = std::thread::spawn(move || {
        stdout
            .map(|s| read_capped(s, max, &out_flag))
            .unwrap_or_default()
    });
    let drain = std::thread::spawn(move || {
        // Never shown (it can hold manuscript text); read so the process cannot block on it.
        if let Some(mut s) = stderr {
            let _ = std::io::copy(&mut s, &mut std::io::sink());
        }
    });
    let started = Instant::now();
    let mut sys = System::new();
    let mut failure: Option<TypstEvalError> = None;
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break Some(status);
        }
        if started.elapsed() > limits.timeout {
            failure = Some(TypstEvalError::Timeout);
        } else if exceeded.load(Ordering::Relaxed) {
            failure = Some(TypstEvalError::OutputTooLarge);
        } else {
            let p = Pid::from_u32(pid);
            sys.refresh_processes_specifics(
                ProcessesToUpdate::Some(&[p]),
                true,
                ProcessRefreshKind::nothing().with_memory(),
            );
            if sys
                .process(p)
                .is_some_and(|p| p.memory() > limits.max_memory_bytes)
            {
                failure = Some(TypstEvalError::MemoryLimit);
            }
        }
        if failure.is_some() {
            kill_group(pid);
            let _ = child.kill();
            let _ = child.wait();
            break None;
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    if let Some(f) = feeder {
        let _ = f.join();
    }
    let stdout = reader.join().unwrap_or_default();
    let _ = drain.join();
    if let Some(f) = failure {
        return Err(f);
    }
    if exceeded.load(Ordering::Relaxed) {
        return Err(TypstEvalError::OutputTooLarge);
    }
    Ok(Captured {
        success: status.is_some_and(|s| s.success()),
        stdout,
    })
}

fn sandboxed(profile: &str, typst: &Path, args: &[OsString], cwd: &Path) -> Command {
    let mut cmd = Command::new(SANDBOX_EXEC);
    cmd.arg("-p")
        .arg(profile)
        .arg(typst)
        .args(args)
        .current_dir(cwd);
    cmd
}

/// Imports `files` by evaluating them with `typst eval` (see the module documentation). `root`
/// is the project root; every file must lie below it. `name` of a file is its path relative to
/// `root` (the label of the map).
pub fn import_evaluated(
    files: &[EvalFile<'_>],
    root: &Path,
    options: &EvalOptions,
) -> Result<EvaluatedImport, TypstEvalError> {
    let typst = availability(options)?;
    if files.is_empty() {
        return Err(TypstEvalError::Input("no files"));
    }
    let root = root
        .canonicalize()
        .ok()
        .filter(|r| r.is_dir())
        .ok_or(TypstEvalError::Input("root is not a folder"))?;
    let mut names = Vec::with_capacity(files.len());
    for f in files {
        let real = f
            .path
            .canonicalize()
            .map_err(|_| TypstEvalError::Input("file cannot be read"))?;
        let rel = real
            .strip_prefix(&root)
            .ok()
            .and_then(Path::to_str)
            .ok_or(TypstEvalError::Input("file is outside the root"))?;
        if rel != f.name {
            return Err(TypstEvalError::Input("file name does not match its path"));
        }
        names.push(rel.to_owned());
    }
    // Packages other than the function set are refused before anything runs.
    let mut versions: Vec<String> = Vec::new();
    for f in files {
        for v in typst_package_imports(f.bytes)? {
            if !versions.contains(&v) {
                versions.push(v);
            }
        }
    }
    let wrapper = wrapper_source(&names.iter().map(String::as_str).collect::<Vec<_>>())?;

    let tmp = TempDir::new()?;
    let packages = tmp.0.join("packages");
    let cache = tmp.0.join("cache");
    let work = tmp.0.join("work");
    for v in &versions {
        let dir = packages.join("local").join("nifelheim").join(v);
        std::fs::create_dir_all(&dir)?;
        std::fs::write(
            dir.join("typst.toml"),
            PACKAGE_TOML.replace(
                &format!("version = \"{PACKAGE_TOML_VERSION}\""),
                &format!("version = \"{v}\""),
            ),
        )?;
        std::fs::write(dir.join("nifelheim.typ"), PACKAGE_EVAL_SOURCE)?;
    }
    std::fs::create_dir_all(&packages)?;
    std::fs::create_dir_all(&cache)?;
    std::fs::create_dir_all(&work)?;
    let profile = sandbox_profile(&root, &tmp.0, &typst)?;
    let limits = Limits {
        timeout: options.timeout,
        max_output_bytes: options.max_output_bytes,
        max_memory_bytes: options.max_memory_bytes,
    };

    // Version first (also under the sandbox: `typst` is never started outside it).
    let probe = supervise(
        sandboxed(&profile, &typst, &[OsString::from("--version")], &work),
        b"",
        &Limits {
            max_output_bytes: 4096,
            ..limits
        },
    )?;
    let version = std::str::from_utf8(&probe.stdout)
        .ok()
        .filter(|_| probe.success)
        .and_then(|s| parse_typst_version(s).map(|v| (v, s.split_whitespace().nth(1))))
        .ok_or(TypstEvalError::UnsupportedVersion)?;
    let newer_than_tested = check_typst_version(version.0)?;
    let typst_version = version.1.unwrap_or_default().to_owned();

    let run = supervise(
        sandboxed(
            &profile,
            &typst,
            &eval_arguments(&root, &packages, &cache),
            &work,
        ),
        wrapper.as_bytes(),
        &limits,
    )?;
    if !run.success {
        return Err(TypstEvalError::Failed);
    }
    let sources: Vec<TypstSource<'_>> = files
        .iter()
        .map(|f| TypstSource {
            name: f.name,
            bytes: f.bytes,
        })
        .collect();
    let import = import_typst_evaluated(&sources, &run.stdout)?;
    Ok(EvaluatedImport {
        import,
        typst_version,
        newer_than_tested,
    })
}
