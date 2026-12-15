## What and why

<!-- What changes, and why. Link the issue if there is one. -->

## Checklist

- [ ] Every commit is signed off (`git commit -s`, see CONTRIBUTING.md)
- [ ] `cargo fmt --check`
- [ ] `cargo clippy --workspace --all-targets -- -D warnings`
- [ ] `cargo test --workspace`
- [ ] `cargo deny --locked check` (if dependencies changed)
- [ ] Worker changes: `uv run ruff check` and `uv run pytest` in `workers/mlx-python`
- [ ] Generated pages regenerated (`scripts/gen-cli-reference.py`, `scripts/gen-onml-reference.py`) if the CLI or the ONML schema changed
- [ ] `CHANGELOG.md` entry under `[Unreleased]` for user-facing changes
- [ ] No private data, voices, clips, local paths or tokens (`python3 scripts/check-leaks.py --no-history`)
