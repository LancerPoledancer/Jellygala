//! Cosmetic turntable for the Home right-side panel.
//!
//! The widget is purely decorative: it paints a plinth, spinning vinyl with
//! the current album art as the center label, and a tonearm that rests on the
//! record whenever a track is loaded. Rotation stops when playback pauses or
//! when GTK animations are disabled.

use std::cell::RefCell;
use std::f64::consts::TAU;
use std::rc::Rc;
use std::time::Duration;

use gtk4::prelude::*;
use gtk4::{cairo, gdk, glib, Align, Box as GtkBox, DrawingArea, Label, Orientation};

use crate::jellyfin::client::Client;
use crate::playback_controller::{PlaybackController, PlaybackSnapshot};
use crate::ui::art::ArtCache;
use crate::ui::snapshots::SnapshotBus;

const TURNTABLE_ART_SIZE: u32 = 360;

const TICK_MS: u64 = 33;
const ANGLE_PER_TICK: f64 = 0.045;

/// Platter geometry as fractions of the canvas size, shared by the drawing
/// and hit-testing code.
const PLATTER_CX: f64 = 0.42;
const PLATTER_CY: f64 = 0.53;
const PLATTER_R: f64 = 0.335;

struct TurntableState {
    angle: f64,
    playing: bool,
    has_track: bool,
    track_id: Option<String>,
    art: Option<cairo::ImageSurface>,
    art_token: u64,
}

