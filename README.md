# BONGO

fork of Amberol (https://gitlab.gnome.org/World/amberol)

![Application icon](./data/icons/hicolor/scalable/apps/io.github.gp_slick_coder.Bongo.svg)

A small and simple sound and music player that is well integrated with GNOME.

Bongo aspires to be as small, unintrusive, and simple as possible. It does
not manage your music collection; it does not let you manage playlists, smart
or otherwise; it does not let you edit the metadata for your songs; it does
not show you lyrics for your songs, or the Wikipedia page for your bands.

Bongo plays music, and nothing else.

![Full UI](./data/screenshots/bongo-full.png)
![Compact UI](./data/screenshots/bongo-compact.png)

## Installation

### Debian package

On Ubuntu 26.04 or newer (x86_64), download
[bongo-amd64.deb](https://github.com/gp-slick-coder/bongo/releases/latest/download/bongo-amd64.deb)
and open it with App Center, or install it from a terminal:

```bash
sudo apt install ./bongo-amd64.deb
```

The package does not update itself. To update, install the package of the
newer release the same way.

### Install script

The script installs Bongo for your user only (into `~/.local`):

```bash
curl -fsSL https://raw.githubusercontent.com/gp-slick-coder/bongo/main/bongo.sh | bash
```

Run the same command again to update or uninstall Bongo; the script asks what
to do. You can also call it directly:

```bash
./bongo.sh install      # install or reinstall the latest release
./bongo.sh update       # update if a newer release exists
./bongo.sh uninstall    # remove Bongo (add --purge to also delete settings)
./bongo.sh status       # show the installed version
```

Use either the package or the script: if both are installed, the version in
`~/.local` is the one that starts.

Requirements: Linux on x86_64 with GTK 4.19.5+, libadwaita 1.8+ and
GStreamer, e.g. Ubuntu 26.04 or newer. The script checks this and offers to
install missing packages with `apt`.

To build and run Bongo from source, see [development.md](./development.md).

## Getting in touch

If you have questions about Bongo, please open an issue on
[GitHub](https://github.com/gp-slick-coder/bongo/issues).

## Contributing

Please, see the [contribution guide](./CONTRIBUTING.md) if you wish to report
and issue, fix a bug, or implement a new feature.

## How to obtain debugging information

Run Bongo from your terminal using:

    RUST_BACKTRACE=1 RUST_LOG=bongo=debug bongo

to obtain a full debug log.

## Copyright and licensing

Copyright 2022 Emmanuele Bassi

Bongo is released under the terms of the GNU General Public License, either
version 3.0 or, at your option, any later version.
