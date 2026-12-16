"""Fun-CosyVoice 3: voice cloning, with a delivery instruction for ONML styles.

The model code lives in `cosyvoice3/` (MLX port from mlx-audio-plus, MIT); this module drives it
like the upstream `CosyVoice3` frontend, in one of two modes:

- Without a style, zero-shot cloning (`inference_zero_shot`): the language model gets
  `You are a helpful assistant. <neutral instruction><|endofprompt|><reference transcript>` and
  the speech tokens of the reference, so it continues the reference voice and its delivery.
- With a style, instructed cloning (`inference_instruct2`): the language model gets
  `You are a helpful assistant. <instruction><|endofprompt|>` without the reference speech
  tokens, so the instruction shapes tempo, pitch and energy; the voice still comes from the
  reference through the flow model and the speaker embedding. Measured on a German reference,
  zero-shot with an instruction in the prompt barely changed the delivery, instructed cloning
  did (for example 134 against 171 words per minute for `neutral` and `friendly`), at a slightly
  lower speaker similarity.

The speech tokenizer ships in a second repository (`mlx-community/S3TokenizerV3`), installed by
the host as the manifest component `speech_tokenizer/` inside the model directory.
"""

from __future__ import annotations

from collections.abc import Iterator
from dataclasses import dataclass
from pathlib import Path
from typing import Any

import numpy as np

from .errors import INVALID_INPUT, WORKER_FAILURE, WorkerError

SOURCE_REPO = "mlx-community/Fun-CosyVoice3-0.5B-2512-fp16"
TOKENIZER_COMPONENT = "speech_tokenizer"

SYSTEM_PROMPT = "You are a helpful assistant."
END_OF_PROMPT = "<|endofprompt|>"
SPECIAL_TOKENS = [
    END_OF_PROMPT,
    "[breath]",
    "<strong>",
    "</strong>",
    "[noise]",
    "[laughter]",
    "[cough]",
    "[clucking]",
    "[accent]",
    "[quick_breath]",
    "<laughter>",
    "</laughter>",
    "[hissing]",
    "[sigh]",
    "[vocalized-noise]",
    "[lipsmack]",
    "[mn]",
]
SAMPLE_RATE = 24000
MAX_REFERENCE_S = 30

# ONML standard style -> delivery instruction. Lively and natural, never "slow".
STYLE_INSTRUCTIONS: dict[str, str] = {
    "neutral": "Speak naturally and clearly, in a conversational tone.",
    "narrative": "Speak like a warm, engaged storyteller.",
    "atmospheric": "Speak in a hushed, vivid, atmospheric way.",
    "suspenseful": "Speak with focused, controlled tension.",
    "thoughtful": "Speak quietly and reflectively, with warmth.",
    "solemn": "Speak in a serious, solemn and resonant tone.",
    "friendly": "Speak in a friendly, relaxed and easygoing way.",
    "tender": "Speak warmly and tenderly.",
    "energetic": "Speak in an animated, eager and lively way.",
    "angry": "Speak angrily, in a sharp tone.",
    "ironic": "Speak with dry, amused irony.",
    "sarcastic": "Speak sarcastically, in a dry tone.",
    "resigned": "Speak in a resigned, tired way.",
    "sad": "Speak quietly and sadly, in a subdued tone.",
    "fearful": "Speak anxiously, sounding uneasy.",
    "urgent": "Speak urgently and quickly, but in control.",
    "whispered": "Whisper.",
    "shouted": "Call out loudly.",
}

# ONML intensity is 0..1 with 0.5 as the neutral middle.
LOW_INTENSITY = 0.35
HIGH_INTENSITY = 0.75


def instruction_for(style: object, intensity: object = None) -> str:
    """The delivery instruction for a standard style and an optional intensity."""
    if not isinstance(style, str) or style not in STYLE_INSTRUCTIONS:
        raise WorkerError(INVALID_INPUT, "invalid_style")
    if intensity is not None and (
        isinstance(intensity, bool)
        or not isinstance(intensity, int | float)
        or not 0.0 <= intensity <= 1.0
    ):
        raise WorkerError(INVALID_INPUT, "invalid_intensity")
    words = STYLE_INSTRUCTIONS[style]
    if intensity is not None and intensity <= LOW_INTENSITY:
        words = f"{words} Keep it subtle."
    elif intensity is not None and intensity >= HIGH_INTENSITY:
        words = f"{words} Make it very pronounced."
    return words


