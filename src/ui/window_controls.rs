use gtk4::prelude::*;
use gtk4::{accessible, Box as GtkBox, Button, HeaderBar, Image, Orientation};

/// Builds the GNOME/macOS-style circular window controls in the canonical
/// close, minimize, maximize order.
///
/// The glyphs are plain `GtkImage`s with per-symbol CSS classes
/// (`jg-window-glyph-close`, `-minimize`, `-maximize`), so size, colour, and
/// optical offsets are all controlled from the skin stylesheet.
pub fn controls<W: IsA<gtk4::Window> + Clone + 'static>(window: &W) -> GtkBox {
    let box_ = GtkBox::new(Orientation::Horizontal, 4);
    box_.add_css_class("jg-window-controls");
    box_.set_valign(gtk4::Align::Center);

    let close = control_button(
        "window-close-symbolic",
        "Close",
        "jg-window-control-close",
        "jg-window-glyph-close",
    );
    let minimize = control_button(
        "window-minimize-symbolic",
        "Minimize",
        "jg-window-control-minimize",
        "jg-window-glyph-minimize",
    );
    let maximize = control_button(
        "window-maximize-symbolic",
        "Maximize",
        "jg-window-control-maximize",
        "jg-window-glyph-maximize",
    );

    box_.append(&close);
    box_.append(&minimize);
    box_.append(&maximize);

    {
        let window = window.clone();
        close.connect_clicked(move |_| window.close());
    }
    {
        let window = window.clone();
        minimize.connect_clicked(move |_| window.minimize());
    }
    {
        let window = window.clone();
        maximize.connect_clicked(move |_| {
            if window.is_maximized() {
                window.unmaximize();
            } else {
                window.maximize();
            }
        });
    }
    set_maximize_state(&maximize, window.is_maximized());
    {
        let maximize = maximize.clone();
        window.connect_maximized_notify(move |window| {
            set_maximize_state(&maximize, window.is_maximized());
        });
    }

    box_
}

/// Replaces the built-in title buttons on a header bar with the custom
/// circular controls on the leading side.
pub fn attach<W: IsA<gtk4::Window> + Clone + 'static>(header: &HeaderBar, window: &W) {
    header.set_show_title_buttons(false);
    let box_ = controls(window);
    header.pack_start(&box_);
}

fn control_button(icon_name: &str, label: &str, class: &str, glyph_class: &str) -> Button {
    let button = Button::new();
    button.add_css_class("jg-window-control");
    button.add_css_class(class);
    button.set_tooltip_text(Some(label));
    button.update_property(&[accessible::Property::Label(label)]);

    let icon = Image::from_icon_name(icon_name);
    icon.add_css_class("jg-window-glyph");
    icon.add_css_class(glyph_class);
    button.set_child(Some(&icon));
    button
}

fn set_maximize_state(button: &Button, maximized: bool) {
    let (icon, label) = if maximized {
        ("window-restore-symbolic", "Restore")
    } else {
        ("window-maximize-symbolic", "Maximize")
    };
    if let Some(image) = button
        .child()
        .and_then(|child| child.downcast::<Image>().ok())
    {
        image.set_icon_name(Some(icon));
    }
    button.set_tooltip_text(Some(label));
    button.update_property(&[accessible::Property::Label(label)]);
}
