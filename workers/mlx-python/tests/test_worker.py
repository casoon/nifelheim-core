from __future__ import annotations

import json
import subprocess
import sys
import wave
from pathlib import Path

import pytest
from conftest import CV_MODEL, MODEL, gen, hello, new_job

from nifelheim_worker import cosyvoice, drama3, ming3
from nifelheim_worker.manifests import DEFAULT_MANIFEST_DIR, ModelEntry, load_entries
from nifelheim_worker.paths import UnsafePathError, validate_safe_path
from nifelheim_worker.worker import split_text

LOAD = {"type": "load", "id": 1, "model": MODEL}


def errors(out):
    return [(m["id"], m["class"], m["code"]) for m in out if m["type"] == "error"]


def test_handshake_announces_capabilities_from_manifests(h):
    h.worker.entries = load_entries(DEFAULT_MANIFEST_DIR)
    (reply,) = h.run(hello())
    assert reply["type"] == "hello"
    assert reply["protocol_version"] == 1
    entries = {
        (e["model_id"], e["variant"]): e["capabilities"] for e in reply["capabilities"]["entries"]
    }
    assert len(entries) == 9
    assert entries[("mlx-community/VoxCPM2-8bit", "base")] == [
        "tts",
        "voice_cloning",
        "voice_design",
    ]
    assert entries[("mlx-community/Qwen3-TTS-12Hz-1.7B-CustomVoice-bf16", "custom_voice")] == [
        "tts",
        "fixed_voice",
    ]
    assert entries[(drama3.SOURCE_REPO, "base")] == ["tts", "voice_cloning", "style_prompt"]
    assert entries[(cosyvoice.SOURCE_REPO, "base")] == ["tts", "voice_cloning", "style_prompt"]
    assert entries[(ming3.SOURCE_REPO, "base")] == [
        "tts",
        "voice_cloning",
        "voice_design",
        "style_prompt",
    ]


def test_cosyvoice3_manifest_names_its_speech_tokenizer_component():
    entries = load_entries(DEFAULT_MANIFEST_DIR)
    (component,) = entries[(cosyvoice.SOURCE_REPO, "base")].components
    assert component.mount == cosyvoice.TOKENIZER_COMPONENT
    assert component.source_repo == "mlx-community/S3TokenizerV3"


@pytest.mark.parametrize(
    ("host", "answer"), [(1, 1), (2, 2), (3, 3), (4, 4), (5, 5), (99, 5), (None, 1), ("x", 1)]
)
def test_handshake_negotiates_protocol_version(h, host, answer):
    (reply,) = h.run({"type": "hello", "protocol_version": host})
    assert reply["protocol_version"] == answer


def test_load_without_model_dir_uses_default_source(h):
    h.run(hello(), LOAD)
    assert h.load_dirs == [None]


def test_load_with_model_dir_passes_resolved_directory(h):
    (h.base / "models/org--fake/r1").mkdir(parents=True)
    out = h.run(hello(2), {**LOAD, "model_dir": "models/org--fake/r1"})
    assert out[1] == {"type": "result", "id": 1, "output": None}
    assert h.load_dirs == [(h.base / "models/org--fake/r1").resolve()]


@pytest.mark.parametrize(
    "bad",
    ["../x", "/abs", "models/missing", "a\\b", "", 5, "link"],
)
def test_load_rejects_bad_model_dir(h, tmp_path_factory, bad):
    outside = tmp_path_factory.mktemp("outside")
    (h.base / "link").symlink_to(outside, target_is_directory=True)
    out = h.run(hello(2), {**LOAD, "model_dir": bad})
    assert errors(out) == [(1, "invalid_input", "invalid_model_dir")]
    assert h.loads == 0


def test_health_reports_peak_rss(h):
    out = h.run(hello(), {"type": "health", "id": 2})
    report = out[1]["report"]
    assert report["rss_mb"] > 0
    if sys.platform == "darwin":
        assert report["phys_footprint_bytes"] > 0