/// Builds the "Now Spinning" turntable panel.
pub fn build(
    controller: &Rc<PlaybackController>,
    client: &Client,
    bus: &SnapshotBus,
    art: &ArtCache,
) -> GtkBox {
    let root = GtkBox::new(Orientation::Vertical, 8);
    root.add_css_class("jg-panel");
    root.add_css_class("jg-turntable-panel");
    root.set_size_request(318, 288);
    root.set_hexpand(true);
    root.set_vexpand(true);
    root.set_halign(Align::Fill);
    root.set_valign(Align::Fill);

    let heading = Label::builder().label("Now Spinning").xalign(0.0).build();
    heading.add_css_class("jg-panel-title");
    root.append(&heading);

    let canvas = DrawingArea::new();
    canvas.add_css_class("jg-turntable-draw");
    canvas.set_size_request(288, 288);
    canvas.set_hexpand(true);
    canvas.set_vexpand(true);
    canvas.set_halign(Align::Fill);
    canvas.set_valign(Align::Fill);
    root.append(&canvas);

    let state = Rc::new(RefCell::new(TurntableState {
        angle: 0.0,
        playing: false,
        has_track: false,
        track_id: None,
        art: None,
        art_token: 0,
    }));

    // Draw function owns the state while the canvas is alive.
    {
        let state = state.clone();
        canvas.set_draw_func(move |area, cr, width, height| {
            draw(area, cr, width, height, &state.borrow());
        });
    }

    // Clicking the record toggles playback; the cursor hints when the platter
    // is under the pointer.
    {
        let controller = controller.clone();
        let gesture = gtk4::GestureClick::new();
        gesture.set_button(gtk4::gdk::BUTTON_PRIMARY);
        let weak_canvas = canvas.downgrade();
        gesture.connect_released(move |_, _, x, y| {
            if let Some(canvas) = weak_canvas.upgrade() {
                if disc_hit(&canvas, x, y) {
                    controller.toggle();
                }
            }
        });
        canvas.add_controller(gesture);

        let motion = gtk4::EventControllerMotion::new();
        let weak_canvas = canvas.downgrade();
        motion.connect_motion(move |_, x, y| {
            if let Some(canvas) = weak_canvas.upgrade() {
                let name = disc_hit(&canvas, x, y).then_some("pointer");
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

    // Animation timer: stops as soon as the Home view is torn down.
    {
        let weak_canvas = canvas.downgrade();
        let weak_state = Rc::downgrade(&state);
        glib::timeout_add_local(Duration::from_millis(TICK_MS), move || {
            let Some(canvas) = weak_canvas.upgrade() else {
                return glib::ControlFlow::Break;
            };
            let Some(state) = weak_state.upgrade() else {
                return glib::ControlFlow::Break;
            };
            if !canvas.is_mapped() {
                return glib::ControlFlow::Continue;
            }
            let animations = gtk4::Settings::default()
                .map(|settings| settings.is_gtk_enable_animations())
                .unwrap_or(true);
            let mut state = state.borrow_mut();
            if animations && state.playing && state.has_track {
                state.angle = (state.angle + ANGLE_PER_TICK) % TAU;
                drop(state);
                canvas.queue_draw();
            }
            glib::ControlFlow::Continue
        });
    }

    // React to playback changes. Keep widgets and state weak in the shared
    // subscriber so the snapshot bus never retains a torn-down Home page.
    let weak_canvas = canvas.downgrade();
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
                let weak_canvas = canvas.downgrade();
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
                    let Some(canvas) = weak_canvas.upgrade() else {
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
                        canvas.queue_draw();
                    }
                });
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

fn prefers_light(widget: &gtk4::Widget) -> bool {
    let mut current = Some(widget.clone());
    while let Some(node) = current {
        if node.has_css_class("jg-theme-light") {
            return true;
        }
        if node.has_css_class("jg-theme-dark") {
            return false;
        }
        current = node.parent();
    }
    false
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
fn disc_hit(canvas: &DrawingArea, x: f64, y: f64) -> bool {
    let w = f64::from(canvas.width());
    let h = f64::from(canvas.height());
    let dx = x - w * PLATTER_CX;
    let dy = y - h * PLATTER_CY;
    let disc_r = h.min(w) * PLATTER_R;
    dx * dx + dy * dy <= disc_r * disc_r
}

fn draw(area: &DrawingArea, cr: &cairo::Context, width: i32, height: i32, state: &TurntableState) {
    let w = f64::from(width);
    let h = f64::from(height);
    if w < 80.0 || h < 80.0 {
        return;
    }

    let accent = Color::from_gdk(area.color());
    let light = prefers_light(area.upcast_ref());
    cr.set_line_join(cairo::LineJoin::Round);
    cr.set_line_cap(cairo::LineCap::Round);

    // ----- plinth -----
    let margin = 6.0;
    let plinth_w = w - margin * 2.0;
    let plinth_h = h - margin * 2.0;
    let plinth_top = if light {
        Color {
            r: 0.93,
            g: 0.90,
            b: 0.84,
            a: 1.0,
        }
    } else {
        Color {
            r: 0.12,
            g: 0.11,
            b: 0.10,
            a: 1.0,
        }
    };
    let plinth_bottom = plinth_top.mix(Color { r: 0.0, g: 0.0, b: 0.0, a: 1.0 }, if light { 0.12 } else { 0.45 });

    cr.set_source_rgba(0.0, 0.0, 0.0, if light { 0.10 } else { 0.35 });
    rounded_rect(cr, margin, margin + 3.0, plinth_w, plinth_h, 18.0);
    cr.fill().ok();

    let plinth = cairo::LinearGradient::new(0.0, margin, 0.0, margin + plinth_h);
    plinth.add_color_stop_rgba(0.0, plinth_top.r, plinth_top.g, plinth_top.b, 1.0);
    plinth.add_color_stop_rgba(1.0, plinth_bottom.r, plinth_bottom.g, plinth_bottom.b, 1.0);
    rounded_rect(cr, margin, margin, plinth_w, plinth_h, 18.0);
    let _ = cr.set_source(&plinth);
    cr.fill().ok();

    set_color(cr, accent.with_alpha(if light { 0.55 } else { 0.35 }));
    cr.set_line_width(1.5);
    rounded_rect(cr, margin + 0.75, margin + 0.75, plinth_w - 1.5, plinth_h - 1.5, 17.25);
    cr.stroke().ok();

    set_color(cr, accent.with_alpha(0.12));
    cr.set_line_width(1.0);
    rounded_rect(cr, margin + 6.0, margin + 6.0, plinth_w - 12.0, plinth_h - 12.0, 13.0);
    cr.stroke().ok();

    // ----- platter + vinyl -----
    let disc_r = h.min(w) * PLATTER_R;
    let cx = w * PLATTER_CX;
    let cy = h * PLATTER_CY;

    cr.set_source_rgba(0.0, 0.0, 0.0, if light { 0.18 } else { 0.45 });
    cr.arc(cx + 2.0, cy + 4.0, disc_r + 8.0, 0.0, TAU);
    cr.fill().ok();

    let platter = cairo::RadialGradient::new(cx - disc_r * 0.2, cy - disc_r * 0.25, disc_r * 0.1, cx, cy, disc_r + 8.0);
    platter.add_color_stop_rgba(0.0, 0.32, 0.31, 0.30, 1.0);
    platter.add_color_stop_rgba(0.75, 0.16, 0.15, 0.15, 1.0);
    platter.add_color_stop_rgba(1.0, 0.07, 0.07, 0.07, 1.0);
    cr.arc(cx, cy, disc_r + 8.0, 0.0, TAU);
    let _ = cr.set_source(&platter);
    cr.fill().ok();
    set_color(cr, accent.with_alpha(0.35));
    cr.set_line_width(1.0);
    cr.arc(cx, cy, disc_r + 7.0, 0.0, TAU);
    cr.stroke().ok();

    let vinyl = cairo::RadialGradient::new(cx - disc_r * 0.22, cy - disc_r * 0.28, disc_r * 0.05, cx, cy, disc_r);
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
        cr.set_source_rgba(1.0, 1.0, 1.0, if state.playing { alpha } else { alpha * 0.6 });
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

    // A rotating highlight dot makes the spin visible even without artwork.
    let dot_angle = state.angle - 0.6;
    let dot_r = disc_r * 0.91;
    set_color(cr, accent.with_alpha(0.65));
    cr.arc(cx + dot_angle.cos() * dot_r, cy + dot_angle.sin() * dot_r, 1.4, 0.0, TAU);
    cr.fill().ok();

    // Center label: album art on the disc, clipped to a circle.
    let label_r = disc_r * 0.37;
    cr.save().ok();
    cr.arc(cx, cy, label_r, 0.0, TAU);
    cr.clip();
    if let Some(surface) = &state.art {
        let art_w = surface.width() as f64;
        let art_h = surface.height() as f64;
        if art_w > 0.0 && art_h > 0.0 {
            let scale = (2.0 * label_r) / art_w.min(art_h);
            cr.save().ok();
            cr.translate(cx, cy);
            cr.rotate(state.angle);
            cr.scale(scale, scale);
            cr.translate(-art_w / 2.0, -art_h / 2.0);
            let _ = cr.set_source_surface(surface, 0.0, 0.0);
            let _ = cr.paint();
            cr.restore().ok();
        }
    } else {
        let label_gradient = cairo::RadialGradient::new(cx - label_r * 0.3, cy - label_r * 0.3, 1.0, cx, cy, label_r);
        let center = if light {
            accent.mix(Color { r: 1.0, g: 1.0, b: 1.0, a: 1.0 }, 0.55)
        } else {
            accent.mix(Color { r: 0.08, g: 0.07, b: 0.06, a: 1.0 }, 0.45)
        };
        let edge = accent.mix(Color { r: 0.05, g: 0.04, b: 0.04, a: 1.0 }, 0.35);
        label_gradient.add_color_stop_rgba(0.0, center.r, center.g, center.b, 1.0);
        label_gradient.add_color_stop_rgba(1.0, edge.r, edge.g, edge.b, 1.0);
        cr.arc(cx, cy, label_r, 0.0, TAU);
        let _ = cr.set_source(&label_gradient);
        cr.fill().ok();
        cr.save().ok();
        cr.translate(cx, cy);
        cr.rotate(state.angle);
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

    // ----- tonearm -----
    // Anchored to the platter (not the canvas) so the arm stays attached to
    // the record at any aspect ratio, and scaled with the disc.
    let s = disc_r / 96.5;
    let pivot_x = cx + disc_r * 1.25;
    let pivot_y = cy - disc_r * 1.12;
    let (tip_x, tip_y) = if state.has_track {
        // Needle resting on the outer groove.
        (cx + disc_r * 0.62, cy - disc_r * 0.05)
    } else {
        // Arm parked off the platter.
        (pivot_x + disc_r * 0.22, pivot_y + disc_r * 1.05)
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
