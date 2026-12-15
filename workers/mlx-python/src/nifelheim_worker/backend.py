"""MLX backend: loads models from local files only (never the network), never with remote code."""

from __future__ import annotations

import gc
import os
from pathlib import Path
from typing import Any

from . import drama3
from .errors import WORKER_FAILURE, WorkerError
from .manifests import ModelEntry

# Models that take a delivery direction (ONML standard style plus intensity) and turn it into
# their own cue form: `source_repo` -> (text, style, intensity) -> text.
STYLE_BACKENDS = {drama3.SOURCE_REPO: drama3.apply_style}
# Models that refuse a reference recording without its transcript.
REFERENCE_TEXT_REQUIRED = frozenset({drama3.SOURCE_REPO})


def load_mlx_model(entry: ModelEntry, model_dir: Path | None = None) -> Any:
    """Load `entry` offline: from `model_dir` (installed and verified by the host) if given,
    otherwise at its pinned revision from the local HF cache."""
    os.environ["HF_HUB_OFFLINE"] = "1"
    from mlx_audio.tts.utils import load_model

    if model_dir is not None:
        if not (model_dir / "config.json").is_file():
            raise WorkerError(WORKER_FAILURE, "model_dir_empty")
        return load_model(model_dir, trust_remote_code=False)

    from huggingface_hub import snapshot_download
    from huggingface_hub.errors import LocalEntryNotFoundError

    try:
        path = snapshot_download(entry.source_repo, revision=entry.revision, local_files_only=True)
    except LocalEntryNotFoundError as exc:
        raise WorkerError(WORKER_FAILURE, "model_not_cached") from exc
    return load_model(Path(path), trust_remote_code=False)


def release_memory() -> None:
    gc.collect()
    try:
        import mlx.core as mx

        mx.clear_cache()
    except Exception:  # noqa: BLE001 - best effort, memory release must never fail an unload
        pass
