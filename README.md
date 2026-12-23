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

## Playing on other devices

Bongo can play on UPnP/DLNA renderers in your network, such as network
players, AV receivers, or foobar2000 with its UPnP renderer component. Select
one in the main menu, under *Output Device*.

The renderer fetches the original file from Bongo. Nothing is converted, so

- ReplayGain is not available: it would have to change the audio data
- songs in a format the renderer does not support are skipped
- the computer has to stay on, with Bongo running, while the music plays

The volume control changes the volume of the renderer.

If no devices are found, or a device does not start to play, a firewall may be
in the way. Bongo uses port 8099, for TCP and UDP. With `ufw`, this opens it
for the local network (change the address to match yours):

```bash
sudo ufw allow from 192.168.0.0/24 to any port 8099
```

If port 8099 is already in use, Bongo takes another one.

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
to do.

Use either the package or the script: if both are installed, the version in
`~/.local` is the one that starts.

Requirements: Linux on x86_64 with GTK 4.19.5+, libadwaita 1.8+ and
GStreamer, e.g. Ubuntu 26.04 or newer. The script checks this and offers to
install missing packages with `apt`.

To build and run Bongo from source, see [development.md](./development.md).

## Getting in touch

If you have questions about Bongo, please open an issue on
[GitHub](https://github.com/gp-slick-coder/bongo/issues).




## Copyright and licensing

Copyright 2022 Emmanuele Bassi

Bongo is released under the terms of the GNU General Public License, either
version 3.0 or, at your option, any later version.
