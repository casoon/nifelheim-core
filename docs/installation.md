# Installation

Release builds exist for macOS on Apple Silicon. Install the CLI with:

```bash
curl --proto '=https' --tlsv1.2 -LsSf https://github.com/casoon/nifelheim-core/releases/latest/download/nifelheim-cli-installer.sh | sh
```

The installer checks the archive's SHA-256 and installs `nifelheim` to `~/.local/bin` (or `$XDG_BIN_HOME`), adding the directory to `PATH` if it is missing. `NIFELHEIM_CLI_UNMANAGED_INSTALL=<dir>` installs to another directory and leaves `PATH` alone. How to verify a download by hand is in the README (section "Verify the download"). The Studio app (Nifelheim Studio) lives in its own, private repository.

## Requirements

- macOS on Apple Silicon (target platform M4; nothing has been measured yet on a 16 GB device).
- To build from source: Rust toolchain, edition 2024, `rust-version` 1.94 (see `Cargo.toml`).
- For the model worker: [`uv`](https://docs.astral.sh/uv/) and Python 3.13 (`workers/mlx-python/pyproject.toml`: `>=3.13,<3.14`); the dependencies are pinned in `workers/mlx-python/uv.lock` (mlx-audio 0.6.10).
- For MP3, M4A, M4B and FLAC export and for video: `ffmpeg` and `ffprobe` on the `PATH`. They are not shipped; their configuration and codec licences have not been reviewed (see [privacy-and-rights.md](privacy-and-rights.md)).
- For transcription: a `whisper.cpp` program (`whisper-cli`, option `--asr-binary`) and a model (`--asr-model` or `NIFELHEIM_WHISPER_MODEL`). Without them, transcription reports `model_missing`.

## Building from source

```bash
cargo build --release --locked -p nifelheim-cli      # binary: <target>/release/nifelheim
cd workers/mlx-python && uv sync --locked          # worker environment from uv.lock
```

## Model worker

The worker is started with `uv run --project <worker directory> python -m nifelheim_worker`. The directory is looked up in this order: `NIFELHEIM_WORKER_DIR`, `<executable dir>/../share/nifelheim/worker`, `<data dir>/worker`, the source checkout (debug builds only). `nifelheim worker path` shows which one is used; `nifelheim doctor` checks the whole installation.

A release binary carries the worker project (`pyproject.toml`, `uv.lock`, the Python sources). When neither `NIFELHEIM_WORKER_DIR` is set nor a worker lies next to the executable, it writes that project to `<data dir>/worker` together with a marker file `.nifelheim-embedded`. A later version replaces the files and keeps the Python environment `.venv`; a directory without the marker is your own and is never touched. The environment is created once, with network access:

```bash
uv sync --locked --project "$(nifelheim worker path)"
```

After that the worker runs offline. When an update changes the dependencies, `nifelheim doctor` reports the failed import and the same `uv sync` command.

## Data directory

Default `~/Library/Application Support/nifelheim`, overridable with `--data-dir` or `NIFELHEIM_DATA_DIR`. It holds the database, the model cache, the voice library, projects and `settings.json`. It is held by exactly one process (exclusive lock); other `nifelheim` processes reach a running service through its gateway (`nifelheim serve`).

## First run

```bash
nifelheim models list
```

Without an installed model, `speak` rejects every job (exit 6, `model file missing`), even with `--engine mock`: startup checks the model files regardless of the engine. Install a model (see [model-management.md](model-management.md)), then:

```bash
echo "Hello world." | nifelheim speak --model voxcpm2-8bit --out probe.wav
```

`--engine mock` starts no worker and writes a test tone instead of speech; it is meant for tests and function checks.

## Checking

```bash
cargo fmt --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

Integration tests that need a real model or macOS frameworks are marked `#[ignore]` and run only on request.
