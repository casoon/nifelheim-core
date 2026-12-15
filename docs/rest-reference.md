# REST reference (local)

The interface is a thin adapter over `nifelheim-core`; it has no logic and no database of its own. The same operations and errors apply to the CLI and MCP.

## Operation and protection

```bash
nifelheim serve --rest [--bind 127.0.0.1:7878] [--token-file FILE] [--allow-root DIR] [--engine worker|mock] [--rate-limit N] [--rate-burst N]
nifelheim serve --rotate-token [--token-file FILE]
```

- Off by default; without `--rest` nothing binds. It binds to loopback only (`127.0.0.0/8`, `::1`); other addresses are rejected before the core is opened. The service holds the exclusive lock of the data directory; further `nifelheim jobs ...` calls find it through `gateway.json`.
- Every request carries `Authorization: Bearer <token>`. The token (32 random bytes, hex) is stored in `gateway.token` in the data directory (mode 0600), compared in constant time and never logged.
- Before any handler, the following are checked: peer address (loopback only), `Host` (protection against DNS rebinding), token, and then the request limit.
- **Token rotation.** `nifelheim serve --rotate-token` replaces the token in the token file with a new one (atomically, mode 0600) and exits; it needs neither the core nor the data directory lock and never prints the token. There is one token without expiry. A running server reads the token only at start (no hot reload): the old token stays valid there until restart, and every server started afterwards and every client that rereads the file knows only the new one.
- **Request limit.** One token bucket per process applies to REST and MCP over HTTP together (`/v1/health` excepted; requests without a valid token consume nothing): `--rate-limit` (environment `NIFELHEIM_RATE_LIMIT`, default 20 requests/s, `0` disables the limit) and `--rate-burst` (`NIFELHEIM_RATE_BURST`, default 40). Above it the service answers 429, error class `ResourceExhausted`, code `rate_limited` and `Retry-After` (whole seconds, at least 1). An SSE stream counts as one request.
- Files are passed as an ID or a path, never as Base64. Paths must lie under the data directory or an `--allow-root`; `..`, control characters, symlinks out of the roots and oversize files are rejected without repeating the path.
- Rights: `voices/clone` and `voices/design` create blocked profiles. Only a human documents consent (CLI/Studio), never the interface.

## Errors and states

Error document: `{"schema_version":"v1","error":{"class","code","message","job_id"?,"parts"?,"count"?,"hint"?}}`. Only `approved_locked` carries `parts`, `count` and `hint` (locked parts as IDs, at most 20; `hint: "unlock_approved"`).

| `class` | HTTP |
| --- | --- |
| `InvalidInput` | 400 (404 `not_found`, 409 `approved_locked`, 403 `approve_requires_human` and `adopt_requires_human`, 413 `payload_too_large`, 422 on hash or size mismatch of model files) |
| `UnsupportedCapability` | 501 |
| `ResourceExhausted` | 429 |
| `WorkerFailure` | 500 (503 `locked`) |
| `Cancelled` | 409 |

401 `unauthorized` (token missing or wrong), 403 `forbidden` (host or peer not local). Job states: `queued`, `running`, `paused`, `cancelling`, `cancelled`, `failed` (with `retryable`), `completed`. All documents carry `schema_version: "v1"`.

## Endpoints

