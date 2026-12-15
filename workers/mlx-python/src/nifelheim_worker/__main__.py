"""Entry point. fd 1 is reserved for the protocol; all other output goes to stderr."""

from __future__ import annotations

import argparse
import os
import sys
from pathlib import Path


def main(argv: list[str] | None = None) -> int:
    os.environ["HF_HUB_OFFLINE"] = "1"
    os.environ.setdefault("TRANSFORMERS_OFFLINE", "1")
    os.environ.setdefault("HF_HUB_DISABLE_TELEMETRY", "1")
    os.environ.setdefault("HF_HUB_DISABLE_PROGRESS_BARS", "1")

    parser = argparse.ArgumentParser(prog="nifelheim-mlx-worker")
    parser.add_argument("--manifest-dir", help="directory with nifelheim-models manifests (*.json)")
    args = parser.parse_args(argv)

    # Keep a private handle on the real stdout, then point fd 1 at stderr so stray prints from
    # any library can never corrupt the protocol stream.
    protocol_out = os.fdopen(os.dup(1), "w", encoding="utf-8", buffering=1)
    os.dup2(2, 1)
    sys.stdout = sys.stderr

    from .backend import load_mlx_model, release_memory
    from .manifests import load_entries, manifest_dir
    from .worker import Worker

    worker = Worker(
        entries=load_entries(manifest_dir(args.manifest_dir)),
        loader=load_mlx_model,
        out=protocol_out,
        base_dir=Path.cwd(),
        release=release_memory,
    )
    worker.start_reader(sys.stdin.buffer)
    worker.run()
    return 0


if __name__ == "__main__":
    sys.exit(main())
