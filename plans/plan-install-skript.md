# Plan: Installation per Skript statt Flatpak

Ziel: Bongo wird mit **einem Skript** installiert, aktualisiert und wieder
entfernt. Kein Flatpak, kein Snap, keine Pakete.

```bash
curl -fsSL https://raw.githubusercontent.com/gp-slick-coder/bongo/main/bongo.sh | bash
```

## Entscheidungen

- **Fertiges Programm** aus den GitHub-Releases, kein Bauen beim Benutzer.
- **Nur für den Benutzer**: alles landet unter `~/.local`, kein `sudo`
  (höchstens für fehlende Bibliotheken über `apt`).
- **Einzeiler** über `curl … | bash`, Abfragen laufen über `/dev/tty`.

## Bausteine

1. **Programm verschiebbar machen** ([src/main.rs](../src/main.rs))
   Das Programm sucht `bongo.gresource` und die Übersetzungen zuerst relativ zu
   seinem eigenen Ort (`<bin>/../share/…`), danach unter den beim Bauen
   eingetragenen Pfaden. Damit funktioniert dasselbe Archiv für jeden Benutzer.

2. **Release-Archiv bauen** (`build-aux/make-release.sh`)
   `meson setup --buildtype=release -Dprofile=default`, `meson install --destdir`,
   daraus `bongo-x86_64.tar.gz` plus `.sha256`. Der Asset-Name enthält keine
   Version, damit `releases/latest/download/…` immer funktioniert. Die Version
   steht in `share/bongo/VERSION` im Archiv.

3. **Installer** (`bongo.sh` im Repo-Root)
   - `install`, `uninstall`, `update`, `status`; ohne Argument interaktiv.
   - `--file <archiv>` für Offline/Tests.
   - Prüfsumme kontrollieren, mit `ldd` fehlende Bibliotheken finden und
     passenden `apt`-Befehl vorschlagen.
   - Dateien nach `~/.local` kopieren, jede Datei in
     `~/.local/share/bongo/installed-files` eintragen.
   - `Exec`/`TryExec` in `.desktop`- und D-Bus-Service-Datei auf den absoluten
     Pfad setzen (sonst fehlt Bongo im Menü, solange `~/.local/bin` nicht im
     `PATH` ist).
   - Schemas kompilieren, Desktop-Datenbank aktualisieren, D-Bus neu laden.
   - Deinstallation löscht genau die Dateien aus der Liste; Einstellungen nur
     auf Nachfrage (`--purge`).

4. **GitHub Action** (`.github/workflows/release.yml`)
   Bei Tag-Push: Build in `ubuntu:26.04` (älteste unterstützte Basis), Archiv
   und Prüfsumme an das GitHub-Release hängen.

5. **Aufräumen**
   Flatpak-Manifest und `.gitlab-ci.yml` entfernen, README und RELEASING.md
   anpassen.

## Grenzen

- Nur x86_64 und nur Systeme mit gleich neuer oder neuerer glibc/GTK als
  Ubuntu 26.04 (GTK ≥ 4.19.5, libadwaita ≥ 1.8).
