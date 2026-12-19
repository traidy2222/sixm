#!/usr/bin/env bash
# Packs libsixm.so as a PengVIn mod folder (fastermp/: mod.toml, the .so, README.md)
# into <out>/fastermp-pengvin-linux-x64.tar.gz, with its sha256 beside it.
set -euo pipefail
so="${1:?usage: pack_pengvin.sh <libsixm.so> <out dir>}"
out="${2:?usage: pack_pengvin.sh <libsixm.so> <out dir>}"
here="$(cd "$(dirname "$0")/.." && pwd)"
rm -rf "$out/fastermp" && mkdir -p "$out/fastermp"
cp "$here/mods/sixm/pengvin/mod.toml" "$out/fastermp/"
cp "$so" "$out/fastermp/libsixm.so"
strip --strip-unneeded "$out/fastermp/libsixm.so" 2>/dev/null || true
cp "$here/docs/players/linux-pengvin.md" "$out/fastermp/README.md"
tar -C "$out" --owner=0 --group=0 --numeric-owner -czf "$out/fastermp-pengvin-linux-x64.tar.gz" fastermp
(cd "$out" && sha256sum fastermp-pengvin-linux-x64.tar.gz > pengvin.sha256)
cat "$out/pengvin.sha256"
