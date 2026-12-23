//! The record's center label.
//!
//! The album art and the label's painted edge are composited by the renderer:
//! the rotation is a transform on the node tree, so spinning the record costs
//! no cairo resampling per frame. The static edge and spindle are rasterized
//! once per size/colour into a texture and blitted afterwards.

use std::cell::{Cell, RefCell};
use std::f64::consts::TAU;

use gtk4::prelude::*;
use gtk4::subclass::prelude::*;
use gtk4::{cairo, gdk, glib, graphene, gsk, Snapshot};

use crate::ui::prefers_light;

/// Padding kept around the label circle inside its own canvas.
const LABEL_PAD: f64 = 6.0;

/// Describes everything the painted label edge depends on.
#[derive(Clone, PartialEq)]
struct DecorKey {
    width: i32,
    height: i32,
    light: bool,
    has_art: bool,
    accent: [u64; 4],
}

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct RecordLabel {
        pub angle: Cell<f64>,
        pub art: RefCell<Option<gdk::Texture>>,
        pub(super) decor: RefCell<Option<(DecorKey, gdk::Texture)>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for RecordLabel {
        const NAME: &'static str = "JgRecordLabel";
        type Type = super::RecordLabel;
        type ParentType = gtk4::Widget;
    }

    impl ObjectImpl for RecordLabel {}

    impl WidgetImpl for RecordLabel {
        fn measure(&self, _orientation: gtk4::Orientation, _for_size: i32) -> (i32, i32, i32, i32) {
            // The parent sizes the label explicitly.
            (0, 0, -1, -1)
        }

        fn snapshot(&self, snapshot: &Snapshot) {
            let widget = self.obj();
            let width = widget.width();
            let height = widget.height();
            let size = width.min(height) as f64;
            if size < 2.0 {
                return;
            }
            let center = graphene::Point::new(width as f32 / 2.0, height as f32 / 2.0);
            let radius = size / 2.0 - LABEL_PAD;
            let art = self.art.borrow();
            snapshot.save();
            snapshot.translate(&center);
            // The turntable state is in radians; GSK's rotate takes degrees.
            snapshot.rotate(self.angle.get().to_degrees() as f32);
            snapshot.translate(&graphene::Point::new(-center.x(), -center.y()));
            if let Some(texture) = art.as_ref() {
                let diameter = (radius * 2.0) as f32;
                let bounds = graphene::Rect::new(
                    center.x() - radius as f32,
                    center.y() - radius as f32,
                    diameter,
                    diameter,
                );
                let corner = graphene::Size::new(radius as f32, radius as f32);
                snapshot.push_rounded_clip(&gsk::RoundedRect::new(
                    bounds, corner, corner, corner, corner,
                ));
                let art_w = texture.width() as f32;
                let art_h = texture.height() as f32;
                if art_w > 0.0 && art_h > 0.0 {
                    let scale = diameter / art_w.min(art_h);
                    snapshot.translate(&graphene::Point::new(
                        center.x() - art_w * scale / 2.0,
                        center.y() - art_h * scale / 2.0,
                    ));
                    snapshot.scale(scale, scale);
                    snapshot.append_texture(texture, &graphene::Rect::new(0.0, 0.0, art_w, art_h));
                }
                snapshot.pop();
            }
            snapshot.restore();
            drop(art);

            let has_art = self.art.borrow().is_some();
            let accent = widget.color();
            let light = prefers_light(widget.upcast_ref());
            let key = DecorKey {
                width,
                height,
                light,
                has_art,
                accent: [
                    u64::from(accent.red().to_bits()),
                    u64::from(accent.green().to_bits()),
                    u64::from(accent.blue().to_bits()),
                    u64::from(accent.alpha().to_bits()),
                ],
            };
            let mut decor = self.decor.borrow_mut();
            let valid = decor.as_ref().is_some_and(|(cached, _)| *cached == key);
            if !valid {
                if let Some(texture) = paint_decor(size, accent, light, has_art) {
                    *decor = Some((key, texture));
                }
            }
            if let Some((_, texture)) = decor.as_ref() {
                snapshot.append_texture(
                    texture,
                    &graphene::Rect::new(0.0, 0.0, width as f32, height as f32),
                );
            }
        }
    }
}

glib::wrapper! {
    /// Rotating record label: art clipped to the circle with the painted edge
    /// on top.
    pub struct RecordLabel(ObjectSubclass<imp::RecordLabel>) @extends gtk4::Widget;
}

impl Default for RecordLabel {
    fn default() -> Self {
        Self::new()
    }
}

impl RecordLabel {
    pub fn new() -> Self {
        glib::Object::new()
    }

