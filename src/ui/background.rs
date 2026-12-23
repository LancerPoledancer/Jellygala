//! Cairo-drawn window background.
//!
//! Skins choose a renderer through their manifest:
//!   * `sunburst` - ink ground, brass rays, séance rings, film grain
//!   * `liquid`   - slow drifting colour blobs
//!   * `none`     - flat base colour
//!
//! Animation is disabled when GTK animations are off.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use gtk4::prelude::*;
use gtk4::{cairo, glib};

use crate::skin::{BackgroundKind, BackgroundStyle};

pub struct Background {
    pub widget: gtk4::DrawingArea,
    style: Rc<RefCell<BackgroundStyle>>,
    phase: Rc<Cell<f64>>,
    generation: Rc<Cell<u64>>,
}

impl Background {
    pub fn new() -> Self {
        let widget = gtk4::DrawingArea::new();
        widget.set_can_target(false);
        widget.set_hexpand(true);
        widget.set_vexpand(true);

        let style = Rc::new(RefCell::new(BackgroundStyle {
            kind: BackgroundKind::None,
            base: crate::skin::Rgb {
                r: 0.04,
                g: 0.06,
                b: 0.07,
            },
            line: crate::skin::Rgb {
                r: 0.79,
                g: 0.64,
                b: 0.36,
            },
            glow: crate::skin::Rgb {
                r: 0.85,
                g: 0.54,
                b: 0.31,
            },
            ring: crate::skin::Rgb {
                r: 0.21,
                g: 0.35,
                b: 0.35,
            },
            dark: true,
        }));
        let grain: Rc<RefCell<Option<cairo::ImageSurface>>> = Rc::new(RefCell::new(None));
        let phase = Rc::new(Cell::new(0.0));
        // Static backgrounds are painted once per size/style into a surface
        // and blitted afterwards; only the liquid renderer redraws live.
        let cache: Rc<RefCell<Option<((i32, i32, u64), cairo::ImageSurface)>>> =
            Rc::new(RefCell::new(None));
        let generation = Rc::new(Cell::new(0u64));

        {
            let style = style.clone();
            let grain = grain.clone();
            let phase = phase.clone();
            let cache = cache.clone();
            let generation = generation.clone();
            widget.set_draw_func(move |_area, cr, width, height| {
                let style = *style.borrow();
                if width <= 0 || height <= 0 {
                    return;
                }
                let mut grain = grain.borrow_mut();
                if style.kind != BackgroundKind::Liquid {
                    let key = (width, height, generation.get());
                    let mut cache = cache.borrow_mut();
                    if cache.as_ref().map(|(cached, _)| *cached) != Some(key) {
                        let surface =
                            cairo::ImageSurface::create(cairo::Format::ARgb32, width, height).ok();
                        if let Some(surface) = surface {
                            if let Ok(ctx) = cairo::Context::new(&surface) {
                                draw(
                                    &ctx,
                                    f64::from(width),
                                    f64::from(height),
                                    &style,
                                    0.0,
                                    &mut grain,
                                );
                            }
                            *cache = Some((key, surface));
                        }
                    }
                    if let Some((_, surface)) = cache.as_ref() {
                        cr.set_source_surface(surface, 0.0, 0.0).ok();
                        cr.paint().ok();
                        return;
                    }
                }
                draw(
                    cr,
                    f64::from(width),
                    f64::from(height),
                    &style,
                    phase.get(),
                    &mut grain,
                );
            });
        }

        // Only the liquid renderer animates; the timer is nearly free otherwise.
        {
            let widget_for_tick = widget.clone();
            let phase = phase.clone();
            let style = style.clone();
            glib::timeout_add_local(Duration::from_millis(100), move || {
                if style.borrow().kind != BackgroundKind::Liquid {
                    return glib::ControlFlow::Continue;
                }
                let animations = gtk4::Settings::default()
                    .map(|settings| settings.is_gtk_enable_animations())
                    .unwrap_or(true);
                if animations {
                    phase.set((phase.get() + 0.012) % (std::f64::consts::TAU * 100.0));
                    widget_for_tick.queue_draw();
                }
                glib::ControlFlow::Continue
            });
        }

        Self {
            widget,
            style,
            phase,
            generation,
        }
    }

