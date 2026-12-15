#!/usr/bin/env python3 -I
"""Release gate for the public core: scan the working tree AND the reachable git history.

Finds local user paths, home directory names, e-mail addresses, private texts and media
(by extension and by name), large binaries and tokens. Exit code 0 = no findings,
1 = findings, 2 = usage or environment error. It never rewrites history.

Usage:  scripts/check-leaks.py [--allow FILE] [--max-blob-kib N] [--terms-from DIR ...]
                               [--no-history] [--json]

Allowlist (default scripts/check-leaks.allow), one entry per line, '#' starts a comment:
    <kind> <path-glob> [<regex>]
kinds: path, home, email, term, file, binary, token, identity. The glob is matched against the
repository path (fnmatch, '*' crosses '/'). The optional regex must match the offending text.
Findings carry the commit (or WORKTREE), the path and a shortened excerpt; tokens are masked.
"""
import argparse
import fnmatch
import getpass
import json
import os
import re
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent

PRIVATE_EXT = {
    ".wav", ".mp3", ".m4b", ".m4a", ".flac", ".ogg", ".opus", ".aiff", ".mp4", ".mov", ".mkv",
    ".webm", ".epub", ".typ", ".pdf", ".docx", ".odt", ".srt", ".vtt",
}
PATH_RES = [
    ("/Users/<name>", re.compile(r"/Users/[A-Za-z0-9._-]+")),
    ("/home/<name>", re.compile(r"/home/[a-z_][a-z0-9_-]*/")),
    ("C:\\Users", re.compile(r"[A-Za-z]:\\Users\\[A-Za-z0-9._ -]+")),
    ("~/GitHub", re.compile(r"~/(GitHub|Dropbox|Library/Application Support/[A-Za-z]+)")),
    ("/private/var", re.compile(r"/private/var/folders/")),
]
EMAIL_RE = re.compile(r"[A-Za-z0-9._%+-]+@[A-Za-z0-9-]+(?:\.[A-Za-z0-9-]+)*\.[A-Za-z]{2,}")
TOKEN_RES = [
    ("github token", re.compile(r"\bgh[pousr]_[A-Za-z0-9]{36,}\b")),
    ("github pat", re.compile(r"\bgithub_pat_[A-Za-z0-9_]{40,}\b")),
    ("huggingface token", re.compile(r"\bhf_[A-Za-z0-9]{30,}\b")),
    ("aws key id", re.compile(r"\bAKIA[0-9A-Z]{16}\b")),
    ("private key", re.compile(r"-----BEGIN [A-Z ]*PRIVATE KEY-----")),
    ("api key (sk-)", re.compile(r"\bsk-[A-Za-z0-9_-]{24,}\b")),
    ("slack token", re.compile(r"\bxox[abprs]-[A-Za-z0-9-]{10,}\b")),
    ("jwt", re.compile(r"\beyJ[A-Za-z0-9_-]{10,}\.eyJ[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,}\b")),
    ("assigned secret", re.compile(
        r"""(?i)\b(?:api[_-]?key|secret|passwd|password|token)\b["']?\s*[:=]\s*["'][^"'\s]{16,}["']""")),
]
# Private names are never written into this public file. Pass them at run time with --term,
# NIFELHEIM_LEAK_TERMS (comma separated) or directories whose entry names count as private names
# (--terms-from, or NIFELHEIM_LEAK_TERMS_FROM separated by the OS path separator).
FIXED_TERMS = []


def run(*args, text=True):
    r = subprocess.run(["git", "-C", str(ROOT), *args], capture_output=True, text=text, check=False)
    if r.returncode != 0:
        sys.exit(f"git {' '.join(args)} failed: {r.stderr.strip() if text else r.stderr[:200]!r}")
    return r.stdout


