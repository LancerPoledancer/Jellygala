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

use crate::jellyfin::client::Client;
use crate::playback_controller::{PlaybackController, PlaybackSnapshot};
use crate::ui::art::ArtCache;
use crate::ui::prefers_light;
use crate::ui::snapshots::SnapshotBus;

const TURNTABLE_ART_SIZE: u32 = 360;

/// Rotation speed in radians per second; the frame clock supplies the time
/// delta so the record turns at the same speed on any refresh rate.
const ANGLE_PER_SEC: f64 = 1.36;

/// Seconds of audio covered by one full scratch rotation of the record.
const SECONDS_PER_TURN: f64 = 4.0;

/// Minimum gap between seeks while scratching: each one is a network
/// round-trip to the server as well as a local audio seek.
const SCRATCH_SEEK: std::time::Duration = std::time::Duration::from_millis(150);

/// Padding kept around the label circle inside its own canvas.
const LABEL_PAD: f64 = 6.0;

/// The rotating label is rendered at most this many pixels wide and scaled
/// up: the album art source is only [`TURNTABLE_ART_SIZE`] px, so sampling a
/// rotated 680px label at fullscreen buys nothing but costs a lot.
const LABEL_RENDER_CAP: f64 = 420.0;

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
    let (cx, _, disc_r) = platter(w, h);
    let s = (disc_r / 96.5).min(3.0);
    let pivot_x = (w * 0.52).max(cx + disc_r + 14.0 * s);
    (pivot_x, h * 0.18, s)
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
    art: Option<cairo::ImageSurface>,
    art_token: u64,
    /// Static layers cached for the current canvas size and state.
    vinyl: Option<LayerCache>,
    arm: Option<LayerCache>,
    /// Low-resolution buffer the rotating label is drawn into.
    label_scratch: Option<cairo::ImageSurface>,
}

/// One scratch interaction: the platter follows the pointer, the song scrubs
/// with it, and the release velocity keeps the record coasting.
struct Scratch {
    state: Rc<RefCell<TurntableState>>,
    controller: Rc<PlaybackController>,
    label: glib::WeakRef<DrawingArea>,
    /// Pointer press point, in the gesture widget's coordinates.
    origin: Cell<(f64, f64)>,
    /// Pointer angle around the disc on the previous update, radians.
    last_angle: Cell<Option<f64>>,
    /// Song position when the scratch began, and seconds scrubbed since.
    base: Cell<f64>,
    offset: Cell<f64>,
    /// Throttles the seek round-trips.
    last_seek: Cell<Instant>,
    /// Latest angular velocity sample for the fling, radians per second.
    velocity: Cell<f64>,
    last_sample: Cell<Option<(Instant, f64)>>,
    was_playing: Cell<bool>,
}

impl Scratch {
    fn begin(&self, x: f64, y: f64, cx: f64, cy: f64) {
        // A new grab catches the record: any coast still running stops.
        self.state.borrow_mut().spin = 0.0;
        self.origin.set((x, y));
        self.last_angle.set(Some((y - cy).atan2(x - cx)));
        self.base
            .set(self.controller.position_secs().unwrap_or(0) as f64);
        self.offset.set(0.0);
        self.velocity.set(0.0);
        self.last_sample.set(None);
        self.last_seek.set(Instant::now() - SCRATCH_SEEK);
        // Grabbing a spinning record stops it; playback resumes when the
        // platter comes to rest.
        self.was_playing
            .set(self.was_playing.get() || self.controller.is_playing());
        if self.controller.is_playing() {
            self.controller.toggle();
        }
        self.state.borrow_mut().scratching = true;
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
        drop(state);
        if let Some(label) = self.label.upgrade() {
            label.queue_draw();
        }

        self.offset
            .set(self.offset.get() + delta / TAU * SECONDS_PER_TURN);

        let now = Instant::now();
        if let Some((then, _)) = self.last_sample.get() {
            let dt = now.duration_since(then).as_secs_f64().max(0.001);
            self.velocity.set(delta / dt);
        }
        self.last_sample.set(Some((now, delta)));

        if now.duration_since(self.last_seek.get()) >= SCRATCH_SEEK {
            self.last_seek.set(now);
            self.seek();
        }
    }

