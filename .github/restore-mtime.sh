#!/usr/bin/env bash
# Lets Cargo reuse cached builds of our own crates (above all the huge generated UI crate).
# Cargo decides freshness of workspace crates by file mtime, and a fresh checkout makes every file
# newer than the cache. So we remember which commit a cache was built from, and after restoring it
# date every file that is unchanged since that commit far in the past; changed files keep "now".
#   record   after the build: store HEAD next to the cache (~/.cargo/git survives rust-cache cleanup)
#   restore  after rust-cache restored: backdate the files unchanged since the stored commit
# Needs full history (actions/checkout fetch-depth: 0). Without a usable stamp it does nothing,
# which only costs a rebuild, never a stale one.
set -euo pipefail
export LC_ALL=C
stamp="${CARGO_HOME:-$HOME/.cargo}/git/hba-cache-commit"

case "${1:-}" in
  record)
    mkdir -p "$(dirname "$stamp")"
    git rev-parse HEAD > "$stamp"
    ;;
  restore)
    [ -f "$stamp" ] || { echo "no cache stamp: full build"; exit 0; }
    base=$(cat "$stamp")
    git cat-file -e "$base^{commit}" 2>/dev/null || { echo "stamp $base not in history: full build"; exit 0; }
    changed=$(git diff --name-only "$base" HEAD | sort)
    echo "cache built from $base; $(printf '%s' "$changed" | grep -c . || true) file(s) changed since"
    comm -23 <(git ls-files | sort) <(printf '%s\n' "$changed") | tr '\n' '\0' | xargs -0 touch -t 200001010000
    ;;
  *)
    echo "usage: $0 record|restore" >&2
    exit 2
    ;;
esac
