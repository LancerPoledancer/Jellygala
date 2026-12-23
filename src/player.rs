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

/// An audio output device offered by the system.
pub struct AudioDevice {
    pub name: String,
    pub device: gst::Device,
}

/// Audio sinks the system currently offers (PipeWire, PulseAudio, ALSA, ...).
/// Empty when GStreamer finds none or the monitor cannot start.
pub fn audio_devices() -> Vec<AudioDevice> {
    let monitor = gst::DeviceMonitor::new();
    monitor.add_filter(Some("Audio/Sink"), Some(&gst::Caps::new_any()));
    if monitor.start().is_err() {
        return Vec::new();
    }
    let devices = monitor
        .devices()
        .into_iter()
        .map(|device| AudioDevice {
            name: device.display_name().to_string(),
            device,
        })
        .collect();
    monitor.stop();
    devices
}

type EventHandler = Rc<RefCell<Option<Box<dyn Fn(PlayerEvent)>>>>;

/// How far into a stream playback must be before a rate seek is attempted.
const SPEED_SEEK_SETTLE: gst::ClockTime = gst::ClockTime::from_seconds(1);

/// GStreamer playback: a `GstPipeline` around a `playbin3` element.
///
/// The pipeline wrapper is not cosmetic: instant rate changes (speed control)
/// are coordinated by `GstPipeline`, which answers the rate-sync requests that
/// clock-synchronised elements send when retimed. A bare playbin3 bin cannot
/// do that.
///
/// Must be created and used from the GTK main thread: the bus watch runs on the
/// default GLib main context.
pub struct Player {
    pipeline: gst::Pipeline,
    playbin: gst::Element,
    authorization: Arc<Mutex<String>>,
    playing: Rc<Cell<bool>>,
    has_track: Cell<bool>,
    /// User volume, before the transition fade.
    volume: Cell<f64>,
    /// Transition multiplier (1.0 = no fade, 0.0 = silent).
    fade: Cell<f64>,
    speed: Cell<f64>,
    applied_speed: Cell<f64>,
    /// Target of the last accepted seek. Until the position moves past it,
    /// the pipeline is still re-prerolling and a rate seek would disturb it.
    seek_target: Cell<Option<gst::ClockTime>>,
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

        let pipeline = gst::Pipeline::new();
        pipeline
            .add(&playbin)
            .map_err(|err| anyhow!("adding playbin3 to the pipeline: {err}"))?;

        let authorization: Arc<Mutex<String>> = Arc::new(Mutex::new(String::new()));
        let event_handler: EventHandler = Rc::new(RefCell::new(None));

        // Pitch-preserving speed changes: scaletempo stretches time instead of
        // resampling, so a faster song does not turn into a chipmunk. It is
        // optional; without it the rate change still works, just with pitch
        // shift.
        if playbin.find_property("audio-filter").is_some() {
            if let Ok(scaletempo) = gst::ElementFactory::make("scaletempo").build() {
                playbin.set_property("audio-filter", &scaletempo);
            }
        }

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
        let bus = pipeline
            .bus()
            .ok_or_else(|| anyhow!("the GStreamer pipeline has no bus"))?;