def apply_style(text: str, style: object, intensity: object = None) -> tuple[str, dict[str, Any]]:
    return text, {"style_instruction": instruction_for(style, intensity)}


def prompt_text(instruction: str, transcript: str = "") -> str:
    """The text prompt: system prompt, instruction, end marker, reference transcript (if any)."""
    return f"{SYSTEM_PROMPT} {instruction.strip()}{END_OF_PROMPT}{transcript.strip()}"


def trim_silence(audio: np.ndarray, top_db: float = 60.0) -> np.ndarray:
    """Cut leading and trailing frames more than `top_db` below the loudest frame (RMS, 25 ms
    frames, 12.5 ms hop), like `librosa.effects.trim` in the upstream frontend."""
    frame = int(0.025 * SAMPLE_RATE)
    hop = int(0.0125 * SAMPLE_RATE)
    if len(audio) < frame:
        return audio
    padded = np.pad(audio, frame // 2)
    starts = np.arange(0, len(padded) - frame + 1, hop)
    rms = np.sqrt(np.array([np.mean(padded[s : s + frame] ** 2) for s in starts]))
    db = 20 * np.log10(np.maximum(rms, 1e-10) / max(float(rms.max()), 1e-10))
    loud = np.flatnonzero(db > -top_db)
    if loud.size == 0:
        return audio
    start = int(loud[0] * hop)
    end = min(len(audio), int((loud[-1] + 1) * hop))
    return audio[start:end]


@dataclass
class Prompt:
    """Everything derived from one reference recording, computed once per voice."""

    speech_token: Any
    speech_token_len: Any
    mel: Any
    mel_len: Any
    embedding: Any


@dataclass
class Result:
    audio: np.ndarray
    sample_rate: int = SAMPLE_RATE


class CosyVoice3Runtime:
    """`generate(text=…, ref_audio=…, ref_text=…, instruction=…)` over the MLX port."""

    def __init__(self, model: Any, tokenizer: Any, speech_tokenizer: Any, speaker: Any) -> None:
        self.model = model
        self.tokenizer = tokenizer
        self.speech_tokenizer = speech_tokenizer
        self.speaker = speaker
        self._prompts: dict[str, Prompt] = {}

    def encode(self, text: str) -> tuple[Any, Any]:
        import mlx.core as mx

        ids = self.tokenizer.encode(text, add_special_tokens=False)
        return mx.array([ids], dtype=mx.int32), mx.array([len(ids)], dtype=mx.int32)

    def prompt(self, ref_audio: str) -> Prompt:
        cached = self._prompts.get(ref_audio)
        if cached is not None:
            return cached
        import mlx.core as mx
        from mlx_audio.utils import load_audio
        from scipy.signal import resample

        from .cosyvoice3.mel import mel_spectrogram
        from .cosyvoice3.s3tokenizer.utils import log_mel_spectrogram_compat

        audio = np.asarray(load_audio(ref_audio, sample_rate=SAMPLE_RATE), dtype=np.float32)
        audio = trim_silence(audio[: MAX_REFERENCE_S * SAMPLE_RATE])
        audio_16k = mx.array(resample(audio, int(len(audio) * 16000 / SAMPLE_RATE)), mx.float32)

        mel_128 = mx.expand_dims(log_mel_spectrogram_compat(audio_16k, n_mels=128), 0)
        tokens, _ = self.speech_tokenizer(mel_128, mx.array([mel_128.shape[2]]))
        mel_80 = mel_spectrogram(
            mx.array(audio),
            n_fft=1920,
            num_mels=80,
            sampling_rate=SAMPLE_RATE,
            hop_size=480,
            win_size=1920,
            fmin=0,
            fmax=8000,
            center=False,
        )
        mel_80 = mx.swapaxes(mel_80, 1, 2)
        # Two mel frames per speech token.
        token_len = min(int(tokens.shape[1]), int(mel_80.shape[1]) // 2)
        prompt = Prompt(
            speech_token=tokens[:, :token_len],
            speech_token_len=mx.array([token_len], dtype=mx.int32),
            mel=mel_80[:, : 2 * token_len, :],
            mel_len=mx.array([2 * token_len], dtype=mx.int32),
            embedding=self.speaker(audio_16k, sample_rate=16000),
        )
        self._prompts[ref_audio] = prompt
        return prompt

    def generate(
        self,
        text: str,
        ref_audio: str | None = None,
        ref_text: str | None = None,
        style_instruction: str | None = None,
        **_: Any,
    ) -> Iterator[Result]:
        """Zero-shot without `style_instruction`, instructed cloning with it."""
        import mlx.core as mx

        if ref_audio is None or not ref_text:
            raise WorkerError(INVALID_INPUT, "reference_text_required")
        prompt = self.prompt(ref_audio)
        text_ids, text_len = self.encode(text)
        if style_instruction is None:
            prompt_ids, prompt_len = self.encode(
                prompt_text(STYLE_INSTRUCTIONS["neutral"], ref_text)
            )
            llm_speech, llm_speech_len = prompt.speech_token, prompt.speech_token_len
        else:
            prompt_ids, prompt_len = self.encode(prompt_text(style_instruction))
            llm_speech = mx.zeros((1, 0), dtype=mx.int32)
            llm_speech_len = mx.array([0], dtype=mx.int32)
        tokens = list(
            self.model.generate_tokens(
                text=text_ids,
                text_len=text_len,
                prompt_text=prompt_ids,
                prompt_text_len=prompt_len,
                prompt_speech_token=llm_speech,
                prompt_speech_token_len=llm_speech_len,
                embedding=prompt.embedding,
            )
        )
        if not tokens:
            raise WorkerError(WORKER_FAILURE, "no_audio_produced")
        mel, _ = self.model.tokens_to_mel(
            tokens=mx.array([tokens], dtype=mx.int32),
            token_len=mx.array([len(tokens)], dtype=mx.int32),
            prompt_token=prompt.speech_token,
            prompt_token_len=prompt.speech_token_len,
            prompt_feat=prompt.mel,
            prompt_feat_len=prompt.mel_len,
            embedding=prompt.embedding,
        )
        audio = np.asarray(self.model.mel_to_audio(mel), dtype=np.float32).reshape(-1)
        # Buffers of varying size per chunk would otherwise pile up in the MLX cache (tens of GB).
        mx.clear_cache()
        yield Result(audio=audio)


def load(model_dir: Path, tokenizer_dir: Path | None = None) -> CosyVoice3Runtime:
    """Load from an installed model directory; the speech tokenizer is its component folder
    unless `tokenizer_dir` names another one (HF cache fallback)."""
    import mlx.core as mx
    from transformers import AutoTokenizer

    from .cosyvoice3.model import load_cosyvoice3
    from .cosyvoice3.s3tokenizer.model_v3 import S3TokenizerV3
    from .cosyvoice3.speaker_encoder import CAMPlusSpeakerEncoder

    tokenizer_dir = tokenizer_dir or model_dir / TOKENIZER_COMPONENT
    if not (tokenizer_dir / "model.safetensors").is_file():
        raise WorkerError(WORKER_FAILURE, "model_dir_empty")
    model = load_cosyvoice3(str(model_dir))

    tokenizer = AutoTokenizer.from_pretrained(str(model_dir), local_files_only=True)
    tokenizer.add_special_tokens({"additional_special_tokens": SPECIAL_TOKENS})

    speech_tokenizer = S3TokenizerV3("speech_tokenizer_v3")
    weights = mx.load(str(tokenizer_dir / "model.safetensors"))
    speech_tokenizer.load_weights(list(weights.items()))
    mx.eval(speech_tokenizer.parameters())

    campplus = {
        k.removeprefix("campplus."): v
        for k, v in mx.load(str(model_dir / "model.safetensors")).items()
        if k.startswith("campplus.")
    }
    if not campplus:
        raise WorkerError(WORKER_FAILURE, "model_dir_empty")
    speaker = CAMPlusSpeakerEncoder()
    speaker.model.load_weights(list(campplus.items()))
    speaker.model.eval()
    speaker._loaded = True
    return CosyVoice3Runtime(model, tokenizer, speech_tokenizer, speaker)
