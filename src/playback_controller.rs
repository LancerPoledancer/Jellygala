//! Playback orchestration: owns the queue and drives the GStreamer player.
//!
//! The controller is main-thread-only, like the widgets that observe it. It is
//! the single source of truth for queue state, so the transport bar, queue
//! panel, and row highlights can all refresh from [`PlaybackSnapshot`].

use std::cell::{Cell, RefCell};
use std::path::Path;
use std::rc::{Rc, Weak};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::Result;
use serde::{Deserialize, Serialize};

use crate::audio_cache::{AudioCache, DownloadProgress};
use crate::downloads::Downloads;
use crate::jellyfin::api::{self, Track};
use crate::jellyfin::client::Client;
use crate::player::{Player, PlayerEvent};
use crate::queue::{Queue, QueueItem, QueueState, RepeatMode, TrackInfo};

const PLAY_METHOD: &str = "DirectStream";
const PROGRESS_INTERVAL: Duration = Duration::from_secs(10);
/// How often the queue and position are written while playing.
const SESSION_SAVE_INTERVAL: Duration = Duration::from_secs(5);
/// Granularity of the crossfade ramp.
const FADE_TICK: Duration = Duration::from_millis(50);
const PLAYBACK_FILE: &str = "playback.toml";

/// Everything needed to resume where the last run left off.
#[derive(Debug, Default, Serialize, Deserialize)]
struct SavedPlayback {
    #[serde(default)]
    queue: Option<QueueState>,
    #[serde(default)]
    position_secs: u64,
    #[serde(default = "default_speed")]
    speed: f64,
}

fn default_speed() -> f64 {
    1.0
}

fn playback_path() -> std::path::PathBuf {
    crate::config::config_dir().join(PLAYBACK_FILE)
}

/// The album a batch of tracks came from. Used to fill in metadata the track
/// endpoint does not return (artist, album id, display name).
#[derive(Debug, Clone)]
pub struct AlbumContext {
    pub album_id: String,
    pub album_name: String,
    pub artist_name: String,
}

impl AlbumContext {
    pub fn track_info(&self, track: &Track) -> TrackInfo {
        let album = track
            .album
            .as_ref()
            .filter(|album| !album.is_empty())
            .cloned()
            .unwrap_or_else(|| self.album_name.clone());
        TrackInfo {
            track_id: track.id.clone(),
            title: track.name.clone(),
            artist: self.artist_name.clone(),
            album,
            album_id: Some(self.album_id.clone()),
            duration_secs: track.duration_secs(),
            duration_ticks: track.run_time_ticks,
            number: track.index_number,
            is_favorite: track.is_favorite(),
        }
    }
}

/// Builds queue metadata from the track's own Jellyfin metadata. Used for
/// mixed lists such as favorites, recent history, search, and playlists.
pub fn track_info_from_track(track: &Track) -> TrackInfo {
    TrackInfo {
        track_id: track.id.clone(),
        title: track.name.clone(),
        artist: track.artist_name(),
        album: track.album_name(),
        album_id: track.album_id.clone(),
        duration_secs: track.duration_secs(),
        duration_ticks: track.run_time_ticks,
        number: track.index_number,
        is_favorite: track.is_favorite(),
    }
}

/// Immutable view of the queue for UI refreshes.
#[derive(Debug, Clone)]
pub struct PlaybackSnapshot {
    pub items: Vec<QueueItem>,
    pub current: Option<usize>,
    pub shuffle: bool,
    pub repeat: RepeatMode,
    pub volume: f64,
    pub speed: f64,
}

impl PlaybackSnapshot {
    pub fn current_item(&self) -> Option<&QueueItem> {
        self.current.and_then(|index| self.items.get(index))
    }
}

type ChangeHandler = Rc<dyn Fn(&PlaybackSnapshot)>;
type ErrorHandler = Rc<dyn Fn(&str)>;

enum PlaybackReport {
    Started(api::PlaybackStartReport),
    Progress(api::PlaybackProgressReport),
    Stopped(api::PlaybackStopReport),
}

/// Serialises session reports in order on the shared HTTP runtime. Sending
/// through one channel prevents a stop for the previous track from overtaking
/// the start for the next one.
struct PlaybackReporter {
    tx: tokio::sync::mpsc::UnboundedSender<PlaybackReport>,
}

impl PlaybackReporter {
    fn new(client: Client) -> Self {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<PlaybackReport>();
        crate::ui::spawn_background(async move {
            while let Some(report) = rx.recv().await {
                let result = match &report {
                    PlaybackReport::Started(report) => {
                        api::report_playback_started(&client, report).await
                    }
                    PlaybackReport::Progress(report) => {
                        api::report_playback_progress(&client, report).await
                    }
                    PlaybackReport::Stopped(report) => {
                        api::report_playback_stopped(&client, report).await
                    }
                };
                if let Err(err) = result {
                    eprintln!("warning: playback report failed: {err:#}");
                }
            }
        });
        Self { tx }
    }