        let bus_guard = {
            let playing = playing.clone();
            let event_handler = event_handler.clone();
            let pipeline_for_bus = pipeline.clone();
            bus.add_watch_local(move |_bus, message| {
                let event = match message.view() {
                    gst::MessageView::Eos(_) => {
                        playing.set(false);
                        // Move back to Ready so pressing Play restarts the track.
                        let _ = pipeline_for_bus.set_state(gst::State::Ready);
                        Some(PlayerEvent::Eos)
                    }
                    gst::MessageView::Error(err) => {
                        playing.set(false);
                        let _ = pipeline_for_bus.set_state(gst::State::Ready);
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
            pipeline,
            playbin,
            authorization,
            playing,
            has_track: Cell::new(false),
            volume: Cell::new(1.0),
            fade: Cell::new(1.0),
            speed: Cell::new(1.0),
            applied_speed: Cell::new(1.0),
            seek_target: Cell::new(None),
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
        let _ = self.pipeline.set_state(gst::State::Ready);
        self.playbin.set_property("uri", uri);
        self.pipeline
            .set_state(gst::State::Playing)
            .map_err(|err| anyhow!("starting playback: {err:?}"))?;
        self.playing.set(true);
        self.has_track.set(true);
        // A new stream starts at 1x; re-apply the chosen speed once it has
        // actually started (retried by `sync_speed`).
        self.applied_speed.set(1.0);
        self.seek_target.set(None);
        Ok(())
    }

    pub fn pause(&self) {
        if self.has_track.get() {
            let _ = self.pipeline.set_state(gst::State::Paused);
            self.playing.set(false);
        }
    }

    /// Mutes the output without touching playback state, volume or the
    /// transition fade (used while the record is scratched).
    pub fn set_muted(&self, muted: bool) {
        self.playbin.set_property("mute", muted);
    }

    pub fn resume(&self) {
        if self.has_track.get() {
            let _ = self.pipeline.set_state(gst::State::Playing);
            self.playing.set(true);
        }
    }

    pub fn stop(&self) {
        self.playing.set(false);
        self.has_track.set(false);
        self.applied_speed.set(1.0);
        self.set_fade(1.0);
        let _ = self.pipeline.set_state(gst::State::Null);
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
        self.volume.set(volume.clamp(0.0, 1.0));
        self.apply_volume();
    }

    pub fn volume(&self) -> f64 {
        self.volume.get()
    }

    /// Applies a transition fade without touching the user's volume.
    pub fn set_fade(&self, fade: f64) {
        let fade = fade.clamp(0.0, 1.0);
        if (fade - self.fade.get()).abs() < 0.001 {
            return;
        }
        self.fade.set(fade);
        self.apply_volume();
    }

    fn apply_volume(&self) {
        self.playbin
            .set_property("volume", self.volume.get() * self.fade.get());
    }

    /// Chooses the playback speed, where 1.0 is normal. Only stores it:
    /// [`sync_speed`](Self::sync_speed) applies it, and callers only do that
    /// when the stream is a local file (retiming a network stream is
    /// unreliable).
    pub fn set_speed(&self, speed: f64) {
        self.speed.set(speed.clamp(0.25, 4.0));
    }

    pub fn speed(&self) -> f64 {
        self.speed.get()
    }

    /// Re-applies the speed after a track change or a reset. Safe to call
    /// repeatedly: it does nothing once the stream runs at the wanted rate.
    pub fn sync_speed(&self) {
        self.apply_speed();
    }

    /// Retimes the running stream without seeking it. `GstPipeline` coordinates
    /// the clock-synchronised elements, so this works on network streams that
    /// a flushing rate seek would stall.
    fn apply_speed(&self) {
        if !self.has_track.get() {
            return;
        }
        let wanted = self.speed.get();
        if (self.applied_speed.get() - wanted).abs() < f64::EPSILON {
            return;
        }
        let Some(position) = self.pipeline.query_position::<gst::ClockTime>() else {
            return;
        };
        // A rate seek on a stream that has just started can make the source
        // report end-of-stream, which looks like the song skipping itself.
        // Wait until playback is under way; `sync_speed` retries later.
        if position < SPEED_SEEK_SETTLE {
            return;
        }
        // Likewise right after a plain seek: wait until the position has
        // moved past the target, proving the new segment is running.
        if let Some(target) = self.seek_target.get() {
            if position <= target {
                return;
            }
            self.seek_target.set(None);
        }
        // NONE for the stop type, like `seek_simple`: FLAC and MPEG parsers
        // reject an END stop with a NONE position.
        let sought = self.pipeline.seek(
            wanted,
            gst::SeekFlags::FLUSH | gst::SeekFlags::ACCURATE,
            gst::SeekType::Set,
            position,
            gst::SeekType::None,
            gst::ClockTime::NONE,
        );
        if sought.is_ok() {
            self.applied_speed.set(wanted);
        }
    }

    pub fn position_secs(&self) -> Option<u64> {
        self.position_clock().map(|time| time.seconds())
    }

    /// Playback position in Jellyfin ticks (100 ns units).
    pub fn position_ticks(&self) -> Option<u64> {
        self.position_clock().map(|time| time.nseconds() / 100)
    }

    /// The position, preferring a just-requested seek target: right after a
    /// flushing seek the pipeline still reports its old (or zero) position
    /// until the new segment prerolls, which makes the UI look stuck after a
    /// scratch.
    fn position_clock(&self) -> Option<gst::ClockTime> {
        let position = self.pipeline.query_position::<gst::ClockTime>();
        if let Some(target) = self.seek_target.get() {
            if position.map_or(true, |position| position <= target) {
                return Some(target);
            }
        }
        position
    }

    pub fn duration_secs(&self) -> Option<u64> {
        self.pipeline
            .query_duration::<gst::ClockTime>()
            .map(|time| time.seconds())
    }

    /// Track duration in Jellyfin ticks (100 ns units), when the stream exposes it.
    pub fn duration_ticks(&self) -> Option<u64> {
        self.pipeline
            .query_duration::<gst::ClockTime>()
            .map(|time| time.nseconds() / 100)
    }

    /// Routes audio to `device`, or back to the automatic sink when `None`.
    /// Applies immediately; a running stream may renegotiate.
    pub fn set_audio_device(&self, device: Option<&gst::Device>) -> Result<()> {
        let element = match device {
            Some(device) => device
                .create_element(None)
                .map_err(|err| anyhow!("creating the audio device: {err}"))?,
            None => gst::ElementFactory::make("autoaudiosink")
                .build()
                .map_err(|err| anyhow!("creating the default audio sink: {err}"))?,
        };
        self.playbin.set_property("audio-sink", &element);
        Ok(())
    }

    /// Re-applies a saved device by display name, falling back silently to
    /// the default when it is gone (unplugged headphones, stopped daemon).
    pub fn restore_audio_device(&self, name: &str) {
        if name.is_empty() {
            return;
        }
        let devices = audio_devices();
        match devices.iter().find(|candidate| candidate.name == name) {
            Some(device) => {
                if let Err(err) = self.set_audio_device(Some(&device.device)) {
                    eprintln!("warning: could not use audio device `{name}`: {err:#}");
                }
            }
            None => eprintln!("warning: saved audio device `{name}` is not available"),
        }
    }

    /// Seeks to `seconds`. Returns whether the seek was accepted.
    pub fn seek(&self, seconds: u64) -> bool {
        if !self.has_track.get() {
            return false;
        }
        // Seek at the normal rate: a rate-carrying seek flushes the stream and
        // is the operation that can stall HTTP sources. `sync_speed` re-applies
        // the chosen speed afterwards through a rate seek.
        //
        // The stop type must be NONE, like `seek_simple`: an END stop with a
        // NONE position is rejected by the FLAC and MPEG parsers.
        let sought = self.pipeline.seek(
            1.0,
            gst::SeekFlags::FLUSH | gst::SeekFlags::ACCURATE,
            gst::SeekType::Set,
            gst::ClockTime::from_seconds(seconds),
            gst::SeekType::None,
            gst::ClockTime::NONE,
        );
        if sought.is_ok() {
            self.applied_speed.set(1.0);
            self.seek_target
                .set(Some(gst::ClockTime::from_seconds(seconds)));
        }
        sought.is_ok()
    }
}
