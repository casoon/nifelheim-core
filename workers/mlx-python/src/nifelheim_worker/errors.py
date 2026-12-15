"""Protocol error classes and exception classification. Codes are static, never user text."""

from __future__ import annotations

INVALID_INPUT = "invalid_input"
UNSUPPORTED_CAPABILITY = "unsupported_capability"
RESOURCE_EXHAUSTED = "resource_exhausted"
WORKER_FAILURE = "worker_failure"
CANCELLED = "cancelled"

_MEMORY_MARKERS = ("memory", "malloc", "resource limit", "allocate", "buffer size")


class WorkerError(Exception):
    """Error with a protocol class and a `[a-z0-9_]` code."""

    def __init__(self, error_class: str, code: str) -> None:
        super().__init__(code)
        self.error_class = error_class
        self.code = code


def classify(exc: BaseException) -> WorkerError:
    """Map an arbitrary exception to a protocol error without echoing its message."""
    if isinstance(exc, WorkerError):
        return exc
    if isinstance(exc, MemoryError):
        return WorkerError(RESOURCE_EXHAUSTED, "out_of_memory")
    if isinstance(exc, RuntimeError) and any(m in str(exc).lower() for m in _MEMORY_MARKERS):
        return WorkerError(RESOURCE_EXHAUSTED, "out_of_memory")
    return WorkerError(WORKER_FAILURE, "worker_internal_error")
