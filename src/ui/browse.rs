use std::cell::RefCell;
use std::rc::Rc;

use gtk::prelude::*;
use gtk::{
    Align, Box as GtkBox, Button, GestureClick, HeaderBar, Image, Label, ListBox, ListBoxRow,
    Orientation, Overlay, Paned, Picture, PolicyType, Popover, ScrolledWindow, SelectionMode,
};

use crate::jellyfin::api::{self, Album, Artist, Track};
use crate::jellyfin::client::{Client, Unauthorized};
use crate::playback_controller::{AlbumContext, PlaybackController, PlaybackSnapshot};
use crate::skin::SkinManager;
use crate::ui::appearance::AppearanceMenu;
use crate::ui::art::ArtCache;
use crate::ui::playback::PlaybackBar;
use crate::ui::queue::QueuePanel;
use crate::ui::spawn_task;
use crate::ui::{Notice, SnapshotBus};

const ART_CACHE_CAPACITY: usize = 96;
const HEADER_ART_SIZE: u32 = 300;

#[derive(Clone)]
struct Column {
    root: GtkBox,
    heading: Label,
    count: Label,
    list: ListBox,
    status: Label,
}

impl Column {
    fn new(title: &str) -> Self {
        let root = GtkBox::new(Orientation::Vertical, 0);
        root.add_css_class("jg-panel");

        let heading = Label::builder()
            .label(title)
            .xalign(0.0)
            .hexpand(true)
            .build();
        heading.add_css_class("jg-panel-title");

        let count = Label::new(None);
        count.add_css_class("jg-count");
        count.set_visible(false);

        let header = GtkBox::new(Orientation::Horizontal, 6);
        header.add_css_class("jg-panel-header");
        header.append(&heading);
        header.append(&count);

        let status = Label::builder()
            .label("")
            .xalign(0.0)
            .wrap(true)
            .visible(false)
            .build();
        status.add_css_class("jg-empty");

        let list = ListBox::builder()
            .selection_mode(SelectionMode::Single)
            .build();
        list.add_css_class("jg-list");
        let scrolled = ScrolledWindow::builder()
            .hscrollbar_policy(PolicyType::Never)
            .vexpand(true)
            .child(&list)
            .build();
        scrolled.add_css_class("jg-panel-body");

        root.append(&header);
        root.append(&rule());
        root.append(&status);
        root.append(&scrolled);

        Self {
            root,
            heading,
            count,
            list,
            status,
        }
    }

    fn set_status(&self, text: Option<&str>) {
        match text {
            Some(text) => {
                self.status.set_label(text);
                self.status.set_visible(true);
            }
            None => self.status.set_visible(false),
        }
    }

    fn set_count(&self, count: usize) {
        if count == 0 {
            self.count.set_visible(false);
        } else {
            self.count.set_label(&count.to_string());
            self.count.set_visible(true);
        }
    }

    fn set_title(&self, title: &str) {
        self.heading.set_label(title);
    }
}

fn rule() -> GtkBox {
    let rule = GtkBox::new(Orientation::Horizontal, 0);
    rule.add_css_class("jg-rule");
    rule.set_size_request(-1, 1);
    rule
}

fn clear_list(list: &ListBox) {
    // GtkListBox can own internal children (such as a popover); only iterate rows.
    while let Some(row) = list.row_at_index(0) {
        list.remove(&row);
    }
}

fn format_time(seconds: u64) -> String {
    let minutes = seconds / 60;
    let secs = seconds % 60;
    format!("{minutes}:{secs:02}")
}

