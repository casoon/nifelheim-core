# nifelheim-core

Project page and documentation: **https://casoon.github.io/nifelheim-core/**

Nifelheim Core is a complete, standalone, local production engine for speech, audiobooks, audio drama and video dubbing. It is driven by a command line (`nifelheim`), a local REST gateway and a local MCP server, all thin adapters over the same core and the same project and job ids. Models run in isolated worker processes. After the models are installed it works offline and sends no telemetry.

It targets macOS on Apple Silicon (MLX models). The core, the directing format and the worker protocol are separate from the model runtime, so other backends can be added (see [docs/worker-protocol.md](docs/worker-protocol.md)).

## What it does

- **Speech:** render text to WAV, MP3 or M4A with a catalog model, a built-in speaker, a cloned or a designed voice.
- **Audiobooks:** manuscript import (TXT, Markdown, EPUB, HTML, DOCX, Typst), directing in ONML, casting of roles to voices, resumable rendering with automatic quality checks, approval, loudness-normalized export (WAV master, chapter MP3s, M4B) and a time map for players.
- **Audio drama and dialog:** multi-role ONML documents or Markdown dialog scripts, mixed with per-line volume and per-role stems.
- **Video dubbing:** time-budgeted speech for a video from a script, retiming, MP4/WAV/SRT/VTT export.
- **Transcription:** local whisper.cpp transcription for quality checks and video import.

## Pillars

**ONML, an open directing format.** ONML 1.0 (Open Narration Markup Language) is a UTF-8 XML directing document: roles, chapters and scenes, spoken segments with style and parameters, pauses, emphasis and pronunciation. Namespace `urn:opennarration:onml:1`, extension `.onml`. The parser rejects DTDs, external entities and XInclude. Around it:

- a validator with stable error codes (`nifelheim onml validate`),
- a machine-readable schema (`nifelheim onml schema`) and a [JSON Schema for the time map](docs/schema/nifelheim-timemap-1.schema.json),
- SSML export with a loss report (`nifelheim onml ssml`),
- a [Typst package](packages/typst/nifelheim/1.0.0) so directions can live in the manuscript itself (`#say`, `#pause`, `#role`, ...), and a Typst importer ([docs/typst-import.md](docs/typst-import.md)),
- migration of the older NFML and OAML formats, which are only read (`nifelheim onml migrate`).

Reference: [docs/onml-reference.md](docs/onml-reference.md).

**A local MCP server.** `nifelheim serve --mcp-stdio` exposes the engine to any MCP client, locally and without network. Sixteen tools: `list_models`, `list_voices`, `generate_speech`, `transcribe_audio`, `validate_onml`, `analyze_manuscript`, `plan_audiobook`, `render_audiobook`, `get_production_status`, `get_locks`, `unlock_approved`, `relock_approved`, `render_video`, `check_audio_quality`, `get_job_status`, `get_job_assets`. Audio is never sent through the protocol, only job ids and relative paths. Parts a person has approved are locked against agents. Details: [docs/mcp-reference.md](docs/mcp-reference.md).

**Pluggable workers.** A worker is a separate process that speaks a small line-delimited JSON protocol on stdin/stdout. The MLX worker in [`workers/mlx-python`](workers/mlx-python) is the reference implementation; the protocol, its errors and how to write another worker are in [docs/worker-protocol.md](docs/worker-protocol.md).

## Requirements

