# Offline operation

After a model is installed, speech synthesis, preview, quality checks and export run without a network. There is no account and no telemetry.

Remote models (manifest field `remote`, for example `gemini-3.8-flash-tts`) are the exception by design: they run at an external service, so every segment rendered with them is sent there over the network. They are used only when a job names them; see [MODELS.md](../MODELS.md#remote-models).

## What needs the network

Only downloading a model, and only on explicit command:

- `nifelheim models install <id>` downloads from the source named in the manifest (default `https://huggingface.co`) and checks every file against the SHA-256 sums of the manifest.
- A production that needs a missing model waits in the state `awaiting_model`; the other passes keep running. A model is fetched only with `--allow-download` on each call or with the standing permission `nifelheim production download-permission on` (off by default, set per source in `settings.json`).
- The gateway (REST/MCP) never downloads a model.

## Importing models offline

`nifelheim models import-hf-cache` takes over a model that is already downloaded from the local Hugging Face cache (pinned revision, SHA-256 checked, no network access).

## How the worker is kept offline

The model worker and the transcription worker start with `HF_HUB_OFFLINE=1`. The environment variable switches the library to offline mode; it is not an operating-system network block.

## Evidence in the code

- `crates/nifelheim-acceptance` (`nifelheim-acceptance export`, `import`, `video`) runs workflows under `sandbox-exec` without network access and checks the results with `ffprobe`.
- `apps/nifelheim-cli/tests/cli.rs` (`offline_use_makes_no_network_requests`, `speak_with_an_uninstalled_model_fails_without_downloading`, `import_hf_cache_takes_over_verified_files_without_network`): a trap server that must see zero requests during offline commands.
- `crates/nifelheim-core/tests/production.rs` and `apps/nifelheim-cli/tests/production.rs`: without consent there is no network traffic when models are fetched later.

A network check on a fresh M4 with a signed installer (`SEC-01`, `AT-01`) is still outstanding.
