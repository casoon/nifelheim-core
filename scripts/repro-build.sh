#!/usr/bin/env bash
# Builds the CLI twice from scratch (two fresh target directories, locked dependencies, path prefixes
# remapped) and compares the SHA-256 of the binaries. Exit 0 = identical, 1 = different, 2 = build failed.
# Takes a few minutes. It proves bit-identical output on THIS machine and toolchain only; it does not
# replace a check on a second machine or in a clean CI runner.
set -euo pipefail
cd "$(dirname "$0")/.."
root=$(pwd)
export SOURCE_DATE_EPOCH=${SOURCE_DATE_EPOCH:-$(git log -1 --format=%ct)}
export CARGO_INCREMENTAL=0
export RUSTFLAGS="--remap-path-prefix=$root=/src --remap-path-prefix=${CARGO_HOME:-$HOME/.cargo}=/cargo --remap-path-prefix=$HOME=/home"

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
for n in 1 2; do
  echo "build $n"
  CARGO_TARGET_DIR="$work/t$n" cargo build --release --locked -p nifelheim-cli >/dev/null || exit 2
done
a=$(shasum -a 256 "$work/t1/release/nifelheim" | cut -d' ' -f1)
b=$(shasum -a 256 "$work/t2/release/nifelheim" | cut -d' ' -f1)
echo "build 1: $a"
echo "build 2: $b"
rustc -V; cargo -V
if [ "$a" = "$b" ]; then echo "reproducible on this machine"; else echo "NOT reproducible"; exit 1; fi
