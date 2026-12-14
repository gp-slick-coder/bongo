# Plan: Ordner schneller laden

Ziel: Ein Ordner mit ~80 Titeln ist in **unter 2 Sekunden** in der Warteschlange,
und die Oberfläche bleibt dabei bedienbar.

Testordner: `/home/george/mediaplayer/D:/Singles/VA 2025`
(77 FLAC-Dateien, 2,9 GB, liegt auf einem **sshfs**-Netzlaufwerk).

## Befund

### Was beim Laden passiert

1. `Window::add_files_to_queue` ([src/window.rs](src/window.rs)) listet den Ordner auf. Das geht schnell.
2. `Window::queue_songs` verarbeitet die Dateien **einzeln nacheinander im
   Haupt-Thread** (`glib::idle_add_local`, eine Datei pro Durchlauf).
3. Für jede Datei läuft `SongData::from_uri` ([src/audio/song.rs](src/audio/song.rs)):
   - lofty liest alle Tags **einschließlich der eingebetteten Cover**
   - `CoverCache::cover_art` ([src/audio/cover_cache.rs](src/audio/cover_cache.rs)) dekodiert das Cover
     in voller Größe, skaliert es auf 384 px, berechnet die Farbpalette
     (color_thief) und schreibt eine PNG-Datei in `~/.cache/amberol/covers`.
   - Der Cover-Cache greift nur bei gleichem Album und Interpreten.
     Bei einem Sampler (VA) hat **jeder Titel ein eigenes Cover**, deshalb
     greift der Cache dort nie.
   - Hat ein Titel kein eingebettetes Cover, wird nach 8 möglichen
     Cover-Dateien gesucht (`Cover.jpg`, `folder.png` …). Über sshfs sind
     das 8 Netzwerkzugriffe.

### Die Cover im Testordner

- Jede Datei hat ein eigenes eingebettetes Cover von **120 KB bis 6 MB**,
  einige mit **4000×4000 oder 5000×5000** Pixeln.
- Zusammen sind es **144 MB Metadaten**, die über das Netzwerk gelesen werden.

### Messungen

Nachgebaut mit denselben Bibliotheken (lofty, gdk-pixbuf, color_thief), mit
warmem sshfs-Cache:

| Variante | Zeit für 77 Titel |
|---|---|
| Wie Amberol heute (Debug-Build) | **5,4 s** (Tags 2,5 s · Cover dekodieren 2,4 s · Palette 0,3 s) |
| Wie Amberol heute (Release-Build) | 4,5 s |
| Tags ohne Cover lesen, ein Thread | **0,22 s** |
| Tags ohne Cover lesen, 16 Threads | **0,05 s** |

**Fazit:** Fast die gesamte Ladezeit entfällt auf die Cover. Die Tags selbst
sind schnell gelesen.

**Offen:** Die gemessenen 5 s erklären die beobachteten 20–30 s noch nicht ganz.
Wahrscheinliche weitere Ursachen sind ein kalter sshfs-Cache (144 MB über das
Netz), die Arbeit im Haupt-Thread zwischen den Bildaufbau-Durchläufen und der
Debug-Build. Schritt 0 klärt das im echten Programm.

### Wie g4music das löst

- Tags werden **parallel in einem Thread-Pool** gelesen (`load_tags_in_threads`).
- Ein **Tag-Cache** wird auf Platte gespeichert. Beim zweiten Öffnen wird fast
  nichts neu gelesen.
- Cover werden **erst bei Bedarf** geladen, also für sichtbare Zeilen und den
  aktuellen Titel. Sie werden beim Dekodieren direkt verkleinert
  (`from_stream_at_scale`) und in einem LRU-Cache gehalten.

## Plan

### Schritt 0: Ausgangswert im echten Programm messen
- Amberol mit `RUST_LOG=amberol=debug` starten (vorher die laufende Instanz
  schließen) und den Ordner laden.
- Die Werte aus `Total loading time` und den `Song … loading time`-Zeilen
  notieren, einmal mit kaltem und einmal mit warmem sshfs-Cache.
- Zum Vergleich einmal mit Release-Build messen (`-Dprofile=default`).