    fn end(&self) {
        let spin = {
            let mut state = self.state.borrow_mut();
            if !state.scratching {
                return;
            }
            state.scratching = false;
            let spin = self.velocity.get().clamp(-25.0, 25.0);
            state.spin = if spin.abs() > 0.5 { spin } else { 0.0 };
            state.spin
        };
        self.last_angle.set(None);
        if spin == 0.0 {
            self.settle();
        }
    }

    /// Keeps the song following the coasting platter, so a fling scrubs as
    /// far as it visibly spins.
    fn coast(&self, angle: f64, finished: bool) {
        self.offset
            .set(self.offset.get() + angle / TAU * SECONDS_PER_TURN);
        if finished {
            self.settle();
            return;
        }
        let now = Instant::now();
        if now.duration_since(self.last_seek.get()) >= SCRATCH_SEEK {
            self.last_seek.set(now);
            self.seek();
        }
    }

    /// The platter came to rest: land on the scrubbed position and, if the
    /// record was playing when it was grabbed, start it again.
    fn settle(&self) {
        self.seek();
        if self.was_playing.replace(false) {
            self.controller.toggle();
        }
    }

    /// Scrubs to the position the platter has turned to. The seek also
    /// reports the new position to the server, so the play state follows.
    fn seek(&self) {
        let duration = self
            .controller
            .duration_secs()
            .map(|seconds| seconds as f64)
            .unwrap_or(f64::MAX);
        let target = (self.base.get() + self.offset.get()).clamp(0.0, duration);
        self.controller.seek(target as u64);
    }
}

/// Wires a drag on `area` into the shared scratch. `center` maps the widget
/// size to the platter centre; `require_disc` limits the grab to the vinyl.
fn attach_scratch(
    area: &DrawingArea,
    scratch: &Rc<Scratch>,
    center: Rc<dyn Fn(i32, i32) -> (f64, f64)>,
    require_disc: bool,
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
        gesture.connect_drag_end(move |_, _, _| scratch.end());
    }
    {
        let scratch = scratch.clone();
        gesture.connect_cancel(move |_, _| scratch.end());
    }
    area.add_controller(gesture);
}

/// Key describing everything a cached layer depends on: canvas size plus the
/// state bits and accent colour used while painting it.
#[derive(Clone, PartialEq)]
struct LayerKey {
    width: i32,
    height: i32,
    light: bool,
    playing: bool,
    has_track: bool,
    accent: [u64; 4],
}