| Method, path | Purpose |
| --- | --- |
| `GET /v1/health` | Liveness |
| `GET /v1/models` | Catalogue with installation state, licence status, fit; per model `fixed_voices` (built-in speakers, only if present) |
| `GET /v1/voices` | Voice profiles with rights state (`production_ready`, `block`) |
| `POST /v1/voices/clone` | `{name, path}`: create a profile from a WAV reference (blocked until consent) |
| `POST /v1/voices/design` | `{name, description, preset?}` (`tutorial`, `sachbuch`, `erzaehlung`) |
| `GET/POST /v1/projects` | List projects / create `{name}` |
| `POST /v1/audio/speech` | OpenAI subset: `{model, input, voice?, fixed_voice?, response_format?: "wav", speed?: 1.0, project_id?, async?}`; response is WAV with `X-Nifelheim-Job-Id` and `X-Nifelheim-Voice` (`profile:<id>` or `fixed:<id>`, only when a voice was chosen), with `async: true` a 202 with the job. Voice rights and terms of use as for any voice use; an audiobook part cannot be named with it, approved parts stay untouched (ADR 0021). `nifelheim speak` uses this route while a gateway is running (WAV only) |
| `POST /v1/audio/transcriptions` | Two forms. JSON `{path, language?}`: a file under an allowed root. Or OpenAI-compatible `multipart/form-data` with `file` (required, exactly once), `model?`, `language?`, `response_format?` (`json` only); any other field gives 400 `invalid_field`. In both cases the response is `{schema_version, language, text, segments[]}`. See below |
| `POST /v1/audio/quality` | `{path, expected_chars?}`: level, peak, silence, clipping, duration |
| `POST /v1/onml/validate` | `{onml}` or `{path}`: findings are a result (`valid: false`), not an error |
| `POST /v1/manuscripts/analyze` | `{format?: txt|md|epub, text?|path?}`: structure and hashes, no manuscript text in the response |
| `POST /v1/audiobooks/plan` | ONML + casting: chapters, segments, cache IDs, blocking findings; synthesises nothing |
| `POST /v1/audiobooks/render` | `{project_id, onml|onml_path, quality_check, max_attempts?, allow_replace[], rerender[]}`; runs within the call |
| `POST /v1/audiobooks/production` | Production state (read only): progress, part states, export block |
| `POST /v1/audiobooks/locks` | `{project_id, onml|onml_path}`: lock state per part, chapter and work (read only; POST because the document is in the body) |
| `POST /v1/audiobooks/locks/unlock` | `{project_id, onml|onml_path, scope, reason}`: lift the lock of approved parts; keys as for MCP `unlock_approved` |
| `POST /v1/audiobooks/locks/relock` | `{project_id, onml|onml_path, scope}`: set the lock again as long as the part is unchanged |
| `POST /v1/video/dub` | `{dir, track, model, script?, speaker?}`: voice track of a video project; runs within the call |
| `GET/POST /v1/jobs` | List / `{kind: "tts", model, input, voice?, fixed_voice?, project_id?}` |
| `GET/DELETE /v1/jobs/{id}` | Status / cancel (deletes no project) |
| `GET /v1/jobs/{id}/assets` | The job and its confirmed assets `{path, sha256, size_bytes}` (paths relative to the project, sorted by path; never audio) |
| `GET /v1/jobs/{id}/audio` | Audio of a completed job |
| `POST /v1/jobs/{id}/pause`, `.../resume` | Pause, resume |
| `GET /v1/jobs/{id}/events`, `GET /v1/events` | SSE progress per job or for all jobs |

Multipart transcription: `file` is streamed into a private directory (`staging/uploads` in the data directory, mode 0700) and deleted after the request, also on every error; leftovers of a crashed process are cleaned up by the next upload after one hour. The file name given by the client is never used (no path, no traversal); only the content determines the format (WAV, FLAC, Ogg, MP3), anything else gives 400 `audio_unsupported`. Hard limits: at most 100 MiB per file (413 `payload_too_large`; the route has its own body limit for this, all other routes stay at 16 MiB), at most 8 fields, text fields at most 256 bytes, WAV at most 2 hours (read from the header, 400 `audio_too_long`; for the compressed formats only the size limits). A wrong or missing Content-Type, missing or truncated multipart boundaries and damaged forms give 400 `invalid_request`. Without a configured recogniser the service answers 501 `asr_not_configured` before a byte is stored. `model` is checked only for characters and length (at most 128 characters from `A-Za-z0-9._-:/`); the local recogniser configured at start always answers, the value only serves compatibility with OpenAI clients. `response_format` other than `json` (`text`, `srt`, `verbose_json`, `vtt`) is 501 `unsupported_response_format`. The calls count against the request limit like all others.

Lock (ADR 0021): every REST client counts as an agent. `POST /v1/audiobooks/render` skips approved parts (`skipped_locked` in the response); `allow_replace` or `rerender` with a locked part gives `409` `approved_locked`. There is no route for approving. Unlocking and relocking are routes of their own, with a mandatory reason, snapshot, log and an hourly limit (`429` `unlock_rate_limited`).

Voice assignment (ADR 0020): `fixed_voice` names a built-in speaker of the model and excludes `voice` (`400`, `voice_conflict`). A bare `voice` is resolved in this order: library ID, profile; prefix `fixed:` (`fixed:serena`), speaker; name of a speaker of the requested model, case-insensitive, speaker; otherwise `400` `invalid_input`. OpenAI names such as `alloy` are never mapped to a voice: that is deliberate (ADR 0020), not an open point; the selection is `fixed_voice`, and there is no alias table. Without `voice` and `fixed_voice`, the default speaker of the model speaks (`default` in the manifest), if it has speakers. The job object carries `voice` (`profile:<id>` or `fixed:<id>`).

Known limits (open): `POST /v1/jobs` knows only TTS; audiobook and video runs are not store jobs with pause and SSE; no export and no approval command (humans only, ADR 0021); no token expiry, no per-client limit (per process only).

The exact fields per DTO are in `crates/nifelheim-api/src/dto.rs`; contracts are tested in `crates/nifelheim-api/tests/contract.rs` and `security.rs`.
