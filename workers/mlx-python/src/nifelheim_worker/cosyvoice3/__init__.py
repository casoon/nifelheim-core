"""Fun-CosyVoice 3 model code for MLX.

Taken from mlx-audio-plus 0.1.8 (`mlx_audio/tts/models/cosyvoice3`, the CAM++ speaker encoder
of `cosyvoice2`, `codec/models/s3gen/{mel,xvector}.py`, `codec/models/s3tokenizer`), MIT,
copyright Anthony DePasquale and Prince Canuma. Ported there from FunAudioLLM/CosyVoice
(Apache-2.0), resemble-ai/chatterbox (MIT) and xingchensong/S3Tokenizer (Apache-2.0); the
licence texts are in `licenses/`. Changes: imports point at mlx-audio 0.6 (`mlx_audio.dsp`,
`mlx_audio.lm`), the Hub download and ONNX conversion paths and the generate wrapper are
removed; the worker drives the model in `nifelheim_worker.cosyvoice`.
"""
