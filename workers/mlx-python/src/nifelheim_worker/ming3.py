"""Ming-3.0 TTS (inclusionAI, MIT): language and delivery direction as generate options.

mlx-audio runs Ming-3.0 through its `bailingmm` model. Without a language code it speaks
English, so every call carries German. A delivery direction is a free-form `instruct` (the same
English instructions as CosyVoice 3); a voice design prompt uses the same field, so the worker
joins the two when both are given.
"""

from __future__ import annotations

from typing import Any

from . import cosyvoice

SOURCE_REPO = "mlx-community/Ming-3.0-tts-0.5B-bf16"

# Options every generate call of this model gets (the voice options may override them).
BASE_OPTIONS: dict[str, Any] = {"lang_code": "de"}


def apply_style(text: str, style: object, intensity: object = None) -> tuple[str, dict[str, Any]]:
    return text, {"instruct": cosyvoice.instruction_for(style, intensity)}
