//! The MLX worker project (`workers/mlx-python`), embedded in the binary. A release binary
//! installed on its own writes it to `<data dir>/worker`, where the worker search finds it, so
//! the installer has to ship nothing but the binary. The Python environment is still created
//! by `uv sync` (see `nifelheim doctor`).

use std::{fs, io, path::Path};

/// Marker file in a worker directory written by this module; holds the digest of the files.
/// A directory without it belongs to the user and is never touched.
const MARKER: &str = ".nifelheim-embedded";

macro_rules! worker_file {
    ($path:literal) => {
        (
            $path,
            include_str!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../workers/mlx-python/",
                $path
            )),
        )
    };
}

/// Every file the worker needs at run time, relative to the worker directory, including the
/// licence texts of the model code it carries. A test checks the list against
/// `workers/mlx-python/src`.
const FILES: &[(&str, &str)] = &[
    worker_file!(".python-version"),
    worker_file!("pyproject.toml"),
    worker_file!("uv.lock"),
    worker_file!("src/nifelheim_worker/__init__.py"),
    worker_file!("src/nifelheim_worker/__main__.py"),
    worker_file!("src/nifelheim_worker/backend.py"),
    worker_file!("src/nifelheim_worker/cosyvoice.py"),
    worker_file!("src/nifelheim_worker/cosyvoice3/__init__.py"),
    worker_file!("src/nifelheim_worker/cosyvoice3/config.py"),
    worker_file!("src/nifelheim_worker/cosyvoice3/convolution.py"),
    worker_file!("src/nifelheim_worker/cosyvoice3/dit.py"),
    worker_file!("src/nifelheim_worker/cosyvoice3/flow.py"),
    worker_file!("src/nifelheim_worker/cosyvoice3/hifigan.py"),
    worker_file!("src/nifelheim_worker/cosyvoice3/licenses/chatterbox.txt"),
    worker_file!("src/nifelheim_worker/cosyvoice3/licenses/cosyvoice.txt"),
    worker_file!("src/nifelheim_worker/cosyvoice3/licenses/mlx-audio-plus.txt"),
    worker_file!("src/nifelheim_worker/cosyvoice3/licenses/s3tokenizer.txt"),
    worker_file!("src/nifelheim_worker/cosyvoice3/llm.py"),
    worker_file!("src/nifelheim_worker/cosyvoice3/mel.py"),
    worker_file!("src/nifelheim_worker/cosyvoice3/model.py"),
    worker_file!("src/nifelheim_worker/cosyvoice3/s3tokenizer/__init__.py"),
    worker_file!("src/nifelheim_worker/cosyvoice3/s3tokenizer/model.py"),
    worker_file!("src/nifelheim_worker/cosyvoice3/s3tokenizer/model_v2.py"),
    worker_file!("src/nifelheim_worker/cosyvoice3/s3tokenizer/model_v3.py"),
    worker_file!("src/nifelheim_worker/cosyvoice3/s3tokenizer/utils.py"),
    worker_file!("src/nifelheim_worker/cosyvoice3/speaker_encoder.py"),
    worker_file!("src/nifelheim_worker/cosyvoice3/xvector.py"),
    worker_file!("src/nifelheim_worker/drama3.py"),
    worker_file!("src/nifelheim_worker/errors.py"),
    worker_file!("src/nifelheim_worker/manifests.py"),
    worker_file!("src/nifelheim_worker/ming3.py"),
    worker_file!("src/nifelheim_worker/paths.py"),
    worker_file!("src/nifelheim_worker/worker.py"),
];

fn digest() -> String {
    let mut all = Vec::new();
    for (name, content) in FILES {
        all.extend_from_slice(name.as_bytes());
        all.push(0);
        all.extend_from_slice(content.as_bytes());
        all.push(0);
    }
    nifelheim_project::sha256_hex(&all)
}

/// Writes the embedded worker to `dir` when `dir` holds no worker project or an embedded copy
/// of another version (the Python environment `.venv` is kept). Returns `false`, and writes
/// nothing, when `dir` holds a worker project of the user's own.
pub fn ensure(dir: &Path) -> io::Result<bool> {
    let digest = digest();
    if dir.join("pyproject.toml").is_file() {
        match fs::read_to_string(dir.join(MARKER)) {
            Ok(found) if found.trim() == digest => return Ok(true),
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(e) => return Err(e),
        }
        // An earlier embedded copy: replace the sources, so removed modules do not linger.
        match fs::remove_dir_all(dir.join("src")) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
            _ => {}
        }
    }
    for (name, content) in FILES {
        let target = dir.join(name);
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)?;
        }
        write(&target, content.as_bytes())?;
    }
    // Last, so an interrupted write is completed on the next run.
    write(&dir.join(MARKER), format!("{digest}\n").as_bytes())?;
    Ok(true)
}

fn write(target: &Path, bytes: &[u8]) -> io::Result<()> {
    nifelheim_project::write_atomic(target, bytes).map_err(io::Error::other)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_list_covers_every_worker_file() {
        fn walk(dir: &Path, base: &Path, out: &mut Vec<String>) {
            for entry in fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                let name = path.file_name().unwrap().to_string_lossy().into_owned();
                if path.is_dir() {
                    if name != "__pycache__" {
                        walk(&path, base, out);
                    }
                } else if !name.starts_with('.') {
                    let rel = path.strip_prefix(base).unwrap().to_string_lossy();
                    out.push(rel.replace('\\', "/"));
                }
            }
        }
        let base = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../workers/mlx-python");
        let mut on_disk = Vec::new();
        walk(&base.join("src/nifelheim_worker"), &base, &mut on_disk);
        on_disk.sort();
        let mut listed: Vec<String> = FILES
            .iter()
            .map(|(n, _)| (*n).to_owned())
            .filter(|n| n.starts_with("src/"))
            .collect();
        listed.sort();
        assert_eq!(listed, on_disk);
    }

    #[test]
    fn writes_once_refreshes_an_old_copy_and_leaves_a_user_project_alone() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("worker");

        assert!(ensure(&dir).unwrap());
        assert!(dir.join("pyproject.toml").is_file());
        assert!(dir.join("src/nifelheim_worker/worker.py").is_file());
        assert_eq!(
            fs::read_to_string(dir.join(MARKER)).unwrap().trim(),
            digest()
        );
        assert!(ensure(&dir).unwrap());

        // An embedded copy of another version: sources replaced, environment kept.
        fs::write(dir.join(MARKER), "old\n").unwrap();
        fs::write(dir.join("src/nifelheim_worker/gone.py"), "").unwrap();
        fs::create_dir_all(dir.join(".venv")).unwrap();
        assert!(ensure(&dir).unwrap());
        assert!(!dir.join("src/nifelheim_worker/gone.py").exists());
        assert!(dir.join("src/nifelheim_worker/worker.py").is_file());
        assert!(dir.join(".venv").is_dir());

        // A worker project of the user's own (no marker) is not touched.
        let own = root.path().join("own");
        fs::create_dir_all(&own).unwrap();
        fs::write(own.join("pyproject.toml"), "mine").unwrap();
        assert!(!ensure(&own).unwrap());
        assert_eq!(
            fs::read_to_string(own.join("pyproject.toml")).unwrap(),
            "mine"
        );
        assert!(!own.join(MARKER).exists());
    }
}
