use std::cell::{Cell, RefCell};
use std::collections::{HashMap, VecDeque};
use std::rc::Rc;

use gtk::prelude::*;
use gtk::{
    Align, Box as GtkBox, Button, HeaderBar, Label, ListBox, ListBoxRow, Orientation, Paned,
    Picture, PolicyType, ScrolledWindow, SelectionMode, Separator,
};

use crate::jellyfin::api::{self, Album, Artist, Track};
use crate::jellyfin::client::{Client, Unauthorized};
use crate::player::Player;

use super::playback::PlaybackBar;
use super::spawn_task;

const ART_CACHE_CAPACITY: usize = 64;

#[derive(Clone)]
struct Column {
    root: GtkBox,
    heading: Label,
    list: ListBox,
    status: Label,
}

impl Column {
    fn new(title: &str) -> Self {
        let root = GtkBox::new(Orientation::Vertical, 0);

        let heading = Label::builder().label(title).xalign(0.0).build();
        heading.add_css_class("heading");
        heading.set_margin_top(8);
        heading.set_margin_bottom(6);
        heading.set_margin_start(10);
        heading.set_margin_end(10);

        let status = Label::builder()
            .label("")
            .xalign(0.0)
            .wrap(true)
            .visible(false)
            .build();
        status.add_css_class("dim-label");
        status.set_margin_top(6);
        status.set_margin_bottom(6);
        status.set_margin_start(10);
        status.set_margin_end(10);

        let list = ListBox::builder()
            .selection_mode(SelectionMode::Single)
            .build();
        let scrolled = ScrolledWindow::builder()
            .hscrollbar_policy(PolicyType::Never)
            .vexpand(true)
            .child(&list)
            .build();

        root.append(&heading);
        root.append(&status);
        root.append(&scrolled);

        Self {
            root,
            heading,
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
}

fn clear_list(list: &ListBox) {
    while let Some(child) = list.first_child() {
        list.remove(&child);
    }
}

fn make_row(text: &str) -> ListBoxRow {
    let label = Label::builder()
        .label(text)
        .xalign(0.0)
        .hexpand(true)
        .ellipsize(gtk::pango::EllipsizeMode::End)
        .build();
    label.set_margin_top(6);
    label.set_margin_bottom(6);
    label.set_margin_start(10);
    label.set_margin_end(10);
    let row = ListBoxRow::new();
    row.set_child(Some(&label));
    row
}

fn error_page(message: &str, on_logout: Rc<dyn Fn()>) -> GtkBox {
    let root = GtkBox::new(Orientation::Vertical, 12);
    root.set_halign(Align::Center);
    root.set_valign(Align::Center);
    let label = Label::builder().label(message).wrap(true).build();
    let button = Button::with_label("Back to login");
    button.connect_clicked(move |_| on_logout());
    root.append(&label);
    root.append(&button);
    root
}

/// Builds the artist -> album -> tracks browser with its transport bar.
pub fn build(
    window: &gtk::ApplicationWindow,
    session: crate::config::Session,
    player: Rc<Player>,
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

    let header = HeaderBar::new();
    let title_text = if session.username.is_empty() {
        "Jellygala".to_string()
    } else {
        format!("Jellygala — {}", session.username)
    };
    let title_label = Label::new(Some(&title_text));
    header.set_title_widget(Some(&title_label));
    let logout_button = Button::with_label("Log out");
    logout_button.set_tooltip_text(Some("Sign out and clear the saved session"));
    header.pack_end(&logout_button);
    window.set_titlebar(Some(&header));
    window.set_title(Some("Jellygala"));

    {
        let on_logout = on_logout.clone();
        logout_button.connect_clicked(move |_| on_logout());
    }

    let artists_col = Column::new("Artists");
    let albums_col = Column::new("Albums");
    let tracks_col = Column::new("Tracks");
    albums_col.set_status(Some("Select an artist."));
    tracks_col.set_status(Some("Select an album."));

    let picture = Picture::new();
    picture.set_content_fit(gtk::ContentFit::Cover);
    picture.set_can_shrink(true);
    picture.set_size_request(160, 160);
    picture.set_halign(Align::Center);
    picture.set_margin_top(8);
    picture.set_margin_bottom(4);
    picture.set_visible(false);
    tracks_col
        .root
        .insert_child_after(&picture, Some(&tracks_col.heading));

    let playback = PlaybackBar::new(player.clone());

    let artists_data: Rc<RefCell<Vec<Artist>>> = Rc::new(RefCell::new(Vec::new()));
    let albums_data: Rc<RefCell<Vec<Album>>> = Rc::new(RefCell::new(Vec::new()));
    let tracks_data: Rc<RefCell<Vec<Track>>> = Rc::new(RefCell::new(Vec::new()));
    let albums_generation = Rc::new(Cell::new(0u64));
    let tracks_generation = Rc::new(Cell::new(0u64));
    let art_cache: Rc<RefCell<HashMap<String, gtk::gdk::Texture>>> =
        Rc::new(RefCell::new(HashMap::new()));
    let art_order: Rc<RefCell<VecDeque<String>>> = Rc::new(RefCell::new(VecDeque::new()));

    // Initial load: artists.
    artists_col.set_status(Some("Loading artists…"));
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
                    if artists.is_empty() {
                        artists_col_ui.set_status(Some("No artists found on this server."));
                    } else {
                        artists_col_ui.set_status(None);
                        for artist in &artists {
                            artists_col_ui.list.append(&make_row(&artist.name));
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

    // Artist selected -> load albums.
    {
        let artists_data = artists_data.clone();
        let albums_col = albums_col.clone();
        let albums_data = albums_data.clone();
        let albums_generation = albums_generation.clone();
        let tracks_col = tracks_col.clone();
        let tracks_data = tracks_data.clone();
        let tracks_generation = tracks_generation.clone();
        let picture = picture.clone();
        let client = client.clone();
        let on_logout = on_logout.clone();
        artists_col.list.connect_row_activated(move |_list, row| {
            let index = row.index() as usize;
            let artist = match artists_data.borrow().get(index) {
                Some(artist) => artist.clone(),
                None => return,
            };
            let artist_id = artist.id.clone();

            clear_list(&albums_col.list);
            albums_data.borrow_mut().clear();
            clear_list(&tracks_col.list);
            tracks_data.borrow_mut().clear();
            picture.set_paintable(None::<&gtk::gdk::Texture>);
            picture.set_visible(false);
            albums_col.set_status(Some("Loading albums…"));
            tracks_col.set_status(Some("Select an album."));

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
                            if albums.is_empty() {
                                albums_col_ui.set_status(Some("No albums found for this artist."));
                            } else {
                                albums_col_ui.set_status(None);
                                for album in &albums {
                                    let label = match album.production_year {
                                        Some(year) => format!("{} ({})", album.name, year),
                                        None => album.name.clone(),
                                    };
                                    albums_col_ui.list.append(&make_row(&label));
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

    // Album selected -> load tracks (and lazily load cover art).
    {
        let albums_data = albums_data.clone();
        let tracks_col = tracks_col.clone();
        let tracks_data = tracks_data.clone();
        let tracks_generation = tracks_generation.clone();
        let picture = picture.clone();
        let client = client.clone();
        let on_logout = on_logout.clone();
        let art_cache = art_cache.clone();
        let art_order = art_order.clone();
        albums_col.list.connect_row_activated(move |_list, row| {
            let index = row.index() as usize;
            let album = match albums_data.borrow().get(index) {
                Some(album) => album.clone(),
                None => return,
            };
            let album_id = album.id.clone();

            let gen = tracks_generation.get().wrapping_add(1);
            tracks_generation.set(gen);

            clear_list(&tracks_col.list);
            tracks_data.borrow_mut().clear();
            tracks_col.set_status(Some("Loading tracks…"));

            // Cover art: show the cached texture or fetch it in the background.
            picture.set_paintable(None::<&gtk::gdk::Texture>);
            picture.set_visible(false);
            if let Some(texture) = art_cache.borrow().get(&album_id).cloned() {
                picture.set_paintable(Some(&texture));
                picture.set_visible(true);
            } else {
                let client_task = client.clone();
                let image_path = format!(
                    "/Items/{}/Images/Primary?maxWidth=300&maxHeight=300&quality=90",
                    album_id
                );
                let picture_ui = picture.clone();
                let tracks_generation_ui = tracks_generation.clone();
                let art_cache_ui = art_cache.clone();
                let art_order_ui = art_order.clone();
                let art_cache_label = album_id.clone();
                spawn_task(
                    async move { client_task.get_bytes(&image_path).await },
                    move |result| {
                        if tracks_generation_ui.get() != gen {
                            return;
                        }
                        let bytes = match result {
                            Ok(bytes) => bytes,
                            Err(_) => return, // no artwork available; just skip it
                        };
                        let glib_bytes = glib::Bytes::from_owned(bytes);
                        let texture = match gtk::gdk::Texture::from_bytes(&glib_bytes) {
                            Ok(texture) => texture,
                            Err(_) => return,
                        };
                        {
                            let mut cache = art_cache_ui.borrow_mut();
                            let mut order = art_order_ui.borrow_mut();
                            if !cache.contains_key(&art_cache_label) {
                                order.push_back(art_cache_label.clone());
                                while order.len() > ART_CACHE_CAPACITY {
                                    if let Some(oldest) = order.pop_front() {
                                        cache.remove(&oldest);
                                    }
                                }
                            }
                            cache.insert(art_cache_label.clone(), texture.clone());
                        }
                        picture_ui.set_paintable(Some(&texture));
                        picture_ui.set_visible(true);
                    },
                );
            }

            let client_task = client.clone();
            let tracks_col_ui = tracks_col.clone();
            let tracks_data_ui = tracks_data.clone();
            let tracks_generation_ui = tracks_generation.clone();
            let on_logout_ui = on_logout.clone();
            spawn_task(
                async move { api::get_tracks(&client_task, &album_id).await },
                move |result| {
                    if tracks_generation_ui.get() != gen {
                        return;
                    }
                    match result {
                        Ok(tracks) => {
                            clear_list(&tracks_col_ui.list);
                            if tracks.is_empty() {
                                tracks_col_ui.set_status(Some("No tracks in this album."));
                            } else {
                                tracks_col_ui.set_status(None);
                                for track in &tracks {
                                    let text = match track.index_number {
                                        Some(number) => format!("{}. {}", number, track.name),
                                        None => track.name.clone(),
                                    };
                                    tracks_col_ui.list.append(&make_row(&text));
                                }
                            }
                            *tracks_data_ui.borrow_mut() = tracks;
                        }
                        Err(err) => {
                            if err.downcast_ref::<Unauthorized>().is_some() {
                                on_logout_ui();
                                return;
                            }
                            tracks_col_ui
                                .set_status(Some(&format!("Could not load tracks: {err:#}")));
                        }
                    }
                },
            );
        });
    }

    // Track clicked -> replace the current track and play it.
    {
        let tracks_data = tracks_data.clone();
        let client = client.clone();
        let player = player.clone();
        let playback = playback.clone();
        tracks_col.list.connect_row_activated(move |_list, row| {
            let index = row.index() as usize;
            let track = match tracks_data.borrow().get(index) {
                Some(track) => track.clone(),
                None => return,
            };
            let uri = client.stream_url(&track.id);
            let token = client.token().unwrap_or_default().to_string();
            match player.play(&uri, &token) {
                Ok(()) => {
                    let title = match &track.album {
                        Some(album) if !album.is_empty() => {
                            format!("{} — {}", track.name, album)
                        }
                        _ => track.name.clone(),
                    };
                    playback.set_track_title(&title);
                }
                Err(err) => {
                    playback.set_error(&format!("Could not start playback: {err:#}"));
                }
            }
        });
    }

    // Layout: artists | albums | tracks, with the transport bar below.
    albums_col.root.set_size_request(180, -1);
    tracks_col.root.set_size_request(220, -1);

    let right_paned = Paned::new(Orientation::Horizontal);
    right_paned.set_start_child(Some(&albums_col.root));
    right_paned.set_end_child(Some(&tracks_col.root));
    right_paned.set_position(300);
    right_paned.set_wide_handle(false);

    let main_paned = Paned::new(Orientation::Horizontal);
    main_paned.set_start_child(Some(&artists_col.root));
    main_paned.set_end_child(Some(&right_paned));
    main_paned.set_position(260);
    main_paned.set_wide_handle(false);
    main_paned.set_vexpand(true);

    let root = GtkBox::new(Orientation::Vertical, 0);
    root.append(&main_paned);
    root.append(&Separator::new(Orientation::Horizontal));
    root.append(&playback.root);
    root
}
