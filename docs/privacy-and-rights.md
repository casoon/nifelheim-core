# Privacy and rights notes

This page describes what the software does and marks open legal questions. It is not legal advice and makes no statement about the legal admissibility of a particular audiobook, voice or video.

## Privacy (backed by code and tests)

- No account and no telemetry. With local models there is no external generation service: network traffic occurs only for an explicitly requested model download ([offline-operation.md](offline-operation.md)).
- Manuscripts do not leave the device, except the segments rendered with a remote model (for example `gemini-3.8-flash-tts`): their text, direction and voice description go to that service under its terms ([MODELS.md](../MODELS.md#remote-models)). An external translation engine (`DUB-05`) runs only with a consent that covers exactly the named engine, the languages, and the segment and character counts; without it, it is not called. There is no AI-conversion opt-in yet.
- Standard logs and events contain IDs, states and technical figures, no text and no audio (`crates/nifelheim-core/tests/safety.rs`: `logs_and_events_contain_no_user_text`). Check findings carry codes and offsets, never manuscript text.
- Reference voices, projects and logs are kept apart in the data directory. A profile can be deleted together with all its references and representations; projects stay untouched.
- Imports, paths and worker parameters are validated (path traversal, symlinks, control characters, sizes); the XML parser rejects DTDs, entities and XInclude; EPUB archives are checked against traversal, zip bombs and encryption.
- REST and MCP are off unless started; when running, they listen on loopback only and require a token.

## Voice rights

- Terms of use (ADR 0024): a person accepts the terms once (`nifelheim terms show|accept|status`, text in `docs/terms/`, draft, to be reviewed by a lawyer). The acceptance is recorded with version, SHA-256 of the text, time (UTC), program version and actor in the append-only log `terms.jsonl` in the data directory. Without acceptance of the current text version, the core, CLI, REST, MCP and user interface do not create a voice, clone or use one, and export nothing (error `terms_not_accepted`); an agent cannot accept (`terms_requires_human`). If the text changes, a new acceptance is needed.
- Each voice keeps a single checkbox ("I have the rights or the consent"; `nifelheim voices consent <id> --confirm`). A profile without this checkbox is blocked for production. The block sits in the core before every worker call and applies to the CLI, REST, MCP and the user interface; a revocation also blocks jobs that were already created (error `voice_blocked_<reason>`). The person concerned, the origin and the authorisation are only optional notes; older profiles keep them.
- After the rights gate, `create_tts_job` checks that the model has the required capability (clone profile: `voice_cloning`, design profile: `voice_design`). Otherwise the core refuses before any worker starts (error class `UnsupportedCapability`, code `unsupported_capability`).
- Fixed voices (built-in speakers of a model, ADR 0020) have no consent, no reference and no profile: no reference data is created and nothing leaves the machine. The voice library's rights gate does not apply; the model check (licence, `commercial_status`) remains. Instead of the checkbox, the manifest records the origin per speaker (`provenance`); `unknown` blocks in commercial mode. The origin of the speakers of the built-in CustomVoice model is not documented and is set to `unknown`.
- The software does not check whether acceptance and checkbox hold up legally. Usage rights to text, voice and audio remain the producer's responsibility; labelling obligations and platform rules may apply.
- The upstream notice of VoxCPM prohibits voice cloning for impersonation, fraud or disinformation. It appears in the README, not in the licence; its legal effect is unknown.

## Licences

- This repository: Apache-2.0 ([LICENSE](../LICENSE), [NOTICE](../NOTICE)). The rights holder is named in the NOTICE. Whether and under which licence the Studio app, the brand and the distribution appear is open and rests with the rights holder.
- Dependencies: Rust crates and Python packages are listed in [NOTICE](../NOTICE) and [supply-chain.md](supply-chain.md); the licence list is generated, the full texts and a legal assessment are outstanding. Weak copyleft (MPL-2.0) is present in the Python dependencies (`certifi`, `tqdm`); `LGPL-2.1-or-later` appears only as an alternative of an `OR` licence (`r-efi`).
- Models: the licence status per revision is in the manifest (`license`, `commercial_status`) and in the catalogue. The information comes from the model cards and is provisional. Open: full LICENSE texts of the model repositories (the HF repositories ship no LICENSE file), licence and origin of the training data, tokenizer per checkpoint, transitive dependencies of mlx-audio.
- FFmpeg: not shipped, used from the `PATH`. The configuration (GPL/LGPL, `--enable-nonfree`) and codec licences (MP3, AAC) of a bundled FFmpeg would need separate review; that has not happened.

## Open decisions and reviews (not done)

1. Trademark and name review, licence model of the app, form of distribution (internal, open source, commercial).
2. Legal review of the model licence matrix per checkpoint, port and tokenizer, and of the FFmpeg and codec configuration (`PRO-05`, `SEC-05`).
3. Legal review of the terms of use (ADR 0024): liability, validity, AI labelling obligation.
4. Assessment of the training-data and voice rights of the models, including the origin of the fixed speakers (`provenance` in the manifest, currently `unknown`).
