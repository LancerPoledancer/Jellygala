//! In-window track options menu.
//!
//! The menu is a layer inside the main window's overlay rather than a native
//! popover window, so it can never draw outside the app or land on another
//! workspace. The layer doubles as a scrim: clicking outside the panel closes
//! the menu. The panel itself floats at the pressed point, aligned to the near
//! corner and kept inside the layer's bounds.

use gtk4::prelude::*;
use gtk4::{Align, Box as GtkBox, GestureClick, Orientation};

/// The menu layer, shared through [`UiContext`](crate::ui::nav::UiContext).
#[derive(Clone)]
pub struct TrackMenu {
    root: GtkBox,
    panel: GtkBox,
}

/// Weak handle for menu handlers stored inside the menu itself, so the
/// content does not keep the layer alive in a reference cycle.
#[derive(Clone)]
pub struct WeakTrackMenu {
    root: glib::WeakRef<GtkBox>,
    panel: glib::WeakRef<GtkBox>,
}

impl WeakTrackMenu {
    pub fn upgrade(&self) -> Option<TrackMenu> {
        Some(TrackMenu {
            root: self.root.upgrade()?,
            panel: self.panel.upgrade()?,
        })
    }
}

impl TrackMenu {
    pub fn new() -> Self {
        let root = GtkBox::new(Orientation::Vertical, 0);
        root.add_css_class("jg-menu-layer");
        root.set_hexpand(true);
        root.set_vexpand(true);
        // Focusable so Escape reaches the key controller below.
        root.set_focusable(true);
        root.set_visible(false);

        let panel = GtkBox::new(Orientation::Vertical, 0);
        panel.add_css_class("jg-menu");
        panel.set_halign(Align::Start);
        panel.set_valign(Align::Start);
        root.append(&panel);

        // A click on the area outside the panel closes the menu.
        {
            let root_weak = root.downgrade();
            let panel_weak = panel.downgrade();
            let gesture = GestureClick::new();
            // Any button dismisses, not just the primary one.
            gesture.set_button(0);
            gesture.connect_pressed(move |_, _, x, y| {
                let (Some(root), Some(panel)) = (root_weak.upgrade(), panel_weak.upgrade()) else {
                    return;
                };
                let bounds = panel.allocation();
                let inside = x >= f64::from(bounds.x())
                    && x < f64::from(bounds.x() + bounds.width())
                    && y >= f64::from(bounds.y())
                    && y < f64::from(bounds.y() + bounds.height());
                if !inside {
                    root.set_visible(false);
                }
            });
            root.add_controller(gesture);
        }

        // Escape closes the menu while focus is inside it.
        {
            let root_weak = root.downgrade();
            let keys = gtk4::EventControllerKey::new();
            keys.connect_key_pressed(move |_, key, _, _| {
                if key == gtk4::gdk::Key::Escape {
                    if let Some(root) = root_weak.upgrade() {
                        root.set_visible(false);
                    }
                    glib::Propagation::Stop
                } else {
                    glib::Propagation::Proceed
                }
            });
            root.add_controller(keys);
        }

        Self { root, panel }
    }

    /// The layer to add to the window overlay.
    pub fn root(&self) -> &GtkBox {
        &self.root
    }

    pub fn downgrade(&self) -> WeakTrackMenu {
        let root = glib::WeakRef::new();
        root.set(Some(&self.root));
        let panel = glib::WeakRef::new();
        panel.set(Some(&self.panel));
        WeakTrackMenu { root, panel }
    }

    pub fn close(&self) {
        self.root.set_visible(false);
    }

    /// Closes the menu only while it shows `content`, and unparents the
    /// content so a torn-down track list does not keep its menu alive.
    pub fn release(&self, content: &gtk4::Widget) {
        if let Some(child) = self.panel.first_child() {
            if child == *content {
                self.root.set_visible(false);
                self.panel.remove(&child);
            }
        }
    }

    /// Shows `content` at `(x, y)`, a point in `anchor`'s coordinates.
    ///
    /// The panel hangs below the point, right-aligned when the point is on the
    /// right half of the app and left-aligned otherwise, and is clamped so it
    /// always stays inside the window.
    pub fn open(
        &self,
        anchor: &impl IsA<gtk4::Widget>,
        x: f64,
        y: f64,
        content: &impl IsA<gtk4::Widget>,
    ) {
        while let Some(child) = self.panel.first_child() {
            self.panel.remove(&child);
        }
        self.panel.append(content);

        // The layer may not have been allocated yet on its first open; the
        // overlay it fills shares its origin and always has the real size.
        let Some(overlay) = self.root.parent() else {
            return;
        };
        let Some(bounds) = anchor.upcast_ref().compute_bounds(&overlay) else {
            return;
        };
        let point_x = f64::from(bounds.x()) + x;
        let point_y = f64::from(bounds.y()) + y;
        let layer_width = f64::from(overlay.width());
        let layer_height = f64::from(overlay.height());
        // Margins left by a previous open would inflate the measurement.
        self.panel.set_margin_start(0);
        self.panel.set_margin_top(0);
        let (_, menu_width, _, _) = self.panel.measure(Orientation::Horizontal, -1);
        let (_, menu_height, _, _) = self.panel.measure(Orientation::Vertical, -1);
        let menu_width = f64::from(menu_width).max(1.0);
        let menu_height = f64::from(menu_height).max(1.0);
        let margin = 8.0;

        let preferred = if point_x > layer_width / 2.0 {
            point_x - menu_width
        } else {
            point_x
        };
        let max_x = (layer_width - menu_width - margin).max(margin);
        let left = preferred.clamp(margin, max_x);

        let top = if point_y + menu_height <= layer_height - margin {
            point_y
        } else {
            (point_y - menu_height).max(margin)
        };

        self.panel.set_margin_start(left as i32);
        self.panel.set_margin_top(top as i32);
        self.root.set_visible(true);
        self.root.grab_focus();
    }
}

impl Default for TrackMenu {
    fn default() -> Self {
        Self::new()
    }
}
