# Short story example

A short original English text with a narrator and two roles (Hollis, the ferryman, and Ines, a passenger). It exercises the whole audiobook pipeline with the **mock engine**: no model download, no worker, no GPU. The mock engine writes a synthetic tone of the right length instead of speech, so the output is not audible speech. It shows the commands, the files and the exports, not the voice quality.

| File | What it is |
| --- | --- |
| `story.md` | The manuscript as plain Markdown (chapters as headings). |
| `story.onml` | The same text as an ONML 1.0 directing document: three roles, styles per line, pauses. |
| `story.typ` | The same text as a Typst manuscript with the `nifelheim` function set (`#role`, `#say`, `#pause`). Read by `onml import`; Typst itself is not needed. |
| `casting.json` | Snapshot of the casting the run below writes (ensemble mode, one voice per role). The voice ids are local to the data directory of the run that produced it; `run.sh` creates its own. |
| `run.sh` | All steps below in one script. |
| `../mock-setup.sh` | Creates a throwaway data directory with a fake catalog model, so that `--engine mock` has a model to point at. |

The text is original to this repository and released under the repository licence.

## Requirements

- Rust toolchain (see the repository README).
- `ffmpeg` and `ffprobe` on `PATH` for the chapter MP3s and the M4B. Without them the export fails; add `--no-mp3 --no-m4b` to the export command to get the WAV master and the time map only.
- No model, no `uv`, no Python worker.

## Run it

```bash
examples/short-story/run.sh /tmp/nifelheim-demo
```

The script builds and runs the CLI through `cargo run -p nifelheim-cli --`; set `NIFELHEIM=/path/to/nifelheim` to use a built binary. With an already built debug binary the run took about 18 seconds on the author's machine (release builds were not timed); the first `cargo run` additionally compiles the workspace. The export, with its loudness pass and MP3/M4B encoding, dominates the runtime.

## The steps by hand

```bash
nf() { cargo run -q -p nifelheim-cli -- "$@"; }       # or: nf() { nifelheim "$@"; }
. examples/mock-setup.sh /tmp/nifelheim-demo           # sets NIFELHEIM_DATA_DIR and NIFELHEIM_MANIFEST_DIR
ONML=examples/short-story/story.onml
```

`mock-setup.sh` writes a manifest for a fake model `mock-tts` and a placeholder weights file into the demo directory and exports `NIFELHEIM_MANIFEST_DIR` (replaces the model catalog) and `NIFELHEIM_DATA_DIR`. The mock engine still checks the model files against the manifest hashes, which is why the fake model has to exist.

**1. Validate the directing document**

```bash
nf onml validate $ONML                                  # valid   (exit 0; 3 if invalid)
```

**2. Accept the terms of use** (once per data directory; a person does this)

```bash
nf terms accept --yes
```

**3. Create three voices.** The mock engine's output serves as the reference recording; the quality warnings (`noisy`, `too_short`) about the synthetic tone are expected.

```bash
nf speak --model mock-tts --engine mock --out /tmp/nifelheim-demo/reference.wav "A reference tone for the mock voices."
for role in narrator hollis ines; do
  nf voices import /tmp/nifelheim-demo/reference.wav --name $role --confirm \
    --origin "mock engine output" --authorization "synthetic test tone"
done
```

`speak` creates the default project of the data directory; its id is the one the next commands need:

```bash
PROJECT=$(nf --json jobs list | python3 -c 'import json,sys; print(json.load(sys.stdin)[0]["project_id"])')
```

**4. Cast the roles** (*Bearbeiten*: explicit bindings; `cast auto` is the *Automatik* variant)

```bash
nf cast --project $PROJECT options --model mock-tts
nf cast --project $PROJECT mode ensemble
nf cast --project $PROJECT --onml $ONML set role:narrator <voice-id>      # voice ids from `nf voices list`
nf cast --project $PROJECT --onml $ONML set role:hollis   <voice-id>
nf cast --project $PROJECT --onml $ONML set role:ines     <voice-id>
nf cast --project $PROJECT --onml $ONML check            # ready
```

The result is `casting.json` in the project directory (compare the one in this folder).

**5. Render, release, export**

```bash
nf audiobook render --project $PROJECT --onml $ONML --engine mock --quality-check    # rendered 12
nf production approve --project $PROJECT --onml $ONML --all                         # approved 12
nf audiobook export --project $PROJECT --onml $ONML --name last-ferry
nf audiobook timemap --project $PROJECT --name last-ferry                            # timemap consistent with the master
```

The export gate refuses unreleased segments, which is why the approval step is there. In real work a person listens before approving; here the segments are only checked by signal tests. The export writes, below `<data dir>/projects/<project dir>/exports/last-ferry/`: `master.wav`, `chapters/01-c1.mp3`, `chapters/02-c2.mp3`, `book.m4b`, `timemap.json` (segments, pauses and chapters in master frames; schema in [`docs/schema/`](../../docs/schema/nifelheim-timemap-1.schema.json)) and `export-report.json`.

**6. Other formats**

```bash
nf onml ssml $ONML > last-ferry.ssml                    # SSML subset on stdout, loss report on stderr
nf onml import examples/short-story/story.typ --out from-typst.onml --lang en --title "The Last Ferry"
nf onml validate from-typst.onml                        # the Typst manuscript becomes a baseline ONML document
nf onml import examples/short-story/story.md  --out from-md.onml  --lang en --title "The Last Ferry"
```

The imports write an ONML draft plus a source map next to it. Compared with `story.onml`, the Typst import keeps the roles and styles written in `story.typ`; the Markdown import has only the narrator, which is the baseline you direct by hand.

## Last run

On the machine this was written on, with a debug build and ffmpeg installed: `rendered 12`, `approved 12`, loudness `-18.0 LUFS` within target, `timemap 2946240 frames (61380 ms), 2 chapters, 15 items`, `timemap consistent with the master`. The duration is that of the mock tone, not of speech.

## With a real model

Replace the setup by `nifelheim models install <id>` and the worker (see [docs/installation.md](../../docs/installation.md)), import real, consented reference recordings or use a model's built-in speakers, and pass `--engine worker` to `audiobook render` (the `--engine` default of that command is `mock`).