    fn send(&self, report: PlaybackReport) {
        let _ = self.tx.send(report);
    }
}

struct ActivePlayback {
    item_id: String,
    session_id: String,
    duration_ticks: Option<u64>,
    paused: bool,
    last_position_ticks: u64,
}

fn volume_level(volume: f64) -> i32 {
    (volume.clamp(0.0, 1.0) * 100.0).round() as i32
}

/// `file://` URI for a local path, escaping spaces and special characters.
fn file_uri(path: &Path) -> String {
    glib::filename_to_uri(path, None)
        .map(|uri| uri.to_string())
        .unwrap_or_else(|_| format!("file://{}", path.display()))
}

/// Volume multiplier for a crossfade: ramps up over the first `seconds` and
/// down over the last `seconds` of a track. Ticks are Jellyfin 100 ns units.
fn crossfade_factor(position: u64, duration: Option<u64>, seconds: u64) -> f64 {
    let fade_ticks = (seconds as f64) * 10_000_000.0;
    if fade_ticks <= 0.0 {
        return 1.0;
    }
    let mut factor = (position as f64 / fade_ticks).min(1.0);
    if let Some(duration) = duration {
        let remaining = duration.saturating_sub(position);
        factor = factor.min((remaining as f64 / fade_ticks).min(1.0));
    }
    factor.clamp(0.0, 1.0)
}

fn new_play_session_id() -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let count = COUNTER.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    format!("jellygala-{nanos:x}-{count:x}")
}

pub struct PlaybackController {
    player: Rc<Player>,
    client: Client,
    cache: AudioCache,
    /// Explicit offline downloads, which win over the cache and the stream.
    /// `None` in tests that only exercise the cache.
    downloads: Option<Rc<Downloads>>,
    self_weak: RefCell<Weak<PlaybackController>>,
    /// Incremented for every track start; stale download callbacks are dropped.
    cache_generation: Cell<u64>,
    /// Whether the current stream is playing from the local cache.
    playing_cached: Cell<bool>,
    /// Position to restore after switching to the cached file.
    pending_resume: Cell<Option<u64>>,
    /// Position shown while the record is scratched: the UI follows the
    /// platter without seeking the pipeline, which is seeked once when the
    /// scratch settles.
    scrub_position: Cell<Option<u64>>,
    /// Last position seen while waiting to restore: the seek is only issued
    /// once the new stream is demonstrably advancing.
    resume_watch: Cell<Option<u64>>,
    /// Track id and byte counter of the in-flight cache download.
    download_progress: RefCell<Option<(String, Arc<DownloadProgress>)>>,
    /// Whether plays are reported to Jellyfin.
    scrobble: Cell<bool>,
    /// Fade-out/fade-in length between tracks, in seconds (0 = off).
    crossfade_secs: Cell<u64>,
    fade_timer: RefCell<Option<glib::SourceId>>,
    /// Whether the queue and position survive a restart.
    remember_session: Cell<bool>,
    /// Position to restore when the restored track finally starts.
    saved_resume: RefCell<Option<(String, u64)>>,
    last_persist: Cell<Instant>,
    queue: RefCell<Queue>,
    loaded: Cell<bool>,
    reporter: PlaybackReporter,
    active_report: RefCell<Option<ActivePlayback>>,
    last_report: Cell<Instant>,
    progress_timer: Cell<Option<glib::SourceId>>,
    on_change: RefCell<Option<ChangeHandler>>,
    on_error: RefCell<Option<ErrorHandler>>,
}

impl Drop for PlaybackController {
    fn drop(&mut self) {
        // Close any still-active playback session when the browse page goes
        // away (e.g. the window is closed).
        self.report_stopped(None, false);
        self.persist_session();
        if let Some(source) = self.progress_timer.take() {
            source.remove();
        }
        if let Some(source) = self.fade_timer.borrow_mut().take() {
            source.remove();
        }
    }
}

impl PlaybackController {
    pub fn new(player: Rc<Player>, client: Client) -> Self {
        let cache = AudioCache::new();
        let settings = crate::config::load_settings();
        let mut controller = Self::with_cache(player, client, cache);
        controller.downloads = Some(Downloads::shared());
        controller.scrobble.set(settings.scrobble);
        controller.crossfade_secs.set(settings.crossfade_secs);
        controller.remember_session.set(settings.remember_session);
        controller
    }

