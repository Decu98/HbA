#!/usr/bin/env bash
# Release versioning for .github/workflows/release.yml (needs full history and tags).
#   next-version.sh          print tag=, version=, exists= for the next release
#   next-version.sh stamp V  write version V into Cargo.toml and the workspace's Cargo.lock entries
set -euo pipefail

if [ "${1:-}" = stamp ]; then
  v="$2"
  perl -pi -e "s/^version = \"[^\"]*\"/version = \"$v\"/" Cargo.toml
  perl -0pi -e "s/(name = \"hba(?:-core|-ui)?\"\r?\nversion = )\"[^\"]*\"/\${1}\"$v\"/g" Cargo.lock
  grep -n "^version = \"$v\"" Cargo.toml
  exit 0
fi

cargo_v=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -n1)
last=$(git tag -l 'v[0-9]*' --sort=-v:refname | head -n1)

if [ -z "$last" ]; then
  v="$cargo_v"
else
  lv="${last#v}"
  # Nothing in the app changed since the last release: nothing to ship.
  if git diff --quiet "$last" HEAD -- src core ui Cargo.toml Cargo.lock; then
    echo "tag=$last"; echo "version=$lv"; echo "exists=true"
    exit 0
  fi
  highest=$(printf '%s\n%s\n' "$lv" "$cargo_v" | sort -V | tail -n1)
  if [ "$highest" = "$cargo_v" ] && [ "$cargo_v" != "$lv" ]; then
    v="$cargo_v"                                  # bumped by hand (minor/major)
  else
    IFS=. read -r major minor patch <<<"$lv"
    v="$major.$minor.$((patch + 1))"              # automatic patch release
  fi
fi
echo "tag=v$v"; echo "version=$v"; echo "exists=false"
