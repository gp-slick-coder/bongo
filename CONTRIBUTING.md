# Contribution guidelines

## Getting started

You need Python 3, Meson, Ninja, Rust and Cargo. Build dependencies are
listed in [`Cargo.toml`](./Cargo.toml), runtime dependencies in
[`meson.build`](./meson.build). GNOME Builder handles all of this for you.

Build and run:

```sh
meson setup _builddir .
meson compile -C _builddir
meson devenv -C _builddir ./src/bongo
```

Fork the repository, work on a branch and open a pull request.

## Code style

Format with `cargo +nightly fmt --all` and run
[`build-aux/checks.sh`](./build-aux/checks.sh).

## Commit messages

A short summary line (max. 72 characters, no trailing period), a blank
line, then a body explaining **why** the change was made. Reference issues
with `Closes #123` or `Fixes #123`.