    /// Like [`new`](Self::new) with an explicit cache (tests use a temporary
    /// directory instead of the user's cache).
    pub fn with_cache(player: Rc<Player>, client: Client, cache: AudioCache) -> Self {
        let reporter = PlaybackReporter::new(client.clone());
        Self {
            player,
            client,
            cache,
            downloads: None,
            self_weak: RefCell::new(Weak::new()),
            cache_generation: Cell::new(0),
            playing_cached: Cell::new(false),
            pending_resume: Cell::new(None),
            scrub_position: Cell::new(None),
            resume_watch: Cell::new(None),
            download_progress: RefCell::new(None),
            scrobble: Cell::new(true),
            crossfade_secs: Cell::new(0),
            fade_timer: RefCell::new(None),
            remember_session: Cell::new(false),
            saved_resume: RefCell::new(None),
            last_persist: Cell::new(Instant::now()),
            queue: RefCell::new(Queue::new()),
            loaded: Cell::new(false),
            reporter,
            active_report: RefCell::new(None),
            last_report: Cell::new(Instant::now()),
            progress_timer: Cell::new(None),
            on_change: RefCell::new(None),
            on_error: RefCell::new(None),
        }
    }

    /// Hooks the controller into the player's bus events. Call once after the
    /// controller is inside an `Rc`.
    pub fn install(self: &Rc<Self>) {
        *self.self_weak.borrow_mut() = Rc::downgrade(self);
        let weak = Rc::downgrade(self);
        self.player.set_event_handler(move |event| {
            if let Some(controller) = weak.upgrade() {
                controller.handle_player_event(event);
            }
        });

        // Periodically report listening progress so the server can keep the
        // session alive and save the resume position for long tracks.
        if let Some(previous) = self.progress_timer.take() {
            previous.remove();
        }
        let weak = Rc::downgrade(self);
        let source = glib::timeout_add_local(Duration::from_secs(1), move || {
            let Some(controller) = weak.upgrade() else {
                return glib::ControlFlow::Break;
            };
            controller.report_progress_if_due();
            controller.persist_if_due();
            glib::ControlFlow::Continue
        });
        self.progress_timer.set(Some(source));
        self.ensure_fade_timer();
    }

    pub fn set_on_change<F>(&self, handler: F)
    where
        F: Fn(&PlaybackSnapshot) + 'static,
    {
        *self.on_change.borrow_mut() = Some(Rc::new(handler));
    }

    pub fn set_on_error<F>(&self, handler: F)
    where
        F: Fn(&str) + 'static,
    {
        *self.on_error.borrow_mut() = Some(Rc::new(handler));
    }

    /// Enables or disables reporting plays to Jellyfin. Disabling closes the
    /// session that is already running.
    pub fn set_scrobbling(&self, enabled: bool) {
        if enabled == self.scrobble.get() {
            return;
        }
        if !enabled {
            self.report_stopped(None, false);
        }
        self.scrobble.set(enabled);
    }

    /// Changes the crossfade length (seconds; 0 disables it) and applies it.
    pub fn set_crossfade(&self, seconds: u64) {
        self.crossfade_secs.set(seconds.min(10));
        self.ensure_fade_timer();
    }

    pub fn set_remember_session(&self, remember: bool) {
        self.remember_session.set(remember);
        if !remember {
            let _ = std::fs::remove_file(playback_path());
        }
    }

    pub fn set_audio_device(&self, device: Option<&gstreamer::Device>) -> Result<()> {
        self.player.set_audio_device(device)
    }

    /// Rebuilds the queue and position from the last run. Playback stays
    /// paused until the user presses play.
    pub fn restore_session(&self) {
        if !self.remember_session.get() {
            return;
        }
        let Ok(text) = std::fs::read_to_string(playback_path()) else {
            return;
        };
        let Ok(saved) = toml::from_str::<SavedPlayback>(&text) else {
            return;
        };
        let Some(queue) = saved.queue else {
            return;
        };
        if queue.items.is_empty() {
            return;
        }
        self.queue.borrow_mut().restore_state(queue);
        if (saved.speed - 1.0).abs() > f64::EPSILON {
            self.player.set_speed(saved.speed);
        }
        if saved.position_secs > 0 {
            if let Some(item) = self.queue.borrow().current_item() {
                *self.saved_resume.borrow_mut() =
                    Some((item.track.track_id.clone(), saved.position_secs));
            }
        }
        self.emit_change();
    }

    fn persist_if_due(&self) {
        if !self.player.is_playing() {
            return;
        }
        if self.last_persist.get().elapsed() < SESSION_SAVE_INTERVAL {
            return;
        }
        self.last_persist.set(Instant::now());
        self.persist_session();
    }

