//! Turntable view: a spinning record with the current album art as its center
//! label, a tonearm that rests on the record whenever a track is loaded, and
//! the lyrics panel on the right.
//!
//! The static record body and tonearm are cached in offscreen surfaces, and
//! the rotating label is a separate small canvas, so a spinning frame only
//! repaints the label. Rotation stops when playback pauses or when GTK
//! animations are disabled.

use std::cell::{Cell, RefCell};
use std::f64::consts::TAU;
use std::rc::Rc;
use std::time::Instant;

use gtk4::prelude::*;
use gtk4::{cairo, gdk, glib, Align, Box as GtkBox, DrawingArea, GestureDrag, Orientation};

use jellygala_gst::scratch::ScratchNoise;

use crate::jellyfin::client::Client;
use crate::playback_controller::{PlaybackController, PlaybackSnapshot};
use crate::ui::art::ArtCache;
use crate::ui::prefers_light;
use crate::ui::snapshots::SnapshotBus;

const TURNTABLE_ART_SIZE: u32 = 360;

/// Platter speed of a 33⅓ RPM LP.
const RPM: f64 = 100.0 / 3.0;

/// Rotation speed in radians per second; the frame clock supplies the time
/// delta so the record turns at the same speed on any refresh rate.
const ANGLE_PER_SEC: f64 = RPM / 60.0 * TAU;

/// Seconds of audio covered by one full scratch rotation of the record: one
/// platter turn plays exactly as much music as it does on a real record.
const SECONDS_PER_TURN: f64 = 60.0 / RPM;

/// Fastest fling after a scratch, as a multiple of the nominal speed.
const FLING_MAX: f64 = 8.0 * ANGLE_PER_SEC;

/// Fraction of its extra speed a flung platter keeps after one second. The
/// motor also pulls it back to the nominal speed, so this only decays the
/// part the swipe added.
const FLING_DECAY: f64 = 0.08;

/// Extra speed below which the fling counts as settled, radians per second.
const FLING_STOP: f64 = 0.15;

/// Audio scrubbed per radian of coasting, relative to the held-platter
/// mapping: a fling is a gesture, so one visual turn carries further than
/// when the hand is on the record.
const FLING_GAIN: f64 = 2.0;

/// Throttle between seeks while the platter is scrubbed, like the seek bar:
/// the muted pipeline stays near the hand, so releasing lands instantly.
const SCRATCH_SEEK: std::time::Duration = std::time::Duration::from_millis(120);

/// Largest gap between the last seek and the platter that is left alone when
/// the scratch settles; seeking again would only flush the stream.
const MIN_SCRUB: f64 = 0.25;

/// Padding kept around the label circle inside its own canvas.
const LABEL_PAD: f64 = 6.0;

/// Platter geometry as fractions of the canvas size, shared by the drawing
/// and hit-testing code. The record is deliberately too large for the panel:
/// it overflows the left, top, and bottom edges.
const PLATTER_CX: f64 = 0.10;
const PLATTER_CY: f64 = 0.52;
const PLATTER_R: f64 = 0.85;

/// Centre and radius of the record for a canvas size.
fn platter(w: f64, h: f64) -> (f64, f64, f64) {
    (w * PLATTER_CX, h * PLATTER_CY, h * PLATTER_R)
}

/// Pivot position and stroke scale of the tonearm for a canvas size. Shared
/// by the drawing code and the lyrics layout, which starts just right of it.
fn tonearm(w: f64, h: f64) -> (f64, f64, f64) {
    let (cx, cy, disc_r) = platter(w, h);
    let s = (disc_r / 96.5).min(3.0);
    // The bearing sits off the record's upper-right edge, like a real deck.
    (cx + disc_r * 0.976, cy - disc_r * 0.41, s)
}

struct TurntableState {
    angle: f64,
    playing: bool,
    has_track: bool,
    /// The pointer is holding the record: rotation follows the drag.
    scratching: bool,
    /// Coasting speed after a fling, radians per second.
    spin: f64,
    track_id: Option<String>,
    /// Static layers cached for the current canvas size and state.
    vinyl: Option<LayerCache>,
    arm: Option<LayerCache>,
    /// The frame-clock tick is installed and running.
    ticking: bool,
}

/// One scratch interaction: the platter follows the pointer, the song scrubs
/// with it, and the release velocity keeps the record coasting.
struct Scratch {
    state: Rc<RefCell<TurntableState>>,
    controller: Rc<PlaybackController>,
    label: glib::WeakRef<crate::ui::record_label::RecordLabel>,
    /// Pointer press point, in the gesture widget's coordinates.
    origin: Cell<(f64, f64)>,
    /// Pointer angle around the disc on the previous update, radians.
    last_angle: Cell<Option<f64>>,
    /// Song position when the scratch began, and seconds scrubbed since.
    base: Cell<f64>,
    offset: Cell<f64>,
    /// Track the scratch started on; a track that advances mid-scratch (the
    /// muted stream ran to its end) is not seeked again.
    track_id: RefCell<Option<String>>,
    /// Throttles the seek round-trips while the pipeline follows the hand.
    last_seek: Cell<Instant>,
    /// Position of the last seek, so a release nearby skips the final flush.
    last_target: Cell<f64>,
    /// The output was muted for the scratch and must be unmuted at the end.
    muted: Cell<bool>,
    /// Synthesized needle noise that follows the platter.
    noise: ScratchNoise,
    /// Latest angular velocity sample for the fling, radians per second.
    velocity: Cell<f64>,
    last_sample: Cell<Option<(Instant, f64)>>,
}

