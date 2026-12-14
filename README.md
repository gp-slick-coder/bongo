BONGO
=====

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

Flatpak builds
--------------

Bongo is not published on Flathub. You can build a development Flatpak
from the manifest in this repository:

    flatpak-builder --user --install --force-clean _flatpak io.github.gp_slick_coder.Bongo.json

To build and run Bongo from source without Flatpak, see
[development.md](./development.md).

Getting in touch
----------------

If you have questions about Bongo, please open an issue on
[GitHub](https://github.com/gp-slick-coder/bongo/issues).

Contributing
------------

Please, see the [contribution guide](./CONTRIBUTING.md) if you wish to report
and issue, fix a bug, or implement a new feature.

How to obtain debugging information
-----------------------------------

Run Bongo from your terminal using:

    RUST_BACKTRACE=1 RUST_LOG=bongo=debug flatpak run io.github.gp_slick_coder.Bongo.Devel

to obtain a full debug log.

Translations
------------

Bongo inherits the translations of Amberol, which are kept in the [`po`](./po)
directory.

Code of conduct
---------------

Bongo follows the GNOME project [Code of Conduct](./code-of-conduct.md). All
communications in project spaces, such as the issue tracker or
[Discourse](https://discourse.gnome.org) are expected to follow it.

About the name
--------------

Bongo is a fork of Amberol. The original name comes from the [Blue Amberol
Records](https://en.wikipedia.org/wiki/Blue_Amberol_Records), a type of cylinder
records made of (blue) nitrocellulose, capable of playback durations of around
four minutes, just about the length of the average song since 1990.

Copyright and licensing
-----------------------

Copyright 2022  Emmanuele Bassi

Bongo is released under the terms of the GNU General Public License, either
version 3.0 or, at your option, any later version.