/// One row for the artist, album, and track columns.
fn make_row(title: &str, secondary: Option<&str>, index: Option<&str>) -> ListBoxRow {
    let marker = GtkBox::new(Orientation::Vertical, 0);
    marker.add_css_class("jg-row-marker");
    marker.set_size_request(3, 16);
    marker.set_valign(Align::Center);

    let body = GtkBox::new(Orientation::Horizontal, 8);
    body.add_css_class("jg-row-box");
    body.append(&marker);

    if let Some(index) = index {
        let label = Label::builder().label(index).xalign(0.0).build();
        label.add_css_class("jg-row-index");
        body.append(&label);
    }

    let title_label = Label::builder()
        .label(title)
        .xalign(0.0)
        .hexpand(true)
        .ellipsize(gtk::pango::EllipsizeMode::End)
        .build();
    title_label.add_css_class("jg-row-title");

    let text = GtkBox::new(Orientation::Vertical, 0);
    text.set_hexpand(true);
    text.set_valign(Align::Center);
    text.append(&title_label);
    if let Some(secondary) = secondary {
        let sub = Label::builder()
            .label(secondary)
            .xalign(0.0)
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .build();
        sub.add_css_class("jg-row-sub");
        text.append(&sub);
    }
    body.append(&text);

    let row = ListBoxRow::new();
    row.add_css_class("jg-row");
    row.set_child(Some(&body));
    row
}

fn mark_now_playing(list: &ListBox, track_id: Option<&str>) {
    let mut child = list.first_child();
    while let Some(widget) = child {
        let next = widget.next_sibling();
        if let Some(row) = widget.downcast_ref::<ListBoxRow>() {
            let is_current = track_id.map(|id| row.widget_name() == id).unwrap_or(false);
            if is_current {
                row.add_css_class("jg-now-playing");
            } else {
                row.remove_css_class("jg-now-playing");
            }
        }
        child = next;
    }
}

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

