use std::cell::{Cell, RefCell};
use std::rc::Rc;

use gtk4::prelude::*;
use gtk4::{
    Align, Box as GtkBox, Button, HeaderBar, Image, Label, Orientation, Overlay, Popover,
    SearchEntry, ShortcutController,
};

use crate::jellyfin::api;
use crate::jellyfin::client::Client;
use crate::playback_controller::PlaybackController;
use crate::skin::SkinManager;
use crate::ui::art::ArtCache;
use crate::ui::components;
use crate::ui::likes::LikedState;
use crate::ui::nav::{Navigator, Route, Section};
use crate::ui::playback::PlaybackBar;
use crate::ui::queue::QueuePanel;
use crate::ui::settings::SettingsPanel;
use crate::ui::sidebar::Sidebar;
use crate::ui::track_menu::TrackMenu;
use crate::ui::{add_shortcut, spawn_task, Notice, SnapshotBus};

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
    set_sigil(image, &state.skin.dir.join("ui/sigil.png"));
}

/// How many entries the search suggestion dropdown shows at most.
const SUGGESTION_LIMIT: usize = 8;

/// One row of the suggestion dropdown: an item that matched the typed query.
struct SuggestionItem {
    title: String,
    subtitle: String,
    /// Jellyfin item id whose primary image is used as the thumbnail.
    image_id: String,
    /// Themed icon shown when the item has no image.
    fallback: &'static str,
}

fn suggestion_row(art: &ArtCache, client: &Client, item: &SuggestionItem) -> Button {
    let button = Button::new();
    // Never take keyboard focus: the entry keeps receiving typed text while
    // the dropdown is open.
    button.set_can_focus(false);
    button.add_css_class("jg-suggestion");

    let row = GtkBox::new(Orientation::Horizontal, 10);

    let thumb = GtkBox::new(Orientation::Vertical, 0);
    thumb.add_css_class("jg-suggestion-art");
    thumb.set_size_request(36, 36);
    thumb.set_valign(Align::Center);
    let icon = Image::from_icon_name(item.fallback);
    icon.add_css_class("jg-suggestion-fallback");
    icon.set_pixel_size(16);
    thumb.append(&icon);
    {
        let thumb_weak = thumb.downgrade();
        art.load(client, &item.image_id, 72, move |texture| {
            let (Some(thumb), Some(texture)) = (thumb_weak.upgrade(), texture) else {
                return;
            };
            while let Some(child) = thumb.first_child() {
                thumb.remove(&child);
            }
            let photo = Image::from_paintable(Some(&texture));
            photo.set_pixel_size(36);
            photo.add_css_class("jg-suggestion-photo");
            thumb.append(&photo);
        });
    }

    let texts = GtkBox::new(Orientation::Vertical, 0);
    texts.set_valign(Align::Center);
    texts.set_hexpand(true);
    let title = Label::builder()
        .label(&item.title)
        .xalign(0.0)
        .ellipsize(gtk4::pango::EllipsizeMode::End)
        .build();
    title.add_css_class("jg-suggestion-name");
    let subtitle = Label::builder()
        .label(&item.subtitle)
        .xalign(0.0)
        .ellipsize(gtk4::pango::EllipsizeMode::End)
        .build();
    subtitle.add_css_class("jg-suggestion-kind");
    texts.append(&title);
    texts.append(&subtitle);

    row.append(&thumb);
    row.append(&texts);
    button.set_child(Some(&row));
    button
}

