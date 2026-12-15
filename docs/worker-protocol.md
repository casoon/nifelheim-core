# Worker protocol

Models run in a separate worker process. The core (the `nifelheim-engine` crate) talks to it over a line-delimited JSON protocol on the worker's stdin and stdout. This page describes the **current protocol** (version 5) as implemented by the host in [`crates/nifelheim-engine/src/protocol.rs`](../crates/nifelheim-engine/src/protocol.rs) and `process.rs`, by the Python reference worker in [`workers/mlx-python`](../workers/mlx-python), and by the Rust worker loop `nifelheim_engine::serve`.

Status: the protocol is versioned and negotiated at the handshake (see [Versioning](#versioning)), and changes inside the supported range are additive only. Beyond that nothing here is a compatibility promise: the project is pre-release, and the protocol can still change before a first release. The authoritative source is the code; where this page and the code disagree, the code wins.

The protocol knows no audio payloads, no network and no model download. The host installs and hash-verifies model files; a worker only loads what the host points it to.

## Process and framing

- The host starts the worker as a child process (its own process group on Unix), with the data directory as working directory, stdin and stdout piped, stderr discarded. stderr is not part of the protocol.
- One message is one JSON object on one line, UTF-8, terminated by `\n`. Empty lines are ignored by the host. A line, without the newline, is at most 1 048 576 bytes (`MAX_LINE_BYTES`); longer lines are refused (the Python worker answers `line_too_long`; the host treats an oversized or non-UTF-8 line from the worker as a protocol violation).
- stdout carries only protocol lines. A worker must keep everything else (library output, progress bars) off stdout; the Python worker re-points file descriptor 1 to stderr before importing any model library.
- Every message has a `"type"` field. Requests from the host carry an integer `id` (unsigned, starting at 1, unique per request). Every reply to a request carries the same `id`.
- The host has one request in flight at a time. The exception is `cancel`, which it may send while a `generate` is running.
- Closing the worker's stdin means "exit". The host waits for a grace period (5 s by default) and then terminates the process group (`SIGTERM`, then `SIGKILL`).

## Handshake

The host sends `hello` first and waits for the worker's `hello` (30 s default timeout, 60 s in the CLI).

```json
{"type":"hello","protocol_version":5}
```

```json
{"type":"hello","protocol_version":5,"worker":"nifelheim-mlx-worker",
 "capabilities":{"entries":[{"model_id":"mlx-community/Qwen3-TTS-12Hz-1.7B-Base-8bit","variant":"base","capabilities":["tts","voice_cloning"]}]}}
```

- `protocol_version` in the answer is `min(host, worker)`. The host accepts an answer in `1..=5`; anything else fails with `protocol_version_mismatch`. A first line that is not a `hello` fails with `handshake_failed`.
- `worker` is a free name for diagnostics.
- `capabilities.entries[]` lists, per `model_id` (the manifest `source_repo`) and `variant` (`base`, `voice_design`, `custom_voice`), the capabilities the worker supports. The host uses this matrix to refuse unsupported requests early. Capability names: `tts`, `voice_cloning`, `voice_design`, `fixed_voice`, `style_prompt`, `voice_conversion`, `asr`, `streaming`. Which of these the core currently uses for synthesis is decided by the host, not by the worker announcing a name.

Any request other than `hello` and `cancel` before the handshake is answered with `hello_required` (Python worker).

## Requests and replies

### `load`

```json
{"type":"load","id":1,"model":{"id":"org/repo","variant":"base","revision":"<pinned revision>"},"model_dir":"models/org--repo/<revision>"}
```

`model_dir` (protocol 2 and up, optional) is a relative safe path below the worker's working directory that holds the files the host has verified against the manifest hashes. The worker loads from there, offline. Without it, the Python worker falls back to its local Hugging Face cache and never uses the network. A host sends `model_dir` only to a worker that answered with version 2 or higher.

Reply: `{"type":"result","id":1,"output":null}`. Loading an already loaded model succeeds.

`model.id` and `model.variant` must match a capability entry and `model.revision` the revision of the worker's manifest entry (`unknown_model`, `revision_mismatch`).

### `unload`

`{"type":"unload","id":2,"model":{...}}` → `{"type":"result","id":2,"output":null}`. The worker frees the model's memory.

### `generate`

```json
{"type":"generate","id":3,"request":{
  "job_id":"<uuid>",
  "model":{"id":"org/repo","variant":"base","revision":"<rev>"},
  "capability":"tts",
  "text":"Text to speak.",
  "voice":null,
  "reference_audio_path":"voices/<id>/refs/<ref>.wav",
  "reference_text":"Transcript of the reference.",
  "output_dir":"staging/<job>"}}
```

| Field | Version | Meaning |
| --- | --- | --- |
| `job_id` | 1 | UUID of the job. The output file is named after it. |
| `model` | 1 | The model to use; it must be loaded. |
| `capability` | 1 | `tts`, `voice_cloning` or `voice_design`. Must be in the model's capabilities. |
| `text` | 1 | Text to synthesize. Must not be blank. User content: do not log it. |
| `voice` | 1 | A library voice id as the host knows it. The reference worker ignores it; voices reach the worker as `reference_audio_path` and `reference_text`. |
| `reference_audio_path` | 3, optional | Cloning reference, a safe path relative to the working directory. |
| `reference_text` | 3, optional | Transcript of the reference. |
| `voice_design_prompt` | 3, optional | Free-text voice description for a voice design model. |
| `speaker` | 4, optional | Built-in speaker id of the model (manifest `fixed_voices`). Excludes the three version-3 fields (`speaker_conflict`). |
| `style` | 5, optional | ONML **standard** style id (for example `whispered`), only for a model with the `style_prompt` capability; the worker turns it into the model's inline cue. A work's own style names never reach the worker: the host resolves them through `extends` first. Unknown id: `invalid_style`; model without a cue form: `style_unsupported`. |
| `style_intensity` | 5, optional | Intensity of `style`, a number from 0 to 1 (ONML `intensity`). Only together with `style` (`invalid_style` otherwise); out of range or not a number: `invalid_intensity`. |
| `output_dir` | 1 | Safe path relative to the working directory the worker must write into. |

The host omits optional fields instead of sending `null` for the version-3 to version-5 fields. The three version-3 fields are separate on purpose: cloning, voice design and a style prompt are different capabilities and must never be answered with some other voice. A host sends them only to a worker that negotiated version 3 or higher (`speaker` version 4 or higher, `style` and `style_intensity` version 5 or higher); an older worker is never asked to guess.

While generating, the worker may send any number of progress lines:

```json
{"type":"progress","id":3,"progress":{"job_id":"<uuid>","completed":1,"total":4}}
```

The final reply is `result` with the audio location, never the audio itself:

```json
{"type":"result","id":3,"output":{"audio_path":"staging/<job>/<uuid>.wav","meta":{"sample_rate":24000,"channels":1,"duration_ms":2100}}}
```

`audio_path` is relative to the working directory and must lie strictly inside `output_dir`; otherwise the host fails the call with `output_outside_dir`. The reference worker writes mono 16-bit PCM WAV atomically (temporary file in the same directory, then rename). Other sample formats are not specified here.

The reference worker splits the text into sentence-sized chunks (at most 300 characters where possible), reports progress after each chunk and checks for `cancel` between chunks.

### `cancel`

`{"type":"cancel","id":4,"job_id":"<uuid>"}` has no reply of its own. The cancelled `generate` ends with `{"type":"error","id":3,"class":"cancelled","code":"cancelled"}`. Cancelling an unknown or finished job is a no-op. Because the host and the worker are separate processes, the Rust worker loop gives a `generate` a few milliseconds (5 ms) to be followed by a `cancel` before it starts.

### `health`

`{"type":"health","id":5}` → `{"type":"health","id":5,"report":{"ok":true,"loaded":[{"id":"org/repo","variant":"base","revision":"<rev>"}],"rss_mb":6400,"phys_footprint_bytes":...,"mlx_active_bytes":...,"mlx_peak_bytes":...}}`.

`ok` and `loaded` are required. The memory fields are optional, are added without a version bump and may be absent: `rss_mb` (peak resident memory in MiB, protocol 2 and up), `phys_footprint_bytes` (Darwin only), `mlx_active_bytes` and `mlx_peak_bytes` (MLX only). The host uses them for its resource display and benchmarks. Because requests are serialized, `health` waits for a running `generate`.

## Errors

```json
{"type":"error","id":3,"class":"invalid_input","code":"unknown_model"}
```

- `id` is the id of the failed request, or `null` for errors not tied to a request (a malformed line). The host accepts an error with `id: null` as the answer to the request in flight.
- `class` is one of `invalid_input`, `unsupported_capability`, `resource_exhausted`, `worker_failure`, `cancelled`. The host maps it onto the same classes the CLI, REST and MCP report; `resource_exhausted` and `worker_failure` count as retryable.
- `code` is a short machine-readable string of lowercase letters, digits and underscores, at most 64 characters. The host replaces anything else with `invalid_code`.
- Neither field may carry user text, file contents or paths. A worker classifies unexpected exceptions into a fixed code instead of passing their message on (the reference worker reports `worker_internal_error`, and `out_of_memory` for memory exhaustion).

Codes the reference worker uses today (a new worker may use its own codes): `malformed_message`, `line_too_long`, `hello_required`, `unknown_message_type`, `unknown_model`, `revision_mismatch`, `invalid_model_dir`, `model_dir_empty`, `model_not_cached`, `model_not_loaded`, `invalid_job_id`, `empty_text`, `invalid_output_dir`, `capability_not_supported`, `voice_reference_unsupported`, `reference_audio_unavailable`, `invalid_reference`, `invalid_reference_text`, `invalid_voice_design_prompt`, `voice_design_prompt_required`, `speaker_unsupported`, `speaker_conflict`, `invalid_speaker`, `style_unsupported`, `invalid_style`, `invalid_intensity`, `no_audio_produced`, `out_of_memory`, `worker_internal_error`.

Codes the host raises itself: `spawn_failed`, `handshake_timeout`, `handshake_failed`, `protocol_version_mismatch`, `protocol_violation` (a reply that does not belong to the request in flight, bad UTF-8, an oversized line), `worker_io_failed`, `worker_exited`, `model_dir_unsupported`, `output_outside_dir`, `kill_failed`.

## Paths

All paths in the protocol are **safe paths**: relative, forward slashes, no empty, `.` or `..` components, no component starting with `.` or `-`, components made of letters, digits, `_`, `-` and `.`, at most 1024 characters in total and 255 per component, no control characters. The worker resolves them below its working directory and must refuse symlink escapes; the reference worker does so and rejects anything else with `invalid_*` codes. A worker never receives absolute paths.

## Versioning

| Version | Adds |
| --- | --- |
| 1 | `hello`, `load`, `unload`, `generate`, `cancel`, `health`, `progress` |
| 2 | `model_dir` in `load`; `rss_mb` in `health` |
| 3 | `reference_audio_path`, `reference_text`, `voice_design_prompt` in `generate` |
| 4 | `speaker` in `generate` |
| 5 | `style`, `style_intensity` in `generate` |

The host announces its newest version, the worker answers with the lower of the two. Within the range changes are additive: new fields are optional, omitted when unset, and a reader ignores fields it does not know. A worker with a lower version must answer a request that needs a newer feature with an error (`unsupported_capability`), never with a default voice.

## Lifecycle

1. The host starts the worker and runs the handshake. A failed handshake kills the process.
2. The host loads a model (`load`), sends `generate` requests for it, and unloads it (`unload`) to free memory before loading another one. The host decides which models are loaded when; the worker does not unload on its own.
3. The host may send `health` at any time between requests.
4. The host closes stdin to end the worker. The worker answers requests it has already received and exits. A worker that does not exit in time is terminated.
5. If the worker dies mid-request, the host fails the request with `worker_exited` or `protocol_violation`. The host does not restart a worker transparently; a job can be resumed, and confirmed segments are kept.

## Writing your own worker

A worker is any program that follows the sections above. A minimal worker needs:

1. Read lines from stdin, write lines to stdout, flush after each line. Keep stdout clean.
2. Answer `hello` with your version (at most 5) and your capability matrix. Only list model ids, variants and capabilities you can actually serve; they must match the `source_repo` and `variant` of the catalog manifests the host knows (see [model-management.md](model-management.md)).
3. Implement `load` (and `unload`) for those models. Load from `model_dir` when it is given, offline.
4. Implement `generate` for `capability: "tts"`: synthesize, write a WAV into `output_dir` as `<job_id>.wav`, report `audio_path` and `meta`. Send `progress` lines if you can; they are optional.
5. Answer `health` with at least `{"ok":true,"loaded":[...]}`.
6. Reject everything you do not support with an `error` of a fixed class and code. Do not include user text.
7. Honor `cancel` between work units if your model allows it; otherwise finish and reply normally.
8. Exit when stdin closes.

A smoke test needs no host:

```sh
printf '%s\n' '{"type":"hello","protocol_version":5}' '{"type":"health","id":1}' | ./my-worker
```

Rust workers can skip the framing: `nifelheim_engine::serve` runs the protocol loop for any type that implements the `Engine` trait ([`crates/nifelheim-engine/src/engine.rs`](../crates/nifelheim-engine/src/engine.rs)); `crates/nifelheim-engine/src/bin/mock_worker.rs` is a complete example, and `run_contract_suite` checks an engine against the contract.

### How the CLI finds and starts a worker

The CLI currently starts one fixed command: `uv run --offline --frozen --project <worker-dir> python -m nifelheim_worker`, with the data directory as working directory. The worker directory is the first of these that contains a `pyproject.toml`: `NIFELHEIM_WORKER_DIR`, `<exe>/../share/nifelheim/worker`, `<data-dir>/worker`, the source checkout (debug builds only) (see `nifelheim doctor` for what was found). A release binary writes its embedded worker to `<data-dir>/worker` when the first two are absent.

So a non-MLX worker can be used today in two ways:

- as a Python project that provides the module `nifelheim_worker` (an entry point `python -m nifelheim_worker` that speaks this protocol), placed in one of those directories or pointed to by `NIFELHEIM_WORKER_DIR`; or
- by embedding the core as a library and constructing `ProcessEngine` with a `WorkerConfig` that names your program and arguments.

Selecting an arbitrary worker command from the CLI or a configuration file is not implemented. The model catalog is likewise fixed to the manifests the core knows (`NIFELHEIM_MANIFEST_DIR` replaces the manifest directory, which is how the tests and the [examples](../examples/short-story/README.md) use a fake model); adding a model for a new backend means adding a manifest and a worker that serves it.