impl LayerKey {
    fn new(
        width: i32,
        height: i32,
        light: bool,
        playing: bool,
        has_track: bool,
        accent: Color,
    ) -> Self {
        Self {
            width,
            height,
            light,
            playing,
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
        art: None,
        art_token: 0,
        vinyl: None,
        arm: None,
        label_scratch: None,
    }));

    // The rotating label is its own small canvas on top of the static record:
    // a spinning frame then only repaints the label instead of the full view.
    let label_canvas = DrawingArea::new();
    label_canvas.add_css_class("jg-turntable-label");
    label_canvas.set_halign(Align::Start);
    label_canvas.set_valign(Align::Start);
    label_canvas.set_cursor_from_name(Some("pointer"));
    {
        let state = state.clone();
        label_canvas.set_draw_func(move |area, cr, width, _height| {
            draw_label(area, cr, width, &mut state.borrow_mut());
        });
    }
    overlay.add_overlay(&label_canvas);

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
        last_seek: Cell::new(Instant::now()),
        velocity: Cell::new(0.0),
        last_sample: Cell::new(None),
        was_playing: Cell::new(false),
    });
    attach_scratch(
        &canvas,
        &scratch,
        Rc::new(|width, height| {
            let (cx, cy, _) = platter(f64::from(width), f64::from(height));
            (cx, cy)
        }),
        true,
    );
    attach_scratch(
        &label_canvas,
        &scratch,
        Rc::new(|width, height| (f64::from(width) / 2.0, f64::from(height) / 2.0)),
        false,
    );
    let weak_scratch = Rc::downgrade(&scratch);

    // Animation: driven by the frame clock so the record turns once per
    // rendered frame (vsync) instead of on a coarse timer. Stops as soon as
    // the Home view is torn down.
    {
        let weak_state = Rc::downgrade(&state);
        let label_weak = label_canvas.downgrade();
        let last_frame = Cell::new(-1i64);
        canvas.add_tick_callback(move |canvas, clock| {
            let Some(state) = weak_state.upgrade() else {
                return glib::ControlFlow::Break;
            };
            let now = clock.frame_time();
            let previous = last_frame.get();
            last_frame.set(now);
            if !canvas.is_mapped() || previous < 0 {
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
                    let turn = state.spin * delta;
                    state.angle = (state.angle + turn).rem_euclid(TAU);
                    state.spin *= 0.9f64.powf(delta * 60.0);
                    let finished = state.spin.abs() < 0.02;
                    if finished {
                        state.spin = 0.0;
                    }
                    coast = Some((turn, finished));
                    redraw = true;
                }
                if animations && state.playing && state.has_track {
                    state.angle = (state.angle + ANGLE_PER_SEC * delta) % TAU;
                    redraw = true;
                }
            }
            drop(state);
            if let Some((turn, finished)) = coast {
                if let Some(scratch) = weak_scratch.upgrade() {
                    scratch.coast(turn, finished);
                }
            }
            if redraw {
                // Only the label rotates; the static record is untouched.
                if let Some(label) = label_weak.upgrade() {
                    label.queue_draw();
                }
            }
            glib::ControlFlow::Continue
        });
    }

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

        let (changed, token, album_id) = {
            let mut state = state_rc.borrow_mut();
            let changed = state.track_id != current_id;
            state.playing = playing;
            if changed {
                state.track_id = current_id.clone();
                state.has_track = current.is_some();
                state.art = None;
                state.art_token = state.art_token.wrapping_add(1);
                state.angle = 0.0;
            }
            (
                changed,
                state.art_token,
                current
                    .as_ref()
                    .and_then(|item| item.track.album_id.clone()),
            )
        };

        if changed {
            if let Some(album_id) = album_id.filter(|id| !id.is_empty()) {
                let weak_label = weak_label.clone();
                let weak_state = Rc::downgrade(&state_rc);
                let art = art.clone();
                let client = client.clone();
                art.load(&client, &album_id, TURNTABLE_ART_SIZE, move |texture| {
                    let Some(texture) = texture else {
                        return;
                    };
                    let surface = texture_to_surface(&texture);
                    let Some(surface) = surface else {
                        return;
                    };
                    let Some(state_rc) = weak_state.upgrade() else {
                        return;
                    };
                    let applied = {
                        let mut state = state_rc.borrow_mut();
                        if state.art_token == token {
                            state.art = Some(surface);
                            true
                        } else {
                            false
                        }
                    };
                    if applied {
                        if let Some(label) = weak_label.upgrade() {
                            label.queue_draw();
                        }
                    }
                });
            }
        }

        canvas.queue_draw();
        if let Some(label) = weak_label.upgrade() {
            label.queue_draw();
        }
    });

    {
        let apply = apply.clone();
        bus.subscribe(move |snapshot| apply(snapshot));
    }
    apply(&controller.snapshot());

    root
}

