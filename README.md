# Jellygala

A basic Linux music player for [Jellyfin](https://jellyfin.org), built with Rust, GTK4, and GStreamer.

## Features

- Log in to a Jellyfin server with a username and password.
- Browse artists → albums → tracks.
- Stream tracks directly from the server with authenticated playback.
- Transport bar with play/pause, seek slider, and elapsed/total time.
- Album cover art, loaded lazily and cached in memory.
- Session persisted at `~/.config/jellygala/session.toml` with `0600` permissions, so the next launch goes straight to your library.

Clicking a track replaces the currently playing track (there is no queue yet).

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

Or run directly:

```sh
cargo run
```

## Usage

1. Enter the server URL (for example `http://localhost:8096`), username, and password, then click **Log in**.
2. Pick an artist in the left column, an album in the middle column, and click a track in the right column to play it.
3. Use the bottom bar to pause/resume, seek, and see the current position.
4. Click **Log out** to clear the saved session.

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

The test suite starts a local mock Jellyfin server and covers login, browse endpoints, token headers, session file permissions, album-art decoding, and GStreamer playback with auth-header injection.

## Project layout

```
src/
  main.rs              — app entry, window setup, login/browse switching
  config.rs            — session.toml load/save with 0600 permissions
  jellyfin/
    client.rs          — reqwest client, server URL normalization, token headers
    auth.rs            — POST /Users/AuthenticateByName
    api.rs             — /Artists and /Items browse endpoints
  player.rs            — GStreamer playbin3 wrapper (headers, play/pause, seek)
  ui/
    login.rs           — server/username/password form
    browse.rs          — artist/album/track columns and album art cache
    playback.rs        — transport bar with position polling
  tests.rs             — mock-server integration tests
```

## License

MIT — see [LICENSE](LICENSE).
