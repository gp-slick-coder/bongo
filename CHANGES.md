# Changes

All notable changes to this project will be documented in this file.

## [2026.12.24] - 2026-12-24

### Added

- Play on UPnP/DLNA renderers in the network, with the new *Output Device* menu.
  The renderer gets the original file, byte for byte; seeking, volume, gapless
  playback, cover art and media keys keep working

### Changed

- Bongo needs `libsoup` 3.2 or newer; the package and the install script take
  care of it
- The version number is the date of the release

### Fixed

- Do not start the first song for a moment at the end of the playlist
- Show the right waveform after changing songs while a waveform is still being
  computed, and replace wrong waveforms in the cache

## [2026.12.1] - 2026-12-22

### Added

- Context menu in the playlist, to remove a song without interrupting playback
- Debian package, to install Bongo with App Center or `apt`

### Fixed

- Keep the shuffled order and the place in the playlist when removing songs

### Removed

- Window menu on right click

## [2026.12] - 2026-12-15

First release as Bongo, a fork of Amberol.

### Added

- Install script `bongo.sh` to install, update and remove Bongo in `~/.local`
- MPRIS volume control
- Persistent cache of song metadata
- Translations: Catalan (Valencian), Chinese (Taiwan), Norwegian Nynorsk,
  Telugu, Thai, Vietnamese

### Changed

- Rename the application from Amberol to Bongo
- Load folders much faster: songs load in parallel, cover art on demand
- Smaller font in the playlist rows
- Port to gtk-rs 0.11
- Translation updates

### Removed

- Flatpak manifest; Bongo is installed with `bongo.sh` instead

## [2026.1] - 2026-04-05

### Changed

- Update dependencies [!171, !184, !187]
- Switch to Blueprint for UI definition files
- Use AdwShortcutsDialog instead of GtkShortcutsWindow

### Fixed

- Allow opening the containing folder of the current song [#156]
- Handle errors when parsing a cached waveform [#416]
- Do not crash on folder enumeration [#417]
- Show playlist when queuing songs [#232]
- Show playlist when triggering a search [#424]
- Add Ctrl+F to the keyboard shortcuts list [#423]
- Fix wording of the repeat button tooltip [#326]
