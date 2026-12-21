use std::cell::{Cell, RefCell};
use std::rc::Rc;

use gtk4::prelude::*;
use gtk4::{
    Align, Box as GtkBox, Button, HeaderBar, Image, Label, Orientation, Overlay, SearchEntry,
};

use crate::jellyfin::client::Client;
use crate::playback_controller::PlaybackController;
use crate::skin::SkinManager;
use crate::ui::appearance::AppearanceMenu;
use crate::ui::art::ArtCache;
use crate::ui::nav::{Navigator, Route, Section};
use crate::ui::playback::PlaybackBar;
use crate::ui::queue::QueuePanel;
use crate::ui::sidebar::Sidebar;
use crate::ui::{Notice, SnapshotBus};

const ART_CACHE_CAPACITY: usize = 96;

fn error_page(message: &str, on_logout: Rc<dyn Fn()>) -> GtkBox {
    let root = GtkBox::new(Orientation::Vertical, 12);
    root.set_halign(Align::Center);
    root.set_valign(Align::Center);
    let label = Label::builder().label(message).wrap(true).build();
    let button = Button::with_label("Return to the entrance");
    button.add_css_class("jg-btn");
    button.connect_clicked(move |_| on_logout());
    root.append(&label);
    root.append(&button);
    root
}

fn apply_sigil(image: &Image, state: &crate::skin::SkinState) {
    let path = if state.theme.is_dark() {
        state.skin.dir.join("ui/sigil.png")
    } else {
        state.skin.dir.join("ui/sigil-light.png")
    };
    set_sigil(image, &path);
}