impl Scratch {
    fn begin(&self, x: f64, y: f64, cx: f64, cy: f64) {
        // A new grab catches the record: any coast still running stops.
        self.state.borrow_mut().spin = 0.0;
        self.origin.set((x, y));
        self.last_angle.set(Some((y - cy).atan2(x - cx)));
        let snapshot = self.controller.snapshot();
        *self.track_id.borrow_mut() = snapshot
            .current_item()
            .map(|item| item.track.track_id.clone());
        self.base
            .set(self.controller.position_secs().unwrap_or(0) as f64);
        self.offset.set(0.0);
        self.velocity.set(0.0);
        self.last_sample.set(None);
        self.last_seek.set(Instant::now() - SCRATCH_SEEK);
        self.last_target.set(self.base.get());
        // Grabbing a spinning record silences it without stopping the
        // pipeline: pausing would make the release wait for a state change
        // and a preroll, which is what makes the resume feel laggy.
        if self.controller.is_playing() {
            self.controller.set_muted(true);
            self.muted.set(true);
        }
        self.noise.start();
        self.state.borrow_mut().scratching = true;
        self.show_position();
    }

    fn update(&self, offset_x: f64, offset_y: f64, cx: f64, cy: f64) {
        let Some(previous) = self.last_angle.get() else {
            return;
        };
        let (origin_x, origin_y) = self.origin.get();
        let x = origin_x + offset_x;
        let y = origin_y + offset_y;
        let angle = (y - cy).atan2(x - cx);
        let mut delta = angle - previous;
        while delta > std::f64::consts::PI {
            delta -= TAU;
        }
        while delta < -std::f64::consts::PI {
            delta += TAU;
        }
        self.last_angle.set(Some(angle));

        let mut state = self.state.borrow_mut();
        if !state.scratching {
            return;
        }
        state.angle = (state.angle + delta).rem_euclid(TAU);
        let angle = state.angle;
        drop(state);
        if let Some(label) = self.label.upgrade() {
            label.set_angle(angle);
        }

        self.offset
            .set(self.offset.get() + delta / TAU * SECONDS_PER_TURN);
        self.show_position();
        self.scrub_seek();

        let now = Instant::now();
        if let Some((then, _)) = self.last_sample.get() {
            let dt = now.duration_since(then).as_secs_f64().max(0.001);
            self.velocity.set(delta / dt);
        }
        self.last_sample.set(Some((now, delta)));
        self.noise.set_level(self.hand_level());
    }

    fn end(&self) {
        let spin = {
            let mut state = self.state.borrow_mut();
            if !state.scratching {
                return;
            }
            state.scratching = false;
            // Releasing after holding still is not a fling: the last velocity
            // sample is stale by then.
            let fresh = self
                .last_sample
                .get()
                .map(|(then, _)| then.elapsed().as_millis() < 120)
                .unwrap_or(false);
            let spin = if fresh {
                self.velocity.get().clamp(-FLING_MAX, FLING_MAX)
            } else {
                0.0
            };
            state.spin = if spin.abs() > 0.5 { spin } else { 0.0 };
            state.spin
        };
        self.last_angle.set(None);
        if spin == 0.0 {
            self.settle();
        }
    }

    /// Keeps the position and the needle noise following the coasting
    /// platter: the motor pulls it back to the nominal speed while the fling
    /// carries it, and the hiss fades with the fling.
    fn coast(&self, motor_turn: f64, extra_turn: f64, extra_speed: f64, finished: bool) {
        self.offset.set(
            self.offset.get()
                + motor_turn / TAU * SECONDS_PER_TURN
                + extra_turn / TAU * SECONDS_PER_TURN * FLING_GAIN,
        );
        self.show_position();
        self.noise.set_level(extra_speed / ANGLE_PER_SEC);
        if finished {
            self.settle();
        } else {
            self.scrub_seek();
        }
    }

    /// The platter came to rest: land on the scrubbed position and unmute.
    /// The pipeline never stopped, so there is no resume to wait for.
    fn settle(&self) {
        let target = self.target();
        let same_track = *self.track_id.borrow()
            == self
                .controller
                .snapshot()
                .current_item()
                .map(|item| item.track.track_id.clone());
        // The pipeline already sits near the platter after the last throttled
        // seek; flushing again for a few tenths would only delay the sound.
        if same_track && (target - self.last_target.get()).abs() >= MIN_SCRUB {
            self.seek_to(target);
        }
        self.controller.set_scrub_position(None);
        self.noise.stop();
        if self.muted.replace(false) {
            self.controller.set_muted(false);
        }
    }

