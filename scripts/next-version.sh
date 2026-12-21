#!/usr/bin/env bash
# Prints the next release version: yopass's major.minor, then this repo's patch.
# `next-version.sh upstream` prints the pinned yopass tag instead.
set -euo pipefail

cd "$(dirname "$0")/.."
upstream=$(sed -nE 's/^yopass-server = .*tag = "([0-9]+\.[0-9]+\.[0-9]+)".*/\1/p' Cargo.toml)
if [[ -z "$upstream" ]]; then
  echo "no yopass-server tag in Cargo.toml" >&2
  exit 1
fi
if [[ "${1:-}" == "upstream" ]]; then
  echo "$upstream"
  exit 0
fi

line=${upstream%.*}
last=$(git tag --list "v${line}.*" | sed "s/^v${line}\.//" | grep -E '^[0-9]+$' | sort -n | tail -1 || true)
echo "${line}.$((${last:--1} + 1))"
