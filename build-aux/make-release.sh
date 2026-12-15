#!/usr/bin/env bash
# SPDX-FileCopyrightText: 2026  Bongo contributors
# SPDX-License-Identifier: GPL-3.0-or-later
#
# Build a relocatable release archive of Bongo.
#
# Usage: build-aux/make-release.sh [OUTPUT_DIR]
#
# Produces:
#   OUTPUT_DIR/bongo-<arch>.tar.gz
#   OUTPUT_DIR/bongo-<arch>.tar.gz.sha256
#
# The archive contains a single top-level directory "bongo" with a
# bin/ + share/ tree that bongo.sh copies into ~/.local.

set -euo pipefail

SRC_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
OUT_DIR="$(mkdir -p "${1:-$SRC_DIR/dist}" && cd "${1:-$SRC_DIR/dist}" && pwd)"
BUILD_DIR="$SRC_DIR/_release"
STAGE_DIR="$BUILD_DIR/stage"
ARCH="$(uname -m)"
ARCHIVE="bongo-$ARCH.tar.gz"

rm -rf "$BUILD_DIR"
meson setup "$BUILD_DIR" "$SRC_DIR" \
    --prefix=/usr \
    --buildtype=release \
    -Dprofile=default
meson compile -C "$BUILD_DIR"
DESTDIR="$STAGE_DIR/root" meson install -C "$BUILD_DIR" --no-rebuild --skip-subprojects

# Re-root the tree: <stage>/root/usr/{bin,share} -> <stage>/bongo/{bin,share}
mv "$STAGE_DIR/root/usr" "$STAGE_DIR/bongo"
rm -rf "$STAGE_DIR/root"

# Compiled schemas are generated per installation by bongo.sh.
rm -f "$STAGE_DIR/bongo/share/glib-2.0/schemas/gschemas.compiled"

VERSION="$(meson introspect --projectinfo "$BUILD_DIR" |
    python3 -c 'import json,sys; print(json.load(sys.stdin)["version"])')"
echo "$VERSION" > "$STAGE_DIR/bongo/share/bongo/VERSION"

strip "$STAGE_DIR/bongo/bin/bongo"

tar -C "$STAGE_DIR" --owner=0 --group=0 -czf "$OUT_DIR/$ARCHIVE" bongo
(cd "$OUT_DIR" && sha256sum "$ARCHIVE" > "$ARCHIVE.sha256")

echo
echo "Bongo $VERSION:"
echo "  $OUT_DIR/$ARCHIVE"
echo "  $OUT_DIR/$ARCHIVE.sha256"