    /// Sets the rotation; a changed angle only queues a redraw, the renderer
    /// applies the transform.
    pub fn set_angle(&self, angle: f64) {
        let imp = self.imp();
        if (imp.angle.get() - angle).abs() < 1e-4 {
            return;
        }
        imp.angle.set(angle);
        self.queue_draw();
    }

    pub fn set_art(&self, art: Option<gdk::Texture>) {
        let imp = self.imp();
        let changed = match (&*imp.art.borrow(), &art) {
            (Some(current), Some(next)) => current != next,
            (None, None) => false,
            _ => true,
        };
        if !changed {
            return;
        }
        *imp.art.borrow_mut() = art;
        // The fallback face of the edge depends on whether art is present.
        *imp.decor.borrow_mut() = None;
        self.queue_draw();
    }
}

/// Rasterizes the label edge into a texture. Returns `None` only when cairo
/// cannot allocate the surface.
fn paint_decor(size: f64, accent: gdk::RGBA, light: bool, has_art: bool) -> Option<gdk::Texture> {
    let side = size as i32;
    let mut surface = cairo::ImageSurface::create(cairo::Format::ARgb32, side, side).ok()?;
    {
        let cr = cairo::Context::new(&surface).ok()?;
        cr.set_operator(cairo::Operator::Source);
        cr.set_source_rgba(0.0, 0.0, 0.0, 0.0);
        cr.paint().ok();
        cr.set_operator(cairo::Operator::Over);
        cr.set_line_join(cairo::LineJoin::Round);
        cr.set_line_cap(cairo::LineCap::Round);
        paint(&cr, size, accent, light, has_art);
    }
    let width = surface.width();
    let height = surface.height();
    let stride = surface.stride() as usize;
    let data = surface.data().ok()?;
    let bytes = glib::Bytes::from(&data[..stride * height as usize]);
    // Cairo's ARGB32 is premultiplied native-endian BGRA on Linux.
    Some(
        gdk::MemoryTexture::new(
            width,
            height,
            gdk::MemoryFormat::B8g8r8a8Premultiplied,
            &bytes,
            stride,
        )
        .upcast(),
    )
}

fn paint(cr: &cairo::Context, size: f64, accent: gdk::RGBA, light: bool, has_art: bool) {
    let cx = size / 2.0;
    let cy = size / 2.0;
    let label_r = cx - LABEL_PAD;
    if label_r <= 0.0 {
        return;
    }
    let (ar, ag, ab, aa) = (
        accent.red() as f64,
        accent.green() as f64,
        accent.blue() as f64,
        accent.alpha() as f64,
    );
    let solid = |alpha: f64| cr.set_source_rgba(ar, ag, ab, aa * alpha);
    let blend = |other: (f64, f64, f64), t: f64| {
        (
            ar + (other.0 - ar) * t,
            ag + (other.1 - ag) * t,
            ab + (other.2 - ab) * t,
        )
    };

    if !has_art {
        // Plain label: a warm disc with engraved rings and a diamond mark.
        let label_gradient = cairo::RadialGradient::new(
            cx - label_r * 0.3,
            cy - label_r * 0.3,
            1.0,
            cx,
            cy,
            label_r,
        );
        let center = if light {
            blend((1.0, 1.0, 1.0), 0.55)
        } else {
            blend((0.08, 0.07, 0.06), 0.45)
        };
        let edge = blend((0.05, 0.04, 0.04), 0.35);
        label_gradient.add_color_stop_rgba(0.0, center.0, center.1, center.2, 1.0);
        label_gradient.add_color_stop_rgba(1.0, edge.0, edge.1, edge.2, 1.0);
        cr.arc(cx, cy, label_r, 0.0, TAU);
        let _ = cr.set_source(&label_gradient);
        cr.fill().ok();
        cr.save().ok();
        cr.translate(cx, cy);
        solid(if light { 0.5 } else { 0.65 });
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

    // Edge and spindle.
    solid(0.55);
    cr.set_line_width(1.2);
    cr.arc(cx, cy, label_r, 0.0, TAU);
    cr.stroke().ok();
    cr.set_source_rgba(0.0, 0.0, 0.0, 0.55);
    cr.arc(cx, cy, 5.0, 0.0, TAU);
    cr.fill().ok();
    let spindle = cairo::RadialGradient::new(cx - 1.2, cy - 1.2, 0.2, cx, cy, 4.2);
    spindle.add_color_stop_rgba(0.0, 0.96, 0.93, 0.86, 1.0);
    spindle.add_color_stop_rgba(1.0, ar * 0.7, ag * 0.7, ab * 0.7, 1.0);
    cr.arc(cx, cy, 4.2, 0.0, TAU);
    let _ = cr.set_source(&spindle);
    cr.fill().ok();
}
