#!/usr/bin/env bash
# Reproducible CycloneDX SBOM for the nifelheim CLI (Cargo.lock as the only input).
# Needs: cargo-cyclonedx (cargo install cargo-cyclonedx), python3.
# Output: dist/sbom/nifelheim-cli.cdx.json (+ .sha256 of the normalised content:
# serial number and timestamp are random per run and are blanked for the hash).
set -euo pipefail
cd "$(dirname "$0")/.."

command -v cargo-cyclonedx >/dev/null || { echo "cargo-cyclonedx is not installed" >&2; exit 2; }

out=dist/sbom
mkdir -p "$out"
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT

cargo metadata --locked --format-version 1 --offline >/dev/null
cargo cyclonedx --manifest-path apps/nifelheim-cli/Cargo.toml --format json \
  --describe binaries --all
# cargo-cyclonedx writes one file per binary next to each manifest; keep the CLI's.
mv apps/nifelheim-cli/nifelheim_bin.cdx.json "$tmp/sbom.json"
rm -f apps/*/*_bin.cdx.json crates/*/*_bin.cdx.json

python3 -I - "$tmp/sbom.json" "$out/nifelheim-cli.cdx.json" "$out/nifelheim-cli.cdx.sha256" <<'PY'
import hashlib, json, sys
src, dst, digest = sys.argv[1:4]
bom = json.load(open(src))
# Absolute build paths would leak the local user directory: keep only relative information.
def scrub(node):
    if isinstance(node, dict):
        return {k: scrub(v) for k, v in node.items()}
    if isinstance(node, list):
        return [scrub(v) for v in node]
    if isinstance(node, str) and node.startswith("path+file://"):
        return "path+file://workspace"
    return node
bom = scrub(bom)
json.dump(bom, open(dst, "w"), indent=2, sort_keys=True)
norm = json.loads(json.dumps(bom))
norm.pop("serialNumber", None)
norm.get("metadata", {}).pop("timestamp", None)
h = hashlib.sha256(json.dumps(norm, sort_keys=True).encode()).hexdigest()
open(digest, "w").write(h + "  nifelheim-cli.cdx.json (normalised)\n")
print(h, len(bom.get("components", [])), "components")
PY
echo "SBOM written to $out"
