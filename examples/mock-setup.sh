#!/bin/sh
# Prepares a throwaway data directory with a fake catalog model ("mock-tts") so that the
# examples run with `--engine mock`: no download, no worker, no real model.
#
#   . examples/mock-setup.sh /tmp/nifelheim-demo     # sets the three variables below
#
# The mock engine writes a synthetic tone instead of speech. The model files are still
# checked against the manifest hashes, so the fake model has to exist on disk.
set -eu

WORK="${1:?usage: . examples/mock-setup.sh <work-dir>}"
REVISION=aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa
MODEL_DIR="$WORK/data/models/mock--tts/$REVISION"

mkdir -p "$MODEL_DIR" "$WORK/manifests"
printf 'mock model weights' > "$MODEL_DIR/weights.bin"
SIZE=$(wc -c < "$MODEL_DIR/weights.bin" | tr -d ' ')
SHA=$(shasum -a 256 "$MODEL_DIR/weights.bin" | cut -d' ' -f1)

cat > "$WORK/manifests/mock.json" <<JSON
{
  "schema_version": 1,
  "id": "mock-tts",
  "variant": "base",
  "quantization": "8bit",
  "display_name": "Mock (no real model)",
  "source_repo": "mock/tts",
  "revision": "$REVISION",
  "files": [{ "path": "weights.bin", "size_bytes": $SIZE, "sha256": "$SHA" }],
  "size_bytes": $SIZE,
  "license": { "spdx": "Apache-2.0", "notice": "" },
  "commercial_status": "allowed",
  "languages": ["de", "en"],
  "capabilities": ["tts", "voice_cloning"],
  "peak_ram_mb": 100,
  "runtime": { "name": "mock", "tested_version": "1" },
  "min_macos": null
}
JSON

export NIFELHEIM_DATA_DIR="$WORK/data"
export NIFELHEIM_MANIFEST_DIR="$WORK/manifests"
