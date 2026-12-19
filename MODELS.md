# Approved models

These models are approved for producing audiobooks, audio dramas and videos with Nifelheim, commercially as well. The statements are based on the licences of the model weights (as of 2026-12-15). This is not legal advice.

| Model | Licence of the weights | Commercial audiobooks and videos | German |
| --- | --- | --- | --- |
| [Qwen3-TTS 1.7B](https://huggingface.co/Qwen/Qwen3-TTS-12Hz-1.7B-Base) | Apache 2.0 | Allowed | Officially supported |
| [VoxCPM2 BF16](https://huggingface.co/openbmb/VoxCPM2) | Apache 2.0 | Allowed | Officially supported |
| [Fish Audio Drama 3](https://huggingface.co/mlx-community/fish-audio-drama-3-4bit) | Fish Audio Community License | [Conditionally allowed](#fish-audio-drama-3-conditionally-allowed) | Supported |
| [Fun-CosyVoice 3 0.5B](https://huggingface.co/FunAudioLLM/Fun-CosyVoice3-0.5B-2512) | Apache 2.0 | Allowed | Supported |
| [Ming-3.0-tts 0.5B](https://huggingface.co/inclusionAI/Ming-3.0-tts-0.5B) | MIT | Allowed | Supported |

Every model in the catalogue has a manifest in `crates/nifelheim-models/manifests` with a pinned revision and SHA-256 checksums for all files. Fish Audio Drama 3 is `fish-audio-drama-3-4bit`; its manifest carries `commercial_status: "conditional"` and states the conditions in `license.notice`.

Fun-CosyVoice 3 is `fun-cosyvoice3-0.5b-fp16`, the mlx-community conversion `mlx-community/Fun-CosyVoice3-0.5B-2512-fp16`. Apache 2.0 is stated on the model card of the base model `FunAudioLLM/Fun-CosyVoice3-0.5B-2512` (revision `29e01c4e8d000f4bcd70751be16fa94bf3d85a18`, checked 2026-12-16). The mlx-community card names no licence, and neither does the card of its speech tokenizer `mlx-community/S3TokenizerV3`, which the manifest installs as the component `speech_tokenizer/`; both are treated as conversions under the base licence. The model speaks only with a cloned voice (reference recording with transcript) and takes ONML styles as a delivery instruction.

Ming-3.0-tts 0.5B is `ming-3.0-tts-0.5b-bf16`, the mlx-community conversion `mlx-community/Ming-3.0-tts-0.5B-bf16` of `inclusionAI/Ming-3.0-tts-0.5B` (revision `ffd36ab5764c39c7e5565dfed66a3aeeced58ab9`, checked 2026-12-19). Both repositories state MIT; the conversion ships the licence text. mlx-audio runs it as `bailingmm`. The worker always sets German, since the model speaks English without a language code. It clones from a reference recording (a transcript is optional), takes a voice description, and takes ONML styles as a delivery instruction.

Speech recognition for the transcript comparison uses `whisper-large-v3-turbo` ([ggerganov/whisper.cpp](https://huggingface.co/ggerganov/whisper.cpp), OpenAI Whisper weights, MIT). It produces no speech.

For all models: cloning an identifiable real voice requires consent or another legal right (see [NOTICE](NOTICE), section 5).

## Fish Audio Drama 3: conditionally allowed

"Conditionally" means commercial use is allowed, but only under the terms of the [Fish Audio Community License, Version 1.0 (13 October 2026)](https://huggingface.co/mlx-community/fish-audio-drama-3-4bit/blob/main/LICENSE). The Apache 2.0 models have no such conditions. The licence text is part of the model snapshot that Nifelheim downloads and verifies.

**What is allowed**

- Produce and sell your own audiobooks, audio dramas and videos.
- Produce finished audio files for clients, for example as an agency, studio or freelancer.
- The rights in the generated audio files are yours as far as applicable law allows (section IV c iii).

**Conditions**

1. **Revenue limit:** The annual revenue of you and all affiliated companies (group, majority holdings), from all sources, must stay below USD 500,000 (section III a).
2. **Exceeding the limit:** You must notify Fish Audio in writing within 30 days (business@fish.audio). A grace period of 90 days follows. After that you need your own licence agreement for commercial use. If revenue falls below the limit again, the Community License applies again. Rights in outputs already generated are unaffected (section III b).
3. **No hosted TTS platform:** If customers can generate audio themselves through an API, SDK or website, you need a separate licence, regardless of revenue. A production service in which you control every generation yourself and deliver only finished results is not a hosted service (section III c).
4. **Attribution:** Anyone who passes on or provides the model or a product built with it must display "Built with Fish Audio" visibly and include the licence text and notice (section IV a).
5. **No imitation without consent:** Do not generate speech that imitates the voice of an identifiable person without their consent or another right. Do not remove watermarks or provenance signals (section IV b).
6. **No training of other speech models** with the model or its outputs (section IV b).

For Nifelheim this means: own productions and commissioned productions delivered as finished audio files are possible under the revenue limit. A feature that lets third parties generate speech themselves would be a hosted service and needs its own licence.

Nifelheim does not enforce these conditions technically. The manifest marks the model as conditional so that commercial mode does not block it; meeting the conditions is the user's responsibility.

## German speech output compared

Word error rate (WER), lower is better. Source: Open TTS Leaderboard, version 1.7.0, December 2026 (figures as stated by the project owner, not re-measured by us).

| Rank | Model | WER | Approval in Nifelheim |
| ---: | --- | ---: | --- |
| 1 | OmniVoice | 1.52 % | not reviewed |
| 2 | Audio8 Realistic Air | 1.62 % | not reviewed |
| 3 | Qwen3-TTS 1.7B Base | 1.78 % | approved |
| 4 | Ming 3.0 TTS | 1.87 % | approved (0.5B) |
| 5 | Higgs TTS 3 | 2.43 % | not in the catalogue: [licence](#reviewed-not-in-the-catalogue) |
| 6 | Fish Audio Drama 3 | 2.44 % | approved, [conditional](#fish-audio-drama-3-conditionally-allowed) |
| 7 | ZONOS3-Mini | 2.61 % | not reviewed |
| 8 | VoxCPM2 | 2.95 % | approved |

WER only measures how intelligible and faithful to the text the speech is, not sound quality or expression. It does not replace a listening test.

## Remote models

Remote models run at an external service, not on this machine: the text of each segment, its direction and the voice description are sent there and the audio comes back. Choosing such a model is that decision; nothing is sent for local models.

| Model | Service and terms | Commercial use | German | Price (paid tier, checked 2026-12-19) |
| --- | --- | --- | --- | --- |
| Gemini 3.8 Flash TTS (`gemini-3.8-flash-tts`) | Google Gemini API, API version `v1beta`, [Gemini API terms](https://ai.google.dev/gemini-api/terms) | Conditional: use a paid tier for client texts (on the free tier Google may use the text to improve its products) | Supported | Audio output USD 9 per 1M tokens until 2026-12-31, USD 18 from 2027-01-01 (about 25 tokens per second, so about USD 0.0023 or 0.0045 per 10 s); text input USD 0.50, from 2027 USD 1.00 per 1M tokens |

- Voices: the built-in Gemini voices are fixed voices with provenance `unknown` (Google does not document their origin), so commercial mode blocks them; design profiles become stored Gemini voices of the API project (at most 200, kept for one year by Google).
- Direction: the ONML style is sent as a short delivery note. Gemini narrates noticeably slowly when only a mood is given; the note therefore always asks for a natural pace.
- Key: `GEMINI_API_KEY` in the environment or as a macOS keychain item of that name. It is never logged or stored by Nifelheim.

## Reviewed, not in the catalogue

- **Higgs TTS 3 4B** ([bosonai/higgs-tts-3-4b](https://huggingface.co/bosonai/higgs-tts-3-4b), revision `239f63fb7b02b1aa085f98d9efae5e35cc5523e8`, reviewed 2026-12-19): mlx-audio 0.6.10 can run it, but the *Boson Higgs TTS 3 Research and Non-Commercial License* requires a separate written commercial licence for "embedding or integrating the Higgs Materials in a product, application, or service made available to third parties" (section II-A c iii), even though its Creator Use Grant lets creators publish monetised podcasts, videos and audiobooks with credit to Boson AI. Not added until Boson confirms that a catalogue entry is covered.
- **MOSS-TTS 1.5** ([OpenMOSS-Team/MOSS-TTS-v1.5](https://huggingface.co/OpenMOSS-Team/MOSS-TTS-v1.5), Apache 2.0, German listed on the model card, revision `e67c3af90c539c7cd018ea9d11563b93126a5423`, reviewed 2026-12-15): not added. mlx-audio 0.6.10 can run it, but there is no MLX checkpoint of this model. The official repository holds the unconverted 8B weights, and the audio tokenizer is fetched from a separate repository at run time, which does not fit Nifelheim's pinned, offline model loading. `mlx-community/MOSS-TTS-8B-8bit` is the earlier MOSS-TTS 1.0 (March 2026), and `mlx-community/MOSS-TTS-Local-Transformer-v1.5-*` is a different model variant. Revisit when an MLX checkpoint of MOSS-TTS 1.5 exists.

## Maintenance

Keep this file current. Record date, source and version with every change:

- New leaderboard version: update the table and the source line.
- New model in the approved list: check the licence of the weights on the model card, add a manifest (revision and checksums from the Hugging Face tree API), extend [NOTICE](NOTICE).
- Licence change (for example a new version of the Fish Audio Community License): compare the section "conditionally allowed" with the licence text again and update `license.notice` in the manifest.

Last updated: 2026-12-19.

## Open points

- Qwen3-TTS 1.7B Base in full precision is `qwen3-tts-1.7b-base-bf16`, the mlx-community bf16 conversion pinned at `a6eb4f68e4b056f1215157bb696209bc82a6db48` (added 2026-12-16). Its `peak_ram_mb` (9421) is the MLX peak measured while cloning a voice for three short paragraphs (2026-12-16).
- Upstream revisions on Hugging Face as of 2026-12-12: Qwen3-TTS 1.7B Base `fd4b254389122332181a7c3db7f27e918eec64e3`, VoxCPM2 `7936080b41163874f38610f46f438e2c0757f9fd`. The catalogue pins the mlx-community conversions named in the manifests; Fish Audio Drama 3 (4-bit, mlx-community) is pinned at `2b0c8028998533972e77359cce56b8bf1c5d6d4a`.
- Fun-CosyVoice 3 (added 2026-12-16): German is listed on the cards of the base model and of the conversion. Model code from mlx-audio-plus 0.1.8 is part of the worker, because mlx-audio 0.6.10 (and 0.6.12) cannot run CosyVoice 3; replace it once mlx-audio can. Its `peak_ram_mb` (4606) is the MLX peak while cloning a voice for a paragraph of 66 words in each delivery mode (2026-12-16). Intelligibility on that paragraph with Whisper large-v3-turbo: no word errors with and without style.
- Fish Audio Drama 3: `peak_ram_mb` (26402) is the MLX peak while synthesising one short sentence without a voice reference; longer texts and cloning may need more. The 4-bit build is an unofficial community conversion of `fishaudio/drama-3`; the NOTICE file in the snapshot lists the changes.
- German support is listed on the model card for VoxCPM2 and Fish Audio Drama 3. For Qwen3-TTS 1.7B Base it is not listed there and is taken from the approval list.
- Not in the approved list: the locally installed variants `qwen3-tts-1.7b-customvoice-bf16`, `qwen3-tts-1.7b-base-8bit` and `voxcpm2-8bit`. The 8-bit builds are conversions of the listed models; their approval is still to be confirmed.
