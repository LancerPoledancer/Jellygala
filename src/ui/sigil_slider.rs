//! Arcane sigil slider overlay.
//!
//! A native `GtkScale` still owns pointer/keyboard input and accessibility,
//! but its stock rendering is hidden. Above it a small Cairo canvas paints the
//! rail and a sigil medallion. The palette comes from the active skin through
//! CSS (`color`), so every style GTK can express stays in the stylesheet; the
//! drawing itself is static and repaints only when the value changes.

use std::f64::consts::TAU;

use gtk4::prelude::*;
use gtk4::{cairo, gdk, Align, DrawingArea, Overlay, Scale};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum SigilKind {
    Seek,
    Volume,
}

/// Wraps `scale` in an overlay that draws the sigil treatment.
pub fn wrap(scale: &Scale, kind: SigilKind) -> Overlay {
    scale.add_css_class("jg-sigil-scale");
    scale.set_hexpand(true);

    let canvas = DrawingArea::new();
    canvas.add_css_class("jg-sigil-draw");
    // Lets the skin give each rail its own `color` (the only style property a
    // custom-drawn widget can read).
    canvas.add_css_class(match kind {
        SigilKind::Seek => "jg-sigil-seek",
        SigilKind::Volume => "jg-sigil-volume",
    });
    canvas.set_hexpand(true);
    canvas.set_vexpand(true);
    canvas.set_halign(Align::Fill);
    canvas.set_valign(Align::Fill);
    canvas.set_can_target(false);

    let overlay = Overlay::new();
    overlay.add_css_class("jg-sigil-rail");
    overlay.set_child(Some(scale));
    overlay.add_overlay(&canvas);

    // Repaint when the scale's value is adjusted (track changes, volume
    // updates from shortcuts, etc.). Nothing animates, so there is no timer.
    {
        let weak = canvas.downgrade();
        scale.connect_value_changed(move |_| {
            if let Some(canvas) = weak.upgrade() {
                canvas.queue_draw();
            }
        });
    }
    {
        let weak = canvas.downgrade();
        scale.adjustment().connect_changed(move |_| {
            if let Some(canvas) = weak.upgrade() {
                canvas.queue_draw();
            }
        });
    }

    {
        let weak_scale = scale.downgrade();
        canvas.set_draw_func(move |area, cr, width, height| {
            if let Some(scale) = weak_scale.upgrade() {
                draw(area, cr, width, height, &scale, kind);
            }
        });
    }

    overlay
}

#[derive(Clone, Copy)]
struct Color {
    r: f64,
    g: f64,
    b: f64,
    a: f64,
}

impl Color {
    const BLACK: Self = Self {
        r: 0.0,
        g: 0.0,
        b: 0.0,
        a: 1.0,
    };
    const WHITE: Self = Self {
        r: 1.0,
        g: 1.0,
        b: 1.0,
        a: 1.0,
    };

