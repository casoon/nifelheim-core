"""Fish Audio Drama 3: delivery direction as inline cue tags.

Drama 3 takes its delivery as bracketed cues at the start of the text, e.g. "[whispering] ...".
The host sends only the ONML standard style (a work's own styles are resolved through their
`extends` chain before) and an optional intensity; the wording of the cue belongs to this model.
"""

from __future__ import annotations

from .errors import INVALID_INPUT, WorkerError

SOURCE_REPO = "mlx-community/fish-audio-drama-3-4bit"

# ONML standard style -> cue. Lively and natural, never "slow".
STYLE_CUES: dict[str, str] = {
    "neutral": "natural, clear, conversational",
    "narrative": "warm, engaged storyteller",
    "atmospheric": "hushed, vivid, atmospheric",
    "suspenseful": "focused, tense but controlled",
    "thoughtful": "quiet, reflective, warm",
    "solemn": "serious, hushed, resonant",
    "friendly": "friendly, relaxed, easygoing",
    "tender": "warm, tender",
    "energetic": "animated, eager, lively",
    "angry": "angry, sharp",
    "ironic": "amused, dry, wry",
    "sarcastic": "sarcastic, dry",
    "resigned": "resigned, tired",
    "sad": "quiet, subdued",
    "fearful": "anxious, uneasy",
    "urgent": "urgent, quick, controlled",
    "whispered": "whispering",
    "shouted": "calling out loudly",
}

# ONML intensity is 0..1 with 0.5 as the neutral middle.
LOW_INTENSITY = 0.35
HIGH_INTENSITY = 0.75


def cue_for(style: object, intensity: object = None) -> str:
    """The cue tag for a standard style and an optional intensity."""
    if not isinstance(style, str) or style not in STYLE_CUES:
        raise WorkerError(INVALID_INPUT, "invalid_style")
    if intensity is not None and (
        isinstance(intensity, bool)
        or not isinstance(intensity, int | float)
        or not 0.0 <= intensity <= 1.0
    ):
        raise WorkerError(INVALID_INPUT, "invalid_intensity")
    words = STYLE_CUES[style]
    if intensity is not None and intensity <= LOW_INTENSITY:
        words = f"understated, relaxed, {words}"
    elif intensity is not None and intensity >= HIGH_INTENSITY:
        words = f"heightened, {words}"
    return f"[{words}]"


def apply_style(text: str, style: object, intensity: object = None) -> str:
    return f"{cue_for(style, intensity)} {text}"