def test_request_before_hello_is_rejected(h):
    out = h.run({"type": "health", "id": 1})
    assert errors(out) == [(1, "invalid_input", "hello_required")]


def test_load_health_unload(h):
    out = h.run(
        hello(),
        LOAD,
        {"type": "health", "id": 2},
        {"type": "unload", "id": 3, "model": MODEL},
        {"type": "health", "id": 4},
    )
    assert out[1] == {"type": "result", "id": 1, "output": None}
    assert out[2]["report"]["ok"] is True
    assert out[2]["report"]["loaded"] == [MODEL]
    assert out[3] == {"type": "result", "id": 3, "output": None}
    assert out[4]["report"]["loaded"] == []
    assert (h.loads, h.releases) == (1, 1)


def test_load_is_idempotent_and_validates_revision(h):
    bad = {"type": "load", "id": 2, "model": MODEL | {"revision": "other"}}
    unknown = {"type": "load", "id": 3, "model": MODEL | {"id": "org/none"}}
    out = h.run(hello(), LOAD, LOAD, bad, unknown)
    assert h.loads == 1
    assert errors(out) == [
        (2, "invalid_input", "revision_mismatch"),
        (3, "invalid_input", "unknown_model"),
    ]


def test_generate_writes_wav_and_reports_progress(h):
    job = new_job()
    out = h.run(hello(), LOAD, gen(job, "Erster Satz. Zweiter Satz.", output_dir="out/job1"))
    progress = [m["progress"] for m in out if m["type"] == "progress"]
    assert [p["completed"] for p in progress] == [0, 1]
    assert progress[0]["total"] == 1
    result = out[-1]
    assert (result["type"], result["id"]) == ("result", 10)
    assert result["output"]["audio_path"] == f"out/job1/{job}.wav"
    assert result["output"]["meta"] == {"sample_rate": 24_000, "channels": 1, "duration_ms": 100}
    with wave.open(str(h.base / "out/job1" / f"{job}.wav")) as w:
        assert (w.getnchannels(), w.getframerate(), w.getnframes()) == (1, 24_000, 2400)
    assert not list((h.base / "out/job1").glob(".*"))


def test_custom_voice_gets_speaker_and_language(h):
    h.run(hello(), {"type": "load", "id": 1, "model": CV_MODEL}, gen(new_job(), model=CV_MODEL))
    assert h.model.calls[0]["voice"] == "serena"
    assert h.model.calls[0]["language"] == "german"


def test_long_text_is_chunked(h):
    text = " ".join(["Das ist ein ganzer Satz mit etwas Länge."] * 20)
    out = h.run(hello(), LOAD, gen(new_job(), text))
    total = [m["progress"]["total"] for m in out if m["type"] == "progress"][0]
    assert total > 1
    assert len(h.model.calls) == total


def test_cancel_between_chunks(h):
    job = new_job()
    h.model.on_call = lambda n: (
        h.feed({"type": "cancel", "id": 99, "job_id": job}) if n == 1 else None
    )
    text = " ".join(["Das ist ein ganzer Satz mit etwas Länge."] * 20)
    out = h.run(hello(), LOAD, gen(job, text))
    assert errors(out) == [(10, "cancelled", "cancelled")]
    assert len(h.model.calls) == 1
    assert not list((h.base / "out/job1").glob("*"))


def test_cancel_for_other_job_is_ignored(h):
    h.model.on_call = lambda n: (
        h.feed({"type": "cancel", "id": 99, "job_id": new_job()}) if n == 1 else None
    )
    text = " ".join(["Das ist ein ganzer Satz mit etwas Länge."] * 20)
    out = h.run(hello(), LOAD, gen(new_job(), text))
    assert out[-1]["type"] == "result"


def test_messages_during_generate_are_deferred_not_lost(h):
    h.model.on_call = lambda n: h.feed({"type": "health", "id": 7}) if n == 1 else None
    out = h.run(hello(), LOAD, gen(new_job()))
    kinds = [m["type"] for m in out]
    assert kinds.index("result") < kinds.index("health")