/// Fills the dropdown with the first few matches, grouped artists → albums →
/// tracks → playlists. `committed` holds the query already sent to the Search
/// page, so a suggestion click (or the delayed signal after it) does not
/// immediately re-open the dropdown.
#[allow(clippy::too_many_arguments)]
fn fill_suggestions(
    list: &GtkBox,
    popover: &Popover,
    entry: &SearchEntry,
    nav: &Rc<Navigator>,
    committed: &Rc<RefCell<String>>,
    art: &ArtCache,
    client: &Client,
    data: &api::SearchResults,
) {
    components::clear_box(list);
    let mut entries: Vec<SuggestionItem> = Vec::new();
    for artist in &data.artists {
        entries.push(SuggestionItem {
            title: artist.name.clone(),
            subtitle: "Artist".to_string(),
            image_id: artist.id.clone(),
            fallback: "system-users-symbolic",
        });
    }
    for album in &data.albums {
        let artist = album
            .album_artist
            .clone()
            .or_else(|| album.artists.first().cloned());
        entries.push(SuggestionItem {
            title: album.name.clone(),
            subtitle: match artist {
                Some(artist) => format!("Album · {artist}"),
                None => "Album".to_string(),
            },
            image_id: album.id.clone(),
            fallback: "media-optical-symbolic",
        });
    }
    for track in &data.tracks {
        let artist = track
            .artists
            .first()
            .cloned()
            .or_else(|| track.album_artist.clone());
        entries.push(SuggestionItem {
            title: track.name.clone(),
            subtitle: match artist {
                Some(artist) => format!("Song · {artist}"),
                None => "Song".to_string(),
            },
            image_id: track.album_id.clone().unwrap_or_else(|| track.id.clone()),
            fallback: "audio-x-generic-symbolic",
        });
    }
    for playlist in &data.playlists {
        entries.push(SuggestionItem {
            title: playlist.name.clone(),
            subtitle: match playlist.child_count {
                Some(count) => format!("Playlist · {count} tracks"),
                None => "Playlist".to_string(),
            },
            image_id: playlist.id.clone(),
            fallback: "view-list-symbolic",
        });
    }
    // The same name can come back from several entity types (or the same
    // track from different albums); keep the first hit per title.
    let mut seen = std::collections::HashSet::new();
    entries.retain(|item| seen.insert(item.title.to_lowercase()));
    entries.truncate(SUGGESTION_LIMIT);
    if entries.is_empty() {
        popover.popdown();
        return;
    }
    for item in entries {
        let button = suggestion_row(art, client, &item);
        let entry = entry.clone();
        let nav = nav.clone();
        let popover = popover.clone();
        let committed = committed.clone();
        let name = item.title;
        button.connect_clicked(move |_| {
            *committed.borrow_mut() = name.clone();
            entry.set_text(&name);
            popover.popdown();
            nav.open_search();
        });
        list.append(&button);
    }
    popover.popup();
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
) -> gtk4::Widget {
    let client = match Client::from_session(&session) {
        Ok(client) => client,
        Err(err) => {
            return error_page(
                &format!("Could not initialize the Jellyfin client: {err:#}"),
                on_logout,
            )
            .upcast()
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
    controller.restore_session();
    let art = ArtCache::new(ART_CACHE_CAPACITY);
    let downloads = crate::downloads::Downloads::shared();
    downloads.set_on_notice(notice.clone());
    let settings = SettingsPanel::new(
        window,
        manager,
        controller.clone(),
        &session,
        on_logout.clone(),
    );

    // ----- header ----

    let header = HeaderBar::new();
    header.add_css_class("jg-header");
    crate::ui::window_controls::attach(&header, window);

    // The decoration itself only carries the controls and the wordmark.
    let wordmark = Label::new(Some("Jellygala"));
    wordmark.add_css_class("jg-wordmark");
    header.set_title_widget(Some(&wordmark));
    window.set_titlebar(Some(&header));
    window.set_title(Some("Jellygala"));

    // ----- toolbar: sigil, search, account, settings -----

    let sigil = Image::new();
    sigil.add_css_class("jg-sigil");
    sigil.set_visible(false);

    let search = SearchEntry::new();
    search.add_css_class("jg-toolbar-search");
    search.set_placeholder_text(Some("Search the archive…"));
    search.set_size_request(320, -1);

    let user_label = Label::new(Some(if session.username.is_empty() {
        ""
    } else {
        &session.username
    }));
    user_label.add_css_class("jg-header-user");

    let toolbar = gtk4::CenterBox::new();
    toolbar.add_css_class("jg-toolbar");
    let search_group = GtkBox::new(Orientation::Horizontal, 8);
    search_group.set_valign(Align::Center);
    search_group.append(&sigil);
    search_group.append(&search);
    toolbar.set_center_widget(Some(&search_group));
    let account_group = GtkBox::new(Orientation::Horizontal, 10);
    account_group.set_valign(Align::Center);
    account_group.append(&user_label);
    account_group.append(&settings.button);
    toolbar.set_end_widget(Some(&account_group));

    // Keep the brand sigil and the settings menu in sync with the skin.
    {
        let state = manager.state();
        apply_sigil(&sigil, &state);
        let sigil = sigil.downgrade();
        manager.add_listener(move |state| {
            if let Some(sigil) = sigil.upgrade() {
                apply_sigil(&sigil, state);
            }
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
    // Filled once the navigation shell exists; lets the turntable hide the
    // page below it.
    let shell_body_slot: Rc<RefCell<Option<GtkBox>>> = Rc::new(RefCell::new(None));
    let on_turntable: Rc<dyn Fn()> = {
        let turntable = turntable.clone();
        let open = turntable_open.clone();
        let shell_body_slot = shell_body_slot.clone();
        let window = window.clone();
        Rc::new(move || {
            let expand = !open.get();
            open.set(expand);
            turntable.set_visible(expand);
            // Turntable mode: hide the page below (it is covered anyway) and
            // let skins drop their backdrop blurs - both make the spinning
            // vinyl choppy because they are recomposited every frame.
            if expand {
                window.add_css_class("jg-turntable-mode");
            } else {
                window.remove_css_class("jg-turntable-mode");
            }
            if let Some(shell_body) = shell_body_slot.borrow().as_ref() {
                shell_body.set_visible(!expand);
            }
        })
    };

    // One liked state shared by the transport heart and the row hearts.
    let liked = LikedState::new();

    let playback = PlaybackBar::new(
        controller.clone(),
        client.clone(),
        &bus,
        &art,
        notice.clone(),
        &liked,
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

    // Track options live inside the window too: a native popover is a
    // separate X11 window that can leave the app's bounds or workspace.
    let track_menu = TrackMenu::new();

    let navigator = Navigator::new(
        &content_host,
        client.clone(),
        controller.clone(),
        bus.clone(),
        art.clone(),
        notice.clone(),
        on_logout.clone(),
        &track_menu,
        &liked,
    );
    // ----- search: suggestions while typing, full page on commit -----
    let suggestion_list = GtkBox::new(Orientation::Vertical, 0);
    suggestion_list.add_css_class("jg-search-suggestions");
    let suggestion_popover = Popover::new();
    suggestion_popover.add_css_class("jg-search-popover");
    suggestion_popover.set_can_focus(false);
    suggestion_popover.set_has_arrow(false);
    suggestion_popover.set_position(gtk4::PositionType::Bottom);
    // Autohide would take a keyboard grab on popup, which stops the entry
    // from receiving typed text. Dismiss manually instead (see below).
    suggestion_popover.set_autohide(false);
    suggestion_popover.set_child(Some(&suggestion_list));
    suggestion_popover.set_parent(&search);

    // Close the dropdown when the entry loses focus or Escape is pressed.
    {
        let popover = suggestion_popover.clone();
        let focus = gtk4::EventControllerFocus::new();
        focus.connect_leave(move |_| popover.popdown());
        search.add_controller(focus);
    }
    {
        let popover = suggestion_popover.clone();
        search.connect_stop_search(move |_| popover.popdown());
    }

    // Query that was committed to the Search page (Enter or a suggestion).
    let committed = Rc::new(RefCell::new(String::new()));

    {
        let nav = navigator.clone();
        let popover = suggestion_popover.clone();
        let committed = committed.clone();
        search.connect_activate(move |entry| {
            *committed.borrow_mut() = entry.text().trim().to_string();
            popover.popdown();
            nav.open_search();
        });
    }
    {
        let nav = navigator.clone();
        let search_model = navigator.search_model();
        let client = client.clone();
        let art = art.clone();
        let generation = Rc::new(Cell::new(0u64));
        let popover = suggestion_popover.clone();
        let list = suggestion_list.clone();
        let committed = committed.clone();
        search.connect_search_changed(move |entry| {
            let text = entry.text().to_string();
            search_model.set_text(&text);
            let term = text.trim().to_string();
            let gen = generation.get().wrapping_add(1);
            generation.set(gen);
            if term.is_empty() || term == *committed.borrow() {
                components::clear_box(&list);
                popover.popdown();
                return;
            }
            let client = client.clone();
            let popover_done = popover.clone();
            let list_done = list.clone();
            let generation_done = generation.clone();
            let nav_done = nav.clone();
            let entry_done = entry.clone();
            let committed_done = committed.clone();
            let art_done = art.clone();
            let client_done = client.clone();
            spawn_task(
                async move { api::search(&client, &term).await },
                move |result| {
                    if generation_done.get() != gen {
                        return;
                    }
                    let Ok(data) = result else { return };
                    fill_suggestions(
                        &list_done,
                        &popover_done,
                        &entry_done,
                        &nav_done,
                        &committed_done,
                        &art_done,
                        &client_done,
                        &data,
                    );
                },
            );
        });
    }
    let sidebar = Sidebar::new(
        navigator.clone(),
        client.clone(),
        on_logout.clone(),
        notice.clone(),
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
    // Breathing room between the navigation rail and the content pages.
    shell_body.set_spacing(16);
    shell_body.append(&sidebar.root);
    shell_body.append(&content_host);
    *shell_body_slot.borrow_mut() = Some(shell_body.clone());

    let overlay = Overlay::new();
    overlay.set_hexpand(true);
    overlay.set_vexpand(true);
    overlay.set_child(Some(&shell_body));
    overlay.add_overlay(&turntable);
    overlay.add_overlay(&queue.scrim);
    overlay.add_overlay(&queue.revealer);
    // Settings sits above everything: opening it from the toolbar covers the
    // page, the turntable, and the queue ledger.
    overlay.add_overlay(&settings.root);

    navigator.open_root(Route::Home, Section::Home);

    let root = GtkBox::new(Orientation::Vertical, 0);
    root.append(&toolbar);
    root.append(&overlay);
    root.set_vexpand(true);
    root.append(&playback.root);
    root.add_controller(keyboard_shortcuts(window, &controller, &settings, &search));

    // The track menu spans the whole window - toolbar, page and transport -
    // so it has room to hang below any row without being clipped.
    let window_overlay = Overlay::new();
    window_overlay.set_child(Some(&root));
    window_overlay.add_overlay(track_menu.root());
    window_overlay.upcast()
}

/// Keyboard bindings for the whole browse view. Space is left alone while a
/// text field has focus so typing still inserts spaces.
fn keyboard_shortcuts(
    window: &gtk4::ApplicationWindow,
    controller: &Rc<PlaybackController>,
    settings: &SettingsPanel,
    search: &SearchEntry,
) -> ShortcutController {
    let shortcuts = ShortcutController::new();

    {
        let controller = controller.clone();
        let window = window.clone();
        // Space belongs to the settings widgets (check buttons, dropdowns)
        // while the overlay is open.
        let settings_root = settings.root.downgrade();
        add_shortcut(&shortcuts, "space", move || {
            let settings_open = settings_root
                .upgrade()
                .map(|root| root.is_visible())
                .unwrap_or(false);
            if !settings_open && !focus_is_text(&window) {
                controller.toggle();
            }
        });
    }
    {
        let opener = settings.opener();
        add_shortcut(&shortcuts, "<Control>comma", move || opener());
    }
    {
        let controller = controller.clone();
        add_shortcut(&shortcuts, "<Control>Left", move || controller.previous());
    }
    {
        let controller = controller.clone();
        add_shortcut(&shortcuts, "<Control>Right", move || controller.next());
    }
    {
        let controller = controller.clone();
        add_shortcut(&shortcuts, "<Control>Up", move || {
            nudge_volume(&controller, 0.05)
        });
    }
    {
        let controller = controller.clone();
        add_shortcut(&shortcuts, "<Control>Down", move || {
            nudge_volume(&controller, -0.05)
        });
    }
    {
        let search = search.clone();
        add_shortcut(&shortcuts, "<Control>l", move || {
            search.grab_focus();
        });
    }
    shortcuts
}

/// Whether keyboard shortcuts should defer to the focused widget.
fn focus_is_text(window: &gtk4::ApplicationWindow) -> bool {
    gtk4::prelude::GtkWindowExt::focus(window)
        .map(|widget| {
            widget.is::<gtk4::Entry>()
                || widget.is::<gtk4::SearchEntry>()
                || widget.is::<gtk4::SpinButton>()
                || widget.is::<gtk4::TextView>()
                || widget.is::<gtk4::Text>()
        })
        .unwrap_or(false)
}

fn nudge_volume(controller: &PlaybackController, delta: f64) {
    let volume = (controller.volume() + delta).clamp(0.0, 1.0);
    controller.set_volume(volume);
    if let Err(err) = crate::config::update_settings(|settings| settings.volume = volume) {
        eprintln!("warning: could not save the volume: {err:#}");
    }
}

fn set_sigil(image: &Image, path: &std::path::Path) {
    if path.is_file() {
        image.set_from_file(Some(path));
        image.set_visible(true);
    } else {
        image.set_visible(false);
    }
}
