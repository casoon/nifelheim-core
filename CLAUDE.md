# nifelheim-core · Working instructions

Public repository. Code and user documentation only; product planning lives elsewhere.

- New crates only after an issue that sets out responsibility boundary, allowed dependencies and test concept.
- Never commit private data, reference voices, measurement clips or local paths. No app or UI dependencies.
- Names: crates `nifelheim-*`, ONML 1.0, namespace `urn:opennarration:onml:1`.
- Language: English for code, help texts and documentation.
- Gates before finishing: `cargo fmt --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`, worker `uv run ruff check` and `uv run pytest`, `scripts/check-leaks.py`. Regenerate `docs/cli-reference.md` and `docs/onml-reference.md` with `scripts/gen-*.py` when help or schema change.
- User-facing changes get an entry under `## [Unreleased]` in `CHANGELOG.md` (Keep a Changelog).
- Keep `MODELS.md` (approved models, licence conditions, WER comparison) current: update it for new models, licence changes and new leaderboard versions, with date and source.
