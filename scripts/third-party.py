#!/usr/bin/env python3 -I
"""Writes dist/third-party-licenses.md: name, version, SPDX licence and source of every third-party
component that ends up in the CLI (Rust crates, normal dependencies only) and in the model worker
(Python packages from workers/mlx-python/.venv, if it exists, otherwise name and version from uv.lock).

The licence texts themselves are not copied here: for each licence the upstream archive of the
crate/package has to be attached at release time (open item, see docs/supply-chain.md).
"""
import json
import subprocess
import sys
import tomllib
from importlib import metadata
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
meta = json.loads(subprocess.run(
    ["cargo", "metadata", "--locked", "--offline", "--format-version", "1", "--filter-platform", "aarch64-apple-darwin"],
    cwd=ROOT, capture_output=True, text=True, check=True).stdout)
pk = {p["id"]: p for p in meta["packages"]}
nodes = {n["id"]: n for n in meta["resolve"]["nodes"]}
root = next(p["id"] for p in meta["packages"] if p["name"] == "nifelheim-cli")
seen, todo = set(), [root]
while todo:
    i = todo.pop()
    if i in seen:
        continue
    seen.add(i)
    for d in nodes[i]["deps"]:
        if any(k["kind"] is None for k in d["dep_kinds"]):  # normal dependency
            todo.append(d["pkg"])
rows = sorted((pk[i]["name"], pk[i]["version"], pk[i].get("license") or "UNKNOWN", pk[i].get("repository") or "")
              for i in seen if pk[i]["source"] is not None)
own = sorted(pk[i]["name"] for i in seen if pk[i]["source"] is None)

out = ["# Drittanbieter-Lizenzen (erzeugt mit scripts/third-party.py)", "",
       f"Rust-Crates im Abhängigkeitsbaum der CLI (normale Abhängigkeiten, aarch64-apple-darwin, `Cargo.lock`): {len(rows)}. "
       f"Eigene Crates ({len(own)}) sind Apache-2.0.", "",
       "| Crate | Version | Lizenz (SPDX) | Quelle |", "| --- | --- | --- | --- |"]
out += [f"| {n} | {v} | {l} | {r} |" for n, v, l, r in rows]

lock = tomllib.loads((ROOT / "workers/mlx-python/uv.lock").read_text())
py = []
for p in lock["package"]:
    if p["name"] == "nifelheim-mlx-worker":
        continue
    py.append([p["name"], p["version"], ""])
venv = next((ROOT / "workers/mlx-python/.venv/lib").glob("python3*/site-packages"), None)
if venv:
    dists = {d.metadata["Name"].lower().replace("_", "-"): d for d in metadata.distributions(path=[str(venv)])}
    for row in py:
        d = dists.get(row[0].lower().replace("_", "-"))
        if d:
            lic = d.metadata.get("License-Expression") or d.metadata.get("License") or ""
            if not lic or len(lic) > 60:
                cls = [c.split("::")[-1].strip() for c in d.metadata.get_all("Classifier") or [] if c.startswith("License ::")]
                lic = "; ".join(cls) or (lic[:60] + "…" if lic else "UNKNOWN")
            row[2] = lic.replace("\n", " ")
out += ["", f"## Python-Pakete des Modell-Workers (`uv.lock`, {len(py)} Pakete)", "",
        "Lizenzangabe aus den Paket-Metadaten der lokalen `.venv`" + ("" if venv else " (keine `.venv` gefunden: Lizenzspalte leer)") +
        ". Metadaten sind Selbstauskünfte der Pakete, keine Prüfung.", "",
        "| Paket | Version | Lizenz laut Metadaten |", "| --- | --- | --- |"]
out += [f"| {n} | {v} | {l or '–'} |" for n, v, l in sorted(py)]
dst = ROOT / "dist"
dst.mkdir(exist_ok=True)
(dst / "third-party-licenses.md").write_text("\n".join(out) + "\n")
print(f"dist/third-party-licenses.md: {len(rows)} crates, {len(py)} python packages")