- macOS on Apple Silicon (the model runtime is MLX). Nothing else is tested.
- For models: [`uv`](https://docs.astral.sh/uv/) and Python 3.13 for the worker (dependencies are locked in `workers/mlx-python/uv.lock`).
- To build from source: Rust 1.94 or newer.
- `ffmpeg` and `ffprobe` on `PATH` for MP3, M4A, M4B, FLAC and video.
- For transcription: a `whisper.cpp` binary and model (optional).

Details: [docs/installation.md](docs/installation.md).

## Install

```bash
curl --proto '=https' --tlsv1.2 -LsSf https://github.com/casoon/nifelheim-core/releases/latest/download/nifelheim-cli-installer.sh | sh
```

The installer checks the archive's SHA-256 and puts `nifelheim` into `~/.local/bin` (or `$XDG_BIN_HOME`), adding that directory to `PATH` if needed. `NIFELHEIM_CLI_UNMANAGED_INSTALL=<dir>` installs elsewhere without touching `PATH`. Release builds exist for macOS on Apple Silicon only.

The binary carries the model worker. On first use it writes it to `<data dir>/worker`; create its Python environment once:

```bash
nifelheim worker path                                # writes the worker, prints its directory
uv sync --locked --project "$(nifelheim worker path)"
nifelheim doctor                                     # uv, Python, worker, ffmpeg, whisper-cli, RAM, data directory, terms, models
nifelheim completions zsh > ~/.zfunc/_nifelheim      # also bash, fish, elvish, powershell
```

A new version replaces the written worker files and keeps the environment; `nifelheim doctor` says when `uv sync` is needed again.

### Build from source

```bash
cargo build --release --locked -p nifelheim-cli      # binary: <target dir>/release/nifelheim
cd workers/mlx-python && uv sync --locked            # worker environment
```

The worker project is looked up in this order: `NIFELHEIM_WORKER_DIR`, `<executable dir>/../share/nifelheim/worker`, `<data dir>/worker`, the source checkout (debug builds only). A release binary that finds none of the first two writes its embedded worker to `<data dir>/worker`; a worker project you placed there yourself is never overwritten. The data directory (database, models, voices, projects) defaults to `~/Library/Application Support/nifelheim`; change it with `--data-dir` or `NIFELHEIM_DATA_DIR`.

### Verify the download

Release files are built only by the release workflow of `casoon/nifelheim-core`, never on a developer machine. Check the hash and the signed build provenance:

```bash
shasum -a 256 -c nifelheim-cli-aarch64-apple-darwin.tar.gz.sha256
gh attestation verify nifelheim-cli-aarch64-apple-darwin.tar.gz --repo casoon/nifelheim-core
```

`sha256.sum` in the release lists the hashes of all files; the installer and the SBOM (`nifelheim-cli.cdx.xml`) carry the same attestation.

## Quickstart

Without any model:

```bash
nifelheim models list                      # catalog with install state
nifelheim onml validate book.onml          # exit 0 valid, 3 invalid
nifelheim onml ssml book.onml              # SSML on stdout, loss report on stderr
```

With a model (installs only on your explicit command; files are hash-checked):

```bash
nifelheim models install voxcpm2-8bit
nifelheim terms accept                     # terms of use, once per data directory
echo "Hello, world." | nifelheim speak --model voxcpm2-8bit --out hello.wav
```

A complete audiobook run that needs no model, using the mock engine, is in [examples/short-story](examples/short-story/README.md): validate, cast, render, approve, export M4B and time map.

## Which command?

| You have... | You want... | Use |
| --- | --- | --- |
| A piece of text | One audio file, one voice | `nifelheim speak` |
| A manuscript or an ONML book with several roles | A finished audiobook with chapters and M4B | `onml import`, `cast`, `audiobook render`, `audiobook export` |
| The same book, but it is long, spans several models or voices, or you approve and correct it in stages | Partial production: passes per model or role, progress per chapter, approval, locks, manuscript corrections | `production ...` (same project and ONML as `audiobook`) |
| A script of roles, lines and pauses (Markdown) | A dialog or audio drama, mixed with volumes and per-role files | `dialog ...` |
| A video and a script or transcript | The video with a speaker track in time, subtitles | `video ...` (`video dub`: one video, one text, one file) |
| An audio file | A transcript, SRT or VTT | `transcribe ...` |

Notes:

- An audio drama is an ONML book with several roles (use `audiobook` or `production`) or a dialog script (use `dialog`). `dialog onml` turns a dialog into an ONML document.
- `audiobook`, `production` and `dialog` work inside a project of the data directory and need a casting (`nifelheim cast`) that binds each role to a voice. `speak` needs no casting. Voices and exports need the current terms of use to be accepted (`nifelheim terms`).
- `--engine mock` selects the deterministic mock engine, which writes a tone instead of speech; it is for tests and examples. The default of several commands, `audiobook render` among them, is `mock`: pass `--engine worker` for real speech.
- Two working modes run through the tool: *Automatik* (proposals applied automatically, open questions collected in a review list) and *Bearbeiten* (explicit edits that automatic runs leave alone). See [docs/operating-modes.md](docs/operating-modes.md).

All commands: [docs/cli-reference.md](docs/cli-reference.md). REST (`nifelheim serve --rest`): [docs/rest-reference.md](docs/rest-reference.md).

## MCP client configuration

Claude Desktop, Cursor and other clients that read an `mcpServers` block start the server as a child process over stdio. Use the absolute path of your binary:

```json
{
  "mcpServers": {
    "nifelheim": {
      "command": "/absolute/path/to/nifelheim",
      "args": ["serve", "--mcp-stdio"]
    }
  }
}
```

Options go into `args`, for example `"--data-dir", "/path/to/data"`, `"--allow-root", "/path/to/manuscripts"` (directories the tools may read from besides the data directory) or `"--asr-model", "/path/to/whisper-model.bin"` for `transcribe_audio`. The process holds the data directory, so run only one per directory. The server has been tested with a hand-written JSON-RPC client (handshake and tool list), not yet with each MCP client.

## Models

| Model | Weights licence | Commercial use |
| --- | --- | --- |
| Qwen3-TTS 1.7B | Apache 2.0 | allowed |
| VoxCPM2 | Apache 2.0 | allowed |
| MOSS-TTS 1.5 | Apache 2.0 | allowed |
| Fish Audio Drama 3 | Fish Audio Community License | conditional |

[MODELS.md](MODELS.md) has the licence conditions, sources and a German word-error-rate comparison. `nifelheim models list` shows what the catalog offers and what is installed; installation and hash checks are in [docs/model-management.md](docs/model-management.md). Cloning an identifiable real voice requires consent or another legal basis ([NOTICE](NOTICE), section 5).

## Documentation

| Page | Content |
| --- | --- |
| [docs/README.md](docs/README.md) | Index |
| [docs/installation.md](docs/installation.md) | Requirements, building, worker, data directory |
| [docs/offline-operation.md](docs/offline-operation.md) | What runs offline, what needs a network, how to check |
| [docs/model-management.md](docs/model-management.md) | Catalog, installation, checksums, licence status |
| [docs/operating-modes.md](docs/operating-modes.md) | *Automatik* and *Bearbeiten* |
| [docs/onml-reference.md](docs/onml-reference.md) | ONML 1.0 reference |
| [docs/typst-import.md](docs/typst-import.md) | Typst manuscripts and the `nifelheim` function set |
| [docs/cli-reference.md](docs/cli-reference.md) | `nifelheim` commands |
| [docs/rest-reference.md](docs/rest-reference.md) | Local REST interface |
| [docs/mcp-reference.md](docs/mcp-reference.md) | Local MCP server |
| [docs/worker-protocol.md](docs/worker-protocol.md) | Engine-worker protocol, writing a worker |
| [docs/privacy-and-rights.md](docs/privacy-and-rights.md) | Privacy, voice rights, licence notes (not legal advice) |
| [docs/supply-chain.md](docs/supply-chain.md) | `cargo deny`/`audit`, SBOM, leak check, reproducibility |
| [examples/short-story](examples/short-story/README.md) | End-to-end example with the mock engine |

## Crates

| Crate | Purpose |
| --- | --- |
| `nifelheim-domain` | Pure domain types and rules, no I/O. |
| `nifelheim-onml` | ONML 1.0 parser, AST, writer, validator, machine-readable schema, SSML export. |
| `nifelheim-models` | Model manifests, registry, resumable hash-checked downloads, compatibility check. |
| `nifelheim-engine` | `Engine` trait, capability matrix, worker protocol, process control, deterministic `MockEngine`. |
| `nifelheim-audio` | Audio assets: WAV and FLAC storage, montage, loudness, export. |
| `nifelheim-project` | Portable project files, manuscript import, source map, text diff. |
| `nifelheim-store` | SQLite persistence with migrations and backup, job and asset repositories, project index. |
| `nifelheim-core` | Application services: projects, models, jobs, events, resources. CLI, REST and MCP are thin adapters. |
| `nifelheim-audiobook` | Casting, render plan, segment versions, approval state, export checks. |
| `nifelheim-quality` | Automatic checks on generated speech: signal checks, ASR comparison, repeat limit, listening ratings. |
| `nifelheim-transcribe` | Speech recognition contract, worker protocol, whisper.cpp adapter, test double. |
| `nifelheim-video` | Video timeline, time budget, retiming, speech tracks, subtitle sync, render plan. |
| `nifelheim-api` | Transport-neutral service and local REST gateway. |
| `nifelheim-mcp` | Local MCP server over the same service. |
| `nifelheim-bench` | Reproducible benchmark suites: real-time factor, load time, peak RAM, quality. |
| `nifelheim-acceptance` | Repeatable acceptance checks with real models, offline, with media checks. |
| `nifelheim-cli` (`apps/nifelheim-cli`) | The `nifelheim` command line. |

## Status

Pre-release. There is no stable API yet: crates, CLI, REST, MCP, file formats and the worker protocol can change. Listening quality and performance on real models are not generally measured; the documentation says where something was not checked with a real model.

## Development

```bash
cargo fmt --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

Contributions are welcome under the Apache-2.0 licence with a DCO sign-off (`git commit -s`); see [CONTRIBUTING.md](CONTRIBUTING.md).

## Licence

[Apache-2.0](LICENSE). Third-party components and models: [NOTICE](NOTICE) and [MODELS.md](MODELS.md).

## Nifelheim Studio

A separate desktop application, Nifelheim Studio, is built on this core.