### Schritt 1: Cover beim Laden nicht mehr verarbeiten (größter Gewinn)
- In `SongData::from_uri` lofty mit `ParseOptions::new().read_cover_art(false)`
  aufrufen. Dann werden die 144 MB nicht mehr gelesen und nicht dekodiert.
- `SongData` merkt sich nur noch Titel, Interpret, Album, Dauer und UUID. Das
  Cover bleibt leer, bis es gebraucht wird.
- Cover **bei Bedarf** laden:
  - für den aktuellen Titel (Hauptansicht, Hintergrundfarben/Palette, MPRIS)
  - für die Zeilen in der Wiedergabeliste, sobald sie sichtbar werden
    (`QueueRow`-Bind)
- Erwartung: 77 Titel in ca. 0,2–0,5 s statt mehrerer Sekunden.

**Status: umgesetzt (noch nicht committet).**
- `SongData::from_uri` liest Tags mit `read_cover_art(false)`.
- `Song::ensure_cover()` lädt das Cover beim ersten Zugriff auf `cover`,
  die Palette oder die Cache-Datei. Das Laden läuft in einem Thread-Pool
  mit höchstens 4 Threads (wegen des Speichers bei 5000×5000-Covern).
  Danach wird `cover` gemeldet.
- `CoverCache::load_for_path` macht die ganze Cover-Arbeit im Worker-Thread.
  `utils::cache_cover_art` schreibt die PNG-Datei jetzt synchron (erst in eine
  Temp-Datei, dann umbenennen), weil der Worker keinen Main-Loop hat.
- PlayerState, Fenster (Cover und Farben) und MPRIS hören auf `cover` des
  aktuellen Titels und aktualisieren sich, sobald das Cover da ist.

Gemessen im echten Programm (Debug-Build, Testordner):
- `Total loading time for 77 files: 867 ms`. Das Einlesen der Tags selbst
  braucht davon nur 174 ms (Median 2 ms pro Titel). Der Rest ist der
  Overhead der Haupt-Thread-Schleife (eine Datei pro Idle-Durchlauf), siehe
  Schritt 2.
- Die Cover laden danach im Hintergrund (ca. 120–220 ms pro Cover).
- GTKs ListView bindet bei einer so kleinen Liste Zeilen für fast alle Titel.
  Deshalb werden trotzdem alle 76 Cover geladen, aber eben im Hintergrund.

### Schritt 2: Tags parallel und außerhalb des Haupt-Threads lesen
- In `queue_songs` das Einlesen in einen Thread-Pool verlegen
  (`gio::spawn_blocking` oder ein eigener Pool mit
  `available_parallelism()` Threads).
- Die Ergebnisse als einfache Daten (`SongData`-ähnliches `Send`-Struct) per
  `async-channel` an den Haupt-Thread zurückgeben. Erst dort werden die
  `Song`-GObjects erzeugt, weil GObjects/Texturen nicht `Send` sind.
- Den Fortschrittsbalken weiter aktualisieren. Titel bei vielen Dateien in
  Blöcken einfügen (`add_songs`), damit die Liste schnell befüllt wirkt.
- Erwartung: Die Oberfläche bleibt flüssig, und das Lesen ist über sshfs
  parallel statt seriell.

**Status: umgesetzt (noch nicht committet).**
- `SongData::load` liest die Metadaten und gibt bei Fehlern `None` zurück.
  Das alte `SongData::from_uri` gibt es weiter, als Hülle um `load`.
- `Song::load_async` übergibt die Datei sofort an einen eigenen Thread-Pool
  (4–16 Threads, je nach CPU). Das `Song`-Objekt entsteht danach im Haupt-Thread.
- `Window::queue_songs` startet alle Dateien auf einmal und sammelt die
  Ergebnisse in der ursprünglichen Reihenfolge ein (`glib::spawn_future_local`
  statt `idle_add_local`).
- Das blockweise Einfügen habe ich weggelassen. Bei diesen Zeiten bringt es
  nichts.

Gemessen im echten Programm (Debug-Build, Testordner, 77 Titel):
- Ordner in der **schon laufenden** App öffnen: **66–111 ms** (vorher 867 ms,
  ursprünglich mehrere Sekunden).