def test_stdin_eof_during_generate_finishes_job_then_exits(h):
    h.model.on_call = lambda n: h.worker.inbox.put(None) if n == 1 else None
    out = h.run(hello(), LOAD, gen(new_job()), {"type": "health", "id": 8})
    assert [m["type"] for m in out][-2:] == ["result", "health"]
    assert h.worker.eof


@pytest.mark.parametrize(
    "bad",
    ["../x", "/abs", "a/../b", "a\\b", "a b", "a;b", ".hidden", "-x", "a//b", "", "a/\x00"],
)
def test_output_dir_traversal_is_rejected(h, bad):
    out = h.run(hello(), LOAD, gen(new_job(), output_dir=bad))
    assert errors(out) == [(10, "invalid_input", "invalid_output_dir")]
    assert not [p for p in h.base.iterdir()]


def test_output_dir_symlink_escape_is_rejected(h, tmp_path_factory):
    outside = tmp_path_factory.mktemp("outside")
    (h.base / "link").symlink_to(outside)
    out = h.run(hello(), LOAD, gen(new_job(), output_dir="link"))
    assert errors(out) == [(10, "invalid_input", "invalid_output_dir")]
    assert not list(outside.iterdir())


def test_safe_path_accepts_valid():
    assert validate_safe_path("out/job-1/ä_b.c") == "out/job-1/ä_b.c"
    with pytest.raises(UnsafePathError):
        validate_safe_path("a/./b")


def test_generate_error_classes(h):
    cases = {
        "model_not_loaded": gen(new_job()),
        "empty_text": gen(new_job(), "   "),
        "invalid_job_id": gen("nope"),
        "unknown_model": gen(new_job(), model=MODEL | {"id": "org/none"}),
    }
    for code, msg in cases.items():
        out = h.run(hello(), msg) if code == "model_not_loaded" else None
        if out is None:
            h2 = type(h)(h.base)
            out = h2.run(hello(), LOAD, msg)
        assert errors(out)[-1] == (10, "invalid_input", code)


def test_unsupported_capabilities(h):
    out = h.run(
        hello(),
        {"type": "load", "id": 1, "model": CV_MODEL},
        gen(new_job(), model=CV_MODEL, capability="voice_cloning"),
        LOAD,
        gen(new_job(), capability="voice_cloning"),
    )
    assert errors(out) == [
        (10, "unsupported_capability", "capability_not_supported"),
        (10, "unsupported_capability", "reference_audio_unavailable"),
    ]


@pytest.mark.parametrize(
    ("exc", "cls", "code"),
    [
        (
            RuntimeError("[metal::malloc] Resource limit (499000) exceeded"),
            "resource_exhausted",
            "out_of_memory",
        ),
        (MemoryError(), "resource_exhausted", "out_of_memory"),
        (RuntimeError("Attempting to allocate 99 bytes"), "resource_exhausted", "out_of_memory"),
        (ValueError("secret user text"), "worker_failure", "worker_internal_error"),
    ],
)
def test_exceptions_are_classified_without_echo(h, exc, cls, code):
    h.model.error = exc
    out = h.run(hello(), LOAD, gen(new_job()))
    assert errors(out) == [(10, cls, code)]
    assert "secret" not in h.out.getvalue()


def test_load_failure_is_reported(h):
    def boom(_entry, _model_dir=None):
        raise MemoryError

    h.worker.loader = boom
    assert errors(h.run(hello(), LOAD)) == [(1, "resource_exhausted", "out_of_memory")]


def test_malformed_input_does_not_kill_worker(h):
    out = h.run(
        hello(),
        "not json",
        "[1]",
        json.dumps({"type": "load", "id": 1}),
        "\x00too_long",
        {"type": "health", "id": 2},
    )
    assert [e[1:] for e in errors(out)] == [("invalid_input", "malformed_message")] * 3 + [
        ("invalid_input", "line_too_long")
    ]
    assert out[-1]["type"] == "health"


