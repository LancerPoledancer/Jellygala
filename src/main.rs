mod assets;
mod playback_controller;
mod skin;
#[cfg(test)]
mod tests;
mod ui;

// The server clients, queue, cache, downloads and settings live in the shared
// core crate; they stay reachable under their old paths for the UI code.
pub use jellygala_core::{audio_cache, config, downloads, jellyfin, lidarr, queue};
pub use jellygala_gst::player;

use std::rc::Rc;

use gtk4::prelude::*;
use gtk4::{
    Align, Application, ApplicationWindow, Box as GtkBox, Button, HeaderBar, Label, Orientation,
    Overlay,
};

use crate::config::Session;
use crate::player::Player;
use crate::skin::SkinManager;
use crate::ui::background::Background;
use crate::ui::Notice;
use crate::ui::{browse, login};

struct Shell {
    window: glib::WeakRef<ApplicationWindow>,
    page: GtkBox,
    player: Rc<Player>,
    manager: Rc<SkinManager>,
    notice: Notice,
}

impl Shell {
    fn set_page(&self, widget: &impl IsA<gtk4::Widget>) {
        while let Some(child) = self.page.first_child() {
            self.page.remove(&child);
        }
        self.page.append(widget);
    }

    fn show_login(self: &Rc<Self>, message: Option<String>) {
        let Some(window) = self.window.upgrade() else {
            return;
        };
        let header = HeaderBar::new();
        header.add_css_class("jg-header");
        crate::ui::window_controls::attach(&header, &window);
        let title = Label::new(Some("Jellygala"));
        title.add_css_class("jg-header-title");
        header.set_title_widget(Some(&title));
        window.set_titlebar(Some(&header));
        let weak = Rc::downgrade(self);
        let page = login::build(message, &self.manager, move |session| {
            if let Some(shell) = weak.upgrade() {
                shell.show_browse(session);
            }
        });
        self.set_page(&page);
    }

    fn show_browse(self: &Rc<Self>, session: Session) {
        let Some(window) = self.window.upgrade() else {
            return;
        };
        let weak = Rc::downgrade(self);
        let player = self.player.clone();
        let on_logout: Rc<dyn Fn()> = Rc::new(move || {
            player.stop();
            config::clear_session();
            if let Some(shell) = weak.upgrade() {
                shell.show_login(Some(
                    "The archive is sealed. Present your credentials again.".to_string(),
                ));
            }
        });
        let root = browse::build(
            &window,
            session,
            self.player.clone(),
            &self.manager,
            self.notice.clone(),
            on_logout,
        );
        self.set_page(&root);
    }
}

fn error_window(window: &ApplicationWindow, message: &str) {
    let label = Label::builder()
        .label(message)
        .wrap(true)
        .halign(Align::Center)
        .valign(Align::Center)
        .margin_top(24)
        .margin_bottom(24)
        .margin_start(24)
        .margin_end(24)
        .build();
    label.add_css_class("jg-empty");
    window.set_child(Some(&label));
}

fn build_banner() -> (GtkBox, Label) {
    let banner = GtkBox::new(Orientation::Horizontal, 8);
    banner.add_css_class("jg-banner");
    banner.add_css_class("jg-banner-error");
    banner.set_visible(false);

    let text = Label::builder()
        .label("")
        .xalign(0.0)
        .hexpand(true)
        .wrap(true)
        .build();
    text.add_css_class("jg-banner-text");

    let close = Button::builder()
        .icon_name("window-close-symbolic")
        .tooltip_text("Dismiss")
        .build();
    close.add_css_class("jg-icon-btn");
    {
        let banner = banner.clone();
        close.connect_clicked(move |_| banner.set_visible(false));
    }

    banner.append(&text);
    banner.append(&close);
    (banner, text)
}

fn activate(app: &Application) {
    let window = ApplicationWindow::builder()
        .application(app)
        .title("Jellygala")
        .default_width(1240)
        .default_height(780)
        .build();
    window.add_css_class("jg-window");

    let player = match Player::new() {
        Ok(player) => Rc::new(player),
        Err(err) => {
            error_window(
                &window,
                &format!("Could not initialize audio playback: {err:#}"),
            );
            window.present();
            return;
        }
    };
    let settings = config::load_settings();
    player.set_volume(settings.volume);
    // Re-select the saved output device; it falls back silently when the
    // device is gone.
    player.restore_audio_device(&settings.audio_device);

    let builtin_root = match assets::prepare() {
        Ok(root) => root,
        Err(err) => {
            error_window(&window, &format!("Could not stage the interface: {err:#}"));
            window.present();
            return;
        }
    };
    let manager = match SkinManager::new(&window, builtin_root) {
        Ok(manager) => manager,
        Err(err) => {
            error_window(&window, &format!("Could not load the skins: {err:#}"));
            window.present();
            return;
        }
    };

    let background = Rc::new(Background::new());
    background.set_style(manager.state().background);
    {
        let background = background.clone();
        manager.add_listener(move |state| background.set_style(state.background));
    }

    let (banner, banner_text) = build_banner();
    let notice: Notice = {
        let banner = banner.clone();
        Rc::new(move |message| match message {
            Some(message) => {
                banner_text.set_label(message);
                banner.set_visible(true);
            }
            None => banner.set_visible(false),
        })
    };
    {
        let notice = notice.clone();
        manager.set_on_notice(move |message| notice(message));
    }

    let page = GtkBox::new(Orientation::Vertical, 0);
    page.set_hexpand(true);
    page.set_vexpand(true);

    let column = GtkBox::new(Orientation::Vertical, 0);
    column.set_hexpand(true);
    column.set_vexpand(true);
    column.add_css_class("jg-app");
    column.append(&banner);
    column.append(&page);

    let overlay = Overlay::new();
    overlay.set_hexpand(true);
    overlay.set_vexpand(true);
    overlay.set_child(Some(&background.widget));
    overlay.add_overlay(&column);
    window.set_child(Some(&overlay));

    let shell_window = glib::WeakRef::new();
    shell_window.set(Some(&window));
    let shell = Rc::new(Shell {
        window: shell_window,
        page: page.clone(),
        player: player.clone(),
        manager: manager.clone(),
        notice,
    });
    {
        // The window owns the Shell for its entire lifetime. Shell only keeps a
        // weak reference back to the window, so this does not form a cycle.
        let shell = shell.clone();
        window.connect_close_request(move |_| {
            let _ = &shell;
            glib::Propagation::Proceed
        });
    }

    if let Some(session) = config::load_session() {
        shell.show_browse(session);
    } else {
        shell.show_login(None);
    }

    window.present();
}

fn main() {
    if let Err(err) = gstreamer::init() {
        eprintln!("warning: GStreamer initialization failed: {err}");
    }

    // The core crate runs downloads on the app's async runtime and delivers
    // their completions on the GTK main thread.
    downloads::Downloads::shared().set_spawner(Rc::new(|transfer, done| {
        ui::spawn_task(transfer, move |result| done(result));
    }));

    let app = Application::builder()
        .application_id("dev.grayson.Jellygala")
        .build();
    app.connect_activate(activate);
    app.run();
}
