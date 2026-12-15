# MCP reference (local)

The server uses the official Rust SDK `rmcp` 3.13.0 and the same transport-neutral service as REST and the CLI; rights checks, error classes (`InvalidInput`, `UnsupportedCapability`, `ResourceExhausted`, `WorkerFailure`, `Cancelled`) and codes are identical.

## Start

```bash
nifelheim serve --mcp-stdio                 # stdio, stdout carries only the protocol
nifelheim serve --rest --mcp-http           # additionally under /mcp of the REST listener (same guard, same token)
```

stdio is a local child process without network. Over HTTP, loopback, `Host` check, bearer token and the shared request limit (429 `ResourceExhausted`, `Retry-After`) apply as in the [REST reference](rest-reference.md).

## Tools (sixteen)

Every tool has an input schema and an output schema (`structuredContent`). Errors arrive as a tool result with `isError` and class and code as in REST. Audio is never embedded, only returned as a job ID and a relative path.

| Tool | Purpose | read-only |
| --- | --- | --- |
| `list_models` | Catalogue with installation state, licence status, fit and built-in speakers (`fixed_voices`) | yes |
| `list_voices` | Voice profiles with rights state | yes |
| `generate_speech` | Synthesise text with a model and optionally a voice (`voice`) or built-in speaker (`fixed_voice`, values from `list_models`); waits for the job; a job of its own, touches no audiobook part and therefore no lock (ADR 0021) | no |
| `transcribe_audio` | Transcribe an audio file (WAV, MP3, FLAC, Ogg) under an allowed root locally; no upload over MCP, path only | no |
| `validate_onml` | Validate ONML 1.0 (inline or path); findings are a result | yes |
| `analyze_manuscript` | Import a manuscript, report structure and hashes (no text) | no |
| `plan_audiobook` | Render plan from ONML and casting, blocking findings; synthesises nothing | yes |
| `render_audiobook` | Render an audiobook project (resumable, with quality check); runs within the call, reports progress | no |
| `get_production_status` | Production state 0 to 100 % per work, chapter, role, model, pass; read only | yes |
| `get_locks` | Lock state per part, chapter and work (`locked`, `unlocked`, `open`); only IDs, states and counts | yes |
| `unlock_approved` | Lift the lock of approved parts (`scope`, `reason`); a separate, explicit step | no |
| `relock_approved` | Set the lock again (`scope`) as long as the part is unchanged | no |
| `render_video` | Generate and mix the voice track of a video project; runs within the call, reports progress | no |
| `check_audio_quality` | Measure a WAV: duration, peak, loudness, silence, clipping | yes |
| `get_job_status` | State and progress of a job (same ID as CLI and REST) | yes |
| `get_job_assets` | A job and its confirmed assets (`path` relative to the project, `sha256`, `size_bytes`), sorted by path; never audio | yes |

### Approved parts are locked

Every MCP client is an agent (name `mcp:<clientInfo.name>` from the handshake, never from an argument). An approved part is locked for it:

- `render_audiobook` skips locked parts and names them in `skipped_locked`; `allow_replace` or `rerender` with a locked part fails with `approved_locked`. There is no parameter that bypasses the lock and no MCP tool for approving: approval, the listening verdict "Approve" and the adoption of approved manuscript parts remain reserved for humans (`approve_requires_human`, `adopt_requires_human`).
- Error shape (class `InvalidInput`): `{"class": "InvalidInput", "code": "approved_locked", "message", "parts": [...at most 20 IDs], "count": n, "hint": "unlock_approved"}`. `hint` is a fixed code, not a sentence; it never contains text.
- `unlock_approved` `{project_id, onml|onml_path, scope, reason}`: `scope` is `segment:<id>`, `chapter:<id>`, `pass:<id>` or `all` (no default), `reason` is required, at most 200 characters. Before the lock is lifted, a snapshot of the text state is taken (`audiobook/history/<id>/`), and the log `audiobook/audit.jsonl` is written first; if either fails, everything stays locked. Response: `unlocked`, `already`, `open`, `unknown`, `count`, `snapshot`.
- Limit: at most 20 unlocks per client per hour (a human changes the number with `nifelheim production unlock-limit`), `all` once per hour and project, otherwise `ResourceExhausted` `unlock_rate_limited`.
- `relock_approved` sets the lock again for parts that are unchanged since the unlock; changed ones appear in `changed` and need a new approval by a human.

`analyze_manuscript` imports `txt`, `md` and `epub` (REST DTO, importer and tool description agree).

### Progress (`notifications/progress`)

If the call carries a `progressToken` in `_meta`, the server sends `notifications/progress` while the tool runs; without a token nothing is sent. Messages arrive in order and before the result, `progress` rises strictly, and they contain only counters, never text or paths:

| Tool | `progress` | `total` | Rhythm |
| --- | --- | --- | --- |
| `generate_speech` | finished segments plus the share of the running one | segments | per engine step |
| `render_audiobook` | finished spoken parts | planned spoken parts | per model batch, not per part (the core reports only after a batch) |
| `render_video` | lines synthesised so far | absent (unknown in advance; reused lines do not count) | per line |

All other tools are short or read-only and report no progress; `get_job_status` queries the state of a job.

Limits (open): tested only with a custom JSON-RPC client, not with Claude Desktop or Claude Code; approval and running a production are not available over MCP (running only for unapproved or unlocked parts).