/// Builds the artist -> album -> tracks browser, transport, and queue ledger.
#[allow(clippy::too_many_arguments)]
pub fn build(
    window: &gtk::ApplicationWindow,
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
    let bus = &bus;
    let art = ArtCache::new(ART_CACHE_CAPACITY);
    let art = &art;
    let appearance = AppearanceMenu::new(manager);

    // ----- header -----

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
    let brand_text = GtkBox::new(Orientation::Vertical, 0);
    brand_text.set_valign(Align::Center);
    brand_text.append(&wordmark);
    brand_text.append(&tagline);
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

    // ----- columns -----

    let artists_col = Column::new("Artists");
    let albums_col = Column::new("Albums");
    let tracks_col = Column::new("Tracks");
    albums_col.set_status(Some("Select an artist."));
    tracks_col.set_status(Some("Select an album."));

    let album_header = GtkBox::new(Orientation::Horizontal, 14);
    album_header.add_css_class("jg-album-header");
    album_header.set_visible(false);
    album_header.set_valign(Align::Center);

    let header_cover = Picture::new();
    header_cover.set_content_fit(gtk::ContentFit::Cover);
    header_cover.set_size_request(72, 72);
    header_cover.add_css_class("jg-cover");
    header_cover.set_visible(false);

    let album_title = Label::builder()
        .label("")
        .xalign(0.0)
        .ellipsize(gtk::pango::EllipsizeMode::End)
        .build();
    album_title.add_css_class("jg-album-title");
    let album_meta = Label::builder().label("").xalign(0.0).build();
    album_meta.add_css_class("jg-album-meta");
    let album_text = GtkBox::new(Orientation::Vertical, 2);
    album_text.set_hexpand(true);
    album_text.set_valign(Align::Center);
    album_text.append(&album_title);
    album_text.append(&album_meta);

    let play_album = Button::with_label("Play album");
    play_album.add_css_class("jg-btn");
    play_album.add_css_class("jg-btn-primary");
    play_album.set_sensitive(false);
    let queue_album = Button::with_label("Add to queue");
    queue_album.add_css_class("jg-btn");
    queue_album.set_sensitive(false);

    album_header.append(&header_cover);
    album_header.append(&album_text);
    album_header.append(&play_album);
    album_header.append(&queue_album);

    // ----- data -----

    let artists_data: Rc<RefCell<Vec<Artist>>> = Rc::new(RefCell::new(Vec::new()));
    let albums_data: Rc<RefCell<Vec<Album>>> = Rc::new(RefCell::new(Vec::new()));
    let tracks_data: Rc<RefCell<Vec<Track>>> = Rc::new(RefCell::new(Vec::new()));
    let album_context: Rc<RefCell<Option<AlbumContext>>> = Rc::new(RefCell::new(None));
    let selected_artist: Rc<RefCell<String>> = Rc::new(RefCell::new(String::new()));
    let albums_generation = Rc::new(std::cell::Cell::new(0u64));
    let tracks_generation = Rc::new(std::cell::Cell::new(0u64));

    // ----- transport and queue -----

    let queue_holder: Rc<RefCell<Option<Rc<QueuePanel>>>> = Rc::new(RefCell::new(None));

    let on_queue: Rc<dyn Fn()> = {
        let queue_holder = queue_holder.clone();
        Rc::new(move || {
            if let Some(queue) = queue_holder.borrow().as_ref() {
                queue.toggle();
            }
        })
    };

    let playback = PlaybackBar::new(controller.clone(), client.clone(), bus, art, on_queue);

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
    let queue = QueuePanel::new(controller.clone(), client.clone(), bus, art, close_queue);
    *queue_holder.borrow_mut() = Some(queue.clone());

    // ----- initial load: artists -----

    artists_col.set_status(Some("Consulting the archive…"));
    {
        let client_task = client.clone();
        let artists_col_ui = artists_col.clone();
        let artists_data_ui = artists_data.clone();
        let on_logout_ui = on_logout.clone();
        spawn_task(
            async move { api::get_artists(&client_task).await },
            move |result| match result {
                Ok(artists) => {
                    clear_list(&artists_col_ui.list);
                    artists_col_ui.set_count(artists.len());
                    if artists.is_empty() {
                        artists_col_ui.set_status(Some("No artists in this archive."));
                    } else {
                        artists_col_ui.set_status(None);
                        for artist in &artists {
                            let row = make_row(&artist.name, None, None);
                            row.set_widget_name(&artist.id);
                            artists_col_ui.list.append(&row);
                        }
                    }
                    *artists_data_ui.borrow_mut() = artists;
                }
                Err(err) => {
                    if err.downcast_ref::<Unauthorized>().is_some() {
                        on_logout_ui();
                        return;
                    }
                    artists_col_ui.set_status(Some(&format!("Could not load artists: {err:#}")));
                }
            },
        );
    }

    // ----- artist selected -> albums -----

    {
        let artists_data = artists_data.clone();
        let albums_col = albums_col.clone();
        let albums_data = albums_data.clone();
        let albums_generation = albums_generation.clone();
        let tracks_col = tracks_col.clone();
        let tracks_data = tracks_data.clone();
        let tracks_generation = tracks_generation.clone();
        let album_context = album_context.clone();
        let selected_artist = selected_artist.clone();
        let album_header = album_header.clone();
        let header_cover = header_cover.clone();
        let client = client.clone();
        let on_logout = on_logout.clone();
        artists_col.list.connect_row_activated(move |_list, row| {
            let index = row.index() as usize;
            let artist = match artists_data.borrow().get(index) {
                Some(artist) => artist.clone(),
                None => return,
            };
            let artist_id = artist.id.clone();
            *selected_artist.borrow_mut() = artist.name.clone();

            clear_list(&albums_col.list);
            albums_col.set_count(0);
            albums_data.borrow_mut().clear();
            clear_list(&tracks_col.list);
            tracks_col.set_count(0);
            tracks_data.borrow_mut().clear();
            *album_context.borrow_mut() = None;
            album_header.set_visible(false);
            header_cover.set_paintable(None::<&gtk::gdk::Texture>);
            header_cover.set_visible(false);
            albums_col.set_status(Some("Looking up albums…"));
            tracks_col.set_status(Some("Select an album."));
            tracks_col.set_title("Tracks");

            let gen = albums_generation.get().wrapping_add(1);
            albums_generation.set(gen);
            tracks_generation.set(tracks_generation.get().wrapping_add(1));

            let client_task = client.clone();
            let albums_col_ui = albums_col.clone();
            let albums_data_ui = albums_data.clone();
            let albums_generation_ui = albums_generation.clone();
            let on_logout_ui = on_logout.clone();
            spawn_task(
                async move { api::get_albums_for_artist(&client_task, &artist_id).await },
                move |result| {
                    if albums_generation_ui.get() != gen {
                        return;
                    }
                    match result {
                        Ok(albums) => {
                            clear_list(&albums_col_ui.list);
                            albums_col_ui.set_count(albums.len());
                            if albums.is_empty() {
                                albums_col_ui.set_status(Some("No albums for this artist."));
                            } else {
                                albums_col_ui.set_status(None);
                                for album in &albums {
                                    let secondary =
                                        album.production_year.map(|year| year.to_string());
                                    let row = make_row(&album.name, secondary.as_deref(), None);
                                    row.set_widget_name(&album.id);
                                    albums_col_ui.list.append(&row);
                                }
                            }
                            *albums_data_ui.borrow_mut() = albums;
                        }
                        Err(err) => {
                            if err.downcast_ref::<Unauthorized>().is_some() {
                                on_logout_ui();
                                return;
                            }
                            albums_col_ui
                                .set_status(Some(&format!("Could not load albums: {err:#}")));
                        }
                    }
                },
            );
        });
    }

    // ----- album selected -> tracks, cover, and header -----

    {
        let albums_data = albums_data.clone();
        let tracks_col = tracks_col.clone();
        let tracks_data = tracks_data.clone();
        let tracks_generation = tracks_generation.clone();
        let album_context = album_context.clone();
        let selected_artist = selected_artist.clone();
        let album_header = album_header.clone();
        let header_cover = header_cover.clone();
        let album_title = album_title.clone();
        let album_meta = album_meta.clone();
        let play_album = play_album.clone();
        let queue_album = queue_album.clone();
        let client = client.clone();
        let on_logout = on_logout.clone();
        let art = art.clone();
        let controller_snapshot = controller.clone();
        albums_col.list.connect_row_activated(move |_list, row| {
            let index = row.index() as usize;
            let album = match albums_data.borrow().get(index) {
                Some(album) => album.clone(),
                None => return,
            };
            let album_id = album.id.clone();
            let artist_name = selected_artist.borrow().clone();
            let context = AlbumContext {
                album_id: album_id.clone(),
                album_name: album.name.clone(),
                artist_name: artist_name.clone(),
            };
            *album_context.borrow_mut() = Some(context);

            let gen = tracks_generation.get().wrapping_add(1);
            tracks_generation.set(gen);

            clear_list(&tracks_col.list);
            tracks_data.borrow_mut().clear();
            tracks_col.set_count(0);
            tracks_col.set_status(Some("Fetching the track list…"));
            album_header.set_visible(true);
            album_title.set_label(&album.name);
            let year = album
                .production_year
                .map(|year| year.to_string())
                .unwrap_or_default();
            album_meta.set_label(&join_meta(&[artist_name.as_str(), year.as_str(), ""]));
            play_album.set_sensitive(false);
            queue_album.set_sensitive(false);

            play_album.set_sensitive(false);
            header_cover.set_paintable(None::<&gtk::gdk::Texture>);
            header_cover.set_visible(false);
            if let Some(texture) = art.cached(&album_id, HEADER_ART_SIZE) {
                header_cover.set_paintable(Some(&texture));
                header_cover.set_visible(true);
            } else {
                let cover_ui = header_cover.clone();
                art.load(&client, &album_id, HEADER_ART_SIZE, move |texture| {
                    if let Some(texture) = texture {
                        cover_ui.set_paintable(Some(&texture));
                        cover_ui.set_visible(true);
                    }
                });
            }

            let client_task = client.clone();
            let tracks_col_ui = tracks_col.clone();
            let tracks_data_ui = tracks_data.clone();
            let tracks_generation_ui = tracks_generation.clone();
            let album_header_ui = album_header.clone();
            let album_meta_ui = album_meta.clone();
            let play_album_ui = play_album.clone();
            let queue_album_ui = queue_album.clone();
            let on_logout_ui = on_logout.clone();
            let album_name = album.name.clone();
            let artist_for_meta = artist_name.clone();
            let year_for_meta = year.clone();
            let controller_for_rows = controller_snapshot.clone();
            spawn_task(
                async move { api::get_tracks(&client_task, &album_id).await },
                move |result| {
                    if tracks_generation_ui.get() != gen {
                        return;
                    }
                    match result {
                        Ok(tracks) => {
                            clear_list(&tracks_col_ui.list);
                            tracks_col_ui.set_count(tracks.len());
                            tracks_col_ui.set_title(&format!("Tracks · {album_name}"));
                            if tracks.is_empty() {
                                tracks_col_ui.set_status(Some("No tracks in this album."));
                            } else {
                                tracks_col_ui.set_status(None);
                                for track in &tracks {
                                    let number =
                                        track.index_number.map(|number| number.to_string());
                                    let duration = track.duration_secs().map(format_time);
                                    let row = make_row(
                                        &track.name,
                                        duration.as_deref(),
                                        number.as_deref(),
                                    );
                                    row.set_widget_name(&track.id);
                                    tracks_col_ui.list.append(&row);
                                }
                                play_album_ui.set_sensitive(true);
                                queue_album_ui.set_sensitive(true);
                                let count = format!("{} tracks", tracks.len());
                                album_meta_ui.set_label(&join_meta(&[
                                    artist_for_meta.as_str(),
                                    year_for_meta.as_str(),
                                    count.as_str(),
                                ]));
                                let snapshot = controller_for_rows.snapshot();
                                mark_now_playing(
                                    &tracks_col_ui.list,
                                    snapshot
                                        .current_item()
                                        .map(|item| item.track.track_id.as_str()),
                                );
                            }
                            *tracks_data_ui.borrow_mut() = tracks;
                        }
                        Err(err) => {
                            if err.downcast_ref::<Unauthorized>().is_some() {
                                on_logout_ui();
                                return;
                            }
                            album_header_ui.set_visible(false);
                            tracks_col_ui
                                .set_status(Some(&format!("Could not load tracks: {err:#}")));
                        }
                    }
                },
            );
        });
    }

    // ----- album header actions -----

    {
        let controller = controller.clone();
        let album_context = album_context.clone();
        let tracks_data = tracks_data.clone();
        play_album.connect_clicked(move |_| {
            let context = album_context.borrow().clone();
            let tracks = tracks_data.borrow().clone();
            if let (Some(context), false) = (context, tracks.is_empty()) {
                controller.play_album(&context, &tracks, 0);
            }
        });
    }
    {
        let controller = controller.clone();
        let album_context = album_context.clone();
        let tracks_data = tracks_data.clone();
        queue_album.connect_clicked(move |_| {
            let context = album_context.borrow().clone();
            let tracks = tracks_data.borrow().clone();
            if let (Some(context), false) = (context, tracks.is_empty()) {
                controller.add_to_queue(&context, &tracks);
            }
        });
    }

    // ----- track activated -> queue the album from there -----

    {
        let tracks_data = tracks_data.clone();
        let album_context = album_context.clone();
        let controller = controller.clone();
        tracks_col.list.connect_row_activated(move |_list, row| {
            let index = row.index() as usize;
            let context = album_context.borrow().clone();
            let tracks = tracks_data.borrow().clone();
            if tracks.get(index).is_none() {
                return;
            }
            if let Some(context) = context {
                controller.play_album(&context, &tracks, index);
            }
        });
    }

    // ----- right-click: play next / add to queue -----

    {
        let menu = Popover::new();
        menu.add_css_class("jg-menu");
        menu.set_has_arrow(false);
        menu.set_parent(&tracks_col.list);
        let menu_box = GtkBox::new(Orientation::Vertical, 2);
        menu.set_child(Some(&menu_box));

        let play_next = Button::with_label("Play next");
        play_next.add_css_class("jg-menu-item");
        let add_queue = Button::with_label("Add to queue");
        add_queue.add_css_class("jg-menu-item");
        menu_box.append(&play_next);
        menu_box.append(&add_queue);

        let target: Rc<RefCell<Option<usize>>> = Rc::new(RefCell::new(None));

        {
            let menu = menu.clone();
            let target = target.clone();
            let list = tracks_col.list.clone();
            let gesture = GestureClick::new();
            gesture.set_button(3);
            {
                let menu = menu.clone();
                let target = target.clone();
                let list = list.clone();
                gesture.connect_pressed(move |_, _, x, y| {
                    let Some(row) = list.row_at_y(y as i32) else {
                        return;
                    };
                    let rect = gtk::gdk::Rectangle::new(x as i32, y as i32, 1, 1);
                    menu.set_pointing_to(Some(&rect));
                    *target.borrow_mut() = Some(row.index() as usize);
                    menu.popup();
                });
            }
            list.add_controller(gesture);
        }

        {
            let controller = controller.clone();
            let album_context = album_context.clone();
            let tracks_data = tracks_data.clone();
            let target = target.clone();
            let menu = menu.clone();
            play_next.connect_clicked(move |_| {
                menu.popdown();
                let Some(index) = *target.borrow() else {
                    return;
                };
                let context = album_context.borrow().clone();
                let tracks = tracks_data.borrow();
                if let (Some(context), Some(track)) = (context, tracks.get(index)) {
                    controller.play_next(&context, track);
                }
            });
        }
        {
            let controller = controller.clone();
            let album_context = album_context.clone();
            let tracks_data = tracks_data.clone();
            let target = target.clone();
            let menu = menu.clone();
            add_queue.connect_clicked(move |_| {
                menu.popdown();
                let Some(index) = *target.borrow() else {
                    return;
                };
                let context = album_context.borrow().clone();
                let tracks = tracks_data.borrow();
                if let (Some(context), Some(track)) = (context, tracks.get(index)) {
                    controller.add_to_queue(&context, std::slice::from_ref(track));
                }
            });
        }
    }

    // ----- now-playing highlight -----

    {
        let tracks_col = tracks_col.clone();
        bus.subscribe(move |snapshot: &PlaybackSnapshot| {
            mark_now_playing(
                &tracks_col.list,
                snapshot
                    .current_item()
                    .map(|item| item.track.track_id.as_str()),
            );
        });
    }

    // ----- layout -----

    albums_col.root.set_size_request(190, -1);
    tracks_col.root.set_size_request(250, -1);

    let right_paned = Paned::new(Orientation::Horizontal);
    right_paned.add_css_class("jg-paned");
    right_paned.set_start_child(Some(&albums_col.root));
    right_paned.set_end_child(Some(&tracks_col.root));
    right_paned.set_position(300);
    right_paned.set_wide_handle(false);

    let main_paned = Paned::new(Orientation::Horizontal);
    main_paned.add_css_class("jg-paned");
    main_paned.set_start_child(Some(&artists_col.root));
    main_paned.set_end_child(Some(&right_paned));
    main_paned.set_position(270);
    main_paned.set_wide_handle(false);
    main_paned.set_vexpand(true);

    let content = GtkBox::new(Orientation::Vertical, 10);
    content.add_css_class("jg-main");
    content.append(&album_header);
    content.append(&main_paned);

    let overlay = Overlay::new();
    overlay.set_child(Some(&content));
    overlay.set_vexpand(true);
    overlay.add_overlay(&queue.scrim);
    overlay.add_overlay(&queue.revealer);

    let root = GtkBox::new(Orientation::Vertical, 0);
    root.append(&overlay);
    root.set_vexpand(true);
    root.append(&playback.root);
    root
}

fn join_meta(parts: &[&str]) -> String {
    parts
        .iter()
        .filter(|part| !part.is_empty())
        .copied()
        .collect::<Vec<_>>()
        .join("  ·  ")
}

fn set_sigil(image: &Image, path: &std::path::Path) {
    if path.is_file() {
        image.set_from_file(Some(path));
        image.set_visible(true);
    } else {
        image.set_visible(false);
    }
}
