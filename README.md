# Jellygala

A music player for [Jellyfin](https://jellyfin.org), built with Rust, GTK4, and GStreamer. No libadwaita — the look and feel comes from plain GTK4 CSS with hot-swappable skins.

## Features

- **Login & session** — authenticate against any Jellyfin server; the session is persisted at `~/.config/jellygala/session.toml` with `0600` permissions, so the next launch goes straight to your library.
- **Browse** — artists → albums → tracks, with album cover art loaded lazily and cached in memory.
- **Queue** — click a track to queue its whole album; right-click offers *Play next* / *Add to queue*. A slide-over panel lists upcoming tracks with click-to-jump, per-row remove, and clear-upcoming.
- **Transport** — play/pause, seek slider, elapsed/total time, shuffle, repeat (off / all / one), playback speed (0.5×–2×, pitch-preserved), and a volume slider. Shuffle keeps the current track and restores the saved order when disabled; previous restarts the track after 3 seconds.
- **Local cache** — tracks are downloaded to `~/.cache/jellygala/audio` in the background, so replays, seeks, and speed changes play from disk instead of the network. Least-recently-used entries are evicted past the budget, which is adjustable in Settings (2 GiB by default).
- **Offline downloads** — download a track, album, or playlist from its Download button or the track context menu. Downloads are kept in `~/.local/share/jellygala/downloads` until removed, never pruned by the cache limit, and played in preference to streaming, so the Downloads page works without a connection.
- **Settings overlay** — an in-app overlay for appearance, playback (remember the queue, scrobbling, crossfade), audio output device, song-cache location/size, downloads (including a lower-bitrate download quality), keyboard shortcuts, and account actions.
- **Appearance** — hot-swappable skins: the built-in *Gala Dark* and *Gala Light* skins (Valve *Deadlock*-inspired art-deco noir), and your own under `~/.config/jellygala/skins/<id>/`. Skin changes apply instantly and persist.

## Requirements

- Rust toolchain (2021 edition)
- GTK 4 development libraries
- GStreamer 1.x with `playbin3`, `souphttpsrc` (GStreamer 1.24+ uses the `extra-headers` property), audio sinks (PipeWire/PulseAudio/ALSA), and codecs/parsers for your library's formats

On Arch Linux, for example:

```sh
sudo pacman -S gtk4 gstreamer gst-plugins-base gst-plugins-good gst-plugins-bad gst-plugins-ugly gst-libav
```

## Build and run

```sh
cargo build --release
./target/release/jellygala
```

Or run directly with `cargo run`.

## Usage

1. Enter the server URL (for example `http://localhost:8096`), username, and password, then click **Log in**.
2. Pick an artist, then an album — clicking a track queues the album and starts playback. Right-click a track for *Play next* / *Add to queue*.
3. Use the bottom bar to pause/resume, seek, shuffle, cycle repeat, change speed, adjust volume, and open the queue panel.
4. Click **Download** on an album or playlist (or right-click a track) to keep it for offline listening; the **Downloads** page in the sidebar lists everything stored locally.
5. The gear opens the Settings overlay: switch skins (they reload live while you edit them), tune playback and audio output, adjust the song-cache budget, manage downloads, and log out.

Keyboard: `Space` play/pause, `Ctrl+,` settings, `Ctrl+←/→` previous/next, `Ctrl+↑/↓` volume, `Ctrl+L` search.

Preferences live in `~/.config/jellygala/settings.toml` (skin, volume, cache limit, playback options); the last queue and position in `playback.toml`; the session in `session.toml`, all beside each other.

### Skins

A skin is a directory under `assets/skins/` (embedded in the binary) or `~/.config/jellygala/skins/<id>/` (yours). Stylesheet layers, in order:

1. `assets/base.css` — structural layout (compiled in)
2. the active skin's `style.css` — colors, typography, imagery
3. `~/.config/jellygala/custom.css` — your overrides, always loaded last

A skin's CSS should express its chrome through the one 9-slice `border-image` contract the base layout expects; see `assets/skins/gala-dark/style.css` for a complete example, and `tools/make_ui_assets.py` for the generator behind its PNG assets. A skin owns its whole look, including whether it is dark or light: *Gala Light* is the same design in a parchment palette.

## AppImage

Build a lean AppImage (it bundles the Jellygala binary; GTK4 and GStreamer with their plugins remain host requirements):

```sh
./packaging/build-appimage.sh
```

The output is written to `dist/Jellygala-x86_64.AppImage`. The script downloads `appimagetool` automatically if it is not installed, or uses `$APPIMAGETOOL` if set.

## Tests

```sh
cargo test
```

The test suite starts a local mock Jellyfin server (with HTTP range support for media) and covers login, browse endpoints, token headers, session file permissions, album-art decoding, GStreamer playback with auth-header injection, seeking and speed changes, and the local track cache. Two tests are `#[ignore]`d: `builtin_stylesheets_parse` (initializes GTK — run it alone) and `live_login_against_real_server` (needs real credentials via environment variables).

## Project layout

```
src/
  main.rs                 — app entry, window setup, login/browse switching
  config.rs               — session/settings persistence (0600 permissions)
  queue.rs                — queue model, shuffle & repeat modes
  player.rs               — GStreamer playbin3 wrapper (headers, play/pause, seek)
  playback_controller.rs  — transport state shared between UI and player
  skin.rs                 — skin manager, staging, live reload
  assets.rs               — embedded built-in skins (include_bytes!)
  audio_cache.rs          — on-disk track cache with LRU eviction
  downloads.rs            — persistent offline downloads and their manifest
  jellyfin/
    client.rs             — reqwest client, URL normalization, auth headers
    auth.rs               — POST /Users/AuthenticateByName
    api.rs                — /Artists and /Items browse endpoints
  ui/
    browse.rs             — shell: header, toolbar, sidebar, content, queue, transport
    nav.rs                — routing and the shared UI context
    components.rs         — shared widgets: track lists, cards, section headers
    home.rs               — Home shelves
    library.rs            — browse and search pages
    offline.rs            — Downloads page (works without a connection)
    sidebar.rs            — navigation rail and playlist section
    playback.rs           — transport bar: position, shuffle, repeat, volume
    queue.rs              — slide-over queue panel
    turntable.rs          — spinning record view
    lyrics.rs             — lyrics panel shown beside the turntable
    sigil_slider.rs       — custom-drawn slider rail
    settings.rs           — settings window: appearance, cache, downloads, account
    snapshots.rs          — playback snapshot bus
    window_controls.rs    — custom window buttons
    art.rs                — in-memory art cache
    background.rs         — themed window background
    login.rs              — server/username/password form
  tests.rs                — mock-server integration tests
assets/
  base.css                — structural stylesheet (first layer)
  skins/gala-dark/        — built-in Gala Dark skin: style.css, skin.toml, fonts, PNGs
  skins/gala-light/       — built-in Gala Light skin: the parchment palette
tools/
  make_ui_assets.py       — generator for the Gala skins' PNG assets
packaging/
  build-appimage.sh       — AppImage build script
  AppRun                  — AppImage entrypoint
  jellygala.desktop       — desktop file
  jellygala.png           — icon
```

## License

MIT — see [LICENSE](LICENSE).