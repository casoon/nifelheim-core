"""Protocol loop (v1–v4): one JSON object per line on stdin (host) and stdout (worker)."""

from __future__ import annotations

import ctypes
import json
import os
import queue
import re
import resource
import sys
import threading
import wave
from collections import deque
from collections.abc import Callable
from pathlib import Path
from typing import IO, Any

import numpy as np

from . import MIN_PROTOCOL_VERSION, PROTOCOL_VERSION, WORKER_NAME
from .backend import (
    BASE_OPTIONS,
    REFERENCE_AUDIO_REQUIRED,
    REFERENCE_TEXT_REQUIRED,
    STYLE_BACKENDS,
)
from .errors import (
    CANCELLED,
    INVALID_INPUT,
    UNSUPPORTED_CAPABILITY,
    WORKER_FAILURE,
    WorkerError,
    classify,
)
from .manifests import ModelEntry
from .paths import UnsafePathError, resolve_model_dir, resolve_output_dir, validate_safe_path

MAX_LINE_BYTES = 1 << 20
MAX_CHUNK_CHARS = 300
# Speaker of a CustomVoice model for a request without `speaker` (hosts before protocol v4).
CUSTOM_VOICE_SPEAKER = "serena"
CUSTOM_VOICE_LANGUAGE = "german"

# Loads a model from the given directory (protocol v2 `model_dir`) or, with `None`, from the
# worker's own source (HF cache).
Loader = Callable[[ModelEntry, Path | None], Any]
Releaser = Callable[[], None]

_SENTENCE_END = re.compile(r"(?<=[.!?…])\s+")


def split_text(text: str, limit: int = MAX_CHUNK_CHARS) -> list[str]:
    """Split into sentence-sized chunks (<= limit chars where possible), the cancel granularity."""
    chunks: list[str] = []
    current = ""
    for sentence in _SENTENCE_END.split(text.strip()):
        sentence = sentence.strip()
        if not sentence:
            continue
        if current and len(current) + 1 + len(sentence) > limit:
            chunks.append(current)
            current = sentence
        else:
            current = f"{current} {sentence}".strip()
    if current:
        chunks.append(current)
    return chunks


