# Model management

Models are versioned separately from projects and are interchangeable. The catalogue consists of manifests (`crates/nifelheim-models/manifests/*.json`) with source, pinned revision, files with size and SHA-256, licence information, capabilities, languages and peak RAM.

## Built-in entries

| ID | Source | Revision |
| --- | --- | --- |
| `voxcpm2-8bit` | `mlx-community/VoxCPM2-8bit` | `d52725898a0675703f7f9ddc5a4d1a3cdbb99032` |
| `voxcpm2-bf16` | `mlx-community/VoxCPM2-bf16` | `a7fb80d9056983135a54ca3f71fcc5a637ccddf5` |
| `qwen3-tts-1.7b-base-8bit` | `mlx-community/Qwen3-TTS-12Hz-1.7B-Base-8bit` | `e7dd0585652209fa0d7783659aad4e8a324de11c` |
| `qwen3-tts-1.7b-base-bf16` | `mlx-community/Qwen3-TTS-12Hz-1.7B-Base-bf16` | `a6eb4f68e4b056f1215157bb696209bc82a6db48` |
| `qwen3-tts-1.7b-customvoice-bf16` | `mlx-community/Qwen3-TTS-12Hz-1.7B-CustomVoice-bf16` | `52f4770fd9726457eae3d3b6aa92047a25a10776` |
| `fish-audio-drama-3-4bit` | `mlx-community/fish-audio-drama-3-4bit` | `2b0c8028998533972e77359cce56b8bf1c5d6d4a` |
| `fun-cosyvoice3-0.5b-fp16` | `mlx-community/Fun-CosyVoice3-0.5B-2512-fp16`, component `mlx-community/S3TokenizerV3` | `18ccb7fbd7246e8cd3420d02f5dd28595cc0fcd9`, `b143914b3e912278104824da706edc9c2d317c4e` |
| `whisper-large-v3-turbo` | `ggerganov/whisper.cpp` (file `ggml-large-v3-turbo.bin`) | `5359861c739e955e79d9a303bcbc70fb988958b1` |

The first five and `fun-cosyvoice3-0.5b-fp16` carry the licence Apache-2.0 according to the model card (for CosyVoice the card of the base model `FunAudioLLM/Fun-CosyVoice3-0.5B-2512`); the information is provisional and not a legal review. `fish-audio-drama-3-4bit` has the commercial status `conditional` (Fish Audio Community License 1.0, conditions in `license.notice` and in [MODELS.md](../MODELS.md)). `whisper-large-v3-turbo` is a speech recognizer (capability `asr`, licence MIT) for the transcript comparison; it runs with the system `whisper-cli`, not in the worker. Whether a model runs on this machine depends on the currently available memory (`nifelheim models list`, `nifelheim resources`).

## Commands

```bash
nifelheim models list                     # catalogue, installation state, fit with the available RAM
nifelheim models install <id>             # download, check against the manifest hashes
nifelheim models verify <id>              # hash all files again
nifelheim models remove <id>              # delete installed files (projects stay)
nifelheim models import-hf-cache [<id>]   # take over from the local HF cache, no network
nifelheim models voices <id>              # built-in speakers of the model (fixed voices)
```

## Components

Some models need files from a second repository, for example a speech tokenizer published on its own. The manifest lists them in the optional field `components`; each component has its own pinned revision, SHA-256 per file and licence, and its files land under `mount/` inside the model directory. `install`, `import-hf-cache` and `verify` treat them like the model's own files.

```json
"components": [
  {
    "mount": "speech_tokenizer",
    "source_repo": "mlx-community/S3TokenizerV3",
    "revision": "b143914b3e912278104824da706edc9c2d317c4e",
    "files": [{ "path": "model.safetensors", "size_bytes": 968059321, "sha256": "ee05…" }],
    "license": { "spdx": "Apache-2.0", "notice": "…" }
  }
]
```

A mount may not overlap the model's own files, and no file may sit where another needs a directory.

Downloads are resumable. At startup the cache checks the manifest and the file inventory against a local, atomically written record; installing, importing and `verify` check SHA-256 in full. A single manipulated byte leads to `checksum_mismatch` (exit 6), without audio and without a path in the error message.