- App direkt mit dem Ordner starten: ~480 ms, weil gleichzeitig das Fenster
  aufgebaut wird.

### Schritt 3: Cover-Laden selbst beschleunigen
- Cover in einem Hintergrund-Thread laden, die fertige Textur per Kanal
  zurückgeben.
- Gleich beim Dekodieren verkleinern (`Pixbuf::from_stream_at_scale`), statt
  erst 5000×5000 zu dekodieren und dann zu skalieren. Den Gewinn messen, er
  hängt vom JPEG-Lader ab.
- Die Palette nur für den **aktuellen** Titel berechnen, nicht für jeden Titel
  der Liste.
- Die Suche nach externen Cover-Dateien **einmal pro Ordner** machen und das
  Ergebnis merken, statt 8 Zugriffe pro Titel.
- Für kleine Zeilen-Thumbnails eine kleinere Größe (z. B. 48–96 px) verwenden.

**Status: teilweise umgesetzt (noch nicht committet).**

Umgesetzt:
- Die **PNG-Kopie für MPRIS** wird nur noch geschrieben, wenn MPRIS danach
  fragt, also nur für den aktuellen Titel (`Song::cover_cache`). Das geschieht
  im Worker-Thread, danach wird `cover` gemeldet. Vorher wurden 76 PNG-Dateien
  geschrieben (je ~22 ms), jetzt eine. Mit `gdbus` geprüft: MPRIS liefert
  `mpris:artUrl`.
- Die **Farbpalette** wird erst beim ersten Zugriff berechnet
  (`CoverArt::palette`), also nur für den aktuellen Titel. Sie wird aus der
  Textur gelesen (`gdk::TextureDownloader`, RGBA) und für alle Titel mit
  demselben Cover geteilt.
- **Externe Cover-Dateien** (`cover.jpg` …) werden einmal pro Ordner gesucht
  und gemerkt (`CoverCache::find_folder_cover`).

Bewusst nicht umgesetzt:
- `from_stream_at_scale`: gemessen **langsamer** (2,86 s statt 2,41 s für 77
  Cover). Der JPEG-Lader von gdk-pixbuf verkleinert beim Dekodieren hier nicht.
- Kleinere Thumbnails: Gewünscht ist volle Qualität für **4K**. 384 px
  entsprechen genau dem großen Cover (192 px logisch) bei 200 % Skalierung.
  Die Größe bleibt deshalb 384 px.

Gemessen (Debug-Build, App mit dem Ordner gestartet, Zeit ab Ordner-Auflistung):

| | Liste fertig | alle Cover geladen | PNG-Dateien |
|---|---|---|---|
| vor Schritt 3 | 0,47 s | 3,7 s | 76 |
| nach Schritt 3 | 0,47 s | 3,6 s | 1 |
| nach Schritt 3, 8 statt 4 Cover-Threads (nur Test) | – | 2,85 s | 1 |

Bis alle Cover da sind, ändert sich wenig. Gespart werden vor allem
Hintergrundarbeit und Plattenplatz. Die Grenze setzen das Lesen der 144 MB
über sshfs und das Dekodieren der großen JPEGs. Mehr Threads bringen ~20 %,
kosten aber Spitzenspeicher (ein 5000×5000-Cover braucht beim Dekodieren
~75 MB). Deshalb bleibt es bei 4.

### Schritt 4 (optional): Persistenter Tag-Cache
- Wie in g4music: Tags pro URI mit mtime und Größe auf Platte speichern
  (`~/.cache/amberol/tags`).
- Beim erneuten Öffnen desselben Ordners werden nur geänderte Dateien gelesen.
  Das hilft besonders bei sshfs.

**Status: umgesetzt (noch nicht committet).**
- Neues Modul `src/audio/tag_cache.rs`: Pro URI werden Interpret, Titel,
  Album, Dauer und UUID gespeichert, dazu Änderungszeit (ns) und Größe der
  Datei. Gespeichert wird als JSON in `~/.cache/amberol/tags.json` (mit
  `serde_json`, das schon eine Abhängigkeit war), mit Versionsnummer im
  Format.
