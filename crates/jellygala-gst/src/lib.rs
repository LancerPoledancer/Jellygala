//! Desktop audio backend for Jellygala, built on GStreamer.

pub mod player;
pub mod scratch;

/// Initializes GStreamer; call once at startup. Failures are only a warning:
/// the app still runs without audio.
pub fn init() {
    if let Err(err) = gstreamer::init() {
        eprintln!("warning: GStreamer initialization failed: {err}");
    }
}
