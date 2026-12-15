mod config;
mod jellyfin;
mod player;
#[cfg(test)]
mod tests;
mod ui;

use std::rc::Rc;

use gtk::prelude::*;
use gtk::{Application, ApplicationWindow};

use crate::config::Session;
use crate::player::Player;
use crate::ui::{browse, login};

fn show_login(window: &ApplicationWindow, message: Option<String>, player: Rc<Player>) {
    window.set_titlebar(None::<&gtk::Widget>);
    let window_for_browse = window.clone();
    let player_for_browse = player.clone();
    let page = login::build(message, move |session| {
        show_browse(&window_for_browse, session, player_for_browse.clone());
    });
    window.set_child(Some(&page));
}

fn show_browse(window: &ApplicationWindow, session: Session, player: Rc<Player>) {
    let window_for_logout = window.clone();
    let player_for_logout = player.clone();
    let on_logout: Rc<dyn Fn()> = Rc::new(move || {
        player_for_logout.stop();
        config::clear_session();
        show_login(
            &window_for_logout,
            Some("Please log in again.".to_string()),
            player_for_logout.clone(),
        );
    });
    let root = browse::build(window, session, player, on_logout);
    window.set_child(Some(&root));
}

fn activate(app: &Application) {
    let window = ApplicationWindow::builder()
        .application(app)
        .title("Jellygala")
        .default_width(1100)
        .default_height(700)
        .build();

    let player = match Player::new() {
        Ok(player) => Rc::new(player),
        Err(err) => {
            let label = gtk::Label::builder()
                .label(format!("Could not initialize audio playback: {err:#}"))
                .wrap(true)
                .margin_top(24)
                .margin_bottom(24)
                .margin_start(24)
                .margin_end(24)
                .build();
            window.set_child(Some(&label));
            window.present();
            return;
        }
    };

    if let Some(session) = config::load_session() {
        show_browse(&window, session, player);
    } else {
        show_login(&window, None, player);
    }

    window.present();
}

fn main() {
    if let Err(err) = gstreamer::init() {
        eprintln!("warning: GStreamer initialization failed: {err}");
    }

    let app = Application::builder()
        .application_id("dev.grayson.Jellygala")
        .build();
    app.connect_activate(activate);
    app.run();
}