    /// Moves the muted pipeline along with the platter, like the seek bar.
    fn scrub_seek(&self) {
        let now = Instant::now();
        if now.duration_since(self.last_seek.get()) < SCRATCH_SEEK {
            return;
        }
        self.last_seek.set(now);
        self.seek_to(self.target());
    }

    fn seek_to(&self, target: f64) {
        self.last_target.set(target);
        self.controller.seek(target as u64);
    }

    /// Hand speed as a fraction of the nominal platter speed, for the needle
    /// noise. A stale sample means the record is held still: no hiss.
    fn hand_level(&self) -> f64 {
        let fresh = self
            .last_sample
            .get()
            .map(|(then, _)| then.elapsed().as_millis() < 120)
            .unwrap_or(false);
        if fresh {
            self.velocity.get().abs() / ANGLE_PER_SEC
        } else {
            0.0
        }
    }

    /// Position the platter has turned to, clamped to the track.
    fn target(&self) -> f64 {
        let duration = self
            .controller
            .duration_secs()
            .map(|seconds| seconds as f64)
            .unwrap_or(f64::MAX);
        (self.base.get() + self.offset.get()).clamp(0.0, duration)
    }

    /// Reports the platter position to the UI, so the transport and lyrics
    /// follow the hand; the pipeline follows through playback-rate changes.
    fn show_position(&self) {
        self.controller
            .set_scrub_position(Some(self.target() as u64));
    }
}

/// Wires a drag on `area` into the shared scratch. `center` maps the widget
/// size to the platter centre; `require_disc` limits the grab to the vinyl;
/// `wake` restarts the frame-clock tick when a fling needs it.
fn attach_scratch(
    area: &gtk4::Widget,
    scratch: &Rc<Scratch>,
    center: Rc<dyn Fn(i32, i32) -> (f64, f64)>,
    require_disc: bool,
    wake: Rc<dyn Fn()>,
) {
    let gesture = GestureDrag::new();
    gesture.set_button(gdk::BUTTON_PRIMARY);
    {
        let scratch = scratch.clone();
        let center = center.clone();
        let weak = area.downgrade();
        gesture.connect_drag_begin(move |_, x, y| {
            let Some(area) = weak.upgrade() else {
                return;
            };
            let (cx, cy) = center(area.width(), area.height());
            if !require_disc || disc_hit(area.width(), area.height(), x, y) {
                scratch.begin(x, y, cx, cy);
            }
        });
    }
    {
        let scratch = scratch.clone();
        let weak = area.downgrade();
        gesture.connect_drag_update(move |_, offset_x, offset_y| {
            let Some(area) = weak.upgrade() else {
                return;
            };
            let (cx, cy) = center(area.width(), area.height());
            scratch.update(offset_x, offset_y, cx, cy);
        });
    }
    {
        let scratch = scratch.clone();
        let wake = wake.clone();
        gesture.connect_drag_end(move |_, _, _| {
            scratch.end();
            wake();
        });
    }
    {
        let scratch = scratch.clone();
        gesture.connect_cancel(move |_, _| scratch.end());
    }
    area.add_controller(gesture);
}