def load_allow(path):
    entries = []
    if not path.exists():
        return entries
    for n, line in enumerate(path.read_text().splitlines(), 1):
        line = line.strip()
        if not line or line.startswith("#"):
            continue
        parts = line.split(None, 2)
        if len(parts) < 2:
            sys.exit(f"{path}:{n}: expected '<kind> <glob> [<regex>]'")
        entries.append((parts[0], parts[1], re.compile(parts[2]) if len(parts) == 3 else None))
    return entries


class Scanner:
    def __init__(self, allow, terms, homes, max_blob):
        self.allow, self.homes, self.max_blob = allow, homes, max_blob
        self.term_res = [re.compile(r"(?<![A-Za-z0-9])" + re.escape(t) + r"(?![A-Za-z0-9])", re.I)
                         for t in sorted(set(terms), key=str.lower)]
        self.findings = []
        self.seen = set()

    def allowed(self, kind, path, text):
        for k, glob, rx in self.allow:
            if k == kind and fnmatch.fnmatch(path, glob) and (rx is None or rx.search(text)):
                return True
        return False

    def add(self, kind, where, path, text, line=None):
        if self.allowed(kind, path, text):
            return
        key = (kind, where, path, text, line)
        if key in self.seen:
            return
        self.seen.add(key)
        self.findings.append({"kind": kind, "where": where, "path": path, "line": line, "text": text})

    def check_line(self, where, path, line_no, line):
        for label, rx in PATH_RES:
            for m in rx.finditer(line):
                self.add("path", where, path, f"{label}: {m.group(0)}", line_no)
        for m in EMAIL_RE.finditer(line):
            self.add("email", where, path, m.group(0), line_no)
        for label, rx in TOKEN_RES:
            for m in rx.finditer(line):
                s = m.group(0)
                self.add("token", where, path, f"{label}: {s[:6]}...({len(s)} chars)", line_no)
        for h in self.homes:
            if re.search(r"(?<![A-Za-z0-9])" + re.escape(h) + r"(?![A-Za-z0-9])", line):
                self.add("home", where, path, f"home directory name '{h}'", line_no)
        for rx in self.term_res:
            m = rx.search(line)
            if m:
                self.add("term", where, path, f"private name '{m.group(0)}'", line_no)

    def check_path(self, where, path, size=None):
        low = path.lower()
        ext = os.path.splitext(low)[1]
        if ext in PRIVATE_EXT:
            self.add("file", where, path, f"{ext} file (private text or media unless allowlisted)")
        for rx in self.term_res:
            m = rx.search(path)
            if m:
                self.add("term", where, path, f"private name '{m.group(0)}' in the file name")
        if size is not None and size > self.max_blob:
            self.add("binary", where, path, f"{size // 1024} KiB blob exceeds {self.max_blob // 1024} KiB")


def scan_worktree(sc):
    names = run("ls-files", "-z", "--cached", "--others", "--exclude-standard").split("\0")
    for rel in filter(None, names):
        p = ROOT / rel
        if not p.is_file() or p.is_symlink():
            continue
        size = p.stat().st_size
        sc.check_path("WORKTREE", rel, size)
        data = p.read_bytes()
        if b"\0" in data[:8192]:
            continue
        for n, line in enumerate(data.decode("utf-8", "replace").splitlines(), 1):
            sc.check_line("WORKTREE", rel, n, line)


