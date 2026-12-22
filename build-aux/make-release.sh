#!/usr/bin/env bash
# SPDX-FileCopyrightText: 2026  Bongo contributors
# SPDX-License-Identifier: GPL-3.0-or-later
#
# Build the release files of Bongo: a relocatable archive and a Debian package.
#
# Usage: build-aux/make-release.sh [OUTPUT_DIR]
#
# Produces:
#   OUTPUT_DIR/bongo-<arch>.tar.gz
#   OUTPUT_DIR/bongo-<arch>.tar.gz.sha256
#   OUTPUT_DIR/bongo-<debian arch>.deb
#
# The archive contains a single top-level directory "bongo" with a
# bin/ + share/ tree that bongo.sh copies into ~/.local. The package installs
# the same tree into /usr.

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

# Debian package. The caches for schemas, icons and desktop files are updated
# by dpkg triggers of the system packages, so no maintainer scripts are needed.
DEB_ARCH="$(dpkg --print-architecture)"
DEB="bongo-$DEB_ARCH.deb"
DEB_DIR="$STAGE_DIR/deb"
DOC_DIR="$DEB_DIR/usr/share/doc/bongo"

mkdir -p "$DEB_DIR/DEBIAN"
cp -a "$STAGE_DIR/bongo" "$DEB_DIR/usr"
mkdir -p "$DOC_DIR"
gzip -9n < "$SRC_DIR/CHANGES.md" > "$DOC_DIR/changelog.gz"
cat > "$DOC_DIR/copyright" <<EOF
Format: https://www.debian.org/doc/packaging-manuals/copyright-format/1.0/
Upstream-Name: Bongo
Source: https://github.com/gp-slick-coder/bongo

Files: *
Copyright: 2022 Emmanuele Bassi
           2026 Bongo contributors
License: GPL-3.0-or-later
 On Debian systems, the full text of the GNU General Public License version 3
 can be found in /usr/share/common-licenses/GPL-3.
EOF

# dpkg-shlibdeps finds the packages of the libraries the binary is linked to,
# but it only runs next to a debian/control file.
mkdir -p "$STAGE_DIR/shlibdeps/debian"
printf 'Source: bongo\n\nPackage: bongo\nArchitecture: any\n' \
    > "$STAGE_DIR/shlibdeps/debian/control"
LIB_DEPENDS="$(cd "$STAGE_DIR/shlibdeps" &&
    dpkg-shlibdeps -O "$DEB_DIR/usr/bin/bongo" | sed -n 's/^shlibs:Depends=//p')"
[[ -n $LIB_DEPENDS ]] || { echo "Error: no library dependencies found." >&2; exit 1; }

# Same versions as in meson.build: the UI files need them, which
# dpkg-shlibdeps can not know.
MIN_DEPENDS="libgtk-4-1 (>= 4.19.5), libadwaita-1-0 (>= 1.8~rc)"

cat > "$DEB_DIR/DEBIAN/control" <<EOF
Package: bongo
Version: $VERSION
Architecture: $DEB_ARCH
Maintainer: Bongo contributors <gp-slick-coder@users.noreply.github.com>
Installed-Size: $(du -sk "$DEB_DIR/usr" | cut -f1)
Depends: $LIB_DEPENDS, $MIN_DEPENDS, gstreamer1.0-plugins-base, gstreamer1.0-plugins-good, gstreamer1.0-plugins-bad, dconf-gsettings-backend | gsettings-backend, hicolor-icon-theme
Section: sound
Priority: optional
Homepage: https://github.com/gp-slick-coder/bongo
Description: Plays music, and nothing else
 Bongo is a small and simple music player that is well integrated with GNOME.
 It does not manage your music collection or edit the metadata of your songs.
EOF

chmod -R u=rwX,go=rX "$DEB_DIR"
dpkg-deb --root-owner-group --build "$DEB_DIR" "$OUT_DIR/$DEB"

echo
echo "Bongo $VERSION:"
echo "  $OUT_DIR/$ARCHIVE"
echo "  $OUT_DIR/$ARCHIVE.sha256"
echo "  $OUT_DIR/$DEB"
