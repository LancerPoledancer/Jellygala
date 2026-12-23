//! Platform-independent core of Jellygala: the Jellyfin and Lidarr clients,
//! the play queue, the audio cache, downloads and persisted settings.
//!
//! No UI toolkit or audio backend lives here, so every frontend (the GTK app
//! today, a Slint or Android shell later) shares the same behavior.

pub mod audio_cache;
pub mod config;
pub mod downloads;
pub mod jellyfin;
pub mod lidarr;
pub mod queue;

use std::rc::Rc;

/// Callback used to surface errors in the shell's banner.
pub type Notice = Rc<dyn Fn(Option<&str>)>;