/// Installs the frame-clock tick if it is not already running. The tick stops
/// itself once nothing animates, so a paused record lets the frame clock idle.
fn ensure_tick(
    canvas: &DrawingArea,
    state: &Rc<RefCell<TurntableState>>,
    label: &crate::ui::record_label::RecordLabel,
    scratch: &Rc<Scratch>,
) {
    if state.borrow().ticking {
        return;
    }
    state.borrow_mut().ticking = true;
    let weak_state = Rc::downgrade(state);
    let label_weak = label.downgrade();
    let weak_scratch = Rc::downgrade(scratch);
    let last_frame = Cell::new(-1i64);
    canvas.add_tick_callback(move |canvas, clock| {
        let Some(state) = weak_state.upgrade() else {
            return glib::ControlFlow::Break;
        };
        let now = clock.frame_time();
        let previous = last_frame.get();
        last_frame.set(now);
        if !canvas.is_mapped() {
            // Hidden mid-fling: land the scratch anyway so the muted stream
            // is not left silent.
            if state.borrow().spin != 0.0 {
                state.borrow_mut().spin = 0.0;
                if let Some(scratch) = weak_scratch.upgrade() {
                    scratch.settle();
                }
            }
            return glib::ControlFlow::Continue;
        }
        if previous < 0 {
            return glib::ControlFlow::Continue;
        }
        // Clamp the delta so a stalled frame doesn't make the disc jump.
        let delta = ((now - previous) as f64 / 1_000_000.0).min(0.1);
        let animations = gtk4::Settings::default()
            .map(|settings| settings.is_gtk_enable_animations())
            .unwrap_or(true);
        let mut state = state.borrow_mut();
        let mut redraw = false;
        let mut coast = None;
        if !state.scratching {
            // A flung record coasts down before settling; the song
            // follows the same rotation so the scrub matches the spin.
            if state.spin.abs() > 0.02 {
                // The motor keeps pulling the platter back to the nominal
                // speed; the fling is only the extra velocity on top.
                let motor = if state.playing && state.has_track {
                    ANGLE_PER_SEC
                } else {
                    0.0
                };
                let extra = state.spin;
                state.angle = (state.angle + (motor + extra) * delta).rem_euclid(TAU);
                state.spin *= FLING_DECAY.powf(delta);
                let finished = state.spin.abs() < FLING_STOP;
                if finished {
                    state.spin = 0.0;
                }
                coast = Some((motor * delta, extra * delta, extra, finished));
                redraw = true;
            } else if animations && state.playing && state.has_track {
                state.angle = (state.angle + ANGLE_PER_SEC * delta) % TAU;
                redraw = true;
            }
        }
        // Nothing moving and no pointer on the record: let the clock idle.
        if !redraw && !state.scratching {
            state.ticking = false;
            return glib::ControlFlow::Break;
        }
        let angle = state.angle;
        drop(state);
        if let Some((motor_turn, extra_turn, speed, finished)) = coast {
            if let Some(scratch) = weak_scratch.upgrade() {
                scratch.coast(motor_turn, extra_turn, speed, finished);
            }
        }
        if redraw {
            // Only the label rotates; the static record is untouched.
            if let Some(label) = label_weak.upgrade() {
                label.set_angle(angle);
            }
        }
        glib::ControlFlow::Continue
    });
}

/// Key describing everything a cached layer depends on: canvas size plus the
/// state bits and accent colour used while painting it.
#[derive(Clone, PartialEq)]
struct LayerKey {
    width: i32,
    height: i32,
    light: bool,
    has_track: bool,
    accent: [u64; 4],
}

impl LayerKey {
    fn new(width: i32, height: i32, light: bool, has_track: bool, accent: Color) -> Self {
        Self {
            width,
            height,
            light,
            has_track,
            accent: [
                accent.r.to_bits(),
                accent.g.to_bits(),
                accent.b.to_bits(),
                accent.a.to_bits(),
            ],
        }
    }
}

/// Offscreen copy of a static layer. Repainting gradients, thick strokes and
/// many arcs every frame is what makes fullscreen drawing choppy; a frame
/// then costs one blit per layer instead.
struct LayerCache {
    key: LayerKey,
    surface: cairo::ImageSurface,
}

/// Returns the cached layer for `key`, repainting it with `paint` when the
/// key changed.
fn cached_layer(
    slot: &mut Option<LayerCache>,
    key: LayerKey,
    paint: impl FnOnce(&cairo::Context),
) -> Option<cairo::ImageSurface> {
    let valid = slot.as_ref().is_some_and(|cache| cache.key == key);
    if !valid {
        let surface =
            cairo::ImageSurface::create(cairo::Format::ARgb32, key.width, key.height).ok()?;
        {
            let cr = cairo::Context::new(&surface).ok()?;
            cr.set_operator(cairo::Operator::Source);
            cr.set_source_rgba(0.0, 0.0, 0.0, 0.0);
            cr.paint().ok();
            cr.set_operator(cairo::Operator::Over);
            cr.set_line_join(cairo::LineJoin::Round);
            cr.set_line_cap(cairo::LineCap::Round);
            paint(&cr);
        }
        *slot = Some(LayerCache { key, surface });
    }
    slot.as_ref().map(|cache| cache.surface.clone())
}