class Worker:
    def __init__(
        self,
        entries: dict[tuple[str, str], ModelEntry],
        loader: Loader,
        out: IO[str],
        base_dir: Path,
        release: Releaser = lambda: None,
    ) -> None:
        self.entries = entries
        self.loader = loader
        self.out = out
        self.base_dir = base_dir
        self.release = release
        self.models: dict[tuple[str, str, str], Any] = {}
        self.inbox: queue.Queue[str | None] = queue.Queue()
        self.deferred: deque[str] = deque()
        self.protocol_version = 0
        self.eof = False

    # --- output -------------------------------------------------------------------------

    def send(self, msg: dict[str, Any]) -> None:
        self.out.write(json.dumps(msg, ensure_ascii=False, separators=(",", ":")) + "\n")
        self.out.flush()

    def send_error(self, req_id: int | None, err: WorkerError) -> None:
        self.send({"type": "error", "id": req_id, "class": err.error_class, "code": err.code})

    def capabilities(self) -> dict[str, Any]:
        return {
            "entries": [
                {
                    "model_id": e.source_repo,
                    "variant": e.variant,
                    "capabilities": list(e.capabilities),
                }
                for e in self.entries.values()
            ]
        }

    # --- input --------------------------------------------------------------------------

    def start_reader(self, stdin: IO[bytes]) -> None:
        threading.Thread(target=self._read_loop, args=(stdin,), daemon=True).start()

    def _read_loop(self, stdin: IO[bytes]) -> None:
        while True:
            raw = stdin.readline(MAX_LINE_BYTES + 2)
            if not raw:
                self.inbox.put(None)
                return
            if not raw.endswith(b"\n") and len(raw) > MAX_LINE_BYTES:
                while raw and not raw.endswith(b"\n"):  # drop the rest of the oversized line
                    raw = stdin.readline(MAX_LINE_BYTES)
                self.inbox.put("\x00too_long")
                continue
            self.inbox.put(raw.decode("utf-8", errors="replace").rstrip("\r\n"))

    def run(self) -> None:
        """Serve requests until stdin is closed; already received requests are still answered."""
        while True:
            if self.deferred:
                line = self.deferred.popleft()
            elif self.eof:
                return
            else:
                msg = self.inbox.get()
                if msg is None:
                    self.eof = True
                    continue
                line = msg
            self.handle_line(line)

    def poll_cancel(self, job_id: str) -> bool:
        """Drain pending input between chunks; True if `job_id` was cancelled."""
        cancelled = False
        while True:
            try:
                line = self.inbox.get_nowait()
            except queue.Empty:
                return cancelled
            if line is None:
                self.eof = True
                return cancelled
            msg = _parse(line)
            if isinstance(msg, dict) and msg.get("type") == "cancel":
                cancelled = cancelled or msg.get("job_id") == job_id
            else:
                self.deferred.append(line)

    # --- dispatch -----------------------------------------------------------------------

    def handle_line(self, line: str) -> None:
        if line == "\x00too_long":
            self.send_error(None, WorkerError(INVALID_INPUT, "line_too_long"))
            return
        msg = _parse(line)
        if not isinstance(msg, dict) or not isinstance(msg.get("type"), str):
            self.send_error(None, WorkerError(INVALID_INPUT, "malformed_message"))
            return
        kind = msg["type"]
        req_id = msg.get("id")
        if kind == "hello":
            host_version = msg.get("protocol_version")
            if not isinstance(host_version, int) or isinstance(host_version, bool):
                host_version = MIN_PROTOCOL_VERSION
            version = max(MIN_PROTOCOL_VERSION, min(host_version, PROTOCOL_VERSION))
            self.protocol_version = version
            self.send(
                {
                    "type": "hello",
                    "protocol_version": version,
                    "worker": WORKER_NAME,
                    "capabilities": self.capabilities(),
                }
            )
            return
        if kind == "cancel":
            return  # nothing is running between requests
        if not isinstance(req_id, int) or isinstance(req_id, bool) or req_id < 0:
            self.send_error(None, WorkerError(INVALID_INPUT, "malformed_message"))
            return
        if not self.protocol_version:
            self.send_error(req_id, WorkerError(INVALID_INPUT, "hello_required"))
            return
        try:
            self.dispatch(kind, req_id, msg)
        except Exception as exc:  # noqa: BLE001 - every failure becomes a protocol error
            self.send_error(req_id, classify(exc))

    def dispatch(self, kind: str, req_id: int, msg: dict[str, Any]) -> None:
        if kind == "load":
            self.load(_model_key(msg), msg.get("model_dir"))
            self.send({"type": "result", "id": req_id, "output": None})
        elif kind == "unload":
            self.unload(_model_key(msg))
            self.send({"type": "result", "id": req_id, "output": None})
        elif kind == "generate":
            self.generate(req_id, msg.get("request"))
        elif kind == "health":
            loaded = [
                {"id": repo, "variant": variant, "revision": rev}
                for repo, variant, rev in self.models
            ]
            report = {"ok": True, "loaded": loaded, "rss_mb": peak_rss_mb()}
            report.update(memory_bytes())
            self.send({"type": "health", "id": req_id, "report": report})
        else:
            raise WorkerError(INVALID_INPUT, "unknown_message_type")

    # --- operations ---------------------------------------------------------------------

    def entry_for(self, key: tuple[str, str, str]) -> ModelEntry:
        entry = self.entries.get((key[0], key[1]))
        if entry is None:
            raise WorkerError(INVALID_INPUT, "unknown_model")
        if entry.revision != key[2]:
            raise WorkerError(INVALID_INPUT, "revision_mismatch")
        return entry

    def load(self, key: tuple[str, str, str], model_dir: Any = None) -> None:
        entry = self.entry_for(key)
        directory = None
        if model_dir is not None:
            if not isinstance(model_dir, str):
                raise WorkerError(INVALID_INPUT, "invalid_model_dir")
            try:
                directory = resolve_model_dir(model_dir, self.base_dir)
            except UnsafePathError as exc:
                raise WorkerError(INVALID_INPUT, "invalid_model_dir") from exc
        if key not in self.models:
            self.models[key] = self.loader(entry, directory)

    def unload(self, key: tuple[str, str, str]) -> None:
        self.entry_for(key)
        self.models.pop(key, None)
        self.release()

    def generate(self, req_id: int, request: Any) -> None:
        if not isinstance(request, dict):
            raise WorkerError(INVALID_INPUT, "malformed_message")
        job_id = request.get("job_id")
        text = request.get("text")
        capability = request.get("capability")
        if not isinstance(job_id, str) or not re.fullmatch(r"[0-9a-fA-F-]{36}", job_id):
            raise WorkerError(INVALID_INPUT, "invalid_job_id")
        if not isinstance(text, str) or not text.strip():
            raise WorkerError(INVALID_INPUT, "empty_text")
        key = _model_key(request)
        entry = self.entry_for(key)
        if capability not in entry.capabilities:
            raise WorkerError(UNSUPPORTED_CAPABILITY, "capability_not_supported")
        kwargs = {**BASE_OPTIONS.get(entry.source_repo, {}), **self.voice_options(entry, request)}
        apply_style = self.style_backend(entry, request)
        model = self.models.get(key)
        if model is None:
            raise WorkerError(INVALID_INPUT, "model_not_loaded")
        output_dir = request.get("output_dir")
        if not isinstance(output_dir, str):
            raise WorkerError(INVALID_INPUT, "invalid_output_dir")
        try:
            target_dir = resolve_output_dir(output_dir, self.base_dir)
        except UnsafePathError as exc:
            raise WorkerError(INVALID_INPUT, "invalid_output_dir") from exc

        chunks = split_text(text)
        total = len(chunks)
        audio: list[np.ndarray] = []
        sample_rate = 0
        self.send_progress(req_id, job_id, 0, total)
        for done, chunk in enumerate(chunks, start=1):
            if self.poll_cancel(job_id):
                raise WorkerError(CANCELLED, "cancelled")
            options = kwargs
            if apply_style is not None:
                chunk, extra = apply_style(chunk)
                options = {**kwargs, **extra}
                if "instruct" in kwargs and "instruct" in extra:
                    # A voice design prompt and a delivery direction share one field.
                    options["instruct"] = f"{kwargs['instruct']} {extra['instruct']}"
            for result in model.generate(text=chunk, **options):
                audio.append(np.asarray(result.audio, dtype="float32").reshape(-1))
                sample_rate = int(result.sample_rate)
            self.send_progress(req_id, job_id, done, total)
        if not audio or sample_rate <= 0:
            raise WorkerError(WORKER_FAILURE, "no_audio_produced")

        samples = np.concatenate(audio)
        final = target_dir / f"{job_id}.wav"
        write_wav(final, samples, sample_rate)
        rel = f"{output_dir}/{job_id}.wav"
        duration_ms = round(len(samples) * 1000 / sample_rate)
        self.send(
            {
                "type": "result",
                "id": req_id,
                "output": {
                    "audio_path": rel,
                    "meta": {"sample_rate": sample_rate, "channels": 1, "duration_ms": duration_ms},
                },
            }
        )

    def style_backend(
        self, entry: ModelEntry, request: dict[str, Any]
    ) -> Callable[[str], tuple[str, dict[str, Any]]] | None:
        """The model's form of the requested ONML standard style (text and extra generate
        options), `None` without one."""
        style = request.get("style")
        intensity = request.get("style_intensity")
        if self.protocol_version < 5 and (style is not None or intensity is not None):
            raise WorkerError(UNSUPPORTED_CAPABILITY, "style_unsupported")
        if style is None:
            if intensity is not None:
                raise WorkerError(INVALID_INPUT, "invalid_style")
            return None
        backend = STYLE_BACKENDS.get(entry.source_repo)
        if backend is None:
            raise WorkerError(UNSUPPORTED_CAPABILITY, "style_unsupported")
        backend("", style, intensity)  # validates both values before any generation
        return lambda text: backend(text, style, intensity)

    def voice_options(self, entry: ModelEntry, request: dict[str, Any]) -> dict[str, Any]:
        reference = request.get("reference_audio_path")
        transcript = request.get("reference_text")
        prompt = request.get("voice_design_prompt")
        speaker = request.get("speaker")
        capability = request["capability"]
        extras = (reference, transcript, prompt)
        if self.protocol_version < 3 and any(v is not None for v in extras):
            raise WorkerError(UNSUPPORTED_CAPABILITY, "voice_reference_unsupported")
        if speaker is not None:
            # A built-in speaker is a capability of its own: never mixed with a cloning or design
            # field, never answered with some other voice.
            if self.protocol_version < 4:
                raise WorkerError(UNSUPPORTED_CAPABILITY, "speaker_unsupported")
            if any(v is not None for v in extras):
                raise WorkerError(INVALID_INPUT, "speaker_conflict")
            if "fixed_voice" not in entry.capabilities:
                raise WorkerError(UNSUPPORTED_CAPABILITY, "capability_not_supported")
            if not isinstance(speaker, str) or speaker not in entry.fixed_voices:
                raise WorkerError(INVALID_INPUT, "invalid_speaker")
            if capability != "tts":
                raise WorkerError(INVALID_INPUT, "invalid_speaker")
            return {"voice": speaker, "language": CUSTOM_VOICE_LANGUAGE}
        if reference is not None:
            if "voice_cloning" not in entry.capabilities or capability == "voice_design":
                raise WorkerError(UNSUPPORTED_CAPABILITY, "capability_not_supported")
            if not isinstance(reference, str):
                raise WorkerError(INVALID_INPUT, "invalid_reference")
            if transcript is not None and not isinstance(transcript, str):
                raise WorkerError(INVALID_INPUT, "invalid_reference_text")
            try:
                root = self.base_dir.resolve()
                path = (root / validate_safe_path(reference)).resolve()
                if root not in path.parents or not path.is_file():
                    raise UnsafePathError
            except UnsafePathError as exc:
                raise WorkerError(INVALID_INPUT, "invalid_reference") from exc
            if not transcript and entry.source_repo in REFERENCE_TEXT_REQUIRED:
                raise WorkerError(INVALID_INPUT, "reference_text_required")
            options = {"ref_audio": str(path)}
            if transcript:
                options["ref_text"] = transcript
            if prompt is not None:
                if "voice_design" not in entry.capabilities:
                    raise WorkerError(UNSUPPORTED_CAPABILITY, "capability_not_supported")
                if not isinstance(prompt, str) or not prompt.strip():
                    raise WorkerError(INVALID_INPUT, "invalid_voice_design_prompt")
                options["instruct"] = prompt
            return options
        if transcript is not None or capability == "voice_cloning":
            raise WorkerError(UNSUPPORTED_CAPABILITY, "reference_audio_unavailable")
        if prompt is not None:
            if "voice_design" not in entry.capabilities:
                raise WorkerError(UNSUPPORTED_CAPABILITY, "capability_not_supported")
            if not isinstance(prompt, str) or not prompt.strip():
                raise WorkerError(INVALID_INPUT, "invalid_voice_design_prompt")
            return {"instruct": prompt, "lang_code": "german"}
        if capability != "tts" or entry.variant == "voice_design":
            raise WorkerError(INVALID_INPUT, "voice_design_prompt_required")
        if entry.source_repo in REFERENCE_AUDIO_REQUIRED:
            raise WorkerError(UNSUPPORTED_CAPABILITY, "reference_audio_unavailable")
        if entry.variant == "custom_voice":
            return {"voice": CUSTOM_VOICE_SPEAKER, "language": CUSTOM_VOICE_LANGUAGE}
        return {}

    def send_progress(self, req_id: int, job_id: str, completed: int, total: int) -> None:
        self.send(
            {
                "type": "progress",
                "id": req_id,
                "progress": {"job_id": job_id, "completed": completed, "total": total},
            }
        )