    /// Writes the current queue and position, or removes the file when there
    /// is nothing worth restoring.
    fn persist_session(&self) {
        // Leave the file alone when the feature is off: it may belong to
        // another run (or another test), and turning it off already cleared it.
        if !self.remember_session.get() {
            return;
        }
        let queue = self.queue.borrow();
        if queue.items().is_empty() {
            let _ = std::fs::remove_file(playback_path());
            return;
        }
        let current_id = queue.current_item().map(|item| item.track.track_id.clone());
        let position = match (self.saved_resume.borrow().clone(), current_id) {
            (Some((id, seconds)), Some(current)) if id == current => seconds,
            _ => self.player.position_secs().unwrap_or(0),
        };
        let saved = SavedPlayback {
            queue: Some(queue.state()),
            position_secs: position,
            speed: self.player.speed(),
        };
        drop(queue);

        let Ok(text) = toml::to_string_pretty(&saved) else {
            return;
        };
        let dir = crate::config::config_dir();
        if let Err(err) = std::fs::create_dir_all(&dir) {
            eprintln!("warning: could not create {}: {err}", dir.display());
            return;
        }
        let path = playback_path();
        let tmp = path.with_extension("toml.tmp");
        if let Err(err) = std::fs::write(&tmp, text).and_then(|_| std::fs::rename(&tmp, &path)) {
            eprintln!("warning: could not save the playback session: {err}");
        }
    }

    /// Starts or stops the fade timer with the crossfade setting.
    fn ensure_fade_timer(&self) {
        if self.crossfade_secs.get() == 0 {
            if let Some(source) = self.fade_timer.borrow_mut().take() {
                source.remove();
            }
            self.player.set_fade(1.0);
            return;
        }
        if self.fade_timer.borrow().is_some() {
            return;
        }
        let weak = self.self_weak.borrow().clone();
        let source = glib::timeout_add_local(FADE_TICK, move || {
            let Some(controller) = weak.upgrade() else {
                return glib::ControlFlow::Break;
            };
            // Do not wake up 20 times a second while paused; the next UI poll
            // restarts the timer when playback resumes.
            if !controller.player.is_playing() {
                *controller.fade_timer.borrow_mut() = None;
                return glib::ControlFlow::Break;
            }
            controller.tick_fade();
            glib::ControlFlow::Continue
        });
        *self.fade_timer.borrow_mut() = Some(source);
    }

    /// Ramps the volume at the start and end of each track.
    fn tick_fade(&self) {
        let seconds = self.crossfade_secs.get();
        if seconds == 0 || !self.player.has_track() {
            return;
        }
        let Some(position) = self.player.position_ticks() else {
            return;
        };
        self.player.set_fade(crossfade_factor(
            position,
            self.player.duration_ticks(),
            seconds,
        ));
    }

    fn handle_player_event(&self, event: PlayerEvent) {
        match event {
            PlayerEvent::Eos => self.handle_eos(),
            PlayerEvent::Error(message) => {
                self.report_stopped(None, true);
                self.loaded.set(false);
                self.player.stop();
                self.emit_error(&format!("Playback error: {message}"));
                self.emit_change();
            }
        }
    }

    fn handle_eos(&self) {
        // The player has already been moved to Ready for EOS, so report the
        // full runtime. For a completed track this is what lets Jellyfin mark
        // it as played (scrobble it).
        let duration_ticks = self
            .active_report
            .borrow()
            .as_ref()
            .and_then(|active| active.duration_ticks);
        self.report_stopped(duration_ticks, false);

        let outcome = self.queue.borrow_mut().auto_advance();
        match outcome {
            crate::queue::AutoAdvance::Play(item) | crate::queue::AutoAdvance::Replay(item) => {
                if let Err(err) = self.start_item(&item) {
                    self.emit_error(&format!("Could not start playback: {err:#}"));
                    self.loaded.set(false);
                    self.emit_change();
                }
            }
            crate::queue::AutoAdvance::Finished => {
                self.loaded.set(false);
                self.player.stop();
                self.emit_change();
            }
        }
    }

