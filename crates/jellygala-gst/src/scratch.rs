//! Synthesized needle noise for the record scratch.
//!
//! Band-passed white noise whose level follows the platter's speed: spinning
//! the record by hand hisses like a needle riding vinyl, and holding it still
//! is silent. The music pipeline is never muted or disturbed - the noise runs
//! through its own tiny pipeline and the sound server mixes the two.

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
        // A raw white-noise hiss doesn't sound like a record. The grit of a
        // needle in vinyl grooves lives in the mids, so we band-pass the
        // noise with a highpass and a lowpass instead of leaving it full
        // spectrum.
        let source = gst::ElementFactory::make("audiotestsrc")
            .property_from_str("wave", "white-noise")
            .property("is-live", true)
            .build()
            .ok()?;
        let highpass = gst::ElementFactory::make("highpass")
            .property("cutoff", 300.0f64)
            .build()
            .ok()?;
        let lowpass = gst::ElementFactory::make("lowpass")
            .property("cutoff", 3000.0f64)
            .build()
            .ok()?;
        let convert = gst::ElementFactory::make("audioconvert").build().ok()?;
        let resample = gst::ElementFactory::make("audioresample").build().ok()?;
        let volume = gst::ElementFactory::make("volume").build().ok()?;
        let sink = gst::ElementFactory::make("autoaudiosink").build().ok()?;
        let pipeline = gst::Pipeline::new();
        pipeline.add_many([
            &source, &highpass, &lowpass, &convert, &resample, &volume, &sink,
        ])
        .ok()?;
        gst::Element::link_many([
            &source, &highpass, &lowpass, &convert, &resample, &volume, &sink,
        ])
        .ok()?;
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
        match self.pipeline.set_state(gst::State::Playing) {
            Ok(_) => self.running.set(true),
            Err(err) => eprintln!("warning: could not start the scratch noise: {err}"),
        }
    }

    fn set_level(&self, level: f64) {
        if !self.running.get() {
            return;
        }
        // Linear in the platter speed so a normal drag is clearly audible,
        // capped so a fast scratch does not overpower the music.
        let level = level.abs().clamp(0.0, 2.0);
        let volume = (level * 0.3).min(0.5);
        self.volume.set_property("volume", volume);
    }

    fn stop(&self) {
        if self.running.replace(false) {
            let _ = self.pipeline.set_state(gst::State::Null);
        }
    }
}