def test_split_text():
    assert split_text("Eins. Zwei! Drei?") == ["Eins. Zwei! Drei?"]
    assert split_text("Eins. Zwei.", limit=6) == ["Eins.", "Zwei."]
    assert split_text("  ") == []


def test_subprocess_protocol_and_clean_exit(tmp_path: Path):
    """Real entry point: stdout carries only protocol lines; stdin EOF ends the process."""
    proc = subprocess.Popen(
        [sys.executable, "-m", "nifelheim_worker"],
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
        cwd=tmp_path,
    )
    stdout, _ = proc.communicate(
        '{"type":"hello","protocol_version":1}\n{"type":"health","id":1}\n', timeout=60
    )
    assert proc.returncode == 0
    lines = [json.loads(line) for line in stdout.splitlines()]
    assert [m["type"] for m in lines] == ["hello", "health"]
    report = lines[1]["report"]
    assert (report["ok"], report["loaded"]) == (True, [])
    assert isinstance(report["rss_mb"], int)
    assert report["rss_mb"] > 0


def test_generation_logs_do_not_contain_user_data(h, capfd, caplog):
    marker = "PrivateTestPhrase4711"
    ref = h.base / "PrivateAudioPath4711.wav"
    ref.touch()
    out = h.run(hello(4), LOAD, gen(new_job(), text=marker, reference_audio_path=ref.name))
    assert not errors(out)
    assert h.model.calls
    stdout, stderr = capfd.readouterr()
    for value in (marker, ref.name):
        assert value not in stdout + stderr + caplog.text


def test_worker_errors_do_not_echo_text_or_audio_paths(tmp_path: Path):
    marker = "PrivateTestPhrase4711"
    path = "PrivateAudioPath4711.wav"
    request = gen(new_job(), text=marker, reference_audio_path=path)
    proc = subprocess.run(
        [sys.executable, "-m", "nifelheim_worker"],
        input=json.dumps(hello(4)) + "\n" + json.dumps(request) + "\n",
        capture_output=True,
        text=True,
        cwd=tmp_path,
        timeout=60,
        check=True,
    )
    assert errors([json.loads(line) for line in proc.stdout.splitlines()])
    for value in (marker, path):
        assert value not in proc.stderr
        assert value not in proc.stdout


def test_clone_passes_local_reference_and_transcript_to_model(h):
    ref = h.base / "reference.wav"
    ref.touch()
    out = h.run(
        hello(3), LOAD, gen(new_job(), reference_audio_path=ref.name, reference_text="Hallo")
    )
    assert not errors(out)
    assert h.model.calls[0]["ref_audio"] == str(ref.resolve())
    assert h.model.calls[0]["ref_text"] == "Hallo"


def test_v2_cannot_fall_back_to_default_voice(h):
    out = h.run(hello(2), LOAD, gen(new_job(), voice_design_prompt="Quiet"))
    assert errors(out) == [(10, "unsupported_capability", "voice_reference_unsupported")]
    assert not h.model.calls


@pytest.mark.parametrize("reference", ["../outside.wav", "/etc/hosts", "missing.wav"])
def test_reference_path_traversal_and_missing_files_are_rejected(h, reference):
    (h.base.parent / "outside.wav").touch()
    out = h.run(hello(3), LOAD, gen(new_job(), reference_audio_path=reference))
    assert errors(out) == [(10, "invalid_input", "invalid_reference")]
    assert not h.model.calls


def test_non_string_reference_text_is_rejected(h):
    (h.base / "reference.wav").touch()
    out = h.run(
        hello(3), LOAD, gen(new_job(), reference_audio_path="reference.wav", reference_text=5)
    )
    assert errors(out) == [(10, "invalid_input", "invalid_reference_text")]
    assert not h.model.calls


def design_entry(h, variant="voice_design"):
    entry = ModelEntry("org/vd", variant, "r1", ("tts", "voice_design"))
    h.worker.entries[("org/vd", variant)] = entry
    return {"id": "org/vd", "variant": variant, "revision": "r1"}


