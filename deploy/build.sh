#!/usr/bin/env bash
# Build the frontend, then cross-compile static (musl) binaries into ./dist/:
# the aggregator for amd64 (it embeds web/dist) and the probe for amd64 and
# arm64. Needs npm, rustup with both *-unknown-linux-musl targets,
# cargo-zigbuild and zig (`pip install ziglang cargo-zigbuild` provides both).
#
# Probes built without BGS_RELEASE_PUBKEY never self-update; release builds
# set it (and BGS_VERSION) in CI.
set -euo pipefail
cd "$(dirname "$0")/.."

echo ">> web"
(cd web && npm ci --no-fund --no-audit && npm run build)

# Queries are checked against .sqlx/, not a live database.
export SQLX_OFFLINE=true
mkdir -p dist
build() { # <dist name> <package> <target triple> <arch>
  cargo zigbuild --locked --release --target "$3" -p "$2"
  cp "target/$3/release/$2" "dist/$1-linux-$4"
  echo ">> $1 linux/$4"
}
build aggregator bgs-aggregator x86_64-unknown-linux-musl amd64
build probe bgs-probe x86_64-unknown-linux-musl amd64
build probe bgs-probe aarch64-unknown-linux-musl arm64

if [[ -z "${BGS_RELEASE_PUBKEY:-}" ]]; then
  echo "note: BGS_RELEASE_PUBKEY is unset, so these probes will not self-update" >&2
fi
ls -la dist/
