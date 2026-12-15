//! `nifelheim doctor`, `completions` and `worker path` end to end. The tools doctor looks for
//! are stand-in scripts in a scratch `PATH`, so the result does not depend on the machine.

use std::{
    os::unix::fs::PermissionsExt,
    path::Path,
    process::{Command, Output},
};

use serde_json::Value;

fn nifelheim(path: &Path, data: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_nifelheim"))
        .env("PATH", path)
        .env_remove("NIFELHEIM_WORKER_DIR")
        .arg("--json")
        .arg("--data-dir")
        .arg(data)
        .args(args)
        .output()
        .unwrap()
}

fn stub(dir: &Path, name: &str, body: &str) {
    let file = dir.join(name);
    std::fs::write(&file, format!("#!/bin/sh\n{body}\n")).unwrap();
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755)).unwrap();
}

fn check<'a>(doc: &'a Value, id: &str) -> &'a Value {
    doc["checks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["id"] == id)
        .unwrap_or_else(|| panic!("no check {id}"))
}

#[test]
fn missing_tools_fail_with_a_fix_and_exit_1() {
    let bin = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let out = nifelheim(bin.path(), data.path(), &["doctor"]);
    assert_eq!(out.status.code(), Some(1));
    let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(doc["ok"], false);
    let uv = check(&doc, "uv");
    assert_eq!(uv["status"], "fail");
    assert!(uv["fix"].as_str().unwrap().contains("brew install uv"));
    assert_eq!(check(&doc, "ffmpeg")["status"], "warn");
    assert_eq!(check(&doc, "terms")["status"], "warn");
    let err: Value = serde_json::from_slice(&out.stderr).unwrap();
    assert_eq!(err["error"]["code"], "doctor_failed");
}

#[test]
fn warnings_alone_do_not_fail() {
    let bin = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let worker = tempfile::tempdir().unwrap();
    std::fs::write(worker.path().join("pyproject.toml"), "").unwrap();
    stub(
        bin.path(),
        "uv",
        r#"case "$1" in
  --version) echo "uv 0.0.0 (stub)" ;;
  python) echo /stub/python3.13 ;;
  run) echo 3.13 ;;
esac"#,
    );
    let out = Command::new(env!("CARGO_BIN_EXE_nifelheim"))
        .env("PATH", bin.path())
        .env("NIFELHEIM_WORKER_DIR", worker.path())
        .args(["--json", "--data-dir"])
        .arg(data.path())
        .arg("doctor")
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
    let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(doc["ok"], true);
    assert_eq!(doc["summary"]["fail"], 0);
    assert_eq!(check(&doc, "uv")["status"], "ok");
    assert_eq!(check(&doc, "python")["status"], "ok");
    assert_eq!(check(&doc, "worker_dir")["status"], "ok");
    assert_eq!(check(&doc, "worker_env")["status"], "ok");
    assert_eq!(check(&doc, "ffprobe")["status"], "warn");
    assert_eq!(check(&doc, "models")["status"], "warn");
    assert_eq!(check(&doc, "gateway")["status"], "ok");
}

#[test]
fn a_wrong_worker_dir_lists_where_it_looked() {
    let bin = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_nifelheim"))
        .env("PATH", bin.path())
        .env("NIFELHEIM_WORKER_DIR", data.path().join("nowhere"))
        .args(["--json", "--data-dir"])
        .arg(data.path())
        .args(["worker", "path"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    let err: Value = serde_json::from_slice(&out.stderr).unwrap();
    assert_eq!(err["error"]["code"], "worker_not_found");
    assert!(
        err["error"]["message"]
            .as_str()
            .unwrap()
            .contains("nowhere")
    );
}

#[test]
fn worker_path_prints_the_directory_and_source() {
    let bin = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let worker = tempfile::tempdir().unwrap();
    std::fs::write(worker.path().join("pyproject.toml"), "").unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_nifelheim"))
        .env("PATH", bin.path())
        .env("NIFELHEIM_WORKER_DIR", worker.path())
        .args(["--json", "--data-dir"])
        .arg(data.path())
        .args(["worker", "path"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
    let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(doc["source"], "environment");
}

#[test]
fn completions_are_printed_for_every_shell() {
    let bin = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    for (shell, marker) in [
        ("bash", "_nifelheim"),
        ("zsh", "#compdef nifelheim"),
        ("fish", "complete -c nifelheim"),
        ("elvish", "nifelheim"),
        ("powershell", "Register-ArgumentCompleter"),
    ] {
        let out = nifelheim(bin.path(), data.path(), &["completions", shell]);
        assert_eq!(out.status.code(), Some(0), "{shell}");
        let text = String::from_utf8(out.stdout).unwrap();
        assert!(text.contains(marker), "{shell}");
        assert!(text.contains("doctor"), "{shell}");
    }
    let out = nifelheim(bin.path(), data.path(), &["completions", "tcsh"]);
    assert_eq!(out.status.code(), Some(2));
}