class _RusageInfoV0(ctypes.Structure):
    """Darwin sys/resource.h, RUSAGE_INFO_V0."""

    _fields_ = [("uuid", ctypes.c_uint8 * 16)] + [
        (field, ctypes.c_uint64)
        for field in (
            "user_time",
            "system_time",
            "pkg_idle_wkups",
            "interrupt_wkups",
            "pageins",
            "wired_size",
            "resident_size",
            "phys_footprint",
            "proc_start_abstime",
            "proc_exit_abstime",
        )
    ]


def memory_bytes() -> dict[str, int]:
    metrics = {}
    if sys.platform == "darwin":
        info = _RusageInfoV0()
        rusage = ctypes.CDLL("/usr/lib/libproc.dylib").proc_pid_rusage
        rusage.argtypes = [ctypes.c_int, ctypes.c_int, ctypes.POINTER(_RusageInfoV0)]
        if rusage(os.getpid(), 0, ctypes.byref(info)) == 0:
            metrics["phys_footprint_bytes"] = info.phys_footprint
    # A health query must not load a model runtime in an idle worker.
    mx = sys.modules.get("mlx.core")
    if mx is not None and mx.metal.is_available():
        metrics["mlx_active_bytes"] = mx.get_active_memory()
        metrics["mlx_peak_bytes"] = mx.get_peak_memory()
    return metrics


