"""Integration test with real weights from the local HF cache (`pytest -m real`)."""

from __future__ import annotations

import json
import subprocess
import sys
import time
import wave
from pathlib import Path

import pytest

from nifelheim_worker.manifests import DEFAULT_MANIFEST_DIR

pytestmark = pytest.mark.real

TEXT = "Der Morgen beginnt mit einem leisen Regen."  # 7 words
REVISION = "d52725898a0675703f7f9ddc5a4d1a3cdbb99032"
MODEL = {"id": "mlx-community/VoxCPM2-8bit", "variant": "base", "revision": REVISION}


def test_voxcpm2_8bit_renders_german_sentence(tmp_path: Path, capsys):
    manifest = json.loads((DEFAULT_MANIFEST_DIR / "voxcpm2-8bit.json").read_text())
    assert manifest["revision"] == REVISION
    job = "00000000-0000-4000-8000-000000000001"
    requests = [
        {"type": "hello", "protocol_version": 1},
        {"type": "load", "id": 1, "model": MODEL},
        {
            "type": "generate",
            "id": 2,
            "request": {
                "job_id": job,
                "model": MODEL,
                "capability": "tts",
                "text": TEXT,
                "voice": None,
                "output_dir": "out",
            },
        },
        {"type": "health", "id": 3},
    ]
    t0 = time.perf_counter()
    proc = subprocess.run(
        [sys.executable, "-m", "nifelheim_worker"],
        input="".join(json.dumps(r) + "\n" for r in requests),
        capture_output=True,
        text=True,
        cwd=tmp_path,
        timeout=600,
    )
    total_s = time.perf_counter() - t0
    assert proc.returncode == 0, proc.stderr[-500:]
    msgs = [json.loads(line) for line in proc.stdout.splitlines()]
    assert [m for m in msgs if m["type"] == "error"] == []
    result = next(m for m in msgs if m["type"] == "result" and m["id"] == 2)
    meta = result["output"]["meta"]
    wav = tmp_path / result["output"]["audio_path"]
    with wave.open(str(wav)) as w:
        assert w.getnframes() / w.getframerate() > 1.0
    assert meta["duration_ms"] > 1000
    assert msgs[-1]["report"]["loaded"] == [MODEL]
    with capsys.disabled():
        audio_s = meta["duration_ms"] / 1000
        print(f"\nREAL wall {total_s:.2f}s incl. spawn+load, audio {audio_s:.2f}s")
