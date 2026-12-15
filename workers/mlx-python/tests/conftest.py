from __future__ import annotations

import io
import json
import queue
import time
import uuid
from dataclasses import dataclass
from pathlib import Path
from typing import Any

import numpy as np
import pytest

from nifelheim_worker.manifests import ModelEntry
from nifelheim_worker.worker import Worker

REPO = "org/fake"
REV = "r1"
MODEL = {"id": REPO, "variant": "base", "revision": REV}
ENTRY = ModelEntry(REPO, "base", REV, ("tts", "voice_cloning"))
CV_MODEL = {"id": "org/cv", "variant": "custom_voice", "revision": REV}
CV_ENTRY = ModelEntry(
    "org/cv", "custom_voice", REV, ("tts", "fixed_voice"), fixed_voices=("serena", "ryan")
)


@dataclass
class FakeResult:
    audio: np.ndarray
    sample_rate: int = 24_000


class FakeModel:
    """Stands in for an mlx-audio model: yields 0.1 s of audio per `generate` call."""

    def __init__(self) -> None:
        self.calls: list[dict[str, Any]] = []
        self.on_call = None
        self.error: BaseException | None = None

    def generate(self, **kwargs: Any):
        self.calls.append(kwargs)
        if self.on_call:
            self.on_call(len(self.calls))
        if self.error:
            raise self.error
        yield FakeResult(np.full(2400, 0.25, dtype="float32"))


class EofWhenIdleQueue(queue.Queue):
    """Blocking `get` on an empty queue means the host closed stdin."""

    def get(self, block: bool = True, timeout: float | None = None):
        try:
            return super().get(block=False)
        except queue.Empty:
            if not block:
                raise
            return None


class Harness:
    def __init__(self, tmp_path: Path) -> None:
        self.out = io.StringIO()
        self.model = FakeModel()
        self.loads = 0
        self.load_dirs: list[Path | None] = []
        self.releases = 0
        self.worker = Worker(
            entries={(e.source_repo, e.variant): e for e in (ENTRY, CV_ENTRY)},
            loader=self._load,
            out=self.out,
            base_dir=tmp_path,
            release=self._release,
        )
        self.worker.inbox = EofWhenIdleQueue()
        self.base = tmp_path

    def _load(self, _entry: ModelEntry, model_dir: Path | None = None) -> FakeModel:
        self.loads += 1
        self.load_dirs.append(model_dir)
        return self.model

    def _release(self) -> None:
        self.releases += 1

    def feed(self, *msgs: dict[str, Any] | str) -> None:
        for m in msgs:
            self.worker.inbox.put(m if isinstance(m, str) else json.dumps(m))

    def run(self, *msgs: dict[str, Any] | str) -> list[dict[str, Any]]:
        """Feed messages, run until EOF (empty inbox) and return the worker output."""
        self.feed(*msgs)
        self.worker.run()
        return self.output()

    def output(self) -> list[dict[str, Any]]:
        return [json.loads(line) for line in self.out.getvalue().splitlines()]


@pytest.fixture
def h(tmp_path: Path) -> Harness:
    return Harness(tmp_path)


def new_job() -> str:
    return str(uuid.uuid4())


def hello(version: int = 1) -> dict[str, Any]:
    return {"type": "hello", "protocol_version": version}


def gen(job: str, text: str = "Hallo Welt. Das ist ein Test.", **over: Any) -> dict[str, Any]:
    request = {
        "job_id": job,
        "model": MODEL,
        "capability": "tts",
        "text": text,
        "voice": None,
        "output_dir": "out/job1",
    } | over
    return {"type": "generate", "id": 10, "request": request}


def wait_for(cond, timeout: float = 5.0) -> None:
    end = time.monotonic() + timeout
    while not cond():
        assert time.monotonic() < end
        time.sleep(0.01)
