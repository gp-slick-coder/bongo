# Entwicklung

Amberol lokal aus dem Quellcode bauen und starten (getestet unter Ubuntu 26.10).

## Einmalig einrichten

Im Projektordner (in einem Terminal, in dem Rust verfügbar ist):

```bash
meson setup --wipe _builddir -Dprofile=development
```

## Bauen

```bash
meson compile -C _builddir
```

Der erste Build dauert ein paar Minuten. Nach jeder Code-Änderung reicht dieser Befehl.

## Starten

```bash
meson devenv -C _builddir
./src/amberol
```

`meson devenv` öffnet eine eigene Shell. Mit `exit` verlässt du sie wieder.

Für ausführliche Logs starte stattdessen mit:

```bash
RUST_LOG=amberol=debug ./src/amberol
```