/// Builds the turntable view.
pub fn build(
    controller: &Rc<PlaybackController>,
    client: &Client,
    bus: &SnapshotBus,
    art: &ArtCache,
) -> GtkBox {
    let root = GtkBox::new(Orientation::Vertical, 0);
    root.add_css_class("jg-panel");
    root.add_css_class("jg-turntable-panel");
    root.set_size_request(318, 288);
    root.set_hexpand(true);
    root.set_vexpand(true);
    root.set_halign(Align::Fill);
    root.set_valign(Align::Fill);

    let canvas = DrawingArea::new();
    canvas.add_css_class("jg-turntable-draw");
    canvas.set_size_request(288, 288);
    canvas.set_hexpand(true);
    canvas.set_vexpand(true);
    canvas.set_halign(Align::Fill);
    canvas.set_valign(Align::Fill);

    let overlay = gtk4::Overlay::new();
    overlay.set_hexpand(true);
    overlay.set_vexpand(true);
    overlay.set_child(Some(&canvas));
    root.append(&overlay);

    let state = Rc::new(RefCell::new(TurntableState {
        angle: 0.0,
        playing: false,
        has_track: false,
        scratching: false,
        spin: 0.0,
        track_id: None,
        vinyl: None,
        arm: None,
        ticking: false,
    }));

    // The rotating label is its own widget on top of the static record: the
    // renderer applies its rotation as a transform, so a spinning frame only
    // repaints the label instead of the full view.
    let label = crate::ui::record_label::RecordLabel::new();
    label.add_css_class("jg-turntable-label");
    label.set_halign(Align::Start);
    label.set_valign(Align::Start);
    label.set_cursor_from_name(Some("pointer"));
    overlay.add_overlay(&label);
    let label_canvas = label.clone();

    let lyrics = crate::ui::lyrics::build(controller, client, bus);
    lyrics.set_margin_end(18);
    lyrics.set_margin_top(14);
    lyrics.set_margin_bottom(14);
    overlay.add_overlay(&lyrics);

    // Draw function owns the state while the canvas is alive.
    {
        let state = state.clone();
        let lyrics_weak = lyrics.downgrade();
        let label_weak = label_canvas.downgrade();
        let last_width = Cell::new(0i32);
        let last_label = Cell::new((0i32, 0i32, 0i32));
        canvas.set_draw_func(move |area, cr, width, height| {
            let w = f64::from(width);
            let h = f64::from(height);
            // Keep the rotating label canvas centered on the record.
            if let Some(label) = label_weak.upgrade() {
                let (cx, cy, disc_r) = platter(w, h);
                let side = (disc_r * 0.74 + LABEL_PAD * 2.0) as i32;
                let x = (cx - f64::from(side) / 2.0) as i32;
                let y = (cy - f64::from(side) / 2.0) as i32;
                if (side, x, y) != last_label.get() {
                    last_label.set((side, x, y));
                    label.set_size_request(side, side);
                    label.set_margin_start(x);
                    label.set_margin_top(y);
                }
            }
            // Size the lyrics column from the canvas: it starts just right of
            // the tonearm, so the gap next to the record stays small and the
            // text can be as large as the space allows.
            if let Some(lyrics) = lyrics_weak.upgrade() {
                let (pivot_x, _, s) = tonearm(w, h);
                let target = (w - (pivot_x + 15.0 * s + 42.0)).clamp(300.0, 640.0) as i32;
                if (target - last_width.get()).abs() > 8 {
                    last_width.set(target);
                    lyrics.set_size_request(target, -1);
                }
            }
            draw(area, cr, width, height, &mut state.borrow_mut());
        });
    }

    // The record is a scratch surface, not a play button: clicking it does
    // nothing, so a grab can never toggle playback mid-scrub. The cursor
    // hints when the platter is under the pointer.
    {
        let motion = gtk4::EventControllerMotion::new();
        let weak_canvas = canvas.downgrade();
        motion.connect_motion(move |_, x, y| {
            if let Some(canvas) = weak_canvas.upgrade() {
                let name = disc_hit(canvas.width(), canvas.height(), x, y).then_some("grab");
                canvas.set_cursor_from_name(name);
            }
        });
        let weak_canvas = canvas.downgrade();
        motion.connect_leave(move |_| {
            if let Some(canvas) = weak_canvas.upgrade() {
                canvas.set_cursor_from_name(None);
            }
        });
        canvas.add_controller(motion);
    }

    // Scratch: dragging the platter spins it and scrubs the song; a fling
    // leaves it coasting. Both the grooves and the center label grab.
    let scratch = Rc::new(Scratch {
        state: state.clone(),
        controller: controller.clone(),
        label: label_canvas.downgrade(),
        origin: Cell::new((0.0, 0.0)),
        last_angle: Cell::new(None),
        base: Cell::new(0.0),
        offset: Cell::new(0.0),
        track_id: RefCell::new(None),
        last_seek: Cell::new(Instant::now()),
        last_target: Cell::new(0.0),
        muted: Cell::new(false),
        noise: ScratchNoise::new(),
        velocity: Cell::new(0.0),
        last_sample: Cell::new(None),
    });
    let wake: Rc<dyn Fn()> = {
        let scratch_weak = Rc::downgrade(&scratch);
        let canvas_weak = canvas.downgrade();
        let label_weak = label_canvas.downgrade();
        let state_weak = Rc::downgrade(&state);
        Rc::new(move || {
            if let (Some(canvas), Some(label), Some(state), Some(scratch)) = (
                canvas_weak.upgrade(),
                label_weak.upgrade(),
                state_weak.upgrade(),
                scratch_weak.upgrade(),
            ) {
                ensure_tick(&canvas, &state, &label, &scratch);
            }
        })
    };
    attach_scratch(
        canvas.upcast_ref(),
        &scratch,
        Rc::new(|width, height| {
            let (cx, cy, _) = platter(f64::from(width), f64::from(height));
            (cx, cy)
        }),
        true,
        wake.clone(),
    );
    attach_scratch(
        label.upcast_ref(),
        &scratch,
        Rc::new(|width, height| (f64::from(width) / 2.0, f64::from(height) / 2.0)),
        false,
        wake.clone(),
    );

    // React to playback changes. Keep widgets and state weak in the shared
    // subscriber so the snapshot bus never retains a torn-down Home page.
    let weak_canvas = canvas.downgrade();
    let weak_label = label_canvas.downgrade();
    let weak_state = Rc::downgrade(&state);
    let weak_controller = Rc::downgrade(controller);
    let art = art.clone();
    let client = client.clone();

    let apply = Rc::new(move |snapshot: &PlaybackSnapshot| {
        let Some(canvas) = weak_canvas.upgrade() else {
            return;
        };
        let Some(state_rc) = weak_state.upgrade() else {
            return;
        };
        let playing = weak_controller
            .upgrade()
            .map(|controller: Rc<PlaybackController>| controller.is_playing())
            .unwrap_or(false);
        let current = snapshot.current_item().cloned();
        let current_id = current.as_ref().map(|item| item.track.track_id.clone());

        let (changed, album_id) = {
            let mut state = state_rc.borrow_mut();
            let changed = state.track_id != current_id;
            state.playing = playing;
            if changed {
                state.track_id = current_id.clone();
                state.has_track = current.is_some();
                state.angle = 0.0;
            }
            (
                changed,
                current
                    .as_ref()
                    .and_then(|item| item.track.album_id.clone()),
            )
        };
        if playing {
            wake();
        }

        if changed {
            if let Some(label) = weak_label.upgrade() {
                let album_id = album_id.filter(|id| !id.is_empty());
                if album_id.is_none() {
                    label.set_art(None);
                }
                if let Some(album_id) = album_id {
                    let weak_label = weak_label.clone();
                    let art = art.clone();
                    let client = client.clone();
                    art.load(&client, &album_id, TURNTABLE_ART_SIZE, move |texture| {
                        let Some(texture) = texture else {
                            return;
                        };
                        if let Some(label) = weak_label.upgrade() {
                            label.set_art(Some(texture));
                        }
                    });
                }
            }
        }

        canvas.queue_draw();
    });

    {
        let apply = apply.clone();
        bus.subscribe(move |snapshot| apply(snapshot));
    }
    apply(&controller.snapshot());

    root
}

