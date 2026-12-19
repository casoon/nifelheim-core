"""Read model revisions, variants and capabilities from the nifelheim-models manifests."""

from __future__ import annotations

import json
import os
from dataclasses import dataclass
from pathlib import Path

MANIFEST_DIR_ENV = "NIFELHEIM_MANIFEST_DIR"
# workers/mlx-python/src/nifelheim_worker/manifests.py -> repository root is parents[4]
DEFAULT_MANIFEST_DIR = (
    Path(__file__).resolve().parents[4] / "crates" / "nifelheim-models" / "manifests"
)


@dataclass(frozen=True)
class Component:
    """Files from a second repository, under `mount/` in the model directory."""

    mount: str
    source_repo: str
    revision: str


@dataclass(frozen=True)
class ModelEntry:
    source_repo: str
    variant: str
    revision: str
    capabilities: tuple[str, ...]
    # Built-in speaker ids of the manifest `fixed_voices` (ADR 0020), empty for other models.
    fixed_voices: tuple[str, ...] = ()
    components: tuple[Component, ...] = ()


def manifest_dir(explicit: str | None = None) -> Path:
    if explicit:
        return Path(explicit)
    env = os.environ.get(MANIFEST_DIR_ENV)
    return Path(env) if env else DEFAULT_MANIFEST_DIR


def load_entries(directory: Path) -> dict[tuple[str, str], ModelEntry]:
    """Entries keyed by (source_repo, variant), matching the protocol's `ModelRef`.

    Remote models (manifest field `remote`) run at an external service, not in this worker,
    so they are skipped.
    """
    entries: dict[tuple[str, str], ModelEntry] = {}
    for path in sorted(directory.glob("*.json")):
        data = json.loads(path.read_text(encoding="utf-8"))
        if data.get("remote"):
            continue
        entry = ModelEntry(
            source_repo=data["source_repo"],
            variant=data["variant"],
            revision=data["revision"],
            capabilities=tuple(data["capabilities"]),
            fixed_voices=tuple(v["id"] for v in data.get("fixed_voices", [])),
            components=tuple(
                Component(c["mount"], c["source_repo"], c["revision"])
                for c in data.get("components", [])
            ),
        )
        entries[(entry.source_repo, entry.variant)] = entry
    return entries