- `SongData::load` macht zuerst ein `stat`. Stimmen Änderungszeit und Größe
  mit dem Cache überein, wird die Datei nicht geöffnet.
- Nach jedem Laden speichert `Song::save_tag_cache()` den Cache im
  Worker-Thread, aber nur, wenn sich etwas geändert hat. Geschrieben wird
  erst in eine Temp-Datei, dann umbenannt.

Gemessen (Debug-Build, App mit dem Ordner gestartet):

| | Total loading time | gelesen / aus Cache |
|---|---|---|
| 1. Start, leerer Cache | 482 ms | 77 / 0 |
| 2. und 3. Start | **2–3 ms** | 0 / 77 |
| 2 Einträge mit veraltetem Zeitstempel | – | 2 / 75 |

Laden und Speichern des Caches (77 Einträge) dauern je ~1 ms.

Noch offen: Der Cache wird nie aufgeräumt. Einträge für gelöschte Dateien
bleiben stehen. Das sind ~320 Byte pro Titel, also ~3 MB bei 10.000 Titeln.
Falls nötig, später Einträge entfernen, die lange nicht benutzt wurden.

### Schritt 5: Kleinigkeiten
- `queue.contains()` ist O(n) pro Titel (O(n²) gesamt). Bei großen
  Bibliotheken durch ein `HashSet` der UUIDs ersetzen.
- `utils::store_playlist` und `cache_cover_art` prüfen, ob sie im Haupt-Thread
  blockieren.

**Status: umgesetzt (noch nicht committet).**
- **Duplikat-Prüfung:** `Queue::song_keys()` sammelt einmal pro Ladevorgang
  UUIDs und URIs der Warteschlange in HashSets. `SongKeys::contains` prüft
  dann in O(1) und verhält sich genau wie `Song::equals` (gleiche UUID, oder
  gleiche URI, wenn einer keine UUID hat). `Queue::contains` ist entfallen.
- **Ordner auflisten:** `add_files_to_queue` prüft die Dateien und durchsucht
  Ordner jetzt in einem Worker-Thread (`gio::spawn_blocking` mit
  `utils::collect_audio_files`). Vorher lief das rekursiv im Haupt-Thread,
  was bei großen Ordnern über sshfs die Oberfläche einfrieren kann.
- **Wiedergabeliste speichern:** `store_playlist` stellt die Daten weiter im
  Haupt-Thread zusammen, schreibt sie aber in einem eigenen Worker mit genau
  einem Thread (`glib::file_set_contents`, atomar). So bleibt die Reihenfolge
  der Schreibvorgänge erhalten.
- `cache_cover_art` läuft seit Schritt 3 schon im Worker-Thread.

Gemessen (Debug-Build, `D:/Singles` rekursiv: 4.999 Dateien, 4.346 Titel,
Tag-Cache warm), denselben Ordner ein zweites Mal öffnen, also alles Duplikate:

| | Total loading time |
|---|---|
| vor Schritt 5 | 3,47 s |
| nach Schritt 5 | **0,84 s** |

Bemerkt, aber nicht geändert:
- Ausgewählte Titel entfernen (`remove_song` in einer Schleife) ist ebenfalls
  O(n²). Das betrifft aber das Entfernen, nicht das Laden.
- Wird die App innerhalb weniger Millisekunden nach einer Änderung beendet,
  kann das Speichern der Wiedergabeliste ausfallen, weil es jetzt im
  Hintergrund läuft.

## Reihenfolge und Prüfung

1. Schritt 0 (messen) → Schritt 1 → erneut messen. Wahrscheinlich ist das Ziel
   von 2 s damit schon erreicht.
2. Schritt 2 für flüssige Oberfläche und große Ordner.
3. Schritt 3, damit Cover trotzdem schnell erscheinen.
4. Schritt 4 nur, wenn wiederholtes Laden über sshfs noch zu langsam ist.

