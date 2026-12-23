#!/usr/bin/env bash
# SPDX-FileCopyrightText: 2026  Bongo contributors
# SPDX-License-Identifier: GPL-3.0-or-later
#
# Install, update or remove Bongo for the current user (in ~/.local).
#
#   curl -fsSL https://raw.githubusercontent.com/gp-slick-coder/bongo/main/bongo.sh | bash
#
# Run with --help for all commands and options.

set -euo pipefail

REPO="${BONGO_REPO:-gp-slick-coder/bongo}"
APP_ID="io.github.gp_slick_coder.Bongo"
SETTINGS_PATH="/io/github/gp_slick_coder/Bongo/"
PREFIX="$HOME/.local"
BIN_DIR="$PREFIX/bin"
SHARE_DIR="$PREFIX/share"
MANIFEST="$SHARE_DIR/bongo/installed-files"
VERSION_FILE="$SHARE_DIR/bongo/VERSION"
CACHE_DIR="${XDG_CACHE_HOME:-$HOME/.cache}/bongo"

ASSUME_YES=0
PURGE=0
FORCE=0
ARCHIVE_FILE=""
TMP_DIR=""

# --- output helpers --------------------------------------------------------

if [[ -t 2 ]]; then
    BOLD=$'\e[1m' RED=$'\e[31m' GREEN=$'\e[32m' YELLOW=$'\e[33m' RESET=$'\e[0m'
else
    BOLD="" RED="" GREEN="" YELLOW="" RESET=""
fi

info() { printf '%s\n' "$*" >&2; }
step() { printf '%s==>%s %s\n' "$BOLD" "$RESET" "$*" >&2; }
ok()   { printf '%s%s%s\n' "$GREEN" "$*" "$RESET" >&2; }
warn() { printf '%sWarning:%s %s\n' "$YELLOW" "$RESET" "$*" >&2; }
die()  { printf '%sError:%s %s\n' "$RED" "$RESET" "$*" >&2; exit 1; }

usage() {
    cat <<EOF
Bongo installer — installs Bongo for the current user in $PREFIX.

Usage: bongo.sh [COMMAND] [OPTIONS]

Commands:
  (none)       Install if Bongo is missing, otherwise ask what to do
  install      Install or reinstall the latest release
  update       Install the latest release if it is newer
  uninstall    Remove Bongo
  status       Show whether and which version is installed

Options:
  --file PATH  Install from a local bongo-<arch>.tar.gz instead of downloading
  --purge      With uninstall: also remove settings and cache
  --force      With update: reinstall even if already up to date
  -y, --yes    Do not ask, assume "yes"
  -h, --help   Show this help

Environment:
  BONGO_VERSION  Release tag to install (default: latest)
EOF
}

# Prompts read from /dev/tty, so they also work with "curl ... | bash".
have_tty() { { : </dev/tty; } 2>/dev/null; }

confirm() { # confirm "Question?" [default y|n]
    local default="${2:-y}" reply hint="[Y/n]"
    [[ $default == n ]] && hint="[y/N]"
    if ((ASSUME_YES)); then return 0; fi
    if ! have_tty; then [[ $default == y ]]; return; fi
    read -r -p "$1 $hint " reply </dev/tty || reply=""
    reply="${reply:-$default}"
    [[ $reply =~ ^[YyJj] ]]
}

cleanup() { [[ -n $TMP_DIR ]] && rm -rf "$TMP_DIR"; }

need() { command -v "$1" >/dev/null 2>&1 || die "'$1' is required but not installed."; }

# --- state -----------------------------------------------------------------

is_installed() { [[ -f $MANIFEST ]]; }

installed_version() { cat "$VERSION_FILE" 2>/dev/null || echo "unknown"; }