def scan_history(sc):
    # Names and sizes of every reachable blob.
    objs = run("rev-list", "--objects", "--all").splitlines()
    named = {}
    for line in objs:
        sha, _, path = line.partition(" ")
        if path:
            named.setdefault(sha, set()).add(path)
    shas = "\n".join(named) + "\n"
    out = subprocess.run(["git", "-C", str(ROOT), "cat-file", "--batch-check=%(objectname) %(objecttype) %(objectsize)"],
                         input=shas, capture_output=True, text=True, check=True).stdout
    for line in out.splitlines():
        sha, typ, size = line.split()
        if typ != "blob":
            continue
        for path in named[sha]:
            sc.check_path(f"blob {sha[:10]}", path, int(size))
    # Added lines of every commit, with commit identities.
    log = subprocess.run(
        ["git", "-C", str(ROOT), "log", "--all", "--no-color", "--no-ext-diff", "-p", "-U0",
         "--format=\x01%H %ae %ce"], capture_output=True, check=True).stdout
    commit, path, line_no = "?", "?", None
    for raw in log.split(b"\n"):
        if raw.startswith(b"\x01"):
            fields = raw[1:].decode("utf-8", "replace").split()
            commit = fields[0][:10]
            for email in set(fields[1:]):
                sc.add("identity", "commits", "(commit metadata)", email)
            continue
        if raw.startswith(b"+++ "):
            path = raw[4:].decode("utf-8", "replace")
            path = path[2:] if path.startswith("b/") else path
            continue
        if raw.startswith(b"@@"):
            m = re.search(rb"\+(\d+)", raw)
            line_no = int(m.group(1)) if m else None
            continue
        if raw.startswith(b"+") and not raw.startswith(b"+++"):
            sc.check_line(commit, path, line_no, raw[1:].decode("utf-8", "replace"))
            if line_no is not None:
                line_no += 1


def private_names(dirs):
    names = []
    for d in dirs:
        d = Path(d).expanduser()
        if not d.is_dir():
            print(f"note: --terms-from {d} does not exist, skipped", file=sys.stderr)
            continue
        for child in d.iterdir():
            stem = child.name if child.is_dir() else child.stem
            if len(stem) >= 5 and not stem.startswith(".") and stem.lower() not in {"output", "readme", "claude", "changelog"}:
                names.append(stem)
    return names


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--allow", default=str(ROOT / "scripts" / "check-leaks.allow"))
    ap.add_argument("--max-blob-kib", type=int, default=1024)
    ap.add_argument("--terms-from", action="append", default=None,
                    help="directory whose entry names count as private names (default: NIFELHEIM_LEAK_TERMS_FROM)")
    ap.add_argument("--term", action="append", default=[], help="extra private name to search for (repeatable)")
    ap.add_argument("--no-history", action="store_true", help="working tree only (never use for a release)")
    ap.add_argument("--json", action="store_true")
    a = ap.parse_args()

    if not (ROOT / ".git").exists():
        sys.exit("not a git checkout")
    dirs = a.terms_from if a.terms_from is not None else [Path(d) for d in os.environ.get("NIFELHEIM_LEAK_TERMS_FROM", "").split(os.pathsep) if d]
    # Generic accounts of CI runners and containers are no personal names; "runner" (GitHub
    # Actions) is also an ordinary word in the code.
    generic = {"runner", "root", "ubuntu", "admin", "user", "vscode", "codespace"}
    homes = {h for h in {getpass.getuser(), Path.home().name, os.environ.get("USER", "")} if len(h) >= 4 and h not in generic}
    sc = Scanner(load_allow(Path(a.allow)), FIXED_TERMS + [t for t in os.environ.get("NIFELHEIM_LEAK_TERMS", "").split(",") if t] + a.term + private_names(dirs), homes, a.max_blob_kib * 1024)
    scan_worktree(sc)
    if not a.no_history:
        scan_history(sc)

    if a.json:
        print(json.dumps({"findings": sc.findings, "history_scanned": not a.no_history}, indent=2))
    else:
        order = ["token", "home", "path", "email", "identity", "file", "binary", "term"]
        for f in sorted(sc.findings, key=lambda f: (order.index(f["kind"]), f["path"], f["where"], f["line"] or 0)):
            loc = f"{f['path']}:{f['line']}" if f["line"] else f["path"]
            print(f"{f['kind']:9} {f['where']:12} {loc}  {f['text'][:120]}")
        kinds = {}
        for f in sc.findings:
            kinds[f["kind"]] = kinds.get(f["kind"], 0) + 1
        mode = "working tree only" if a.no_history else "working tree and reachable history"
        print(f"\ncheck-leaks ({mode}): {len(sc.findings)} finding(s) {kinds if kinds else ''}")
    sys.exit(1 if sc.findings else 0)


if __name__ == "__main__":
    main()