#[derive(Clone, Copy)]
struct Color {
    r: f64,
    g: f64,
    b: f64,
    a: f64,
}

impl Color {
    fn from_gdk(color: gdk::RGBA) -> Self {
        Self {
            r: f64::from(color.red()),
            g: f64::from(color.green()),
            b: f64::from(color.blue()),
            a: f64::from(color.alpha()),
        }
    }

    fn with_alpha(self, alpha: f64) -> Self {
        Self {
            a: alpha.clamp(0.0, 1.0),
            ..self
        }
    }
}

fn set_color(cr: &cairo::Context, color: Color) {
    cr.set_source_rgba(color.r, color.g, color.b, color.a);
}

fn rounded_rect(cr: &cairo::Context, x: f64, y: f64, width: f64, height: f64, radius: f64) {
    if width <= 0.0 || height <= 0.0 {
        return;
    }
    let r = radius.min(width / 2.0).max(0.0).min(height / 2.0);
    cr.new_sub_path();
    cr.arc(x + width - r, y + r, r, -std::f64::consts::FRAC_PI_2, 0.0);
    cr.arc(
        x + width - r,
        y + height - r,
        r,
        0.0,
        std::f64::consts::FRAC_PI_2,
    );
    cr.arc(
        x + r,
        y + height - r,
        r,
        std::f64::consts::FRAC_PI_2,
        std::f64::consts::PI,
    );
    cr.arc(
        x + r,
        y + r,
        r,
        std::f64::consts::PI,
        1.5 * std::f64::consts::PI,
    );
    cr.close_path();
}

/// Whether a point lies on the vinyl disc drawn by [`draw`].
fn disc_hit(width: i32, height: i32, x: f64, y: f64) -> bool {
    let w = f64::from(width);
    let h = f64::from(height);
    let (cx, cy, disc_r) = platter(w, h);
    let dx = x - cx;
    let dy = y - cy;
    dx * dx + dy * dy <= disc_r * disc_r
}

