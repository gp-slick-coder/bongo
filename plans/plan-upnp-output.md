# Plan: Play directly on UPnP renderers

Goal: Bongo's main menu has an *Output Device* submenu. If the user picks a UPnP/DLNA renderer there,
the renderer fetches the **original file, byte for byte**, from Bongo. Nothing
is decoded, resampled, mixed or re-encoded on the desktop.

```
today:   file → GStreamer → PipeWire (48 kHz) → pa-dlna (16 bit FLAC) → renderer
planned: file → HTTP server in Bongo → renderer
```

Bongo stays the remote control: queue, shuffle, repeat, seeking, volume, cover
and media keys (MPRIS) keep working as they do now.

**Status (2026-12-24): steps 0 to 8 are done.** See [Results](#results).

## Findings

### In Bongo

- [`AudioPlayer`](../src/audio/player.rs) owns one `GstBackend` and calls it
  from about 20 places. There is no trait for backends yet.
- [`GstBackend`](../src/audio/gst_backend.rs) reports back through a channel
  (`PlaybackAction::UpdatePosition`, `VolumeChanged`, `PlayNext`). A second
  backend can use the same channel, so the UI does not need to know about it.
- A song change is the sequence *pause, set URI, seek to 0, play*. That is fine
  locally, but would be four or more network requests on a renderer.
- `set_song_uri()` only gets a URI. A renderer also needs title, artist, album,
  duration and MIME type.
- GStreamer errors are only logged. A network backend needs visible errors.
- `PlayerState` starts with volume 1.0 (see the volume risk below).
- Songs are always local paths. The waveform and the covers read the file
  themselves, so they work unchanged with a remote output.
- `AudioPlayer::seek_position_abs()` uses `u64::max` where `u64::min` is meant.
  It has no callers. Remove it, or fix it before using it.
- At the end of the queue, `skip_next()` calls `skip_to(0)` while the state is
  still "playing", and stops afterwards. The first song is started for a moment.
- `update_volume()` sends every reported volume back to the backend. With a
  renderer, that would overwrite a change just made on the device.
- `app.quit` does not stop the playback explicitly.

### The test renderer

foobar2000 with the UPnP renderer component 0.99.49, queried on 2026-12-23:

- Accepts FLAC, WAV, AIFF, MP3, MP4/M4A, Ogg, Musepack, WavPack, WMA and L16.
- Supports `SetAVTransportURI`, `SetNextAVTransportURI`, `Play`, `Pause`,
  `Stop`, `Seek`, `GetPositionInfo`, `GetTransportInfo`, and `GetVolume`.
- Reports its volume as 100.
- Returns a nonsense duration (`1193046:28:15`) for streams without a length,
  so durations must come from Bongo's own tags.

## What we need

| Part | Choice | Why |
|---|---|---|
| HTTP server and client | [`soup3`](https://gitlab.gnome.org/World/Rust/soup3-rs) 0.9 (libsoup 3) | Needs glib/gio 0.22, exactly what Bongo uses. Runs on the GLib main loop, so no second async runtime. GNOME's own HTTP library. |
| XML parsing | `roxmltree` 0.21 | Small, read-only, actively maintained. |
| Discovery (SSDP) | Own code on `gio::Socket` | One multicast request and parsing a few header lines. |
| SOAP and DIDL-Lite | Own code | About ten fixed requests, built from templates with XML escaping. |

Not chosen:

- `rupnp` 3.0: good UPnP client, but needs Tokio and has no file server, so we
  would run two async runtimes and still need an HTTP server.
- `crab-dlna`: last release 2023. `upnp-client`: hardly used.
- GUPnP: C library that would need its own Rust bindings.

New build dependency: `libsoup-3.0-dev`. At runtime libsoup is already pulled
in by `gstreamer1.0-plugins-good`, which the Debian package depends on.

## Architecture

```
AudioPlayer ── Output ─┬─ GstBackend      (this computer, as today)
                       └─ UpnpBackend ─┬─ control: SOAP to the renderer
                                       ├─ poller: position, state, volume
                                       └─ FileServer: HTTP, original bytes
RendererMonitor (SSDP) ──► list of renderers ──► output menu
```

New files:

```
src/audio/backend.rs            trait Backend
src/audio/upnp/mod.rs
src/audio/upnp/discovery.rs     SSDP search, device description
src/audio/upnp/soap.rs          requests, responses, faults, time format
src/audio/upnp/didl.rs          track metadata
src/audio/upnp/file_server.rs   HTTP server with range requests
src/audio/upnp/backend.rs       UpnpBackend and its state machine
```

The network code runs on its own thread with its own `glib::MainContext`.
A slow renderer or a slow network file system must never block the UI.

## Steps

Each step from 1 on builds, passes `build-aux/checks.sh`, and can be merged alone.

### Step 0: Prototype of the file server

A small throwaway program, not merged. It answers one question: can `soup3` send
a large file from sshfs in chunks, without filling the memory?

- Read the next chunk only after the previous one was sent (`wrote-chunk`
  signal), with `set_accumulate(false)` on the response body.
- Check that libsoup does not process the `Range` header a second time.
- Check that the reading stops when the renderer closes the connection.

Done when: a file of several hundred MB arrives unchanged, also as ranges, and
the memory use stays flat. If not, choose another HTTP server before step 1.

**Result (2026-12-23): it works, `soup3` stays.** Tested over the loopback
interface with `curl`, not yet with a renderer:

- A 600 MB file and a 550 MB FLAC from sshfs arrived unchanged, the first one
  also when assembled from ranges. The sshfs file took 5.7 s.
- The memory use stayed at about 11 MB, also with three downloads at once.
- libsoup does not touch a `206` answer that has its own `Content-Range`.
- With a slow client, only slightly more than it received was read. After it
  disconnected, the reading stopped.

For step 3:

- `soup3` needs the feature `v3_2` for `pause()` and `unpause()` on a message,
  so `meson.build` must ask for `libsoup-3.0 >= 3.2`.
- Per chunk (256 KB): read, `append_bytes()`, `unpause()`, wait for
  `wrote-chunk`. Also listen for `disconnected` and `finished`, or the task
  waits forever after an abort.

### Step 1: Split the backend from the player

No visible change.

- Add `trait Backend` with `load(song, start_position, play)`, `play`, `pause`,
  `stop`, `seek`, `set_volume`, `set_replaygain` and `replaygain_available`.
- `load()` replaces the *pause, set URI, seek, play* sequence in
  `skip_next`, `skip_previous`, `skip_to` and `set_playback_state`.
- Move the calculation of relative seeks from `GstBackend` to `AudioPlayer`.
- Tag every backend message with a **session number** that changes on each
  `load()` and output switch. Messages from an old session are dropped.
  Otherwise a late "stopped" of the previous song would skip the next one.
- At the end of the queue, load the first song with `play = false`, so that it
  is never started.
- Separate a volume **reported** by the backend from one **requested** by the
  user or MPRIS. Only a requested volume is sent to the backend.

Done when: local playback behaves as before, including repeat, shuffle,
ReplayGain, media keys, removing the current song, and the end of the queue.

### Step 2: Discovery

- Send `M-SEARCH` for `MediaRenderer:1` on every active IPv4 interface except
  loopback, when the main menu opens and again every 60 s while it is open.
  Listen for `NOTIFY` as well, so devices appear and disappear on their own.
- Send the search from a **fixed port** too: the answers come back to it, and a
  firewall rule needs to name it. If it is taken, use a free one.
- Read the device description: name, UDN and the control URLs of `AVTransport`,
  `RenderingControl` and `ConnectionManager`. Resolve relative URLs.
- Read `GetProtocolInfo` for the supported MIME types.
- Remember **which local address** reached the renderer. The file server must
  use that one. This computer also has several Docker networks.

Done when: a debug log lists foobar2000 and, if it runs, the local upmpdcli.

### Step 3: File server

- Listen only on the local address found in step 2, and only while a renderer is
  selected.
- Use a **fixed default port**, so that a firewall rule is possible. If it is
  taken, use a free one and log it. Choose the port number in this step.
- Serve `GET` and `HEAD` for `/<random token>/<name>.<ext>`. Every `load()` gets
  a **new token**, even for the same song. Otherwise repeating one song would
  not change the `TrackURI`, and step 7 could not see the song change.
- Only the current and the next song are registered; everything else is 404. No
  paths from the request are ever used to open files. Only accept the renderer's
  IP address.
- Send the unchanged file with `Content-Length`, `Accept-Ranges: bytes`, the
  right `Content-Type`, and `206 Partial Content` for ranges. Renderers use
  ranges for seeking.
- Read in chunks, never the whole file into memory. Many files are on sshfs, so
  reads must be asynchronous.
- Serve the cover the same way, as a small image, for renderers with a display.

Done when: `curl` returns a file with the same SHA-256 as the original, also
when it is assembled from ranges.

### Step 4: Playing on the renderer

- `load()`: `SetAVTransportURI` with DIDL-Lite metadata, then `Play`. If the
  start position is not 0, `Seek` once the renderer reports `PLAYING`.
- Fast skipping must not queue up requests: only the last `load()` counts.
- Poll `GetTransportInfo` and `GetPositionInfo` once per second while playing.
  Between two polls, advance the position locally so the waveform moves smoothly.
- Ignore `STOPPED` until the renderer has reported `PLAYING` once since the last
  `load()`. Before that, it is only the state from before the start. If
  `PLAYING` does not come within 10 s of `Play`, treat it as an error.
- End of song: `STOPPED` **and** the position was within about 3 s of the end →
  `PlayNext`. Use the last position **before** `STOPPED`, because some renderers
  reset it to 0. `STOPPED` at any other point means somebody stopped the renderer:
  Bongo pauses and does not skip.
- If the renderer's URI is no longer ours, another app took over. Bongo pauses
  and sends no further commands.
- If the renderer does not support the file's MIME type, say so and skip the
  song. **Never convert silently.** Try the usual aliases (`audio/flac`,
  `audio/x-flac`) first.
- Do not send any volume until step 6.
- On quitting Bongo, send `Stop` and wait at most 1 s for the answer. Do not send
  it if another app has taken over the renderer.
- After three failed requests in a row: pause, show a toast, and return to
  "This Computer" without starting to play there.

Done when: a whole album plays through on foobar2000, with pausing, seeking and
skipping from Bongo and from the media keys.

### Step 5: Output menu

- An *Output Device* submenu in the existing main menu (the ☰ button), in the
  same section as *ReplayGain* and built the same way: one choice is marked.
  No new button in the playback controls.

  ```
  ReplayGain     ▸
  Output Device  ▸   ● This Computer
                     ○ foobar2000
                     ○ upmpdcli
  ```

- "This Computer" is always there. The renderers come from a `gio::Menu` that
  is filled at runtime. The action is `win.output` with the UDN as its target.
- Opening the main menu starts the search, so the list is usually ready when
  the submenu opens. Check that the open submenu survives a list update.
- While a renderer is active, the ☰ button is highlighted and its tooltip
  names the renderer. Otherwise the active output would be hidden in the menu.
- Switching keeps the song, the position, and whether it was playing. The old
  output is stopped first, so both never play at the same time.
- Disable the *ReplayGain* submenu's choices while a renderer is active: it
  would need to change the audio data. Explain this in the README, because menu
  items have no room for it.
- If no renderer is found, the submenu shows a disabled entry "No devices found".
  The README explains which firewall rules are needed.
- Toasts for "Renderer not reachable" and "Format not supported".
- Remember the last renderer (GSettings key with its UDN) and mark it in the
  list, but always **start with "This Computer"**.
- The computer must stay awake while a renderer plays, because the file comes
  from here. `InhibitController` already prevents suspend while playing, so
  the renderer's state only has to reach `PlaybackState`.

Done when: it can be used without reading instructions, also by keyboard.

### Step 6: Volume

- On connecting, **read** the renderer's volume and show it. Never send Bongo's
  own volume: it starts at 100 % and could be dangerously loud.
- The slider sets the renderer's volume, at most about 10 times per second.
- Hide the slider if the renderer has no `RenderingControl`.
- On switching back, restore the previous local volume.

### Step 7: Gapless playback

- Send the next song with `SetNextAVTransportURI` if the renderer lists that
  action. Send it again whenever queue, shuffle or repeat mode change.
- Recognise the song change by the changed `TrackURI`, and update Bongo's queue
  without a new `load()`.

This is a separate step because it reverses who decides about the song change.
Until then there is a short gap between songs.

### Step 8: Packaging and documentation

- `Cargo.toml`, `Cargo.lock`, `meson.build` (`libsoup-3.0`), and
  `libsoup-3.0-dev` in `.github/workflows/release.yml`.
- Check the package check in `bongo.sh` and the dependencies of the `.deb`.
- `po/POTFILES.in`, REUSE headers, `CHANGES.md`, README, and the shortcuts
  dialog if there is a shortcut for the output menu.

## Tests

Unit tests, without a network:

- SSDP answers and device descriptions, including relative URLs
- `Range` headers: open, closed, suffix, invalid, past the end
- DIDL-Lite with `&`, `<`, quotes, umlauts and missing tags
- Time format `H:MM:SS`, including `NOT_IMPLEMENTED` and nonsense values
- State machine: end of song, position reset to 0, `STOPPED` before the first
  `PLAYING`, stopped from outside, taken over, late messages
- End of the queue: the first song is loaded but never started
- A reported volume is not sent back

On real devices:

| Test | Expected |
|---|---|
| FLAC 44.1/16, 96/24; MP3; M4A; WAV | Plays; foobar2000 shows the original sample rate and bit depth |
| Song from the sshfs mount | Plays without dropouts |
| Skip quickly ten times | Only the last song plays |
| Stop in foobar2000 | Bongo pauses and does not skip |
| Switch off the renderer | Message within a few seconds, UI stays responsive |
| End of the queue | Playback stops, the first song is not heard |
| Change the volume on the renderer | Bongo follows and does not change it back |
| Quit Bongo while playing | The renderer stops |
| Firewall active | The README rules are enough for discovery and playback |
| Second renderer (upmpdcli) | Same behaviour |

## Risks

- **Renderers differ.** Only foobar2000 and upmpdcli are tested. Others may
  need workarounds; collect them in one place, by model name.
- **Files on sshfs.** Bongo reads the file over the network and sends it over
  the network again. In the test setup the `mediaplayer` mount and foobar2000 are
  on the same computer (192.168.50.3), so files travel to Bongo and back. That
  costs bandwidth, not quality.
- **Firewall.** The renderer must be able to reach Bongo's port. If no request
  arrives within 10 s of `Play`, the message should name the firewall. It can
  also block the answers to the search, which come to the port that sent it.
  Then the device list stays empty.
- **Bit-perfect only up to the renderer.** What reaches the DAC depends on the
  output and DSP settings in foobar2000.

## Not planned

- Transcoding, streaming to several renderers at once, Chromecast, AirPlay
- Browsing media servers: Bongo does not manage collections
- UPnP events (GENA) instead of polling: possible later, needs a callback server

## Open decisions

1. **Merge steps 1 to 6 first, and gapless (7) later?** Recommended: yes.
2. **Format not supported: skip or stop?** Recommended: skip with a message, but
   stop after three songs in a row.
3. **Keep the scope?** The README says "Bongo plays music, and nothing else". An
   output menu fits that; a media server browser would not.

## Order

Step 0 first, because it can change the choice of library. Then steps 1 to 4,
with the renderer chosen by an environment variable. That proves the hard part,
playback on a real device, before any UI work. Then 5, 6 and 8 for a release,
and 7 after that.

## Results

Tested on 2026-12-24 with foobar2000 (muted), upmpdcli with a private mpd, and
a small fake renderer for the error cases.

Works on foobar2000: FLAC 44.1/16 and 96/24, WAV, MP3, M4A, Ogg, a 550 MB FLAC
from sshfs, seeking, pausing, volume, cover, gapless playback, the end of the
queue, skipping an unsupported format (raw AAC), being taken over by another
app, and stopping the renderer when Bongo quits.

Works on upmpdcli: the same controls, pausing and stopping from outside,
changing the volume on the device, repeat, and skipping quickly.

Checked with the fake renderer: songs it refuses (Bongo stops after three), a
renderer that never fetches the file (the message names the firewall), and one
that stops answering (back to "This Computer" after 14 s, paused).

Decisions made on the way:

- Port 8099, for the file server (TCP) and the search (UDP). If it is taken,
  a free one is used.
- An unsupported song is skipped with a message. After three failures in a row
  the playback stops.
- Muting is per output: a renderer always starts with its own volume, and this
  computer gets its mute state back.
- A refused Stop is repeated until the renderer has stopped or plays something
  that is not ours.

Left for a separate refactoring: replacing the `is_remote()` checks with
capabilities of the `Backend`, an enum for the state of the worker, `Failed`
events from GStreamer, and one way to measure time.

Not tested: listening to it, the bit depth foobar2000 shows, a whole album in
one go, using the menu with the keyboard only, and other renderers.
