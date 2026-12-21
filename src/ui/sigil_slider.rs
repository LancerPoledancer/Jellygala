//! Arcane sigil slider overlay.
//!
//! A native `GtkScale` still owns pointer/keyboard input and accessibility,
//! but its stock rendering is hidden. Above it a small Cairo canvas paints the
//! brass rail, a lacquer sigil medallion, and a living flame wisp that follows
//! the thumb. The accent colour comes from the active skin through CSS.

use std::f64::consts::TAU;
use std::time::Duration;

use gtk4::prelude::*;
use gtk4::{cairo, gdk, glib, Align, DrawingArea, Overlay, Scale};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum SigilKind {
    Seek,
    Volume,
}

/// Wraps `scale` in an overlay that draws the sigil flame treatment.
pub fn wrap(scale: &Scale, kind: SigilKind) -> Overlay {
    scale.add_css_class("jg-sigil-scale");
    scale.set_hexpand(true);

    let canvas = DrawingArea::new();
    canvas.add_css_class("jg-sigil-draw");
    canvas.set_hexpand(true);
    canvas.set_vexpand(true);
    canvas.set_halign(Align::Fill);
    canvas.set_valign(Align::Fill);
    canvas.set_can_target(false);

    let overlay = Overlay::new();
    overlay.add_css_class("jg-sigil-rail");
    overlay.set_child(Some(scale));
    overlay.add_overlay(&canvas);

    // Repaint whenever the scale's value is adjusted programmatically (track
    // changes, volume updates from shortcuts, etc.).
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

    // Drive the wispy flame animation. The timer ends once the canvas is gone
    // (browse page teardown), so it cannot keep the page alive.
    {
        let weak = canvas.downgrade();
        glib::timeout_add_local(Duration::from_millis(33), move || {
            let Some(canvas) = weak.upgrade() else {
                return glib::ControlFlow::Break;
            };
            if !canvas.is_mapped() {
                return glib::ControlFlow::Continue;
            }
            let animations = gtk4::Settings::default()
                .map(|settings| settings.is_gtk_enable_animations())
                .unwrap_or(true);
            if animations {
                canvas.queue_draw();
            }
            glib::ControlFlow::Continue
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

    let accent = Color::from_gdk(area.color());
    let light = prefers_light(area.upcast_ref());
    let dim = if scale.is_sensitive() { 1.0 } else { 0.42 };
    let time = glib::monotonic_time() as f64 / 1_000_000.0;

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

    // ----- flame + sigil medallion -----
    draw_flames(cr, tx, cy, radius, accent, time, dim, kind, light);
    draw_medallion(cr, tx, cy, radius, accent, dim);
}

#[allow(clippy::too_many_arguments)]
fn draw_flames(
    cr: &cairo::Context,
    tx: f64,
    cy: f64,
    radius: f64,
    accent: Color,
    time: f64,
    dim: f64,
    kind: SigilKind,
    light: bool,
) {
    let boost = match kind {
        SigilKind::Seek => 1.08,
        SigilKind::Volume => 1.04,
    };
    let pulse = 0.86 + 0.14 * (time * 2.4).sin();

    // Soft ember halo around the medallion.
    let halo_cy = cy - radius * 0.10;
    let halo_radius = radius * 2.15;
    let halo = cairo::RadialGradient::new(tx, halo_cy, 0.0, tx, halo_cy, halo_radius);
    let glow = accent.lighten(0.18);
    halo.add_color_stop_rgba(0.0, glow.r, glow.g, glow.b, 0.34 * pulse * dim);
    halo.add_color_stop_rgba(0.45, accent.r, accent.g, accent.b, 0.15 * pulse * dim);
    halo.add_color_stop_rgba(1.0, accent.r, accent.g, accent.b, 0.0);
    let _ = cr.set_source(&halo);
    cr.arc(tx, halo_cy, halo_radius, 0.0, TAU);
    cr.fill().ok();

    // Outer wispy tongues.
    for i in 0..5 {
        let fi = i as f64;
        let phase = time * (2.10 + 0.27 * fi) + fi * 1.31;
        let spread = fi - 2.0;
        let base_x = tx + spread * radius * 0.16 + (time * 1.6 + fi * 1.7).sin() * radius * 0.04;
        let base_y = cy - radius * 0.08;
        let height = radius
            * boost
            * (2.05 - spread.abs() * 0.22
                + 0.38 * (phase * 0.87).sin()
                + 0.12 * (time * 1.4 + fi * 0.7).cos());
        let sway = phase.sin() * radius * 0.38
            + (phase * 0.57 + 0.8).sin() * radius * 0.18
            + spread * radius * 0.09;
        let tip_x = base_x + sway;
        let tip_y = (base_y - height).max(1.0);
        let half = radius * (0.22 + 0.06 * ((i % 3) as f64));
        flame_tongue(
            cr,
            base_x,
            base_y,
            tip_x,
            tip_y,
            half,
            sway,
            if light { accent.darken(0.12) } else { accent },
            if light { 0.88 } else { 0.80 } * dim,
            0.28 * boost,
        );
    }

    // Bright inner core.
    for i in 0..3 {
        let fi = i as f64;
        let phase = time * (2.60 + 0.40 * fi) + fi * 1.90;
        let spread = fi - 1.0;
        let base_x = tx + spread * radius * 0.12;
        let base_y = cy - radius * 0.05;
        let height = radius * boost * (1.45 + 0.22 * (phase * 1.10).sin());
        let sway = phase.sin() * radius * 0.24;
        let tip_x = base_x + sway;
        let tip_y = (base_y - height).max(2.0);
        flame_tongue(
            cr,
            base_x,
            base_y,
            tip_x,
            tip_y,
            radius * 0.14,
            sway,
            accent.lighten(if light { 0.18 } else { 0.48 }),
            0.95 * dim,
            0.18 * boost,
        );
    }

    // Rising embers.
    for i in 0..7 {
        let fi = i as f64;
        let p = (time * (0.32 + 0.03 * fi) + fi * 0.137) % 1.0;
        let lateral = (fi - 3.0) * radius * 0.18;
        let drift = (time * 2.2 + fi * 1.77).sin() * radius * 0.48 * p;
        let x = tx + lateral + drift;
        let y = (cy - radius * 1.10 - p * radius * 2.20).max(1.5);
        let alpha = (1.0 - p) * 0.78 * dim;
        if alpha > 0.02 {
            let color = accent.lighten(if light { 0.12 } else { 0.35 });
            cr.set_source_rgba(color.r, color.g, color.b, alpha);
            cr.arc(x, y, (1.5 - p * 0.9).max(0.4), 0.0, TAU);
            cr.fill().ok();
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn flame_tongue(
    cr: &cairo::Context,
    base_x: f64,
    base_y: f64,
    tip_x: f64,
    tip_y: f64,
    half_w: f64,
    sway: f64,
    color: Color,
    alpha: f64,
    spread: f64,
) {
    let height = (base_y - tip_y).max(1.0);
    let gradient = cairo::LinearGradient::new(base_x, base_y, tip_x, tip_y);
    gradient.add_color_stop_rgba(0.0, color.r, color.g, color.b, alpha);
    gradient.add_color_stop_rgba(0.50, color.r, color.g, color.b, alpha * 0.72);
    gradient.add_color_stop_rgba(1.0, color.r, color.g, color.b, 0.0);
    let _ = cr.set_source(&gradient);

    cr.new_path();
    cr.move_to(base_x - half_w * 0.8, base_y);
    cr.curve_to(
        base_x - half_w * (1.25 + spread),
        base_y - height * 0.35,
        base_x - half_w * 0.45 + sway * 0.35,
        base_y - height * 0.68,
        tip_x,
        tip_y,
    );
    cr.curve_to(
        base_x + half_w * 0.55 + sway * 0.40,
        base_y - height * 0.62,
        base_x + half_w * (1.10 + spread * 0.5),
        base_y - height * 0.30,
        base_x + half_w * 0.8,
        base_y,
    );
    cr.close_path();
    cr.fill().ok();
}

fn draw_medallion(cr: &cairo::Context, tx: f64, cy: f64, radius: f64, accent: Color, dim: f64) {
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

    // Inner ring.
    cr.set_line_width(0.9);
    set_color(cr, accent.lighten(0.05).with_alpha(0.45 * dim));
    cr.arc(tx, cy, radius * 0.70, 0.0, TAU);
    cr.stroke().ok();

    // Four-point arcane star.
    set_color(cr, accent.lighten(0.42).with_alpha(0.98 * dim));
    let top = (tx, cy - radius * 0.56);
    let right = (tx + radius * 0.42, cy);
    let bottom = (tx, cy + radius * 0.56);
    let left = (tx - radius * 0.42, cy);
    cr.new_path();
    cr.move_to(top.0, top.1);
    cr.curve_to(
        tx + radius * 0.10,
        cy - radius * 0.16,
        tx + radius * 0.16,
        cy - radius * 0.10,
        right.0,
        right.1,
    );
    cr.curve_to(
        tx + radius * 0.16,
        cy + radius * 0.10,
        tx + radius * 0.10,
        cy + radius * 0.16,
        bottom.0,
        bottom.1,
    );
    cr.curve_to(
        tx - radius * 0.10,
        cy + radius * 0.16,
        tx - radius * 0.16,
        cy + radius * 0.10,
        left.0,
        left.1,
    );
    cr.curve_to(
        tx - radius * 0.16,
        cy - radius * 0.10,
        tx - radius * 0.10,
        cy - radius * 0.16,
        top.0,
        top.1,
    );
    cr.close_path();
    cr.fill().ok();

    // Dark eye at the centre of the star, with a bright ember point.
    set_color(cr, accent.darken(0.90).with_alpha(0.95 * dim));
    cr.arc(tx, cy, radius * 0.13, 0.0, TAU);
    cr.fill().ok();
    set_color(cr, accent.lighten(0.70).with_alpha(0.95 * dim));
    cr.arc(tx, cy, radius * 0.05, 0.0, TAU);
    cr.fill().ok();
}