/// Paints the static record body: shadow, vinyl disc, grooves, and sheen.
fn draw_vinyl_body(cr: &cairo::Context, cx: f64, cy: f64, disc_r: f64, light: bool) {
    cr.set_source_rgba(0.0, 0.0, 0.0, if light { 0.18 } else { 0.45 });
    cr.arc(cx + 2.0, cy + 4.0, disc_r + 4.0, 0.0, TAU);
    cr.fill().ok();

    let vinyl = cairo::RadialGradient::new(
        cx - disc_r * 0.22,
        cy - disc_r * 0.28,
        disc_r * 0.05,
        cx,
        cy,
        disc_r,
    );
    vinyl.add_color_stop_rgba(0.0, 0.16, 0.16, 0.18, 1.0);
    vinyl.add_color_stop_rgba(0.55, 0.075, 0.075, 0.085, 1.0);
    vinyl.add_color_stop_rgba(1.0, 0.025, 0.025, 0.03, 1.0);
    cr.arc(cx, cy, disc_r, 0.0, TAU);
    let _ = cr.set_source(&vinyl);
    cr.fill().ok();

    // Grooves.
    for index in 0..18 {
        let fraction = 0.39 + (index as f64 / 18.0) * 0.59;
        let radius = disc_r * fraction;
        let alpha = if index % 2 == 0 { 0.055 } else { 0.03 };
        cr.set_source_rgba(1.0, 1.0, 1.0, alpha);
        cr.set_line_width(0.7);
        cr.arc(cx, cy, radius, 0.0, TAU);
        cr.stroke().ok();
    }

    // Fixed sheen on the vinyl.
    cr.set_source_rgba(1.0, 1.0, 1.0, 0.055);
    cr.set_line_width(disc_r * 0.05);
    cr.arc(cx, cy, disc_r * 0.78, -2.55, -1.95);
    cr.stroke().ok();
    cr.set_source_rgba(1.0, 1.0, 1.0, 0.035);
    cr.arc(cx, cy, disc_r * 0.78, 0.45, 0.95);
    cr.stroke().ok();
}

fn draw(
    area: &DrawingArea,
    cr: &cairo::Context,
    width: i32,
    height: i32,
    state: &mut TurntableState,
) {
    let w = f64::from(width);
    let h = f64::from(height);
    if w < 80.0 || h < 80.0 {
        return;
    }

    let accent = Color::from_gdk(area.color());
    let light = prefers_light(area.upcast_ref());
    cr.set_line_join(cairo::LineJoin::Round);
    cr.set_line_cap(cairo::LineCap::Round);

    // ----- vinyl -----
    // The record body (gradients, grooves, sheen) is expensive at fullscreen
    // sizes and does not rotate, so it is cached in an offscreen surface; the
    // rotating label lives in its own canvas above this one.
    let (cx, cy, disc_r) = platter(w, h);
    let has_track = state.has_track;
    let key = LayerKey::new(width, height, light, has_track, accent);
    if let Some(surface) = cached_layer(&mut state.vinyl, key.clone(), |scratch| {
        draw_vinyl_body(scratch, cx, cy, disc_r, light);
    }) {
        cr.set_source_surface(&surface, 0.0, 0.0).ok();
        cr.paint().ok();
    }

    // ----- tonearm -----
    // Static apart from `has_track`, so it gets its own cached layer, painted
    // above the rotating label.
    if let Some(surface) = cached_layer(&mut state.arm, key, |arm| {
        draw_tonearm(arm, w, h, cx, cy, disc_r, light, accent, has_track);
    }) {
        cr.set_source_surface(&surface, 0.0, 0.0).ok();
        cr.paint().ok();
    }
}

