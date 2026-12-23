//! Synthesized needle noise for the record scratch.
//!
//! White noise whose level follows the platter's speed: spinning the record
//! by hand hisses like a needle riding vinyl, and holding it still is silent.
//! It plays through its own tiny pipeline so the music pipeline is never
//! disturbed; the sound server mixes the two.

use std::cell::Cell;

use gstreamer as gst;
use gstreamer::prelude::*;

pub struct ScratchNoise {
    inner: Option<Inner>,
}

struct Inner {
    pipeline: gst::Pipeline,
    volume: gst::Element,
    running: Cell<bool>,
}

impl ScratchNoise {
    pub fn new() -> Self {
        Self {
            inner: Inner::build(),
        }
    }

    /// Starts the noise loop; it stays silent until the platter moves.
    pub fn start(&self) {
        if let Some(inner) = &self.inner {
            inner.start();
        }
    }

    /// Follows the platter speed (1.0 = nominal speed): zero is silent.
    pub fn set_level(&self, level: f64) {
        if let Some(inner) = &self.inner {
            inner.set_level(level);
        }
    }

    pub fn stop(&self) {
        if let Some(inner) = &self.inner {
            inner.stop();
        }
    }
}

impl Default for ScratchNoise {
    fn default() -> Self {
        Self::new()
    }
}

impl Inner {
    fn build() -> Option<Self> {
        let source = gst::ElementFactory::make("audiotestsrc")
            .property_from_str("wave", "white-noise")
            .property("is-live", true)
            .build()
            .ok()?;
        let convert = gst::ElementFactory::make("audioconvert").build().ok()?;
        let resample = gst::ElementFactory::make("audioresample").build().ok()?;
        let volume = gst::ElementFactory::make("volume").build().ok()?;
        let sink = gst::ElementFactory::make("autoaudiosink").build().ok()?;
        let pipeline = gst::Pipeline::new();
        pipeline
            .add_many([&source, &convert, &resample, &volume, &sink])
            .ok()?;
        gst::Element::link_many([&source, &convert, &resample, &volume, &sink]).ok()?;
        volume.set_property("volume", 0.0f64);
        Some(Self {
            pipeline,
            volume,
            running: Cell::new(false),
        })
    }

    fn start(&self) {
        if self.running.get() {
            return;
        }
        if self.pipeline.set_state(gst::State::Playing).is_ok() {
            self.running.set(true);
        }
    }

    fn set_level(&self, level: f64) {
        if !self.running.get() {
            return;
        }
        // Squared so slow drags stay quiet and quick scratches hiss, capped
        // so the noise sits under the music.
        let level = level.abs().clamp(0.0, 2.0);
        let volume = (level * level * 0.18).min(0.30);
        self.volume.set_property("volume", volume);
    }

    fn stop(&self) {
        if self.running.replace(false) {
            let _ = self.pipeline.set_state(gst::State::Null);
        }
    }
}