## Style prompt

A model with the capability `style_prompt` (`fish-audio-drama-3-4bit`, `fun-cosyvoice3-0.5b-fp16`) takes delivery direction in its own form: Fish Audio Drama 3 as an inline cue at the start of the text, Fun-CosyVoice 3 as an English instruction in its prompt (`You are a helpful assistant. <instruction><|endofprompt|>`; the text itself stays unchanged). The worker maps every ONML standard style to that form; an intensity up to 0.35 asks for an understated, from 0.75 for a pronounced delivery. For such a model the audiobook render sends the ONML *standard* style of a segment and its intensity to the worker (`style`, `style_intensity`, [worker protocol](worker-protocol.md) version 5): a work's own style is resolved through its `extends` chain first, a style without a standard base sends nothing. Style and intensity count as supported for the model in the direction matrix, and the cue is part of the segment fingerprint, so a take rendered without it is rendered again. Models without the capability get neither field.

Fun-CosyVoice 3 speaks only with a cloned voice: a reference recording and its transcript are required (`reference_audio_unavailable`, `reference_text_required` otherwise). Without a style the worker clones zero-shot: the model continues the reference recording (transcript and speech) and keeps its delivery. With a style it clones by instruction: the reference supplies only the voice, the instruction sets tempo, pitch and energy. Measured on one German reference, the instructed mode changes the delivery clearly (for example 134 against 171 words per minute for `neutral` and `friendly`) at a slightly lower speaker similarity; the zero-shot mode with an instruction barely changed it.

## Fixed voices

Models of the variant `custom_voice` speak with speakers built into the model (ADR 0020). The manifest lists them in the optional field `fixed_voices`; a model has the capability `fixed_voice` exactly when the list is not empty (otherwise the manifest is invalid).

```json
"capabilities": ["tts", "fixed_voice"],
"fixed_voices": [
  { "id": "serena", "display_name": "Serena", "languages": ["de"], "default": true, "provenance": "unknown" }
]
```

- `id`: speaker name the worker expects (`[a-z0-9_-]{1,32}`, unique per model). `default: true` on at most one entry; `gender` is optional. `languages` are confirmed languages of the model, not a quality judgement.
- `provenance` (required): `vendor_synthetic`, `vendor_licensed` or `unknown`. `unknown` blocks in commercial mode (`fixed_voice_blocked_provenance`), otherwise it only produces a log entry. The origin has to be documented per speaker and cannot be determined from the model files; it is `unknown` for all speakers of the built-in CustomVoice model.
- The nine speakers of `qwen3-tts-1.7b-customvoice-bf16` come from `talker_config.spk_id` in the `config.json` of the pinned revision: `serena` (default), `vivian`, `uncle_fu`, `ryan`, `aiden`, `ono_anna`, `sohee`, `eric`, `dylan`. A test compares the list with that file when it is in the local HF cache. According to `config.json`, `eric` and `dylan` are dialect speakers (Sichuan, Beijing).
- Selection in a job: `nifelheim speak --fixed-voice <id>`, REST/MCP `fixed_voice`; without it `default` applies, and the job freezes the choice. There is no silent switch to another speaker: unknown speaker `fixed_voice_unknown`, model without speakers `unsupported_capability`, no `default` and no choice `fixed_voice_required`, together with `voice` `voice_conflict`.
- The worker reads the list from the same manifests and checks it a second time (`invalid_speaker`). Protocol v4 carries the speaker in the field `speaker`; an older worker rejects it with `speaker_unsupported`.

## Model per role

`casting.json` (version 2 and later) can set a model and a preset per role. Capability, style and rights checks run per role against its model; a model change makes only the segments of that role stale (`nifelheim cast options --role-model`).

## Custom models

Further models are added as manifests; `NIFELHEIM_MANIFEST_DIR` replaces the built-in catalogue with all `*.json` manifests of a directory (meant for tests and advanced users). Before adding an entry, check the licence per checkpoint, port and tokenizer; this is a manual, non-automated step.