    pub fn set_style(&self, style: BackgroundStyle) {
        let changed_kind = self.style.borrow().kind != style.kind;
        *self.style.borrow_mut() = style;
        if changed_kind {
            self.phase.set(0.0);
        }
        self.generation.set(self.generation.get() + 1);
        self.widget.queue_draw();
    }
}

fn draw(
    cr: &cairo::Context,
    width: f64,
    height: f64,
    style: &BackgroundStyle,
    phase: f64,
    grain: &mut Option<cairo::ImageSurface>,
) {
    fill(cr, width, height, style.base, 1.0);

    match style.kind {
        BackgroundKind::None => {}
        BackgroundKind::Sunburst => {
            sunburst(cr, width, height, style);
            if grain.is_none() {
                *grain = Some(grain_surface());
            }
            if let Some(surface) = grain {
                let pattern = cairo::SurfacePattern::create(surface);
                pattern.set_extend(cairo::Extend::Repeat);
                let _ = cr.set_source(&pattern);
                cr.paint().ok();
            }
            vignette(cr, width, height, style.dark, 0.55);
        }
        BackgroundKind::Liquid => {
            liquid(cr, width, height, style, phase);
            vignette(cr, width, height, style.dark, 0.35);
        }
    }
}

fn fill(cr: &cairo::Context, width: f64, height: f64, color: crate::skin::Rgb, alpha: f64) {
    cr.set_source_rgba(color.r, color.g, color.b, alpha);
    cr.rectangle(0.0, 0.0, width, height);
    cr.fill().ok();
}

fn sunburst(cr: &cairo::Context, width: f64, height: f64, style: &BackgroundStyle) {
    let cx = width / 2.0;
    let cy = -height * 0.08;
    let max = width.max(height) * 1.9;

    // Warm haze behind the rays.
    let glow = cairo::RadialGradient::new(cx, cy, 0.0, cx, cy, height * 1.15);
    glow.add_color_stop_rgba(0.0, style.glow.r, style.glow.g, style.glow.b, 0.20);
    glow.add_color_stop_rgba(0.45, style.glow.r, style.glow.g, style.glow.b, 0.05);
    glow.add_color_stop_rgba(1.0, style.glow.r, style.glow.g, style.glow.b, 0.0);
    let _ = cr.set_source(&glow);
    cr.rectangle(0.0, 0.0, width, height);
    cr.fill().ok();

    // Rays.
    cr.set_line_width(1.0);
    let rays = 96;
    for index in 0..rays {
        let angle = std::f64::consts::PI * (index as f64 + 0.5) / rays as f64;
        let alpha = if index % 2 == 0 { 0.055 } else { 0.027 };
        cr.set_source_rgba(style.line.r, style.line.g, style.line.b, alpha);
        cr.move_to(cx, cy);
        cr.line_to(cx + (angle.cos()) * max, cy + (angle.sin()) * max);
        cr.stroke().ok();
    }

    // Séance rings around the centre of the window.
    let ring_cx = width / 2.0;
    let ring_cy = height * 0.48;
    for (radius, alpha) in [
        (height * 0.30, 0.05),
        (height * 0.40, 0.04),
        (height * 0.52, 0.03),
        (height * 0.66, 0.02),
    ] {
        cr.set_source_rgba(style.ring.r, style.ring.g, style.ring.b, alpha);
        cr.set_line_width(1.0);
        cr.arc(ring_cx, ring_cy, radius, 0.0, std::f64::consts::TAU);
        cr.stroke().ok();
    }

    // Keyhole watermark.
    let key_r = height * 0.055;
    cr.set_source_rgba(style.line.r, style.line.g, style.line.b, 0.035);
    cr.arc(
        ring_cx,
        ring_cy - key_r * 0.6,
        key_r,
        0.0,
        std::f64::consts::TAU,
    );
    cr.fill().ok();
    cr.new_path();
    cr.move_to(ring_cx - key_r * 0.55, ring_cy - key_r * 0.15);
    cr.line_to(ring_cx + key_r * 0.55, ring_cy - key_r * 0.15);
    cr.line_to(ring_cx + key_r * 0.95, ring_cy + key_r * 1.9);
    cr.line_to(ring_cx - key_r * 0.95, ring_cy + key_r * 1.9);
    cr.close_path();
    cr.fill().ok();
}

