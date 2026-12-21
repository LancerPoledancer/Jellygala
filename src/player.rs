use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::{Arc, Mutex};

use anyhow::{anyhow, Result};
use gstreamer as gst;
use gstreamer::prelude::*;

pub enum PlayerEvent {
    Eos,
    Error(String),
}

type EventHandler = Rc<RefCell<Option<Box<dyn Fn(PlayerEvent)>>>>;

/// Thin wrapper around a GStreamer `playbin3` element.
///
/// Must be created and used from the GTK main thread: the bus watch runs on the
/// default GLib main context.
pub struct Player {
    playbin: gst::Element,
    authorization: Arc<Mutex<String>>,
    playing: Rc<Cell<bool>>,
    has_track: Cell<bool>,
    volume: Cell<f64>,
    event_handler: EventHandler,
    _bus_guard: gst::bus::BusWatchGuard,
}

impl Player {
    pub fn new() -> Result<Self> {
        let playbin = gst::ElementFactory::make("playbin3")
            .name("jellygala-playbin")
            .build()
            .map_err(|err| {
                anyhow!("creating playbin3 (are GStreamer plugins installed?): {err}")
            })?;

        let authorization: Arc<Mutex<String>> = Arc::new(Mutex::new(String::new()));
        let event_handler: EventHandler = Rc::new(RefCell::new(None));

        // Inject the Jellyfin Authorization header into souphttpsrc once
        // playbin3 creates it. The signal may fire from a streaming thread,
        // hence the Send + Sync closure.
        {
            let authorization = authorization.clone();
            playbin.connect("source-setup", false, move |values| {
                if let Some(source) = values
                    .get(1)
                    .and_then(|value| value.get::<gst::Element>().ok())
                {
                    let authorization = authorization
                        .lock()
                        .map(|guard| guard.clone())
                        .unwrap_or_default();
                    if !authorization.is_empty() {
                        if source.find_property("extra-headers").is_some() {
                            // GStreamer >= 1.24 souphttpsrc: GstStructure of headers.
                            let headers = gst::Structure::from_iter(
                                "extra-headers",
                                [("Authorization", authorization.to_send_value())],
                            );
                            source.set_property("extra-headers", headers);
                        } else if source.find_property("http-headers").is_some() {
                            // Older souphttpsrc: CRLF-separated header string.
                            let headers = format!("Authorization: {authorization}\r\n");
                            source.set_property("http-headers", headers);
                        }
                    }
                }
                None
            });
        }

        let playing: Rc<Cell<bool>> = Rc::new(Cell::new(false));
        let bus = playbin
            .bus()
            .ok_or_else(|| anyhow!("playbin3 has no bus"))?;

        let bus_guard = {
            let playing = playing.clone();
            let event_handler = event_handler.clone();
            let playbin_for_bus = playbin.clone();
            bus.add_watch_local(move |_bus, message| {
                let event = match message.view() {
                    gst::MessageView::Eos(_) => {
                        playing.set(false);
                        // Move back to Ready so pressing Play restarts the track.
                        let _ = playbin_for_bus.set_state(gst::State::Ready);
                        Some(PlayerEvent::Eos)
                    }
                    gst::MessageView::Error(err) => {
                        playing.set(false);
                        let _ = playbin_for_bus.set_state(gst::State::Ready);
                        let text = match err.debug() {
                            Some(debug) if !debug.is_empty() => {
                                format!("{} ({debug})", err.error())
                            }
                            _ => err.error().to_string(),
                        };
                        Some(PlayerEvent::Error(text))
                    }
                    _ => None,
                };

                if let Some(event) = event {
                    if let Some(handler) = event_handler.borrow().as_ref() {
                        handler(event);
                    }
                }
                glib::ControlFlow::Continue
            })
            .map_err(|err| anyhow!("watching GStreamer bus: {err}"))?
        };

        Ok(Self {
            playbin,
            authorization,
            playing,
            has_track: Cell::new(false),
            volume: Cell::new(1.0),
            event_handler,
            _bus_guard: bus_guard,
        })
    }

    /// Registers the callback invoked on end-of-stream and playback errors.
    pub fn set_event_handler<F>(&self, handler: F)
    where
        F: Fn(PlayerEvent) + 'static,
    {
        *self.event_handler.borrow_mut() = Some(Box::new(handler));
    }

    /// Replaces the current track and starts playing the given URI.
    /// `authorization` is the full `Authorization` header value.
    pub fn play(&self, uri: &str, authorization: &str) -> Result<()> {
        if let Ok(mut guard) = self.authorization.lock() {
            *guard = authorization.to_string();
        }
        let _ = self.playbin.set_state(gst::State::Ready);
        self.playbin.set_property("uri", uri);
        self.playbin
            .set_state(gst::State::Playing)
            .map_err(|err| anyhow!("starting playback: {err:?}"))?;
        self.playing.set(true);
        self.has_track.set(true);
        Ok(())
    }

    pub fn pause(&self) {
        if self.has_track.get() {
            let _ = self.playbin.set_state(gst::State::Paused);
            self.playing.set(false);
        }
    }

    pub fn resume(&self) {
        if self.has_track.get() {
            let _ = self.playbin.set_state(gst::State::Playing);
            self.playing.set(true);
        }
    }

    pub fn stop(&self) {
        self.playing.set(false);
        self.has_track.set(false);
        let _ = self.playbin.set_state(gst::State::Null);
    }

    pub fn is_playing(&self) -> bool {
        self.playing.get()
    }

    /// Whether a track is currently loaded (playing, paused, or just ended).
    pub fn has_track(&self) -> bool {
        self.has_track.get()
    }

    /// Sets the output volume. The value is kept here as well, because playbin3
    /// forwards it to whichever audio sink it creates; before a sink exists the
    /// property read-back is not authoritative.
    pub fn set_volume(&self, volume: f64) {
        let volume = volume.clamp(0.0, 1.0);
        self.volume.set(volume);
        self.playbin.set_property("volume", volume);
    }

    pub fn volume(&self) -> f64 {
        self.volume.get()
    }

    pub fn position_secs(&self) -> Option<u64> {
        self.playbin
            .query_position::<gst::ClockTime>()
            .map(|time| time.seconds())
    }

    /// Playback position in Jellyfin ticks (100 ns units).
    pub fn position_ticks(&self) -> Option<u64> {
        self.playbin
            .query_position::<gst::ClockTime>()
            .map(|time| time.nseconds() / 100)
    }

    pub fn duration_secs(&self) -> Option<u64> {
        self.playbin
            .query_duration::<gst::ClockTime>()
            .map(|time| time.seconds())
    }

    /// Track duration in Jellyfin ticks (100 ns units), when the stream exposes it.
    pub fn duration_ticks(&self) -> Option<u64> {
        self.playbin
            .query_duration::<gst::ClockTime>()
            .map(|time| time.nseconds() / 100)
    }

    pub fn seek(&self, seconds: u64) {
        if !self.has_track.get() {
            return;
        }
        let _ = self.playbin.seek_simple(
            gst::SeekFlags::FLUSH | gst::SeekFlags::ACCURATE,
            gst::ClockTime::from_seconds(seconds),
        );
    }
}
