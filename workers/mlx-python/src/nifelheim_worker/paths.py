"""Output path validation mirroring `nifelheim_domain::SafePath` and `ensure_within`."""

from __future__ import annotations

from pathlib import Path

MAX_PATH_LEN = 1024
MAX_COMPONENT_LEN = 255


class UnsafePathError(ValueError):
    pass


def validate_safe_path(value: str) -> str:
    """Raise `UnsafePathError` unless `value` is a relative, forward-slash safe path."""
    if not value or len(value) > MAX_PATH_LEN:
        raise UnsafePathError
    if value.startswith("/") or "\\" in value or any(not c.isprintable() for c in value):
        raise UnsafePathError
    for comp in value.split("/"):
        if not comp or comp.startswith((".", "-")) or len(comp) > MAX_COMPONENT_LEN:
            raise UnsafePathError
        if not all(c.isalnum() or c in "_-." for c in comp):
            raise UnsafePathError
    return value


def resolve_output_dir(output_dir: str, base: Path) -> Path:
    """Resolve `output_dir` below `base` and refuse symlink escapes. Creates the directory."""
    validate_safe_path(output_dir)
    root = base.resolve()
    target = root.joinpath(*output_dir.split("/"))
    target.mkdir(parents=True, exist_ok=True)
    resolved = target.resolve()
    if resolved == root or root not in resolved.parents:
        raise UnsafePathError
    return resolved


def resolve_model_dir(model_dir: str, base: Path) -> Path:
    """Resolve the host-provided `model_dir` below `base`; it must be an existing directory
    that stays inside `base` after resolving symlinks."""
    validate_safe_path(model_dir)
    root = base.resolve()
    resolved = root.joinpath(*model_dir.split("/")).resolve()
    if root not in resolved.parents or not resolved.is_dir():
        raise UnsafePathError
    return resolved
