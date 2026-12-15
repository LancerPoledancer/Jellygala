use std::cell::Cell;
use std::rc::Rc;

use gtk::prelude::*;
use gtk::{Align, Box as GtkBox, Button, Entry, Label, Orientation, PasswordEntry, Spinner};

use crate::config::Session;
use crate::jellyfin::auth;
use crate::ui::spawn_task;

/// Builds the login screen and calls `on_success` on the main thread once authenticated.
pub fn build<F>(message: Option<String>, on_success: F) -> GtkBox
where
    F: Fn(Session) + 'static,
{
    let root = GtkBox::new(Orientation::Vertical, 12);
    root.set_halign(Align::Center);
    root.set_valign(Align::Center);
    root.set_width_request(360);

    let heading = Label::new(Some("Jellygala"));
    heading.add_css_class("title-1");

    let subtitle = Label::new(Some("Sign in to your Jellyfin server"));
    subtitle.add_css_class("dim-label");

    let server_entry = Entry::builder()
        .placeholder_text("http://localhost:8096")
        .build();
    let username_entry = Entry::builder().placeholder_text("Username").build();
    let password_entry = PasswordEntry::builder()
        .placeholder_text("Password")
        .show_peek_icon(true)
        .build();

    let login_button = Button::with_label("Log in");
    login_button.add_css_class("suggested-action");

    let spinner = Spinner::new();
    spinner.set_visible(false);

    let status_label = Label::builder()
        .label("")
        .wrap(true)
        .xalign(0.5)
        .visible(false)
        .build();
    status_label.add_css_class("error");

    root.append(&heading);
    root.append(&subtitle);
    root.append(&server_entry);
    root.append(&username_entry);
    root.append(&password_entry);
    root.append(&login_button);
    root.append(&spinner);
    root.append(&status_label);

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
