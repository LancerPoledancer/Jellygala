use std::cell::Cell;
use std::rc::Rc;

use gtk4::prelude::*;
use gtk4::{Align, Box as GtkBox, Button, Entry, Image, Label, Orientation, PasswordEntry, Spinner};

use crate::config::Session;
use crate::jellyfin::auth;
use crate::skin::SkinManager;
use crate::ui::spawn_task;

/// Builds the login screen: an invitation card on top of the active skin's
/// background. Calls `on_success` on the main thread once authenticated.
pub fn build<F>(message: Option<String>, manager: &Rc<SkinManager>, on_success: F) -> GtkBox
where
    F: Fn(Session) + 'static,
{
    let root = GtkBox::new(Orientation::Vertical, 0);
    root.add_css_class("jg-login");
    root.set_halign(Align::Center);
    root.set_valign(Align::Center);
    root.set_hexpand(true);
    root.set_vexpand(true);

    let card = GtkBox::new(Orientation::Vertical, 12);
    card.add_css_class("jg-card");
    card.set_width_request(380);
    card.set_halign(Align::Center);
    card.set_valign(Align::Center);

    let state = manager.state();
    let sigil = Image::new();
    sigil.add_css_class("jg-login-sigil");
    sigil.set_halign(Align::Center);
    let sigil_path = if state.theme.is_dark() {
        state.skin.dir.join("ui/sigil.png")
    } else {
        state.skin.dir.join("ui/sigil-light.png")
    };
    if sigil_path.is_file() {
        sigil.set_from_file(Some(&sigil_path));
    } else {
        sigil.set_visible(false);
    }

    let heading = Label::new(Some("Jellygala"));
    heading.add_css_class("jg-login-title");
    heading.set_halign(Align::Center);

    let subtitle = Label::new(Some("A PRIVATE LISTENING ARCHIVE"));
    subtitle.add_css_class("jg-login-sub");
    subtitle.set_halign(Align::Center);

    let invite = Label::builder()
        .label("Present your credentials to be admitted.")
        .wrap(true)
        .justify(gtk4::Justification::Center)
        .halign(Align::Center)
        .build();
    invite.add_css_class("jg-dim");

    let server_entry = Entry::builder()
        .placeholder_text("http://localhost:8096")
        .build();
    server_entry.add_css_class("jg-field");
    let username_entry = Entry::builder().placeholder_text("Username").build();
    username_entry.add_css_class("jg-field");
    let password_entry = PasswordEntry::builder()
        .placeholder_text("Password")
        .show_peek_icon(true)
        .build();
    password_entry.add_css_class("jg-field");

    let login_button = Button::with_label("Enter the archive");
    login_button.add_css_class("jg-btn");
    login_button.add_css_class("jg-btn-primary");
    login_button.set_hexpand(true);

    let spinner = Spinner::new();
    spinner.set_visible(false);
    spinner.set_halign(Align::Center);

    let status_label = Label::builder()
        .label("")
        .wrap(true)
        .justify(gtk4::Justification::Center)
        .visible(false)
        .build();
    status_label.add_css_class("jg-status");

    card.append(&sigil);
    card.append(&heading);
    card.append(&subtitle);
    card.append(&invite);
    card.append(&spacer(4));
    card.append(&server_entry);
    card.append(&username_entry);
    card.append(&password_entry);
    card.append(&login_button);
    card.append(&spinner);
    card.append(&status_label);

    root.append(&card);

    if let Some(message) = message {
        status_label.set_label(&message);
        status_label.set_visible(true);
    }

    let on_success = Rc::new(on_success);
    let busy = Rc::new(Cell::new(false));

    let do_login: Rc<dyn Fn()> = {
        let busy = busy.clone();
        let server_entry = server_entry.clone();
        let username_entry = username_entry.clone();
        let password_entry = password_entry.clone();
        let login_button = login_button.clone();
        let spinner = spinner.clone();
        let status_label = status_label.clone();
        let on_success = on_success.clone();
        Rc::new(move || {
            if busy.get() {
                return;
            }
            let server = server_entry.text().trim().to_string();
            let username = username_entry.text().trim().to_string();
            let password = password_entry.text().to_string();

            let problem = if server.is_empty() {
                Some("Enter your Jellyfin server URL.")
            } else if username.is_empty() {
                Some("Enter your username.")
            } else if password.is_empty() {
                Some("Enter your password.")
            } else {
                None
            };
            if let Some(problem) = problem {
                status_label.set_label(problem);
                status_label.set_visible(true);
                return;
            }

            busy.set(true);
            login_button.set_sensitive(false);
            server_entry.set_sensitive(false);
            username_entry.set_sensitive(false);
            password_entry.set_sensitive(false);
            spinner.set_visible(true);
            spinner.start();
            status_label.set_visible(false);

            let login_button_ui = login_button.clone();
            let server_entry_ui = server_entry.clone();
            let username_entry_ui = username_entry.clone();
            let password_entry_ui = password_entry.clone();
            let spinner_ui = spinner.clone();
            let status_label_ui = status_label.clone();
            let busy_ui = busy.clone();
            let on_success = on_success.clone();

            spawn_task(
                async move { auth::login(&server, &username, &password).await },
                move |result| {
                    busy_ui.set(false);
                    spinner_ui.stop();
                    spinner_ui.set_visible(false);
                    login_button_ui.set_sensitive(true);
                    server_entry_ui.set_sensitive(true);
                    username_entry_ui.set_sensitive(true);
                    password_entry_ui.set_sensitive(true);

                    match result {
                        Ok(session) => {
                            if let Err(err) = crate::config::save_session(&session) {
                                eprintln!("warning: could not save session: {err:#}");
                            }
                            on_success(session);
                        }
                        Err(err) => {
                            status_label_ui.set_label(&format!("{err:#}"));
                            status_label_ui.set_visible(true);
                        }
                    }
                },
            );
        })
    };

    {
        let do_login = do_login.clone();
        login_button.connect_clicked(move |_| do_login());
    }
    {
        let do_login = do_login.clone();
        password_entry.connect_activate(move |_| do_login());
    }
    {
        let do_login = do_login.clone();
        username_entry.connect_activate(move |_| do_login());
    }

    root
}

fn spacer(height: i32) -> GtkBox {
    let spacer = GtkBox::new(Orientation::Vertical, 0);
    spacer.set_size_request(-1, height);
    spacer
}
