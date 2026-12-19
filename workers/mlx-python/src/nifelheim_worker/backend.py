"""MLX backend: loads models from local files only (never the network), never with remote code."""

from __future__ import annotations

import gc
import os
from pathlib import Path
from typing import Any

from . import cosyvoice, drama3, ming3
from .errors import WORKER_FAILURE, WorkerError
from .manifests import ModelEntry

# Models that take a delivery direction (ONML standard style plus intensity) and turn it into
# their own form: `source_repo` -> (text, style, intensity) -> (text, extra generate options).
# Drama 3 puts a cue into the text, CosyVoice 3 an instruction into its prompt, Ming-3.0 an
# `instruct` option.
STYLE_BACKENDS = {
    drama3.SOURCE_REPO: lambda text, style, intensity: (
        drama3.apply_style(text, style, intensity),
        {},
    ),
    cosyvoice.SOURCE_REPO: cosyvoice.apply_style,
    ming3.SOURCE_REPO: ming3.apply_style,
}
# Generate options a model always needs: `source_repo` -> options (voice options override them).
BASE_OPTIONS = {ming3.SOURCE_REPO: ming3.BASE_OPTIONS}
# Models that refuse a reference recording without its transcript.
REFERENCE_TEXT_REQUIRED = frozenset({drama3.SOURCE_REPO, cosyvoice.SOURCE_REPO})
# Models that speak only with a cloned voice (no default voice of their own).
REFERENCE_AUDIO_REQUIRED = frozenset({cosyvoice.SOURCE_REPO})


def load_mlx_model(entry: ModelEntry, model_dir: Path | None = None) -> Any:
    """Load `entry` offline: from `model_dir` (installed and verified by the host) if given,
    otherwise at its pinned revision from the local HF cache."""
    os.environ["HF_HUB_OFFLINE"] = "1"
    from mlx_audio.tts.utils import load_model

    if model_dir is not None:
        if not (model_dir / "config.json").is_file():
            raise WorkerError(WORKER_FAILURE, "model_dir_empty")
        if entry.source_repo == cosyvoice.SOURCE_REPO:
            return cosyvoice.load(model_dir)
        return load_model(model_dir, trust_remote_code=False)

    path = _cached_snapshot(entry.source_repo, entry.revision)
    if entry.source_repo == cosyvoice.SOURCE_REPO:
        mounts = {c.mount: _cached_snapshot(c.source_repo, c.revision) for c in entry.components}
        if cosyvoice.TOKENIZER_COMPONENT not in mounts:
            raise WorkerError(WORKER_FAILURE, "model_not_cached")
        return cosyvoice.load(path, mounts[cosyvoice.TOKENIZER_COMPONENT])
    return load_model(path, trust_remote_code=False)


def _cached_snapshot(repo: str, revision: str) -> Path:
    from huggingface_hub import snapshot_download
    from huggingface_hub.errors import LocalEntryNotFoundError

    try:
        return Path(snapshot_download(repo, revision=revision, local_files_only=True))
    except LocalEntryNotFoundError as exc:
        raise WorkerError(WORKER_FAILURE, "model_not_cached") from exc


def release_memory() -> None:
    gc.collect()
    try:
        import mlx.core as mx

        mx.clear_cache()
    except Exception:  # noqa: BLE001 - best effort, memory release must never fail an unload
        pass
