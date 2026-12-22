# Development

Build and run Bongo locally from source (tested on Ubuntu 26.10).

## One-time setup

In the project folder (in a terminal where Rust is available):

```bash
meson setup --wipe _builddir -Dprofile=development
```

## Build

```bash
meson compile -C _builddir
```

The first build takes a few minutes. After each code change, this command is all you need.

## Run

```bash
meson devenv -C _builddir
./src/bongo
```

`meson devenv` opens its own shell. Use `exit` to leave it.

For verbose logs, start it with this instead:

```bash
RUST_LOG=bongo=debug ./src/bongo
```

## How to obtain debugging information

Run Bongo from your terminal using:

    RUST_BACKTRACE=1 RUST_LOG=bongo=debug bongo

to obtain a full debug log.