    fn from_gdk(rgba: gdk::RGBA) -> Self {
        Self {
            r: f64::from(rgba.red()),
            g: f64::from(rgba.green()),
            b: f64::from(rgba.blue()),
            a: f64::from(rgba.alpha()),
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

    fn darken(self, amount: f64) -> Self {
        self.mix(Self::BLACK, amount)
    }

    fn lighten(self, amount: f64) -> Self {
        self.mix(Self::WHITE, amount)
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

fn draw(
    area: &DrawingArea,
    cr: &cairo::Context,
    width: i32,
    height: i32,
    scale: &Scale,
    kind: SigilKind,
) {
    let w = f64::from(width);
    let h = f64::from(height);
    if w < 16.0 || h < 16.0 {
        return;
    }

    let adjustment = scale.adjustment();
    let lower = adjustment.lower();
    let upper = adjustment.upper();
    let span = upper - lower;
    let fraction = if span > 0.0 {
        ((scale.value() - lower) / span).clamp(0.0, 1.0)
    } else {
        0.0
    };

    // Colour comes from the stylesheet (`color` on the canvas), so the skin
    // owns the palette.
    let accent = Color::from_gdk(area.color());
    let light = prefers_light(area.upcast_ref());
    let dim = if scale.is_sensitive() { 1.0 } else { 0.42 };

    let (radius, track_h) = match kind {
        SigilKind::Seek => (10.0, 4.5),
        SigilKind::Volume => (12.0, 5.5),
    };
    let pad = radius + 2.5;
    let x0 = pad;
    let x1 = (w - pad).max(x0 + 2.0);
    let cy = h - 14.0;
    let tx = x0 + (x1 - x0) * fraction;
    let trough_y = cy - track_h / 2.0;

    cr.set_line_cap(cairo::LineCap::Round);
    cr.set_line_join(cairo::LineJoin::Round);

    // ----- rail -----
    let trough = if light {
        accent.darken(0.30).with_alpha(0.20 * dim)
    } else {
        accent.darken(0.58).with_alpha(0.58 * dim)
    };
    rounded_rect(cr, x0, trough_y, x1 - x0, track_h, track_h / 2.0);
    set_color(cr, trough);
    cr.fill().ok();

    let rim = accent.with_alpha(if light { 0.34 } else { 0.24 } * dim);
    rounded_rect(
        cr,
        x0 + 0.5,
        trough_y + 0.5,
        (x1 - x0 - 1.0).max(0.0),
        (track_h - 1.0).max(0.0),
        (track_h - 1.0) / 2.0,
    );
    set_color(cr, rim);
    cr.set_line_width(1.0);
    cr.stroke().ok();

    // Filled portion up to the thumb.
    let fill_w = tx - x0;
    if fill_w > 0.5 {
        rounded_rect(
            cr,
            x0,
            trough_y - 1.5,
            fill_w,
            track_h + 3.0,
            (track_h + 3.0) / 2.0,
        );
        set_color(cr, accent.lighten(0.10).with_alpha(0.14 * dim));
        cr.fill().ok();

        let gradient = cairo::LinearGradient::new(x0, cy, x0 + fill_w.max(1.0), cy);
        let start = accent.darken(0.10).with_alpha(0.95 * dim);
        let end = accent.lighten(0.24).with_alpha(0.98 * dim);
        gradient.add_color_stop_rgba(0.0, start.r, start.g, start.b, start.a);
        gradient.add_color_stop_rgba(1.0, end.r, end.g, end.b, end.a);
        rounded_rect(cr, x0, trough_y, fill_w, track_h, track_h / 2.0);
        let _ = cr.set_source(&gradient);
        cr.fill().ok();
    }

    // ----- sigil medallion -----
    // The loudness still shapes the mark (a quiet ember at silence, a bold
    // sigil at full volume), but nothing animates.
    let energy = match kind {
        SigilKind::Volume => fraction,
        SigilKind::Seek => 0.55,
    };
    draw_medallion(cr, tx, cy, radius, accent, dim, kind, energy);
}

fn draw_medallion(
    cr: &cairo::Context,
    tx: f64,
    cy: f64,
    radius: f64,
    accent: Color,
    dim: f64,
    kind: SigilKind,
    energy: f64,
) {
    // Drop shadow.
    let shadow = cairo::RadialGradient::new(
        tx,
        cy + radius * 0.25,
        radius * 0.40,
        tx,
        cy + radius * 0.25,
        radius * 1.60,
    );
    shadow.add_color_stop_rgba(0.0, 0.0, 0.0, 0.0, 0.45 * dim);
    shadow.add_color_stop_rgba(1.0, 0.0, 0.0, 0.0, 0.0);
    let _ = cr.set_source(&shadow);
    cr.arc(tx, cy + radius * 0.25, radius * 1.60, 0.0, TAU);
    cr.fill().ok();

    // Lacquer disc.
    let disc = cairo::RadialGradient::new(
        tx - radius * 0.20,
        cy - radius * 0.28,
        radius * 0.15,
        tx,
        cy,
        radius,
    );
    let inner = accent.darken(0.82);
    let outer = accent.darken(0.92);
    let edge = accent.darken(0.72);
    disc.add_color_stop_rgba(0.0, inner.r, inner.g, inner.b, 0.98 * dim);
    disc.add_color_stop_rgba(0.72, outer.r, outer.g, outer.b, 0.98 * dim);
    disc.add_color_stop_rgba(1.0, edge.r, edge.g, edge.b, 0.98 * dim);
    let _ = cr.set_source(&disc);
    cr.arc(tx, cy, radius, 0.0, TAU);
    cr.fill().ok();

    // Rim.
    cr.set_line_width(1.5);
    set_color(cr, accent.lighten(0.22).with_alpha(0.95 * dim));
    cr.arc(tx, cy, radius - 0.8, 0.0, TAU);
    cr.stroke().ok();

    // Inner ring frames the pentagram; the reticle brings its own ring.
    if kind == SigilKind::Volume {
        cr.set_line_width(0.9);
        set_color(cr, accent.lighten(0.05).with_alpha(0.45 * dim));
        cr.arc(tx, cy, radius * 0.70, 0.0, TAU);
        cr.stroke().ok();
    }

    match kind {
        SigilKind::Seek => draw_reticle(cr, tx, cy, radius, accent, dim),
        SigilKind::Volume => draw_pentagram(cr, tx, cy, radius, accent, dim, energy),
    }
}

/// Gun-sight reticle used by the seek rail: an open ring with cardinal ticks.
fn draw_reticle(cr: &cairo::Context, tx: f64, cy: f64, radius: f64, accent: Color, dim: f64) {
    let ring = radius * 0.54;

    // Open reticle ring, broken at the cardinal points.
    cr.set_line_width(radius * 0.11);
    set_color(cr, accent.with_alpha(0.95 * dim));
    for i in 0..4 {
        let start = i as f64 * std::f64::consts::FRAC_PI_2 + 0.38;
        let end = (i + 1) as f64 * std::f64::consts::FRAC_PI_2 - 0.38;
        cr.arc(tx, cy, ring, start, end);
        cr.stroke().ok();
    }

    // Cardinal ticks.
    cr.set_line_width(radius * 0.13);
    for (dx, dy) in [(0.0, -1.0), (0.0, 1.0), (-1.0, 0.0), (1.0, 0.0)] {
        cr.move_to(tx + dx * ring * 1.22, cy + dy * ring * 1.22);
        cr.line_to(tx + dx * ring * 1.62, cy + dy * ring * 1.62);
        cr.stroke().ok();
    }

    // Centre dot.
    set_color(cr, accent.lighten(0.38).with_alpha(dim));
    cr.arc(tx, cy, radius * 0.08, 0.0, TAU);
    cr.fill().ok();
}

/// Refined pentagram for the volume sigil: a crisp five-point star inside a
/// fine ring, bolder as the loudness rises.
fn draw_pentagram(
    cr: &cairo::Context,
    tx: f64,
    cy: f64,
    radius: f64,
    accent: Color,
    dim: f64,
    energy: f64,
) {
    let glow_alpha = (0.10 + 0.16 * energy) * dim;

    // Soft aura behind the mark.
    let aura = cairo::RadialGradient::new(tx, cy, 0.0, tx, cy, radius * 0.9);
    aura.add_color_stop_rgba(0.0, accent.r, accent.g, accent.b, glow_alpha);
    aura.add_color_stop_rgba(1.0, accent.r, accent.g, accent.b, 0.0);
    let _ = cr.set_source(&aura);
    cr.arc(tx, cy, radius * 0.9, 0.0, TAU);
    cr.fill().ok();

    // Points of the star, leaning slightly for a hand-set look.
    let reach = radius * (0.50 + 0.04 * energy);
    let tilt = -0.28;
    let mut points = [(0.0, 0.0); 5];
    for (i, point) in points.iter_mut().enumerate() {
        let angle = tilt + i as f64 * TAU / 5.0 - std::f64::consts::FRAC_PI_2;
        *point = (tx + angle.cos() * reach, cy + angle.sin() * reach);
    }

    // Fine containing ring.
    cr.set_line_width(0.8);
    set_color(cr, accent.with_alpha((0.35 + 0.25 * energy) * dim));
    cr.arc(tx, cy, radius * 0.64, 0.0, TAU);
    cr.stroke().ok();

    // The star itself, in the classic stroke order.
    let order = [0usize, 2, 4, 1, 3, 0];
    for pair in order.windows(2) {
        let (x1, y1) = points[pair[0]];
        let (x2, y2) = points[pair[1]];
        cr.move_to(x1, y1);
        cr.line_to(x2, y2);
    }
    cr.set_line_width(1.1 + 0.5 * energy);
    set_color(
        cr,
        accent.lighten(0.22).with_alpha((0.75 + 0.25 * energy) * dim),
    );
    cr.stroke().ok();

    // Vertex studs.
    set_color(cr, accent.lighten(0.45).with_alpha(0.9 * dim));
    for point in points {
        cr.arc(point.0, point.1, 0.9, 0.0, TAU);
        cr.fill().ok();
    }

    // Ember at the crossing.
    set_color(
        cr,
        accent.lighten(0.55).with_alpha((0.70 + 0.30 * energy) * dim),
    );
    cr.arc(tx, cy, 1.2 + energy * 0.6, 0.0, TAU);
    cr.fill().ok();
}