def peak_rss_mb() -> int:
    """Peak resident memory of this process in MiB (`ru_maxrss`: bytes on macOS, KiB elsewhere)."""
    peak = resource.getrusage(resource.RUSAGE_SELF).ru_maxrss
    return round(peak / (1 << 20)) if sys.platform == "darwin" else round(peak / 1024)


def write_wav(path: Path, samples: np.ndarray, sample_rate: int) -> None:
    """Write mono 16-bit PCM atomically (temp file in the same directory, then rename)."""
    pcm = (np.clip(samples, -1.0, 1.0) * 32767).astype("<i2")
    tmp = path.with_name(f".{path.name}.tmp")
    try:
        with wave.open(str(tmp), "wb") as w:
            w.setnchannels(1)
            w.setsampwidth(2)
            w.setframerate(sample_rate)
            w.writeframes(pcm.tobytes())
        tmp.replace(path)
    finally:
        tmp.unlink(missing_ok=True)


def _parse(line: str) -> Any:
    try:
        return json.loads(line)
    except ValueError:
        return None


def _model_key(msg: dict[str, Any]) -> tuple[str, str, str]:
    model = msg.get("model")
    if not isinstance(model, dict):
        raise WorkerError(INVALID_INPUT, "malformed_message")
    parts = (model.get("id"), model.get("variant"), model.get("revision"))
    if not all(isinstance(p, str) for p in parts):
        raise WorkerError(INVALID_INPUT, "malformed_message")
    return parts  # type: ignore[return-value]