    fn start_item(&self, item: &QueueItem) -> Result<()> {
        // Finish the previous report before the player resets its position.
        self.report_stopped(None, false);
        let track_id = item.track.track_id.clone();
        // A deliberate download is the best source: it is permanent, so it
        // works offline, and it is a local file, so seeks and speed changes do
        // too.
        let downloaded = self
            .downloads
            .as_ref()
            .and_then(|downloads| downloads.path_for(&track_id));
        let cached = if downloaded.is_some() {
            None
        } else {
            self.cache.get(&track_id)
        };
        let local = downloaded.as_ref().or(cached.as_ref());
        let uri = match local {
            Some(path) => file_uri(path),
            None => self.client.stream_url(&track_id),
        };
        self.player.play(&uri, self.client.authorization_header())?;
        self.player.set_fade(if self.crossfade_secs.get() > 0 {
            0.0
        } else {
            1.0
        });
        self.playing_cached.set(local.is_some());
        self.pending_resume.set(None);
        self.resume_watch.set(None);
        // A restored track resumes at the saved position once it runs.
        if let Some((id, seconds)) = self.saved_resume.take() {
            if id == track_id {
                self.pending_resume.set(Some(seconds));
            }
        }
        self.loaded.set(true);
        self.report_started(&item.track);
        self.emit_change();

        let generation = self.cache_generation.get().wrapping_add(1);
        self.cache_generation.set(generation);
        if local.is_none() {
            self.start_cache_download(&track_id, generation);
        }
        Ok(())
    }

    /// Downloads the current track in the background so later plays, seeks,
    /// and speed changes run from a local file.
    fn start_cache_download(&self, track_id: &str, generation: u64) {
        let weak = self.self_weak.borrow().clone();
        if weak.upgrade().is_none() {
            return;
        }
        let client = self.client.clone();
        let cache = self.cache.clone();
        let track = track_id.to_string();
        let track_for_download = track.clone();
        let part = cache.part_path_for(track_id, generation);
        let progress = Arc::new(DownloadProgress::default());
        *self.download_progress.borrow_mut() = Some((track.clone(), progress.clone()));
        crate::ui::spawn_task(
            async move {
                client
                    .download_stream(&track_for_download, &part, &progress)
                    .await?;
                Ok::<_, anyhow::Error>(part)
            },
            move |result| {
                if let Some(controller) = weak.upgrade() {
                    controller.finish_cache_download(&track, generation, result);
                }
            },
        );
    }

    fn clear_download_progress(&self, track_id: &str) {
        let mut guard = self.download_progress.borrow_mut();
        if guard.as_ref().is_some_and(|(track, _)| track == track_id) {
            *guard = None;
        }
    }

    /// How much of the current track is already available locally (0.0-1.0),
    /// for the seek rail's loaded indicator.
    pub fn cache_fraction(&self) -> Option<f64> {
        let current = self
            .queue
            .borrow()
            .current_item()
            .map(|item| item.track.track_id.clone())?;
        if self
            .downloads
            .as_ref()
            .is_some_and(|downloads| downloads.is_downloaded(&current))
        {
            return Some(1.0);
        }
        if self.cache.path_for(&current).is_file() {
            return Some(1.0);
        }
        let progress = self.download_progress.borrow();
        let (track, progress) = progress.as_ref()?;
        if *track != current {
            return None;
        }
        progress.fraction()
    }

    fn finish_cache_download(
        &self,
        track_id: &str,
        generation: u64,
        result: Result<std::path::PathBuf>,
    ) {
        self.clear_download_progress(track_id);
        let downloaded = match result {
            Ok(path) => path,
            Err(err) => {
                eprintln!("warning: could not cache `{track_id}`: {err:#}");
                return;
            }
        };
        let path = match self.cache.insert(track_id, &downloaded) {
            Ok(path) => path,
            Err(err) => {
                eprintln!("warning: could not store `{track_id}` in the cache: {err:#}");
                return;
            }
        };
        // A newer track may have started while the download ran; the file is
        // still cached, but it must not disturb the current playback.
        if generation != self.cache_generation.get() {
            return;
        }
        let current = self
            .queue
            .borrow()
            .current_item()
            .map(|item| item.track.track_id.clone());
        if current.as_deref() != Some(track_id) {
            return;
        }
        // If the user asked for a different speed while the track was still
        // streaming, continue from the cached copy where the rate seek works.
        if !self.playing_cached.get() && (self.player.speed() - 1.0).abs() > f64::EPSILON {
            self.switch_to_cached(&path);
        }
    }

    /// Restarts the current track from its cached file, keeping the position
    /// and pause state. The position is restored on the next UI poll.
    fn switch_to_cached(&self, path: &Path) {
        let was_playing = self.player.is_playing();
        let position = self.player.position_secs().unwrap_or(0);
        if let Err(err) = self
            .player
            .play(&file_uri(path), self.client.authorization_header())
        {
            eprintln!("warning: could not switch to the cached track: {err:#}");
            return;
        }
        if !was_playing {
            self.player.pause();
        }
        self.playing_cached.set(true);
        self.pending_resume.set(Some(position));
    }