fn liquid(cr: &cairo::Context, width: f64, height: f64, style: &BackgroundStyle, phase: f64) {
    let blobs = [
        (style.glow, 0.46, 1.0, 0.0, 0.26),
        (style.ring, 1.7, 0.7, 2.1, 0.20),
        (style.line, 2.9, 0.9, 4.2, 0.16),
        (style.glow, 4.4, 0.55, 1.1, 0.12),
    ];

    let max = width.max(height);
    for (index, (color, speed, scale, offset, alpha)) in blobs.iter().enumerate() {
        let angle = phase * speed + offset;
        let radius = max * (0.32 + 0.06 * index as f64);
        let cx = width * (0.5 + 0.26 * angle.cos() * scale);
        let cy = height * (0.5 + 0.24 * angle.sin() * scale);
        let gradient = cairo::RadialGradient::new(cx, cy, 0.0, cx, cy, radius);
        gradient.add_color_stop_rgba(0.0, color.r, color.g, color.b, *alpha);
        gradient.add_color_stop_rgba(0.55, color.r, color.g, color.b, alpha * 0.45);
        gradient.add_color_stop_rgba(1.0, color.r, color.g, color.b, 0.0);
        let _ = cr.set_source(&gradient);
        cr.rectangle(0.0, 0.0, width, height);
        cr.fill().ok();
    }
}

fn vignette(cr: &cairo::Context, width: f64, height: f64, dark: bool, strength: f64) {
    let (r, g, b) = if dark {
        (0.0, 0.0, 0.0)
    } else {
        (0.32, 0.24, 0.10)
    };
    let gradient = cairo::RadialGradient::new(
        width / 2.0,
        height / 2.0,
        width.min(height) * 0.28,
        width / 2.0,
        height / 2.0,
        width.max(height) * 0.78,
    );
    gradient.add_color_stop_rgba(0.0, r, g, b, 0.0);
    gradient.add_color_stop_rgba(1.0, r, g, b, strength);
    let _ = cr.set_source(&gradient);
    cr.rectangle(0.0, 0.0, width, height);
    cr.fill().ok();
}

/// A deterministic film-grain tile, generated once and repeated.
fn grain_surface() -> cairo::ImageSurface {
    const SIZE: i32 = 96;
    let surface = cairo::ImageSurface::create(cairo::Format::ARgb32, SIZE, SIZE)
        .expect("create grain surface");
    let cr = cairo::Context::new(&surface).expect("grain context");
    cr.set_source_rgba(0.0, 0.0, 0.0, 0.0);
    cr.paint().ok();

    let mut state: u64 = 0x5eed_1234_abcd_9876;
    let mut next = || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };

    for _ in 0..SIZE * SIZE / 2 {
        let x = (next() % SIZE as u64) as f64;
        let y = (next() % SIZE as u64) as f64;
        let alpha = (next() % 22) as f64 / 1000.0;
        let light = next() % 2 == 0;
        let value = if light { 1.0 } else { 0.0 };
        cr.set_source_rgba(value, value, value, alpha);
        cr.rectangle(x, y, 1.0, 1.0);
        cr.fill().ok();
    }
    surface
}
