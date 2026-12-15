#!/bin/sh
# Runs the short-story example end to end with the mock engine (no model download, no worker).
#
#   examples/short-story/run.sh [work-dir]
#
# Needs only the repository (Rust toolchain). ffmpeg/ffprobe on PATH are needed for the MP3 and
# M4B files; without them, remove the export step or pass --no-mp3 --no-m4b to it.
# Set NIFELHEIM to an installed binary to skip `cargo run`, e.g. NIFELHEIM=nifelheim.
set -eu

HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/../.." && pwd)
WORK="${1:-$(mktemp -d)}"
NIFELHEIM="${NIFELHEIM:-cargo run -q --manifest-path $ROOT/Cargo.toml -p nifelheim-cli --}"
nf() { $NIFELHEIM "$@"; }

. "$ROOT/examples/mock-setup.sh" "$WORK"      # fake catalog model + data dir + env variables
ONML="$HERE/story.onml"
echo "work dir: $WORK"

# 1. Check the directing file.
nf onml validate "$ONML"

# 2. Accept the terms of use (a person does this once per data directory).
nf terms accept --yes

# 3. A reference recording for three mock voices. The mock engine writes a synthetic tone,
#    which is all the voice import needs here; the "too short" and "noisy" warnings are expected.
nf speak --model mock-tts --engine mock --out "$WORK/reference.wav" "A reference tone for the mock voices."
PROJECT=$(nf --json jobs list | python3 -c 'import json,sys; print(json.load(sys.stdin)[0]["project_id"])')
for role in narrator hollis ines; do
  nf voices import "$WORK/reference.wav" --name "$role" --confirm \
    --origin "mock engine output" --authorization "synthetic test tone"
done

# 4. Casting: one voice per role, ensemble mode.
voice_id() { nf --json voices list | python3 -c "import json,sys; print([v['id'] for v in json.load(sys.stdin)['voices'] if v['name']=='$1'][0])"; }
nf cast --project "$PROJECT" options --model mock-tts
nf cast --project "$PROJECT" mode ensemble
for role in narrator hollis ines; do
  nf cast --project "$PROJECT" --onml "$ONML" set "role:$role" "$(voice_id "$role")"
done
nf cast --project "$PROJECT" --onml "$ONML" check

# 5. Render with the signal check, release (a human step in real work), export, verify the time map.
nf audiobook render --project "$PROJECT" --onml "$ONML" --engine mock --quality-check
nf production approve --project "$PROJECT" --onml "$ONML" --all
nf audiobook export --project "$PROJECT" --onml "$ONML" --name last-ferry
nf audiobook timemap --project "$PROJECT" --name last-ferry

# 6. SSML export of the same document, and the Typst variant of the manuscript.
nf onml ssml "$ONML" > "$WORK/last-ferry.ssml"
nf onml import "$HERE/story.typ" --out "$WORK/from-typst.onml" --lang en --title "The Last Ferry"
nf onml validate "$WORK/from-typst.onml"
cp "$WORK"/data/projects/*/casting.json "$WORK/casting.json"

echo
echo "exports: $(ls -d "$WORK"/data/projects/*/exports/last-ferry)"
