#!/usr/bin/env bash
# Fresh export of the working tree as a git repository with exactly one initial commit.
set -euo pipefail

usage() {
  cat <<'USAGE'
Usage: scripts/fresh-export.sh [-h|--help] TARGET_DIR

Exports the tracked, non-ignored files (git ls-files) of the current working tree to
TARGET_DIR and creates a new git repository there (branch main) with ONE commit
"Initial commit". Author and committer come from NIFELHEIM_EXPORT_NAME and
NIFELHEIM_EXPORT_EMAIL, or else from user.name and user.email of the source repository;
they are set for this commit only and no git configuration is changed. Afterwards
scripts/check-leaks.py runs in the target (NIFELHEIM_LEAK_TERMS and NIFELHEIM_LEAK_TERMS_FROM
are taken from the environment); its exit code is the script's (0 = no finding, 1 = findings).

TARGET_DIR must not exist or must be empty and must not lie inside the source repository.
The script never pushes, adds no remote and does not change the source repository.
USAGE
}

case "${1:-}" in
  -h|--help) usage; exit 0 ;;
esac
if [ "$#" -ne 1 ] || [ -z "$1" ]; then usage >&2; exit 2; fi

src="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd -P)"
mkdir -p "$1"
dest="$(cd "$1" && pwd -P)"

case "$dest/" in
  "$src"/*) echo "error: target lies inside the source repository: $dest" >&2; exit 2 ;;
esac
if [ -n "$(ls -A "$dest")" ]; then
  echo "error: target is not empty: $dest" >&2; exit 2
fi

# Skip tracked files that are missing from the working tree (deleted, not staged).
(
  cd "$src"
  git ls-files -z --cached --exclude-standard | while IFS= read -r -d '' f; do
    [ -e "$f" ] || [ -L "$f" ] && printf '%s\0' "$f"
  done | tar --null -T - -cf -
) | tar -xf - -C "$dest"

name="${NIFELHEIM_EXPORT_NAME:-$(git -C "$src" config user.name || true)}"
email="${NIFELHEIM_EXPORT_EMAIL:-$(git -C "$src" config user.email || true)}"
if [ -z "$name" ] || [ -z "$email" ]; then
  echo "error: set NIFELHEIM_EXPORT_NAME and NIFELHEIM_EXPORT_EMAIL or git user.name/user.email" >&2; exit 2
fi

cd "$dest"
git init -q -b main
git add -A
GIT_AUTHOR_NAME="$name" GIT_AUTHOR_EMAIL="$email" \
GIT_COMMITTER_NAME="$name" GIT_COMMITTER_EMAIL="$email" \
  git -c commit.gpgsign=false commit -q -m "Initial commit"
echo "Export: $dest ($(git rev-list --count HEAD) commit, $(git ls-files | wc -l | tr -d ' ') files)"

echo "Leak gate:"
rc=0
python3 scripts/check-leaks.py || rc=$?
echo "Leak gate exit code: $rc"
exit "$rc"
