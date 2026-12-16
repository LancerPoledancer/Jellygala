//! Playback orchestration: owns the queue and drives the GStreamer player.
//!
//! The controller is main-thread-only, like the widgets that observe it. It is
//! the single source of truth for queue state, so the transport bar, queue
//! panel, and row highlights can all refresh from [`PlaybackSnapshot`].

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use anyhow::Result;

use crate::jellyfin::api::Track;
use crate::jellyfin::client::Client;
use crate::player::{Player, PlayerEvent};
use crate::queue::{Queue, QueueItem, RepeatMode, TrackInfo};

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
            number: track.index_number,
        }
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
}

impl PlaybackSnapshot {
    pub fn current_item(&self) -> Option<&QueueItem> {
        self.current.and_then(|index| self.items.get(index))
    }
}

type ChangeHandler = Rc<dyn Fn(&PlaybackSnapshot)>;
type ErrorHandler = Rc<dyn Fn(&str)>;

pub struct PlaybackController {
    player: Rc<Player>,
    client: Client,
    queue: RefCell<Queue>,
    loaded: Cell<bool>,
    on_change: RefCell<Option<ChangeHandler>>,
    on_error: RefCell<Option<ErrorHandler>>,
}

impl PlaybackController {
    pub fn new(player: Rc<Player>, client: Client) -> Self {
        Self {
            player,
            client,
            queue: RefCell::new(Queue::new()),
            loaded: Cell::new(false),
            on_change: RefCell::new(None),
            on_error: RefCell::new(None),
        }
    }

    /// Hooks the controller into the player's bus events. Call once after the
    /// controller is inside an `Rc`.
    pub fn install(self: &Rc<Self>) {
        let weak = Rc::downgrade(self);
        self.player.set_event_handler(move |event| {
            if let Some(controller) = weak.upgrade() {
                controller.handle_player_event(event);
            }
        });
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

    fn handle_player_event(&self, event: PlayerEvent) {
        match event {
            PlayerEvent::Eos => self.handle_eos(),
            PlayerEvent::Error(message) => {
                self.loaded.set(false);
                self.player.stop();
                self.emit_error(&format!("Playback error: {message}"));
                self.emit_change();
            }
        }
    }

    fn handle_eos(&self) {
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
        let token = self.client.token().unwrap_or_default().to_string();
        let uri = self.client.stream_url(&item.track.track_id);
        self.player.play(&uri, &token)?;
        self.loaded.set(true);
        self.emit_change();
        Ok(())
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
        } else if self.loaded.get() && self.player.has_track() {
            self.player.resume();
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

    pub fn volume(&self) -> f64 {
        self.player.volume()
    }

    pub fn seek(&self, seconds: u64) {
        self.player.seek(seconds);
    }

    pub fn is_playing(&self) -> bool {
        self.player.is_playing()
    }

    pub fn position_secs(&self) -> Option<u64> {
        self.player.position_secs()
    }

    pub fn duration_secs(&self) -> Option<u64> {
        self.player.duration_secs()
    }

    pub fn has_track(&self) -> bool {
        self.player.has_track()
    }

    /// Stops playback and empties the queue (used when logging out).
    pub fn stop(&self) {
        self.player.stop();
        self.loaded.set(false);
        self.queue.borrow_mut().clear();
        self.emit_change();
    }

    pub fn snapshot(&self) -> PlaybackSnapshot {
        let queue = self.queue.borrow();
        PlaybackSnapshot {
            items: queue.items().to_vec(),
            current: queue.current_index(),
            shuffle: queue.shuffle(),
            repeat: queue.repeat(),
            volume: self.player.volume(),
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
