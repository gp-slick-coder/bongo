#!/usr/bin/env bash
# SPDX-FileCopyrightText: 2026  Bongo contributors
# SPDX-License-Identifier: GPL-3.0-or-later
#
# Print the description of a GitHub release: the changes of that version from
# CHANGES.md, followed by how to install it.
#
# Usage: build-aux/release-notes.sh VERSION

set -euo pipefail

VERSION="${1:?Usage: release-notes.sh VERSION}"
SRC_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"

# The section of this version, without the headings that have no entries
CHANGES="$(awk -v heading="## [$VERSION]" '
    /^## / { found = (index($0, heading) == 1); next }
    !found { next }
    /^### / { pending = $0; next }
    /^[[:space:]]*$/ { blank = 1; next }
    {
        if (pending != "") {
            if (printed) print ""
            print pending "\n"
            pending = ""
        } else if (blank && printed) {
            print ""
        }
        print
        blank = 0
        printed = 1
    }
' "$SRC_DIR/CHANGES.md")"

if [[ -z $CHANGES ]]; then
    echo "Error: CHANGES.md has no changes for version $VERSION." >&2
    exit 1
fi

cat <<EOF
## Changes

$CHANGES

## Installation

Requires Ubuntu 26.04 or newer, on x86_64.

- **Debian package:** download \`bongo-amd64.deb\` below and open it with
  App Center, or run \`sudo apt install ./bongo-amd64.deb\`
- **Install script**, for your user only:
  \`curl -fsSL https://raw.githubusercontent.com/gp-slick-coder/bongo/main/bongo.sh | bash\`
EOF