/// Builds the navigation shell: header, sidebar, content host, transport, and
/// queue ledger.
#[allow(clippy::too_many_arguments)]
pub fn build(
    window: &gtk4::ApplicationWindow,
    session: crate::config::Session,
    player: Rc<crate::player::Player>,
    manager: &Rc<SkinManager>,
    notice: Notice,
    on_logout: Rc<dyn Fn()>,
) -> GtkBox {
    let client = match Client::from_session(&session) {
        Ok(client) => client,
        Err(err) => {
            return error_page(
                &format!("Could not initialize the Jellyfin client: {err:#}"),
                on_logout,
            )
        }
    };

    let controller = Rc::new(PlaybackController::new(player, client.clone()));
    controller.install();
    // Logging out or bouncing on an expired session should close the current
    // Jellyfin playback session before the page is torn down.
    let on_logout: Rc<dyn Fn()> = {
        let controller = controller.clone();
        let on_logout = on_logout.clone();
        Rc::new(move || {
            controller.stop();
            on_logout();
        })
    };
    let bus = SnapshotBus::new();
    {
        let bus = bus.clone();
        controller.set_on_change(move |snapshot| bus.emit(snapshot));
    }
    {
        let notice = notice.clone();
        controller.set_on_error(move |message| notice(Some(message)));
    }
    let art = ArtCache::new(ART_CACHE_CAPACITY);
    let appearance = AppearanceMenu::new(manager);

    // ----- header ----

    let header = HeaderBar::new();
    header.add_css_class("jg-header");
    crate::ui::window_controls::attach(&header, window);

    let sigil = Image::new();
    sigil.add_css_class("jg-sigil");
    sigil.set_visible(false);

    let wordmark = Label::new(Some("Jellygala"));
    wordmark.add_css_class("jg-wordmark");
    let tagline = Label::new(Some("PRIVATE LISTENING ARCHIVE"));
    tagline.add_css_class("jg-tagline");
    let search = SearchEntry::new();
    search.add_css_class("jg-header-search");
    search.set_placeholder_text(Some("Search the archive…"));
    search.set_size_request(300, -1);
    let brand_text = GtkBox::new(Orientation::Vertical, 0);
    brand_text.set_valign(Align::Center);
    brand_text.append(&wordmark);
    brand_text.append(&tagline);
    brand_text.append(&search);
    let brand = GtkBox::new(Orientation::Horizontal, 10);
    brand.add_css_class("jg-brand");
    brand.append(&sigil);
    brand.append(&brand_text);
    header.set_title_widget(Some(&brand));

    let user_label = Label::new(Some(if session.username.is_empty() {
        ""
    } else {
        &session.username
    }));
    user_label.add_css_class("jg-header-user");
    let logout_button = Button::with_label("Log out");
    logout_button.add_css_class("jg-btn");
    logout_button.set_tooltip_text(Some("Sign out and clear the saved session"));
    header.pack_end(&logout_button);
    header.pack_end(&user_label);
    header.pack_end(&appearance.button);
    window.set_titlebar(Some(&header));
    window.set_title(Some("Jellygala"));

    {
        let controller = controller.clone();
        let on_logout = on_logout.clone();
        logout_button.connect_clicked(move |_| {
            controller.stop();
            on_logout();
        });
    }

    // Keep the brand sigil and the appearance menu in sync with the skin.
    {
        let state = manager.state();
        apply_sigil(&sigil, &state);
        appearance.refresh(&state);
        let sigil = sigil.downgrade();
        let appearance = appearance.clone();
        manager.add_listener(move |state| {
            if let Some(sigil) = sigil.upgrade() {
                apply_sigil(&sigil, state);
            }
            appearance.refresh(state);
        });
    }

    // ----- transport and queue ----

    let queue_holder: Rc<RefCell<Option<Rc<QueuePanel>>>> = Rc::new(RefCell::new(None));
    let on_queue: Rc<dyn Fn()> = {
        let queue_holder = queue_holder.clone();
        Rc::new(move || {
            if let Some(queue) = queue_holder.borrow().as_ref() {
                queue.toggle();
            }
        })
    };

    // ----- turntable overlay above the content, below the transport ----

    let turntable = crate::ui::turntable::build(&controller, &client, &bus, &art);
    // While open the turntable must own pointer input instead of letting
    // clicks fall through to the lists underneath; it stays unmapped while
    // closed so it cannot intercept input either.
    turntable.set_visible(false);
    let turntable_open = Rc::new(Cell::new(false));
    let on_turntable: Rc<dyn Fn()> = {
        let turntable = turntable.clone();
        let open = turntable_open.clone();
        Rc::new(move || {
            let expand = !open.get();
            open.set(expand);
            turntable.set_visible(expand);
        })
    };

    let playback = PlaybackBar::new(
        controller.clone(),
        client.clone(),
        &bus,
        &art,
        on_queue.clone(),
        on_turntable.clone(),
    );

    let close_queue: Rc<dyn Fn()> = {
        // Weak so the panel's close button does not form an Rc cycle with
        // `queue_holder` that would keep the controller alive after teardown.
        let queue_holder = Rc::downgrade(&queue_holder);
        Rc::new(move || {
            if let Some(holder) = queue_holder.upgrade() {
                if let Some(queue) = holder.borrow().as_ref() {
                    queue.close();
                }
            }
        })
    };
    let queue = QueuePanel::new(controller.clone(), client.clone(), &bus, &art, close_queue);
    *queue_holder.borrow_mut() = Some(queue.clone());

    // ----- navigation shell ----

    let content_host = GtkBox::new(Orientation::Vertical, 0);
    content_host.add_css_class("jg-content-host");
    content_host.set_hexpand(true);
    content_host.set_vexpand(true);

    let navigator = Navigator::new(
        &content_host,
        client.clone(),
        controller.clone(),
        bus.clone(),
        art.clone(),
        notice.clone(),
        on_logout.clone(),
    );
    {
        let nav = navigator.clone();
        let search_model = navigator.search_model();
        search.connect_search_changed(move |entry| {
            let text = entry.text().to_string();
            search_model.set_text(&text);
            if !text.is_empty() {
                nav.open_search();
            }
        });
    }
    let sidebar = Sidebar::new(
        navigator.clone(),
        client.clone(),
        on_logout.clone(),
        notice.clone(),
        search.clone(),
    );
    navigator.set_sidebar(&sidebar);

    // The sidebar is referenced weakly by the navigator and strongly owned by
    // the shell for as long as the navigation host exists.
    {
        let sidebar = sidebar.clone();
        content_host.connect_destroy(move |_| {
            let _ = &sidebar;
        });
    }

    let shell_body = GtkBox::new(Orientation::Horizontal, 0);
    shell_body.add_css_class("jg-shell-body");
    shell_body.set_hexpand(true);
    shell_body.set_vexpand(true);
    shell_body.append(&sidebar.root);
    shell_body.append(&content_host);

    let overlay = Overlay::new();
    overlay.set_hexpand(true);
    overlay.set_vexpand(true);
    overlay.set_child(Some(&shell_body));
    overlay.add_overlay(&turntable);
    overlay.add_overlay(&queue.scrim);
    overlay.add_overlay(&queue.revealer);

    navigator.open_root(Route::Home, Section::Home);

    let root = GtkBox::new(Orientation::Vertical, 0);
    root.append(&overlay);
    root.set_vexpand(true);
    root.append(&playback.root);
    root
}

fn set_sigil(image: &Image, path: &std::path::Path) {
    if path.is_file() {
        image.set_from_file(Some(path));
        image.set_visible(true);
    } else {
        image.set_visible(false);
    }
}
