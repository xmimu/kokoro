#!/usr/bin/env bash
# Test only what Cargo would ship. Resolve unpublished siblings from the
# archives, with no source checkout or workspace-level fixtures in reach.
set -euo pipefail
cd "$(dirname "$0")/.."
work="$(mktemp -d "${TMPDIR:-/tmp}/kokoro-packages.XXXXXX")"
trap 'rm -rf "$work"' EXIT
cargo package --locked --workspace --exclude offline-render --exclude standalone-player \
    --exclude stress-test --no-verify --target-dir "$work" "$@"
cp Cargo.lock "$work/"
cd "$work"
mkdir crates
printf '[workspace]\nresolver = "3"\nmembers = ["crates/*"]\n\n[patch.crates-io]\n' > Cargo.toml
for archive in package/*.crate; do
    tar -xzf "$archive" -C crates
    dir="$(basename "$archive" .crate)"
    name="$(awk -F '"' '/^name = / {print $2; exit}' "crates/$dir/Cargo.toml")"
    printf '%s = { path = "crates/%s" }\n' "$name" "$dir" >> Cargo.toml
done
# Avoid reusing binaries that embedded a previous extraction directory.
cargo test --workspace --all-targets --all-features --target-dir "$work/target"
