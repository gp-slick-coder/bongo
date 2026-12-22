Releasing Bongo
=================

QA Plan
-------

1. Initial state
  - Open folder
  - Open file
  - Drag and drop
2. Main view
  - Play/pause
  - Previous/next
  - Scrubbing
3. Playlist
  - Shuffle
  - Repeat: all, one, continuous
  - Select
  - Remove song
  - Remove all
  - Toggle playlist

Release
-------

The version is the date of the release, as `YYYY.MM.DD`: a release on
5 January 2027 is `2027.01.05`. For a second release on the same day, add a
number: `2027.01.05.1`.

Checklist for a release.

- [ ] Update the [change log](./CHANGES.md); the section of the version becomes
  the description of the GitHub release
  - [ ] Rename `[unreleased]` to `[$VERSION] - $DATE`
  - [ ] **Added**: New features, settings, UI, translations
  - [ ] **Changed**: UI updates, improvements, translation updates
  - [ ] **Fixed**: bug fixes, with reference
  - [ ] **Removed**: Removed features, settings, UI; **IMPORTANT**: anything
    inside this list requires a version bump
- [ ] Set the project version in [`meson.build`](./meson.build); it must
  match the tag, `bongo.sh update` compares the two
- [ ] Update the [appdata](./data/io.github.gp_slick_coder.Bongo.metainfo.xml.in.in)
  - [ ] New `<release>` element
  - [ ] *Optional*: new screenshots
- [ ] `git commit -m 'Release Bongo $VERSION'`
- [ ] `git tag -a $VERSION -m "Bongo $VERSION"`
- [ ] `git push origin HEAD && git push origin $VERSION`

Release files
-------------

Pushing the tag starts the [release workflow](./.github/workflows/release.yml).
It builds `bongo-x86_64.tar.gz` and `bongo-amd64.deb` on Ubuntu 26.04 and
attaches them, with the SHA256 checksum of the archive, to the GitHub release
for the tag. It fails if `CHANGES.md` has no section for the version.
`bongo.sh` always installs the latest release, so nothing else needs to be
updated.

- [ ] Check that the workflow succeeded and the release has all three files
- [ ] Test: `./bongo.sh update`

To preview the description: `build-aux/release-notes.sh $VERSION`

To build the files locally: `build-aux/make-release.sh` (output in `dist/`),
then install it with `./bongo.sh install --file dist/bongo-x86_64.tar.gz`.