def test_voice_design_without_prompt_is_refused(h):
    model = design_entry(h)
    out = h.run(
        hello(3),
        {"type": "load", "id": 1, "model": model},
        gen(new_job(), model=model, capability="voice_design"),
    )
    assert errors(out) == [(10, "invalid_input", "voice_design_prompt_required")]
    assert not h.model.calls


def test_voice_design_prompt_is_passed_as_instruct(h):
    model = design_entry(h)
    out = h.run(
        hello(3),
        {"type": "load", "id": 1, "model": model},
        gen(new_job(), model=model, voice_design_prompt="Ruhige, tiefe Stimme"),
    )
    assert not errors(out)
    assert h.model.calls[0]["instruct"] == "Ruhige, tiefe Stimme"
    assert h.model.calls[0]["lang_code"] == "german"
    assert "ref_audio" not in h.model.calls[0]


def test_blank_voice_design_prompt_is_refused(h):
    model = design_entry(h)
    out = h.run(
        hello(3),
        {"type": "load", "id": 1, "model": model},
        gen(new_job(), model=model, voice_design_prompt="  "),
    )
    assert errors(out) == [(10, "invalid_input", "invalid_voice_design_prompt")]


# --- fixed voices (protocol v4, ADR 0020) --------------------------------------------------

# Speakers of the pinned CustomVoice snapshot; the Rust registry test hard-codes the same list.
CUSTOMVOICE_SPEAKERS = (
    "serena", "vivian", "uncle_fu", "ryan", "aiden", "ono_anna", "sohee", "eric", "dylan",
)  # fmt: skip
CUSTOMVOICE_KEY = ("mlx-community/Qwen3-TTS-12Hz-1.7B-CustomVoice-bf16", "custom_voice")


def test_worker_reads_the_host_manifest_speakers():
    """Host/worker parity: the worker takes its speakers from the very manifests the host uses."""
    entry = load_entries(DEFAULT_MANIFEST_DIR)[CUSTOMVOICE_KEY]
    assert entry.fixed_voices == CUSTOMVOICE_SPEAKERS
    assert "fixed_voice" in entry.capabilities
    manifest = json.loads(
        (DEFAULT_MANIFEST_DIR / "qwen3-tts-1.7b-customvoice-bf16.json").read_text(encoding="utf-8")
    )
    assert [v["id"] for v in manifest["fixed_voices"] if v.get("default")] == ["serena"]
    for other, e in load_entries(DEFAULT_MANIFEST_DIR).items():
        if other != CUSTOMVOICE_KEY:
            assert e.fixed_voices == ()
            assert "fixed_voice" not in e.capabilities


def test_speaker_is_passed_as_voice_to_a_custom_voice_model(h):
    out = h.run(
        hello(4),
        {"type": "load", "id": 1, "model": CV_MODEL},
        gen(new_job(), model=CV_MODEL, speaker="ryan"),
    )
    assert not errors(out)
    assert h.model.calls[0]["voice"] == "ryan"
    assert h.model.calls[0]["language"] == "german"


def test_custom_voice_without_speaker_keeps_the_old_default(h):
    out = h.run(
        hello(4), {"type": "load", "id": 1, "model": CV_MODEL}, gen(new_job(), model=CV_MODEL)
    )
    assert not errors(out)
    assert h.model.calls[0]["voice"] == "serena"


def test_speaker_needs_protocol_v4(h):
    out = h.run(
        hello(3),
        {"type": "load", "id": 1, "model": CV_MODEL},
        gen(new_job(), model=CV_MODEL, speaker="ryan"),
    )
    assert errors(out) == [(10, "unsupported_capability", "speaker_unsupported")]
    assert not h.model.calls


@pytest.mark.parametrize("speaker", ["nobody", "Ryan", "", 5, ["ryan"]])
def test_unknown_or_malformed_speaker_is_rejected(h, speaker):
    out = h.run(
        hello(4),
        {"type": "load", "id": 1, "model": CV_MODEL},
        gen(new_job(), model=CV_MODEL, speaker=speaker),
    )
    assert errors(out) == [(10, "invalid_input", "invalid_speaker")]
    assert not h.model.calls