    /// Restores the position saved by [`switch_to_cached`] once the new stream
    /// is running, then lets the chosen speed apply. Waiting for the position
    /// to advance avoids seeking during the fresh stream's preroll.
    fn resume_pending(&self) {
        let Some(target) = self.pending_resume.get() else {
            return;
        };
        let Some(position) = self.player.position_ticks() else {
            self.resume_watch.set(None);
            return;
        };
        let previous = self.resume_watch.replace(Some(position));
        if !previous.is_some_and(|previous| position > previous) {
            return;
        }
        if self.player.seek(target) {
            self.pending_resume.set(None);
            self.resume_watch.set(None);
            self.player.sync_speed();
        }
    }

    /// Replaces the queue with the album and starts at `start`.
    pub fn play_album(&self, context: &AlbumContext, tracks: &[Track], start: usize) {
        let entries: Vec<TrackInfo> = tracks
            .iter()
            .map(|track| context.track_info(track))
            .collect();
        {
            let mut queue = self.queue.borrow_mut();
            queue.replace(entries, start);
        }
        self.play_current();
    }

    /// Replaces the queue with tracks from any albums (favorites, recent
    /// history, search results, or playlists) and starts at `start`.
    pub fn play_tracks(&self, tracks: &[Track], start: usize) {
        let entries: Vec<TrackInfo> = tracks.iter().map(track_info_from_track).collect();
        {
            let mut queue = self.queue.borrow_mut();
            queue.replace(entries, start);
        }
        self.play_current();
    }

    /// Appends tracks from any albums to the end of the queue.
    pub fn add_tracks_to_queue(&self, tracks: &[Track]) {
        {
            let mut queue = self.queue.borrow_mut();
            for track in tracks {
                queue.append(track_info_from_track(track));
            }
        }
        self.emit_change();
    }

    /// Inserts one track from any album directly after the current item.
    pub fn play_next_track(&self, track: &Track) {
        self.queue
            .borrow_mut()
            .insert_next(track_info_from_track(track));
        self.emit_change();
    }

    /// Plays the current queue item, doing nothing when the queue is empty.
    pub fn play_current(&self) {
        let item = self.queue.borrow().current_item();
        if let Some(item) = item {
            if let Err(err) = self.start_item(&item) {
                self.emit_error(&format!("Could not start playback: {err:#}"));
                self.emit_change();
            }
        }
    }

    pub fn toggle(&self) {
        if self.player.is_playing() {
            self.player.pause();
            self.set_report_paused(true);
        } else if self.loaded.get() && self.player.has_track() {
            self.player.resume();
            self.set_report_paused(false);
        } else {
            self.play_current();
        }
        self.emit_change();
    }

    pub fn next(&self) {
        let item = self.queue.borrow_mut().next();
        if let Some(item) = item {
            if let Err(err) = self.start_item(&item) {
                self.emit_error(&format!("Could not start playback: {err:#}"));
            }
        }
    }

    pub fn previous(&self) {
        if self.player.has_track() && self.player.position_secs().unwrap_or(0) > 3 {
            self.player.seek(0);
            self.report_progress_with_position(Some(0));
            self.emit_change();
            return;
        }
        let item = self.queue.borrow_mut().previous();
        if let Some(item) = item {
            if let Err(err) = self.start_item(&item) {
                self.emit_error(&format!("Could not start playback: {err:#}"));
            }
        }
    }

    pub fn jump(&self, index: usize) {
        let item = self.queue.borrow_mut().jump(index);
        if let Some(item) = item {
            if let Err(err) = self.start_item(&item) {
                self.emit_error(&format!("Could not start playback: {err:#}"));
            }
        }
    }

    pub fn add_to_queue(&self, context: &AlbumContext, tracks: &[Track]) {
        {
            let mut queue = self.queue.borrow_mut();
            for track in tracks {
                queue.append(context.track_info(track));
            }
        }
        self.emit_change();
    }

    pub fn play_next(&self, context: &AlbumContext, track: &Track) {
        self.queue
            .borrow_mut()
            .insert_next(context.track_info(track));
        self.emit_change();
    }

    pub fn remove(&self, index: usize) {
        let removal = self.queue.borrow_mut().remove(index);
        let Some(removal) = removal else {
            return;
        };
        if removal.was_current {
            if let Some(next) = removal.next {
                if let Err(err) = self.start_item(&next) {
                    self.emit_error(&format!("Could not start playback: {err:#}"));
                }
            } else {
                self.report_stopped(None, false);
                self.loaded.set(false);
                self.player.stop();
                self.emit_change();
            }
        } else {
            self.emit_change();
        }
    }

    pub fn clear_upcoming(&self) {
        self.queue.borrow_mut().clear_upcoming();
        self.emit_change();
    }

    pub fn toggle_shuffle(&self) {
        self.queue.borrow_mut().toggle_shuffle();
        self.emit_change();
    }