/// Paints the tonearm: stand-off, tube, and headshell.
#[allow(clippy::too_many_arguments)]
fn draw_tonearm(
    cr: &cairo::Context,
    w: f64,
    h: f64,
    cx: f64,
    cy: f64,
    disc_r: f64,
    light: bool,
    accent: Color,
    has_track: bool,
) {
    // The bearing sits off the record's upper-right edge; the arm sweeps
    // down-left and the needle rides the outer grooves below-right of the
    // spindle, like a record just dropped.
    let (pivot_x, pivot_y, s) = tonearm(w, h);
    let (tip_x, tip_y) = if has_track {
        let sweep: f64 = 0.75; // radians below horizontal
        let needle_r = disc_r * 0.70;
        (cx + needle_r * sweep.cos(), cy + needle_r * sweep.sin())
    } else {
        // Arm resting on its clip along the right edge of the plinth: same
        // length as when playing, just swung away from the record.
        (pivot_x + 20.0 * s, pivot_y + h * 0.75)
    };
    let arm_angle = (tip_y - pivot_y).atan2(tip_x - pivot_x);
    let (dir_x, dir_y) = (arm_angle.cos(), arm_angle.sin());

    // Shadow of the arm on the record.
    cr.set_source_rgba(0.0, 0.0, 0.0, if light { 0.18 } else { 0.40 });
    cr.set_line_width(5.0 * s);
    cr.move_to(pivot_x + 3.0 * s, pivot_y + 5.0 * s);
    cr.line_to(tip_x + 3.0 * s, tip_y + 5.0 * s);
    cr.stroke().ok();

    // Counterweight behind the bearing.
    let cw_x = pivot_x - dir_x * 17.0 * s;
    let cw_y = pivot_y - dir_y * 17.0 * s;
    cr.set_source_rgba(0.34, 0.33, 0.32, 0.9);
    cr.set_line_width(2.4 * s);
    cr.move_to(pivot_x, pivot_y);
    cr.line_to(cw_x, cw_y);
    cr.stroke().ok();
    cr.save().ok();
    cr.translate(cw_x, cw_y);
    cr.rotate(arm_angle);
    let weight = cairo::LinearGradient::new(0.0, -5.0 * s, 0.0, 5.0 * s);
    weight.add_color_stop_rgba(0.0, 0.44, 0.43, 0.42, 1.0);
    weight.add_color_stop_rgba(0.55, 0.14, 0.14, 0.15, 1.0);
    weight.add_color_stop_rgba(1.0, 0.33, 0.32, 0.31, 1.0);
    rounded_rect(cr, -5.5 * s, -5.0 * s, 11.0 * s, 10.0 * s, 2.5 * s);
    let _ = cr.set_source(&weight);
    cr.fill().ok();
    cr.restore().ok();

    // Chrome arm tube: a dark outline with a bright core.
    cr.set_source_rgba(0.08, 0.08, 0.09, 0.95);
    cr.set_line_width(3.6 * s);
    cr.move_to(pivot_x, pivot_y);
    cr.line_to(tip_x, tip_y);
    cr.stroke().ok();
    // Gradient across the tube (perpendicular to the arm) for the chrome look.
    let tube = cairo::LinearGradient::new(
        pivot_x + dir_y * 1.8 * s,
        pivot_y - dir_x * 1.8 * s,
        pivot_x - dir_y * 1.8 * s,
        pivot_y + dir_x * 1.8 * s,
    );
    tube.add_color_stop_rgba(0.0, 0.16, 0.16, 0.16, 1.0);
    tube.add_color_stop_rgba(0.55, 0.60, 0.59, 0.57, 1.0);
    tube.add_color_stop_rgba(1.0, 0.94, 0.93, 0.90, 1.0);
    cr.set_line_width(1.8 * s);
    cr.move_to(pivot_x, pivot_y);
    cr.line_to(tip_x, tip_y);
    let _ = cr.set_source(&tube);
    cr.stroke().ok();

    // Headshell: black cartridge angled inward from the arm.
    cr.save().ok();
    cr.translate(tip_x, tip_y);
    cr.rotate(arm_angle + 0.6);
    cr.set_source_rgba(0.0, 0.0, 0.0, 0.5);
    rounded_rect(cr, -7.0 * s, -2.5 * s, 17.0 * s, 8.0 * s, 2.0 * s);
    cr.fill().ok();
    let shell = cairo::LinearGradient::new(0.0, -4.0 * s, 0.0, 4.0 * s);
    shell.add_color_stop_rgba(0.0, 0.34, 0.33, 0.32, 1.0);
    shell.add_color_stop_rgba(1.0, 0.06, 0.06, 0.06, 1.0);
    rounded_rect(cr, -8.0 * s, -3.0 * s, 16.0 * s, 6.5 * s, 1.5 * s);
    let _ = cr.set_source(&shell);
    cr.fill().ok();
    set_color(cr, accent.with_alpha(0.45));
    cr.set_line_width(0.7 * s);
    rounded_rect(cr, -8.0 * s, -3.0 * s, 16.0 * s, 6.5 * s, 1.5 * s);
    cr.stroke().ok();
    // Cartridge block and stylus.
    cr.set_source_rgba(0.10, 0.09, 0.09, 0.95);
    rounded_rect(cr, -6.0 * s, -1.4 * s, 9.0 * s, 3.0 * s, 1.0 * s);
    cr.fill().ok();
    cr.restore().ok();

    // Bearing housing at the pivot.
    cr.set_source_rgba(0.0, 0.0, 0.0, if light { 0.20 } else { 0.45 });
    cr.arc(pivot_x + 1.5 * s, pivot_y + 2.5 * s, 8.5 * s, 0.0, TAU);
    cr.fill().ok();
    let base = cairo::RadialGradient::new(
        pivot_x - 2.5 * s,
        pivot_y - 2.5 * s,
        0.5,
        pivot_x,
        pivot_y,
        7.5 * s,
    );
    base.add_color_stop_rgba(0.0, 0.60, 0.59, 0.56, 1.0);
    base.add_color_stop_rgba(1.0, 0.09, 0.09, 0.09, 1.0);
    cr.arc(pivot_x, pivot_y, 7.5 * s, 0.0, TAU);
    let _ = cr.set_source(&base);
    cr.fill().ok();
    set_color(cr, accent.with_alpha(0.55));
    cr.set_line_width(0.9 * s);
    cr.arc(pivot_x, pivot_y, 7.5 * s, 0.0, TAU);
    cr.stroke().ok();
    cr.set_source_rgba(0.90, 0.88, 0.84, 0.9);
    cr.arc(pivot_x, pivot_y, 2.4 * s, 0.0, TAU);
    cr.fill().ok();
}
