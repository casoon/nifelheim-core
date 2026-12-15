# Supply chain, evidence and release gate

All commands run locally in the repository root. Status of the findings: 2026-12-15. This page covers `nifelheim-core` only.

## Tools

| Purpose | Call | Output |
| --- | --- | --- |
| Licences, sources, bans, advisories | `cargo deny --locked check` (configuration `deny.toml`) | console |
| Known vulnerabilities | `cargo audit` | console |
| SBOM (CycloneDX 1.x, JSON) | `scripts/sbom.sh` | `dist/sbom/nifelheim-cli.cdx.json` and `.sha256` |
| Third-party licence list | `scripts/third-party.py` | `dist/third-party-licenses.md` |
| Leak check (working tree and history) | `scripts/check-leaks.py` | console, exit 1 on findings |
| Reproducible build | `scripts/repro-build.sh` | console, exit 1 on mismatch |

`dist/` is ignored. A release includes the SBOM, the licence list, NOTICE and the output of `cargo deny`/`cargo audit`. Continuous integration runs `cargo deny` and the leak check on every push and pull request (`.github/workflows/ci.yml`).

## Advisories

`cargo deny --locked check` (advisories, licences, bans, sources) and `cargo audit` report no vulnerability. Re-checked on 2026-12-12 against an advisory database of 1641 entries: `cargo deny --locked check` passes all four checks; `cargo audit` (342 packages) reports 9 allowed warnings (`heapless` 0.8.0, `unsound`, known, expiry 2027-06-30). Re-checked on 2026-12-15 against 1650 entries: `cargo deny --locked check` passes all four checks (only `duplicate` warnings); `cargo audit` (347 packages; new since then: `clap_complete` 4.6.12, MIT OR Apache-2.0, for shell completions) reports the same 9 allowed warnings. The 54 PyPI packages of `workers/mlx-python/uv.lock` were queried against OSV (`api.osv.dev`, querybatch): no finding.

| Advisory | Measure |
| --- | --- |
| RUSTSEC-2026-0194, -0195 | `quick-xml` 0.38.4 to 0.42.0 (`nifelheim-onml`, `nifelheim-project`). Events now yield `str` instead of bytes; `decode()` is gone, attribute values go through `normalized_value`. Regression tests: a start tag with 100,000 or 200,000 attributes and 50,000 namespace declarations stays fast and is rejected within bounds. The parser uses `Reader`, not `NsReader` (-0195 affects `NsReader`). |
| RUSTSEC-2026-0459 | `sqlx` 0.8.6 to 0.9.1 (requires Rust 1.94, the workspace `rust-version` was raised accordingly), `libsqlite3-sys` 0.30.1 to 0.40.0 (bundled SQLite 3.54 or newer). `sqlx::raw_sql` and dynamic `PRAGMA user_version` now need `AssertSqlSafe` (embedded migrations, loop counter). Store tests and migrations pass. |
| RUSTSEC-2026-0574 to -0582 (`unsound`, `heapless` 0.8.0) | Not fixable: `flacenc` 0.5.1 is the latest version and requires `heapless` 0.8. `flacenc` uses only `heapless::Vec` (`new`, `push`, `from_slice`) with `f64` and integer elements; `Deque`, `IndexMap`, `SortedLinkedList`, `Spsc`, the driver stack and `HistoryBuf` do not occur, `Vec::IntoIter` is not used, and a `Drop` of numbers cannot panic. Ignored in `deny.toml` per ID with a reason (`unsound = "all"` so that new findings stay visible), expiry 2027-06-30 or as soon as `flacenc` uses `heapless` >= 0.9.4. `cargo audit` keeps showing them as warnings. |

### Dependencies added since `bb31cb5` (core lockfile, 22 external packages)

`sha2` is not new (in the lockfile since the audio checksum, 0.10.9; 0.11.3 additionally as a transitive dependency). New is `typst-syntax` (ADR 0019, `nifelheim-project`, pinned exactly `=0.15.1`) with its tree. All licences pass `cargo deny` (allowlist ok), no source other than crates.io.

