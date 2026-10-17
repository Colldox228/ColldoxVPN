#!/usr/bin/env bash
# Builds a server release archive:
#   dist/nyqorix-<version>-<arch>.tar.gz (+ .sha256)
# containing static (musl) binaries that run on any Ubuntu LTS / Linux
# (VPN node, control plane, nyqctl, Linux client, the Nyqorix portal), the
# deploy scripts and the operator documentation.
# Usage: scripts/release.sh [--target x86_64-unknown-linux-musl|aarch64-unknown-linux-musl]
# Needs: rustup target add <target>; musl-tools (x86_64) or a cross linker (aarch64).
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
TARGET="x86_64-unknown-linux-musl"
[ "${1:-}" = --target ] && TARGET=$2
ARCH=${TARGET%%-*}
cd "$ROOT"
VER=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
REV=$(git rev-parse --short=10 HEAD 2>/dev/null || echo nogit)
[ -z "$(git status --porcelain 2>/dev/null)" ] || REV="$REV-dirty"
VERSION="$VER+g$REV"
NAME="nyqorix-$VERSION-$ARCH"

cargo build --release --locked --target "$TARGET" \
  -p nyqorix-node -p nyqorix-control -p nyqorix-client -p nyqorix-portal
OUT="$ROOT/dist/$NAME"
rm -rf "$OUT" && mkdir -p "$OUT/bin" "$OUT/docs"
for b in nyqorix-node nyqorix-control nyqctl nyqorix-client nyqorix-portal; do
  install -m 0755 "target/$TARGET/release/$b" "$OUT/bin/$b"
done
cp -a deploy "$OUT/deploy"
cp README.md SECURITY.md CHANGELOG.md "$OUT/" 2>/dev/null || true
cp docs/*.md "$OUT/docs/" 2>/dev/null || true
echo "$VERSION" >"$OUT/VERSION"
( cd "$OUT/bin" && sha256sum ./* >../SHA256SUMS )
tar -C "$ROOT/dist" --owner=0 --group=0 -czf "$ROOT/dist/$NAME.tar.gz" "$NAME"
( cd "$ROOT/dist" && sha256sum "$NAME.tar.gz" >"$NAME.tar.gz.sha256" )
rm -rf "$OUT"
echo "dist/$NAME.tar.gz"