    pub fn cycle_repeat(&self) {
        self.queue.borrow_mut().cycle_repeat();
        self.emit_change();
    }

    pub fn set_volume(&self, volume: f64) {
        self.player.set_volume(volume);
        self.emit_change();
    }

    /// The replay cache, exposed so settings can inspect and tune it.
    pub fn audio_cache(&self) -> &AudioCache {
        &self.cache
    }

    pub fn volume(&self) -> f64 {
        self.player.volume()
    }

    /// Sets the playback speed (1.0 is normal). It applies to the current
    /// track and every following one until changed again.
    pub fn set_speed(&self, speed: f64) {
        // A rate seek on a streamed track may be refused and can reset its
        // position. If the track is already cached, move to the local file
        // first (reading the live position), then set the speed there. If the
        // download is still in flight, it switches over when it completes.
        let cached = if !self.playing_cached.get() && (speed - 1.0).abs() > f64::EPSILON {
            self.queue
                .borrow()
                .current_item()
                .and_then(|item| self.cache.get(&item.track.track_id))
        } else {
            None
        };
        if let Some(path) = cached {
            self.switch_to_cached(&path);
        }
        self.player.set_speed(speed);
        self.emit_change();
    }

    pub fn seek(&self, seconds: u64) {
        let _ = self.player.seek(seconds);
        self.report_progress_with_position(Some(seconds.saturating_mul(10_000_000)));
        // Keep the transport's position display in step with the seek, which
        // matters while paused (scratching the record).
        self.emit_change();
    }

    pub fn is_playing(&self) -> bool {
        self.player.is_playing()
    }

    pub fn position_secs(&self) -> Option<u64> {
        if let Some(scrub) = self.scrub_position.get() {
            return Some(scrub);
        }
        self.prepare_position();
        self.player.position_secs()
    }

    /// Playback position in Jellyfin ticks (100 ns units), for smooth progress
    /// display.
    pub fn position_ticks(&self) -> Option<u64> {
        if let Some(scrub) = self.scrub_position.get() {
            return Some(scrub.saturating_mul(10_000_000));
        }
        self.prepare_position();
        self.player.position_ticks()
    }

    /// Overrides the reported position while the record is scratched, so the
    /// transport and lyrics follow the platter instantly. The pipeline is not
    /// touched until the scratch settles and issues one seek.
    pub fn set_scrub_position(&self, seconds: Option<u64>) {
        self.scrub_position.set(seconds);
    }

    /// Silences the output without changing playback state, for the record
    /// scratch: the pipeline keeps running so releasing resumes instantly.
    pub fn set_muted(&self, muted: bool) {
        self.player.set_muted(muted);
    }

    /// Restores a pending position and re-applies the chosen speed before the
    /// position is read.
    fn prepare_position(&self) {
        self.resume_pending();
        // Only retime a local file. A rate seek on a network stream can stall
        // or end it, which is what the cache is there to avoid.
        if self.playing_cached.get() {
            self.player.sync_speed();
        }
        // The fade timer stops itself while paused; bring it back on resume.
        if self.player.is_playing() && self.fade_timer.borrow().is_none() {
            self.ensure_fade_timer();
        }
    }

    pub fn duration_secs(&self) -> Option<u64> {
        self.player.duration_secs().or_else(|| {
            self.queue
                .borrow()
                .current_item()
                .and_then(|item| item.track.duration_secs)
        })
    }

    pub fn has_track(&self) -> bool {
        self.player.has_track()
    }

    /// Stops playback and empties the queue (used when logging out).
    pub fn stop(&self) {
        self.report_stopped(None, false);
        self.player.stop();
        self.loaded.set(false);
        self.playing_cached.set(false);
        self.pending_resume.set(None);
        self.resume_watch.set(None);
        *self.saved_resume.borrow_mut() = None;
        *self.download_progress.borrow_mut() = None;
        self.cache_generation
            .set(self.cache_generation.get().wrapping_add(1));
        self.queue.borrow_mut().clear();
        let _ = std::fs::remove_file(playback_path());
        self.emit_change();
    }

    fn report_started(&self, track: &TrackInfo) {
        if !self.scrobble.get() {
            return;
        }
        let session_id = new_play_session_id();
        let volume = self.player.volume();
        *self.active_report.borrow_mut() = Some(ActivePlayback {
            item_id: track.track_id.clone(),
            session_id: session_id.clone(),
            duration_ticks: track.duration_ticks,
            paused: false,
            last_position_ticks: 0,
        });
        self.last_report.set(Instant::now());
        self.reporter
            .send(PlaybackReport::Started(api::PlaybackStartReport {
                can_seek: true,
                item_id: track.track_id.clone(),
                is_paused: false,
                is_muted: volume <= 0.001,
                position_ticks: 0,
                play_method: PLAY_METHOD,
                play_session_id: session_id,
                volume_level: volume_level(volume),
            }));
    }