latest_version() {
    if [[ -n ${BONGO_VERSION:-} ]]; then echo "$BONGO_VERSION"; return; fi
    local url
    url="$(curl -fsSLI -o /dev/null -w '%{url_effective}' \
        "https://github.com/$REPO/releases/latest")" || return 1
    [[ $url == */tag/* ]] || return 1
    echo "${url##*/tag/}"
}

# --- download and checks ---------------------------------------------------

fetch_archive() { # extracts into $TMP_DIR, prints the "bongo" directory
    local arch archive url_base
    arch="$(uname -m)"
    archive="bongo-$arch.tar.gz"

    if [[ -n $ARCHIVE_FILE ]]; then
        [[ -f $ARCHIVE_FILE ]] || die "File not found: $ARCHIVE_FILE"
        step "Using $ARCHIVE_FILE"
        cp "$ARCHIVE_FILE" "$TMP_DIR/$archive"
        if [[ -f $ARCHIVE_FILE.sha256 ]]; then
            cp "$ARCHIVE_FILE.sha256" "$TMP_DIR/$archive.sha256"
        fi
    else
        need curl
        if [[ -n ${BONGO_VERSION:-} ]]; then
            url_base="https://github.com/$REPO/releases/download/$BONGO_VERSION"
        else
            url_base="https://github.com/$REPO/releases/latest/download"
        fi
        step "Downloading $archive"
        curl -fL --progress-bar -o "$TMP_DIR/$archive" "$url_base/$archive" ||
            die "Download failed. Is there a release for $arch?"
        curl -fsSL -o "$TMP_DIR/$archive.sha256" "$url_base/$archive.sha256" ||
            die "Could not download the checksum file."
    fi

    if [[ -f $TMP_DIR/$archive.sha256 ]]; then
        step "Verifying checksum"
        (cd "$TMP_DIR" && sha256sum --quiet -c "$archive.sha256") >&2 ||
            die "Checksum mismatch — the download is corrupted."
    else
        warn "No checksum file next to the archive, skipping verification."
    fi

    tar -C "$TMP_DIR" -xzf "$TMP_DIR/$archive"
    [[ -x $TMP_DIR/bongo/bin/bongo ]] || die "The archive does not contain bin/bongo."
    echo "$TMP_DIR/bongo"
}

APT_PACKAGES=(
    libgtk-4-1
    libadwaita-1-0
    libsoup-3.0-0
    gstreamer1.0-plugins-base
    gstreamer1.0-plugins-good
    gstreamer1.0-plugins-bad
)

check_dependencies() { # check_dependencies <extracted dir>
    local tree="$1" ldd_out missing="" pkg apt_missing=()

    step "Checking system libraries"
    if command -v ldd >/dev/null 2>&1; then
        ldd_out="$(ldd "$tree/bin/bongo" 2>&1 || true)"
        if grep -q "version .* not found" <<<"$ldd_out"; then
            grep "version .* not found" <<<"$ldd_out" | sed 's/^/  /' >&2
            die "Your system is too old for this build of Bongo (needs Ubuntu 26.04 or newer)."
        fi
        missing="$(awk '/not found/ {print "  " $1}' <<<"$ldd_out")"
    fi

    if command -v dpkg-query >/dev/null 2>&1; then
        for pkg in "${APT_PACKAGES[@]}"; do
            if ! dpkg-query -W -f='${Status}' "$pkg" 2>/dev/null | grep -q "ok installed"; then
                apt_missing+=("$pkg")
            fi
        done
    fi

    if [[ -z $missing && ${#apt_missing[@]} -eq 0 ]]; then
        return 0
    fi

    [[ -n $missing ]] && { warn "Missing libraries:"; info "$missing"; }

    if ((${#apt_missing[@]})) && command -v apt-get >/dev/null 2>&1; then
        warn "Missing packages: ${apt_missing[*]}"
        info "  sudo apt-get install ${apt_missing[*]}"
        if confirm "Run this command now?"; then
            sudo apt-get install -y "${apt_missing[@]}" </dev/tty ||
                die "Package installation failed."
            return 0
        fi
    fi

    [[ -z $missing ]] || die "Install the missing libraries first, then run this script again."
    warn "Continuing without the GStreamer plugins; some formats may not play."
}

# --- install / uninstall ---------------------------------------------------

refresh_caches() {
    local schemas="$SHARE_DIR/glib-2.0/schemas"
    if [[ -d $schemas ]] && command -v glib-compile-schemas >/dev/null 2>&1; then
        if compgen -G "$schemas/*.xml" >/dev/null; then
            glib-compile-schemas "$schemas"
        else
            rm -f "$schemas/gschemas.compiled"
        fi
    fi
    if command -v update-desktop-database >/dev/null 2>&1; then
        update-desktop-database -q "$SHARE_DIR/applications" 2>/dev/null || true
    fi
    if [[ -f $SHARE_DIR/icons/hicolor/index.theme ]] &&
        command -v gtk-update-icon-cache >/dev/null 2>&1; then
        gtk-update-icon-cache -q -f -t "$SHARE_DIR/icons/hicolor" || true
    else
        touch "$SHARE_DIR/icons/hicolor" 2>/dev/null || true
    fi
    # Let the session bus pick up the new D-Bus service file.
    if command -v busctl >/dev/null 2>&1; then
        busctl --user call org.freedesktop.DBus /org/freedesktop/DBus \
            org.freedesktop.DBus ReloadConfig >/dev/null 2>&1 || true
    elif command -v dbus-send >/dev/null 2>&1; then
        dbus-send --session --type=method_call --dest=org.freedesktop.DBus \
            /org/freedesktop/DBus org.freedesktop.DBus.ReloadConfig 2>/dev/null || true
    fi
}

remove_files() { # removes every file in the manifest, then empty Bongo dirs
    local file
    [[ -f $MANIFEST ]] || return 0
    while IFS= read -r file; do
        [[ $file == "$PREFIX"/* ]] || continue # never touch anything outside ~/.local
        rm -f -- "$file"
    done <"$MANIFEST"
    rm -f -- "$MANIFEST" "$VERSION_FILE"
    rmdir "$SHARE_DIR/bongo" 2>/dev/null || true
    find "$SHARE_DIR/locale" -type d -empty -delete 2>/dev/null || true
}

do_install() {
    local tree file rel dest version new_manifest
    need tar
    need sha256sum
    TMP_DIR="$(mktemp -d)"
    trap cleanup EXIT

    tree="$(fetch_archive)"
    version="$(cat "$tree/share/bongo/VERSION" 2>/dev/null || echo unknown)"
    check_dependencies "$tree"

    if is_installed; then
        step "Removing Bongo $(installed_version)"
        remove_files
    fi

    step "Installing Bongo $version into $PREFIX"
    new_manifest="$TMP_DIR/installed-files"
    : >"$new_manifest"
    while IFS= read -r -d '' file; do
        rel="${file#"$tree"/}"
        dest="$PREFIX/$rel"
        mkdir -p "$(dirname "$dest")"
        # Copy then rename, so a running Bongo is not disturbed.
        cp -P "$file" "$dest.bongo-new"
        mv -f "$dest.bongo-new" "$dest"
        printf '%s\n' "$dest" >>"$new_manifest"
    done < <(find "$tree" \( -type f -o -type l \) -print0)

    # Point the launchers at the absolute path, so Bongo shows up in the app
    # menu even if ~/.local/bin is not in PATH yet.
    sed -i -e "s|^Exec=bongo|Exec=$BIN_DIR/bongo|" \
        -e "s|^TryExec=bongo|TryExec=$BIN_DIR/bongo|" \
        "$SHARE_DIR/applications/$APP_ID.desktop"
    sed -i -e "s|^Exec=.*/bongo |Exec=$BIN_DIR/bongo |" \
        "$SHARE_DIR/dbus-1/services/$APP_ID.service"

    mv "$new_manifest" "$MANIFEST"
    printf '%s\n' "$MANIFEST" >>"$MANIFEST"

    refresh_caches

    ok "Bongo $version is installed."
    info "Start it from your app menu."
    if [[ ":$PATH:" != *":$BIN_DIR:"* ]]; then
        info "To start it from a terminal, add $BIN_DIR to your PATH (or log out and in again)."
    else
        info "Or run: bongo"
    fi
}

do_update() {
    local current latest
    if ! is_installed; then do_install; return; fi
    current="$(installed_version)"
    if [[ -z $ARCHIVE_FILE ]] && ((!FORCE)); then
        need curl
        latest="$(latest_version)" || die "Could not find the latest release."
        if [[ $latest == "$current" ]]; then
            ok "Bongo $current is up to date."
            return
        fi
        step "Updating Bongo $current → $latest"
    fi
    do_install
}

do_uninstall() {
    if ! is_installed; then
        info "Bongo is not installed."
        return
    fi
    if ! confirm "Remove Bongo $(installed_version) from $PREFIX?"; then
        info "Nothing changed."
        return
    fi

    if ((!PURGE)) && have_tty && ((!ASSUME_YES)); then
        confirm "Also delete settings and cache (playlist, covers)?" n && PURGE=1
    fi
    if ((PURGE)); then
        step "Removing settings and cache"
        if command -v dconf >/dev/null 2>&1; then
            dconf reset -f "$SETTINGS_PATH" || true
        fi
        rm -rf -- "$CACHE_DIR"
    fi

    step "Removing Bongo"
    remove_files
    refresh_caches
    ok "Bongo has been removed."
}

do_status() {
    if is_installed; then
        info "Bongo $(installed_version) is installed in $PREFIX."
    else
        info "Bongo is not installed."
    fi
}

do_interactive() {
    local choice
    if ! is_installed; then
        if confirm "Install Bongo into $PREFIX?"; then do_install; fi
        return
    fi
    if ! have_tty || ((ASSUME_YES)); then
        do_update
        return
    fi
    info "Bongo $(installed_version) is installed."
    info "  1) Update"
    info "  2) Reinstall"
    info "  3) Uninstall"
    info "  4) Cancel"
    read -r -p "Choose [1-4]: " choice </dev/tty || choice=4
    case "$choice" in
        1) do_update ;;
        2) do_install ;;
        3) do_uninstall ;;
        *) info "Nothing changed." ;;
    esac
}

main() {
    local command=""
    while (($#)); do
        case "$1" in
            install | update | uninstall | status) command="$1" ;;
            remove) command="uninstall" ;;
            --file) ARCHIVE_FILE="${2:?--file needs a path}"; shift ;;
            --file=*) ARCHIVE_FILE="${1#--file=}" ;;
            --purge) PURGE=1 ;;
            --force) FORCE=1 ;;
            -y | --yes) ASSUME_YES=1 ;;
            -h | --help) usage; return ;;
            *) usage >&2; die "Unknown argument: $1" ;;
        esac
        shift
    done
    if [[ -n $ARCHIVE_FILE ]]; then
        ARCHIVE_FILE="$(realpath "$ARCHIVE_FILE")"
    fi

    [[ $EUID -ne 0 ]] || die "Run this script as your normal user, not as root."
    [[ $(uname -s) == Linux ]] || die "Bongo can only be installed on Linux."

    case "$command" in
        install) do_install ;;
        update) do_update ;;
        uninstall) do_uninstall ;;
        status) do_status ;;
        "") do_interactive ;;
    esac
}

# Everything runs from here, so a partially downloaded script does nothing.
main "$@"