fn texture_to_surface(texture: &gdk::Texture) -> Option<cairo::ImageSurface> {
    let png_bytes = texture.save_to_png_bytes();
    let mut decoder = png::Decoder::new(std::io::Cursor::new(png_bytes.as_ref()));
    decoder.set_transformations(png::Transformations::normalize_to_color8());
    let mut reader = decoder.read_info().ok()?;
    let mut buffer = vec![0u8; reader.output_buffer_size()?];
    let info = reader.next_frame(&mut buffer).ok()?;
    let width = info.width as i32;
    let height = info.height as i32;
    if width <= 0 || height <= 0 {
        return None;
    }
    let pixels = &buffer[..info.buffer_size()];
    let mut surface = cairo::ImageSurface::create(cairo::Format::ARgb32, width, height).ok()?;
    let stride = surface.stride() as usize;
    {
        let mut data = surface.data().ok()?;
        let channels = match info.color_type {
            png::ColorType::Rgba => 4,
            png::ColorType::Rgb => 3,
            png::ColorType::GrayscaleAlpha => 2,
            png::ColorType::Grayscale => 1,
            png::ColorType::Indexed => return None,
        };
        for y in 0..height as usize {
            for x in 0..width as usize {
                let src = (y * width as usize + x) * channels;
                let (r, g, b, a) = match channels {
                    4 => (
                        pixels[src] as u16,
                        pixels[src + 1] as u16,
                        pixels[src + 2] as u16,
                        pixels[src + 3] as u16,
                    ),
                    3 => (
                        pixels[src] as u16,
                        pixels[src + 1] as u16,
                        pixels[src + 2] as u16,
                        255,
                    ),
                    2 => {
                        let gray = pixels[src] as u16;
                        (gray, gray, gray, pixels[src + 1] as u16)
                    }
                    _ => {
                        let gray = pixels[src] as u16;
                        (gray, gray, gray, 255)
                    }
                };
                let alpha = a.min(255);
                let dst = y * stride + x * 4;
                // Cairo ARGB32 is native-endian premultiplied BGRA on Linux.
                data[dst] = (b * alpha / 255) as u8;
                data[dst + 1] = (g * alpha / 255) as u8;
                data[dst + 2] = (r * alpha / 255) as u8;
                data[dst + 3] = alpha as u8;
            }
        }
    }
    Some(surface)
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

    fn mix(self, other: Self, amount: f64) -> Self {
        let t = amount.clamp(0.0, 1.0);
        Self {
            r: self.r + (other.r - self.r) * t,
            g: self.g + (other.g - self.g) * t,
            b: self.b + (other.b - self.b) * t,
            a: self.a + (other.a - self.a) * t,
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
fn draw_vinyl_body(cr: &cairo::Context, cx: f64, cy: f64, disc_r: f64, light: bool, playing: bool) {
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
        cr.set_source_rgba(1.0, 1.0, 1.0, if playing { alpha } else { alpha * 0.6 });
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
    let playing = state.playing;
    let has_track = state.has_track;
    let key = LayerKey::new(width, height, light, playing, has_track, accent);
    if let Some(surface) = cached_layer(&mut state.vinyl, key.clone(), |scratch| {
        draw_vinyl_body(scratch, cx, cy, disc_r, light, playing);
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

/// Paints the rotating center label. At large sizes it is rendered into a
/// small buffer first and scaled up: the art source is small anyway, and the
/// rotated sampling cost grows with the square of the label size.
fn draw_label(area: &DrawingArea, cr: &cairo::Context, side: i32, state: &mut TurntableState) {
    let size = f64::from(side);
    if size < 2.0 {
        return;
    }
    let accent = Color::from_gdk(area.color());
    let light = prefers_light(area.upcast_ref());
    let art = state.art.clone();
    let angle = state.angle;

    if size > LABEL_RENDER_CAP {
        let render_side = LABEL_RENDER_CAP as i32;
        let valid = state.label_scratch.as_ref().is_some_and(|surface| {
            surface.width() == render_side && surface.height() == render_side
        });
        if !valid {
            state.label_scratch =
                cairo::ImageSurface::create(cairo::Format::ARgb32, render_side, render_side).ok();
        }
        if let Some(surface) = state.label_scratch.clone() {
            if let Ok(scratch) = cairo::Context::new(&surface) {
                scratch.set_operator(cairo::Operator::Source);
                scratch.set_source_rgba(0.0, 0.0, 0.0, 0.0);
                scratch.paint().ok();
                scratch.set_operator(cairo::Operator::Over);
                paint_label(
                    &scratch,
                    LABEL_RENDER_CAP,
                    LABEL_PAD * LABEL_RENDER_CAP / size,
                    accent,
                    light,
                    art.as_ref(),
                    angle,
                );
            }
            cr.save().ok();
            let factor = size / LABEL_RENDER_CAP;
            cr.scale(factor, factor);
            cr.set_source_surface(&surface, 0.0, 0.0).ok();
            cr.paint().ok();
            cr.restore().ok();
            return;
        }
    }
    paint_label(cr, size, LABEL_PAD, accent, light, art.as_ref(), angle);
}

/// Draws the label at `size`, keeping a `pad` margin to the canvas edge.
#[allow(clippy::too_many_arguments)]
fn paint_label(
    cr: &cairo::Context,
    size: f64,
    pad: f64,
    accent: Color,
    light: bool,
    art: Option<&cairo::ImageSurface>,
    angle: f64,
) {
    let cx = size / 2.0;
    let cy = size / 2.0;
    let label_r = cx - pad;
    if label_r <= 0.0 {
        return;
    }
    cr.set_line_join(cairo::LineJoin::Round);
    cr.set_line_cap(cairo::LineCap::Round);

    cr.save().ok();
    cr.arc(cx, cy, label_r, 0.0, TAU);
    cr.clip();
    if let Some(surface) = art {
        let art_w = surface.width() as f64;
        let art_h = surface.height() as f64;
        if art_w > 0.0 && art_h > 0.0 {
            let scale = (2.0 * label_r) / art_w.min(art_h);
            cr.save().ok();
            cr.translate(cx, cy);
            cr.rotate(angle);
            cr.scale(scale, scale);
            cr.translate(-art_w / 2.0, -art_h / 2.0);
            let _ = cr.set_source_surface(surface, 0.0, 0.0);
            let _ = cr.paint();
            cr.restore().ok();
        }
    } else {
        let label_gradient = cairo::RadialGradient::new(
            cx - label_r * 0.3,
            cy - label_r * 0.3,
            1.0,
            cx,
            cy,
            label_r,
        );
        let center = if light {
            accent.mix(
                Color {
                    r: 1.0,
                    g: 1.0,
                    b: 1.0,
                    a: 1.0,
                },
                0.55,
            )
        } else {
            accent.mix(
                Color {
                    r: 0.08,
                    g: 0.07,
                    b: 0.06,
                    a: 1.0,
                },
                0.45,
            )
        };
        let edge = accent.mix(
            Color {
                r: 0.05,
                g: 0.04,
                b: 0.04,
                a: 1.0,
            },
            0.35,
        );
        label_gradient.add_color_stop_rgba(0.0, center.r, center.g, center.b, 1.0);
        label_gradient.add_color_stop_rgba(1.0, edge.r, edge.g, edge.b, 1.0);
        cr.arc(cx, cy, label_r, 0.0, TAU);
        let _ = cr.set_source(&label_gradient);
        cr.fill().ok();
        cr.save().ok();
        cr.translate(cx, cy);
        cr.rotate(angle);
        set_color(cr, accent.with_alpha(if light { 0.5 } else { 0.65 }));
        cr.set_line_width(1.2);
        for radius in [label_r * 0.76, label_r * 0.52] {
            cr.arc(0.0, 0.0, radius, 0.0, TAU);
            cr.stroke().ok();
        }
        cr.move_to(0.0, -label_r * 0.55);
        cr.line_to(label_r * 0.30, 0.0);
        cr.line_to(0.0, label_r * 0.55);
        cr.line_to(-label_r * 0.30, 0.0);
        cr.close_path();
        cr.stroke().ok();
        cr.restore().ok();
    }
    cr.restore().ok();

    // Label edge and spindle.
    set_color(cr, accent.with_alpha(0.55));
    cr.set_line_width(1.2);
    cr.arc(cx, cy, label_r, 0.0, TAU);
    cr.stroke().ok();
    cr.set_source_rgba(0.0, 0.0, 0.0, 0.55);
    cr.arc(cx, cy, 5.0, 0.0, TAU);
    cr.fill().ok();
    let spindle = cairo::RadialGradient::new(cx - 1.2, cy - 1.2, 0.2, cx, cy, 4.2);
    spindle.add_color_stop_rgba(0.0, 0.96, 0.93, 0.86, 1.0);
    spindle.add_color_stop_rgba(1.0, accent.r * 0.7, accent.g * 0.7, accent.b * 0.7, 1.0);
    cr.arc(cx, cy, 4.2, 0.0, TAU);
    let _ = cr.set_source(&spindle);
    cr.fill().ok();

    let dot_angle = angle - 0.6;
    let dot_r = label_r * 0.92;
    set_color(cr, accent.with_alpha(0.65));
    cr.arc(
        cx + dot_angle.cos() * dot_r,
        cy + dot_angle.sin() * dot_r,
        1.4,
        0.0,
        TAU,
    );
    cr.fill().ok();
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
    // The stand-off hugs the record's edge so the right side of the panel
    // stays free, and the arm reaches deep across the vinyl.
    let (pivot_x, pivot_y, s) = tonearm(w, h);
    let (tip_x, tip_y) = if has_track {
        // Needle resting on the grooves, aligned with the pivot.
        let dx = pivot_x - cx;
        let dy = pivot_y - cy;
        let len = (dx * dx + dy * dy).sqrt().max(1.0);
        let needle_r = disc_r * 0.52;
        (cx + dx / len * needle_r, cy + dy / len * needle_r)
    } else {
        // Arm parked away from the record.
        (pivot_x + w * 0.01, pivot_y + h * 0.50)
    };
    let arm_angle = (tip_y - pivot_y).atan2(tip_x - pivot_x);

    // Shadow.
    cr.set_source_rgba(0.0, 0.0, 0.0, if light { 0.18 } else { 0.40 });
    cr.set_line_width(7.0 * s);
    cr.move_to(pivot_x + 2.0 * s, pivot_y + 5.0 * s);
    cr.line_to(tip_x + 2.0 * s, tip_y + 5.0 * s);
    cr.stroke().ok();

    // Base.
    set_color(cr, accent.with_alpha(0.35));
    cr.arc(pivot_x, pivot_y, 15.0 * s, 0.0, TAU);
    cr.fill().ok();
    let base_gradient = cairo::RadialGradient::new(
        pivot_x - 4.0 * s,
        pivot_y - 4.0 * s,
        1.0,
        pivot_x,
        pivot_y,
        13.0 * s,
    );
    base_gradient.add_color_stop_rgba(0.0, 0.55, 0.54, 0.52, 1.0);
    base_gradient.add_color_stop_rgba(1.0, 0.14, 0.13, 0.13, 1.0);
    cr.arc(pivot_x, pivot_y, 13.0 * s, 0.0, TAU);
    let _ = cr.set_source(&base_gradient);
    cr.fill().ok();
    set_color(cr, accent.with_alpha(0.75));
    cr.set_line_width(1.4 * s);
    cr.arc(pivot_x, pivot_y, 13.0 * s, 0.0, TAU);
    cr.stroke().ok();
    cr.set_source_rgba(0.88, 0.86, 0.82, 0.9);
    cr.arc(pivot_x, pivot_y, 4.2 * s, 0.0, TAU);
    cr.fill().ok();

    // Arm tube.
    cr.set_source_rgba(0.06, 0.06, 0.07, 0.95);
    cr.set_line_width(5.5 * s);
    cr.move_to(pivot_x, pivot_y);
    cr.line_to(tip_x, tip_y);
    cr.stroke().ok();
    let arm_gradient = cairo::LinearGradient::new(pivot_x, pivot_y, tip_x, tip_y);
    arm_gradient.add_color_stop_rgba(0.0, 0.78, 0.77, 0.74, 0.95);
    arm_gradient.add_color_stop_rgba(1.0, 0.42, 0.41, 0.40, 0.95);
    cr.set_line_width(2.6 * s);
    cr.move_to(pivot_x, pivot_y);
    cr.line_to(tip_x, tip_y);
    let _ = cr.set_source(&arm_gradient);
    cr.stroke().ok();
    cr.set_source_rgba(1.0, 1.0, 1.0, 0.35);
    cr.set_line_width(0.8 * s);
    cr.move_to(pivot_x - 0.5 * s, pivot_y - 0.5 * s);
    cr.line_to(tip_x - 0.5 * s, tip_y - 0.5 * s);
    cr.stroke().ok();

    // Headshell and cartridge.
    cr.save().ok();
    cr.translate(tip_x, tip_y);
    cr.rotate(arm_angle);
    cr.set_source_rgba(0.0, 0.0, 0.0, 0.45);
    rounded_rect(cr, -14.0 * s, -4.0 * s, 28.0 * s, 14.0 * s, 4.0 * s);
    cr.fill().ok();
    let shell_gradient = cairo::LinearGradient::new(0.0, -8.0 * s, 0.0, 8.0 * s);
    shell_gradient.add_color_stop_rgba(0.0, 0.80, 0.78, 0.74, 1.0);
    shell_gradient.add_color_stop_rgba(1.0, 0.30, 0.29, 0.29, 1.0);
    rounded_rect(cr, -16.0 * s, -7.0 * s, 28.0 * s, 13.0 * s, 4.0 * s);
    let _ = cr.set_source(&shell_gradient);
    cr.fill().ok();
    set_color(cr, accent.with_alpha(0.65));
    cr.set_line_width(1.0 * s);
    rounded_rect(cr, -16.0 * s, -7.0 * s, 28.0 * s, 13.0 * s, 4.0 * s);
    cr.stroke().ok();
    cr.set_source_rgba(0.10, 0.09, 0.09, 0.95);
    rounded_rect(cr, -10.0 * s, -3.5 * s, 17.0 * s, 7.5 * s, 2.0 * s);
    cr.fill().ok();
    cr.restore().ok();
}