    fn report_progress_if_due(&self) {
        // The record is scratched: the pipeline drifts under the mute and the
        // platter position is only a local guess, so report nothing until the
        // scratch settles and seeks.
        if self.scrub_position.get().is_some() {
            return;
        }
        if self.active_report.borrow().is_none() || !self.player.is_playing() {
            return;
        }
        if self.last_report.get().elapsed() >= PROGRESS_INTERVAL {
            self.report_progress_with_position(None);
        }
    }

    fn set_report_paused(&self, paused: bool) {
        {
            let mut guard = self.active_report.borrow_mut();
            let Some(active) = guard.as_mut() else {
                return;
            };
            active.paused = paused;
        }
        self.report_progress_with_position(None);
    }

    fn report_progress_with_position(&self, position_override: Option<u64>) {
        if !self.scrobble.get() {
            return;
        }
        let player_duration = self.player.duration_ticks();
        let snapshot = {
            let mut active = self.active_report.borrow_mut();
            let Some(active) = active.as_mut() else {
                return;
            };
            if active.duration_ticks.is_none() {
                active.duration_ticks = player_duration;
            }
            let position = position_override
                .or_else(|| self.player.position_ticks())
                .unwrap_or(active.last_position_ticks);
            let position = active
                .duration_ticks
                .map(|duration| position.min(duration))
                .unwrap_or(position);
            (
                active.item_id.clone(),
                active.session_id.clone(),
                active.paused,
                position,
            )
        };
        let (item_id, session_id, paused, position) = snapshot;
        if let Some(active) = self.active_report.borrow_mut().as_mut() {
            active.last_position_ticks = position;
        }
        let volume = self.player.volume();
        self.last_report.set(Instant::now());
        self.reporter
            .send(PlaybackReport::Progress(api::PlaybackProgressReport {
                can_seek: true,
                item_id,
                is_paused: paused,
                is_muted: volume <= 0.001,
                position_ticks: position,
                play_method: PLAY_METHOD,
                play_session_id: session_id,
                volume_level: volume_level(volume),
            }));
    }

    fn report_stopped(&self, position_override: Option<u64>, failed: bool) {
        let Some(active) = self.active_report.borrow_mut().take() else {
            return;
        };
        if !self.scrobble.get() {
            return;
        }
        let position = position_override
            .or_else(|| self.player.position_ticks())
            .unwrap_or(active.last_position_ticks);
        let position = active
            .duration_ticks
            .map(|duration| position.min(duration))
            .unwrap_or(position);
        self.reporter
            .send(PlaybackReport::Stopped(api::PlaybackStopReport {
                item_id: active.item_id,
                position_ticks: position,
                failed,
                play_method: PLAY_METHOD,
                play_session_id: active.session_id,
            }));
    }

    pub fn snapshot(&self) -> PlaybackSnapshot {
        let queue = self.queue.borrow();
        PlaybackSnapshot {
            items: queue.items().to_vec(),
            current: queue.current_index(),
            shuffle: queue.shuffle(),
            repeat: queue.repeat(),
            volume: self.player.volume(),
            speed: self.player.speed(),
        }
    }

    fn emit_change(&self) {
        let snapshot = self.snapshot();
        let handler = self.on_change.borrow().clone();
        if let Some(handler) = handler {
            handler(&snapshot);
        }
    }

    fn emit_error(&self, message: &str) {
        let handler = self.on_error.borrow().clone();
        if let Some(handler) = handler {
            handler(message);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::crossfade_factor;

    #[test]
    fn crossfade_ramps_in_and_out() {
        let second = 10_000_000u64;
        let duration = Some(100 * second);
        assert!((crossfade_factor(0, duration, 2) - 0.0).abs() < 1e-9);
        assert!((crossfade_factor(second, duration, 2) - 0.5).abs() < 1e-9);
        assert!((crossfade_factor(50 * second, duration, 2) - 1.0).abs() < 1e-9);
        assert!((crossfade_factor(99 * second, duration, 2) - 0.5).abs() < 1e-9);
        assert!((crossfade_factor(100 * second, duration, 2) - 0.0).abs() < 1e-9);
        // A track shorter than both ramps is limited by the smaller side.
        assert!((crossfade_factor(second, Some(2 * second), 2) - 0.5).abs() < 1e-9);
        // Off means full volume.
        assert!((crossfade_factor(0, None, 0) - 1.0).abs() < 1e-9);
    }
}