def test_speaker_on_a_model_without_fixed_voices_is_unsupported(h):
    out = h.run(hello(4), LOAD, gen(new_job(), speaker="serena"))
    assert errors(out) == [(10, "unsupported_capability", "capability_not_supported")]
    assert not h.model.calls


@pytest.mark.parametrize(
    "field",
    [("reference_audio_path", "r.wav"), ("reference_text", "x"), ("voice_design_prompt", "x")],
)
def test_speaker_excludes_the_voice_reference_fields(h, field):
    out = h.run(
        hello(4),
        {"type": "load", "id": 1, "model": CV_MODEL},
        gen(new_job(), model=CV_MODEL, speaker="ryan", **{field[0]: field[1]}),
    )
    assert errors(out) == [(10, "invalid_input", "speaker_conflict")]
    assert not h.model.calls


@pytest.mark.parametrize("combined", [True, False])
def test_directed_clone_requires_both_capabilities(h, combined):
    ref = h.base / "reference.wav"
    ref.touch()
    if combined:
        h.worker.entries[("org/fake", "base")] = ModelEntry(
            "org/fake", "base", "r1", ("tts", "voice_cloning", "voice_design")
        )
    out = h.run(
        hello(4), LOAD, gen(new_job(), reference_audio_path=ref.name, voice_design_prompt="warmer")
    )
    if combined:
        assert not errors(out)
        assert h.model.calls[0]["ref_audio"] == str(ref.resolve())
        assert h.model.calls[0]["instruct"] == "warmer"
    else:
        assert errors(out) == [(10, "unsupported_capability", "capability_not_supported")]
        assert not h.model.calls


def drama_entry(h):
    entry = ModelEntry(drama3.SOURCE_REPO, "base", "r1", ("tts", "voice_cloning", "style_prompt"))
    h.worker.entries[(drama3.SOURCE_REPO, "base")] = entry
    return {"id": drama3.SOURCE_REPO, "variant": "base", "revision": "r1"}


def drama_run(h, *messages):
    model = drama_entry(h)
    load = {"type": "load", "id": 1, "model": model}
    return h.run(hello(5), load, *[m(model) for m in messages])


def test_drama3_style_becomes_an_inline_cue_on_every_chunk(h):
    long_text = " ".join(f"Satz Nummer {i} steht hier." for i in range(30))
    out = drama_run(h, lambda m: gen(new_job(), long_text, model=m, style="whispered"))
    assert not errors(out)
    assert len(h.model.calls) > 1
    assert all(c["text"].startswith("[whispering] ") for c in h.model.calls)


@pytest.mark.parametrize(
    ("intensity", "cue"),
    [
        (0.5, "[warm, tender]"),
        (0.2, "[understated, relaxed, warm, tender]"),
        (0.9, "[heightened, warm, tender]"),
        (None, "[warm, tender]"),
    ],
)
def test_drama3_intensity_shapes_the_cue(h, intensity, cue):
    out = drama_run(
        h, lambda m: gen(new_job(), "Hallo.", model=m, style="tender", style_intensity=intensity)
    )
    assert not errors(out)
    assert h.model.calls[0]["text"] == f"{cue} Hallo."


def test_drama3_maps_every_ONML_standard_style():
    standard = {
        "neutral", "narrative", "atmospheric", "suspenseful", "thoughtful", "solemn", "friendly",
        "tender", "energetic", "angry", "ironic", "sarcastic", "resigned", "sad", "fearful",
        "urgent", "whispered", "shouted",
    }  # fmt: skip
    assert set(drama3.STYLE_CUES) == standard


@pytest.mark.parametrize(
    ("over", "code"),
    [
        ({"style": "custom-style"}, "invalid_style"),
        ({"style": 5}, "invalid_style"),
        ({"style": None, "style_intensity": 0.5}, "invalid_style"),
        ({"style": "sad", "style_intensity": 1.5}, "invalid_intensity"),
        ({"style": "sad", "style_intensity": True}, "invalid_intensity"),
        ({"style": "sad", "style_intensity": "high"}, "invalid_intensity"),
    ],
)
def test_drama3_rejects_unknown_styles_and_bad_intensity(h, over, code):
    out = drama_run(h, lambda m: gen(new_job(), model=m, **over))
    assert errors(out) == [(10, "invalid_input", code)]
    assert not h.model.calls