| Crate | Version | Licence | Build script / proc macro | Maintenance (crates.io) | Assessment |
| --- | --- | --- | --- | --- | --- |
| `typst-syntax` | 0.15.1 | Apache-2.0 | no | Typst project, last release 2026-07-17, 5.7 M downloads | needed (parser, ADR 0019); 11 normal dependencies, no evaluator, no file access |
| `typst-timing` | 0.15.1 | Apache-2.0 | no | as above | instrumentation, pulled in |
| `typst-utils` | 0.15.1 | Apache-2.0 | `build.rs` | as above | pulls `rayon`, `portable-atomic`, `siphasher`, `thin-vec`; `build.rs` not reviewed for content, only one build script in the new tree |
| `ecow` | 0.2.6 | MIT OR Apache-2.0 | no | Typst project; current 0.3.1, `typst-syntax` requires 0.2 | ok, lag due to upstream |
| `rayon` / `rayon-core` | 1.12.0 / 1.13.0 | MIT OR Apache-2.0 | `rayon-core`: `build.rs` | very widespread (740 M downloads) | ok; cannot be disabled, thread pool unused in the importer |
| `crossbeam-deque` / `-epoch` | 0.8.8 / 0.9.21 | MIT OR Apache-2.0 | `build.rs` (feature detection) | maintained, update 2026-09 | ok, standard building block |
| `libm` | 0.2.16 | MIT | `build.rs` | rust-lang/compiler-builtins | ok |
| `toml` 0.8.23, `toml_edit` 0.22.27, `toml_write`, `toml_datetime` 0.6.11, `serde_spanned` 0.6.9, `winnow` 0.7.15 | | MIT OR Apache-2.0 (winnow MIT) | no | toml-rs, active (toml 1.2.3 current); old lines only because of `typst-syntax` | ok; manifests (`typst_syntax::package`) are not read by the importer |
| `semver` | 1.0.28 | MIT OR Apache-2.0 | no | dtolnay | ok |
| `siphasher`, `thin-vec` | 1.0.5, 0.2.21 | MIT OR Apache-2.0 | no | siphasher active (2026-12-10), thin-vec Mozilla | ok |
| `unicode-script`, `unicode-segmentation` | 0.5.9, 1.14.0 | MIT OR Apache-2.0 | no | unicode-rs, active | ok |
| `unicode-math-class`, `unscanny` | 0.1.0 | MIT OR Apache-2.0 | no | Typst project, small crates, last release 2023 and 2022 | ok, small and stable; maintenance depends on the Typst project |

Growth: 342 instead of 320 packages in the core lockfile (22 external, plus the renamed workspace crates). New proc macros: none (`serde_derive`, `syn`, `proc-macro2` were already there). New `build.rs`: `typst-utils`, `rayon-core`, `crossbeam-deque`, `crossbeam-epoch`, `libm`. Assessment: the risk hangs on `typst-syntax` and its maintainers (Typst GmbH and community); mitigated by exact pinning, byte and walker limits in the importer, and `cargo deny` on every update.

## SBOM and NOTICE

`scripts/sbom.sh` writes a CycloneDX SBOM of the CLI (251 components) with sanitised paths. Serial number and timestamp are random; the hash in `nifelheim-cli.cdx.sha256` is computed over the normalised content and was identical in two runs. The SBOM covers Rust only; for the Python worker, `scripts/third-party.py` lists the packages from `uv.lock` (a CycloneDX SBOM for it is outstanding). The CLI tree has 254 external Rust packages for Apple Silicon, including `multer` 3.1.0 (MIT). [NOTICE](../NOTICE) lists the third-party components, the model revisions and the tokenizers; the full licence texts and the legal review are outstanding.

## Leak check (release gate before push or export)

`scripts/check-leaks.py` scans the working tree (tracked and non-ignored files) and all reachable commits (all refs: added lines, file names, blob sizes, commit identities) for local user paths, home directory names, e-mail addresses, private media and texts (extensions such as `wav`, `mp3`, `m4b`, `epub`, `typ`, `pdf`), private names (passed with `--term` or `NIFELHEIM_LEAK_TERMS`), blobs over 1 MiB and token patterns. Exceptions are listed with a reason in `scripts/check-leaks.allow`. The script rewrites nothing. A negative control in a throwaway repository (path, e-mail, token, WAV, large blob, deleted later) was detected. `--no-history` limits the scan to the working tree; CI uses it, because the public repository starts without prior history. For the public release, `scripts/fresh-export.sh <target directory>` creates a fresh repository with a single initial commit from the working tree (no prior history, no remote, no push) and runs this leak gate in it.

The check proves only what its patterns capture; it is no substitute for reading the files.

## Lockfiles and reproducibility

| Lockfile | State |
| --- | --- |
| `Cargo.lock` | present, `cargo metadata --locked` ok |
| `workers/mlx-python/uv.lock` | present, `uv lock --check` ok (55 packages, hashes) |

`scripts/repro-build.sh` builds `nifelheim` twice in fresh target directories (`--release --locked`, paths unified via `--remap-path-prefix`): both binaries had the same SHA-256 (`d197c9019027801d334269dbcf79a0c445c17d93a54c59117f392f1591e89071`, rustc 1.100.0, about 100 s). This applies only to that machine and toolchain; a second machine is unchecked.

## Release provenance

Release binaries are built only by `.github/workflows/release.yml` from a `v*` tag, together with a `SHA256SUMS` file and a signed build provenance attestation (see the README, section "Verify the download").