Bei jedem Schritt prüfen:
- Ladezeit des Testordners (Log `Total loading time`)
- Cover und Hintergrundfarbe des aktuellen Titels stimmen
- Cover in der Wiedergabeliste erscheinen beim Scrollen
- MPRIS zeigt das Cover (nutzt die Cache-Datei in `~/.cache/amberol/covers`)
- Duplikat-Erkennung funktioniert weiter. **Achtung:** Die UUID hängt heute nicht
  am Cover, das muss so bleiben.

## Nacharbeit nach externem Code-Review

**Status: umgesetzt (noch nicht committet).**

| Punkt | Änderung |
|---|---|
| 1. `cover` hatte zwei Bedeutungen | `cover` wird nur noch gemeldet, wenn sich die Textur ändert. MPRIS schreibt die PNG-Kopie selbst über `Song::cache_cover()` (Future) und aktualisiert danach seine Metadaten, wenn der Titel noch aktuell ist. |
| 2. Cover-Datei doppelt gelesen | Die Cover-ID wird beim Tag-Lesen berechnet und im Tag-Cache gespeichert (Format-Version 2). `Song::request_cover` sieht zuerst im `CoverCache` nach und liest die Datei nur, wenn das Cover noch nicht geladen ist. „Kein Cover“ wird ebenfalls gemerkt. |
| 3. unterschiedliche Tag-Wahl | Gelöst durch 2: Die Cover-ID kommt aus demselben Tag wie die Metadaten. |
| 4. alter synchroner Code | `Song::new`, `Song::from_uri`, `SongData::from_uri` und der Setter für `uri` sind entfernt. `uri` ist nur noch lesbar. |
| 5. drei Arten von Hintergrundarbeit | Neues Modul `audio::workers` mit den Pools `Songs`, `Covers` und `Serial` sowie `spawn()` / `run()`. Alle Stellen nutzen es. |
| 6. Cover-Beobachtung doppelt | MPRIS hängt nicht mehr direkt am `Song`. Der Player leitet `cover` von `PlayerState` über das neue `Controller::set_cover` weiter. |
| 7. überlappendes Hinzufügen | `set_queue_loading(true)` sperrt die Aktionen und zeigt den Fortschritt schon vor dem Durchsuchen der Ordner. Der Fortschrittsbalken verschwindet jetzt auch, wenn nichts hinzugefügt wurde. |
| 8. Getter startet Arbeit | Getter sind ohne Nebenwirkung. Cover werden explizit mit `request_cover()` angefordert, von `QueueRow` und von `PlayerState::set_current_song`. |

Kleinere Punkte:
- Der Doc-Kommentar von `load_for_path` ist korrigiert.
- `TagCache::save` serialisiert unter der Sperre und schreibt danach ohne sie.
- Der Tag-Cache nutzt `serde`-Derive statt handgeschriebenem JSON. `serde` steht
  jetzt direkt in `Cargo.toml`, war aber schon über andere Abhängigkeiten
  im Lockfile.
- Doppeltes Dekodieren desselben Covers verhindert eine Warteliste pro
  Cover-ID (`PENDING_COVERS`). Beim Ordner-Cover erklärt ein Kommentar, warum
  das doppelte Nachsehen harmlos ist.
- `SongKeys` liegt jetzt neben `Song::equals`, beide verweisen aufeinander.
- Dass der Tag-Cache nur wächst, ist im Modul dokumentiert, mit Begründung:
  Prüfen, ob Dateien noch existieren, würde über sshfs pro Datei einen
  Netzwerkzugriff kosten und bei nicht eingehängtem Laufwerk alles löschen.
- `subprojects/.wraplock` steht in `.gitignore`.

Gemessen (Debug-Build):
- Testordner (77 Titel): 159 ms beim ersten Laden, 4 ms aus dem Tag-Cache.
  MPRIS liefert `artUrl`, und es wird nur eine PNG-Datei geschrieben.
- Album-Ordner `VA 2014/old cd rip` (228 Titel): Dateien, die samt Bildern
  geöffnet werden, gehen von 205 auf 167 zurück. Jedes Cover wird jetzt genau
  einmal gelesen.

Offen, und deine Entscheidung: `development.md` und `plans/` sind persönliche
Notizen. Für einen Merge-Request nach upstream gehören sie auf einen eigenen
Branch ohne diese Dateien.