def test_style_on_a_model_without_cues_is_unsupported(h):
    out = h.run(hello(5), LOAD, gen(new_job(), style="sad"))
    assert errors(out) == [(10, "unsupported_capability", "style_unsupported")]
    assert not h.model.calls


def test_style_needs_protocol_version_5(h):
    model = drama_entry(h)
    load = {"type": "load", "id": 1, "model": model}
    out = h.run(hello(4), load, gen(new_job(), model=model, style="sad"))
    assert errors(out) == [(10, "unsupported_capability", "style_unsupported")]
    assert not h.model.calls


def test_without_style_the_text_is_untouched(h):
    out = drama_run(h, lambda m: gen(new_job(), "Hallo.", model=m))
    assert not errors(out)
    assert h.model.calls[0]["text"] == "Hallo."


def test_drama3_clone_needs_the_reference_transcript(h):
    (h.base / "reference.wav").touch()
    out = drama_run(h, lambda m: gen(new_job(), model=m, reference_audio_path="reference.wav"))
    assert errors(out) == [(10, "invalid_input", "reference_text_required")]
    assert not h.model.calls


def test_drama3_clone_passes_reference_and_transcript(h):
    (h.base / "reference.wav").touch()
    out = drama_run(
        h,
        lambda m: gen(
            new_job(), model=m, reference_audio_path="reference.wav", reference_text="Hallo"
        ),
    )
    assert not errors(out)
    assert h.model.calls[0]["ref_text"] == "Hallo"


def cosy_run(h, *messages):
    entry = ModelEntry(
        cosyvoice.SOURCE_REPO, "base", "r1", ("tts", "voice_cloning", "style_prompt")
    )
    h.worker.entries[(cosyvoice.SOURCE_REPO, "base")] = entry
    model = {"id": cosyvoice.SOURCE_REPO, "variant": "base", "revision": "r1"}
    (h.base / "reference.wav").touch()
    load = {"type": "load", "id": 1, "model": model}
    return h.run(hello(5), load, *[m(model) for m in messages])


def cosy_clone(**over):
    return lambda m: gen(
        new_job(),
        "Hallo. Wie geht es?",
        model=m,
        reference_audio_path="reference.wav",
        reference_text="Guten Tag",
        **over,
    )


def test_cosyvoice3_style_becomes_an_instruction_not_text(h):
    out = cosy_run(h, cosy_clone(style="friendly"))
    assert not errors(out)
    call = h.model.calls[0]
    assert call["text"] == "Hallo. Wie geht es?"
    assert call["ref_text"] == "Guten Tag"
    assert call["style_instruction"] == cosyvoice.STYLE_INSTRUCTIONS["friendly"]


def test_cosyvoice3_without_style_has_no_instruction(h):
    out = cosy_run(h, cosy_clone())
    assert not errors(out)
    assert "style_instruction" not in h.model.calls[0]


@pytest.mark.parametrize(
    ("intensity", "suffix"),
    [(0.5, ""), (None, ""), (0.2, " Keep it subtle."), (0.9, " Make it very pronounced.")],
)
def test_cosyvoice3_intensity_shapes_the_instruction(h, intensity, suffix):
    out = cosy_run(h, cosy_clone(style="urgent", style_intensity=intensity))
    assert not errors(out)
    expected = cosyvoice.STYLE_INSTRUCTIONS["urgent"] + suffix
    assert h.model.calls[0]["style_instruction"] == expected


def test_cosyvoice3_maps_every_ONML_standard_style():
    assert set(cosyvoice.STYLE_INSTRUCTIONS) == set(drama3.STYLE_CUES)


def test_cosyvoice3_needs_a_reference_with_transcript(h):
    out = cosy_run(
        h,
        lambda m: gen(new_job(), model=m),
        lambda m: gen(new_job(), model=m, reference_audio_path="reference.wav"),
    )
    assert errors(out) == [
        (10, "unsupported_capability", "reference_audio_unavailable"),
        (10, "invalid_input", "reference_text_required"),
    ]
    assert not h.model.calls


def test_cosyvoice3_prompt_puts_the_instruction_before_the_transcript():
    assert cosyvoice.prompt_text("Speak warmly.") == (
        "You are a helpful assistant. Speak warmly.<|endofprompt|>"
    )
    assert cosyvoice.prompt_text("Speak warmly.", " Guten Tag. ") == (
        "You are a helpful assistant. Speak warmly.<|endofprompt|>Guten Tag."
    )


def test_cosyvoice3_trim_silence_cuts_quiet_edges():
    import numpy as np

    rate = cosyvoice.SAMPLE_RATE
    tone = 0.5 * np.sin(np.linspace(0, 2000 * np.pi, rate)).astype("float32")
    silence = np.zeros(rate // 2, dtype="float32")
    trimmed = cosyvoice.trim_silence(np.concatenate([silence, tone, silence]))
    assert rate <= len(trimmed) < rate + rate // 10


def ming_run(h, *messages):
    entry = ModelEntry(
        ming3.SOURCE_REPO, "base", "r1", ("tts", "voice_cloning", "voice_design", "style_prompt")
    )
    h.worker.entries[(ming3.SOURCE_REPO, "base")] = entry
    model = {"id": ming3.SOURCE_REPO, "variant": "base", "revision": "r1"}
    (h.base / "reference.wav").touch()
    load = {"type": "load", "id": 1, "model": model}
    return h.run(hello(5), load, *[m(model) for m in messages])


def test_ming3_always_speaks_german(h):
    long_text = " ".join(f"Satz Nummer {i} steht hier." for i in range(30))
    out = ming_run(h, lambda m: gen(new_job(), long_text, model=m))
    assert not errors(out)
    assert len(h.model.calls) > 1
    assert all(c["lang_code"] == "de" for c in h.model.calls)
    assert all("instruct" not in c for c in h.model.calls)


def test_ming3_style_becomes_an_instruct_option_not_text(h):
    out = ming_run(h, lambda m: gen(new_job(), "Hallo.", model=m, style="whispered"))
    assert not errors(out)
    call = h.model.calls[0]
    assert call["text"] == "Hallo."
    assert call["instruct"] == cosyvoice.STYLE_INSTRUCTIONS["whispered"]
    assert call["lang_code"] == "de"


def test_ming3_joins_voice_design_and_style_in_one_instruct(h):
    out = ming_run(
        h,
        lambda m: gen(
            new_job(),
            "Hallo.",
            model=m,
            capability="voice_design",
            voice_design_prompt="Ruhige, tiefe Frauenstimme.",
            style="friendly",
            style_intensity=0.9,
        ),
    )
    assert not errors(out)
    expected = cosyvoice.instruction_for("friendly", 0.9)
    assert h.model.calls[0]["instruct"] == f"Ruhige, tiefe Frauenstimme. {expected}"


def test_ming3_clones_without_a_transcript(h):
    out = ming_run(
        h, lambda m: gen(new_job(), "Hallo.", model=m, reference_audio_path="reference.wav")
    )
    assert not errors(out)
    call = h.model.calls[0]
    assert call["ref_audio"] == str((h.base / "reference.wav").resolve())
    assert "ref_text" not in call
    assert call["lang_code"] == "de"


def test_ming3_rejects_unknown_styles(h):
    out = ming_run(h, lambda m: gen(new_job(), "Hallo.", model=m, style="mumbled"))
    assert errors(out) == [(10, "invalid_input", "invalid_style")]
    assert not h.model.calls


def test_remote_models_are_not_announced():
    keys = load_entries(DEFAULT_MANIFEST_DIR)
    assert ("google/gemini-3.8-flash-tts", "voice_design") not in keys
