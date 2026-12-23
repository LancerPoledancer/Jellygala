//! Library and detail pages rendered inside the main content host.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use gtk4::prelude::*;
use gtk4::{Box as GtkBox, Button, Label, Orientation, PolicyType, ScrolledWindow};

use crate::jellyfin::api::{self, SearchResults, Track};
use crate::jellyfin::client::Unauthorized;
use crate::playback_controller::AlbumContext;
use crate::ui::components::{
    self, album_grid, artist_grid, back_button, build_track_list, clear_box, download_button,
    favorite_button, hscroll, playlist_row, section_header, unique_recent_albums, PageHeader,
    TrackListOptions,
};
use crate::ui::nav::{AlbumRef, PlaylistRef, Route, UiContext};
use crate::ui::sorting::{self, SortChoice, SortKey};
use crate::ui::spawn_task;

struct PageShell {
    root: ScrolledWindow,
    header: PageHeader,
    body: GtkBox,
}

fn page_shell(ctx: &UiContext, title: &str, subtitle: &str) -> PageShell {
    let scroll = ScrolledWindow::new();
    scroll.set_policy(PolicyType::Never, PolicyType::Automatic);
    scroll.set_hexpand(true);
    scroll.set_vexpand(true);
    scroll.add_css_class("jg-page-scroll");

    let content = GtkBox::new(Orientation::Vertical, 16);
    content.add_css_class("jg-page-content");

    let header = components::page_header(ctx, title, subtitle);
    content.append(&header.root);

    let body = GtkBox::new(Orientation::Vertical, 16);
    body.add_css_class("jg-page-body");
    content.append(&body);

    scroll.set_child(Some(&content));

    PageShell {
        root: scroll,
        header,
        body,
    }
}

fn message_label(text: &str) -> Label {
    let label = Label::builder().label(text).xalign(0.0).wrap(true).build();
    label.add_css_class("jg-empty");
    label
}

pub fn build(ctx: &UiContext, route: &Route) -> gtk4::Widget {
    match route {
        Route::Home => crate::ui::home::build(ctx).upcast(),
        Route::Search => search_page(ctx).upcast(),
        Route::RecentlyPlayed => recently_played_page(ctx).upcast(),
        Route::LikedSongs => liked_songs_page(ctx).upcast(),
        Route::LikedAlbums => liked_albums_page(ctx).upcast(),
        Route::Artists => artists_page(ctx).upcast(),
        Route::Albums => albums_page(ctx).upcast(),
        Route::Downloads => crate::ui::offline::build(ctx).upcast(),
        Route::Discover => crate::ui::discover::build(ctx).upcast(),
        Route::Requests => crate::ui::requests::build(ctx).upcast(),
        Route::Album(album) => album_page(ctx, album).upcast(),
        Route::Artist { id, name } => artist_page(ctx, id, name).upcast(),
        Route::Playlist(playlist) => playlist_page(ctx, playlist).upcast(),
    }
}

// ---------------------------------------------------------------------------
// Recently Played
// ---------------------------------------------------------------------------

fn recently_played_page(ctx: &UiContext) -> ScrolledWindow {
    let PageShell {
        root,
        header: PageHeader {
            actions, subtitle, ..
        },
        body,
    } = page_shell(ctx, "Recently Played", "Your latest listening history");
    body.append(&message_label("Loading listening history…"));

    let client = ctx.client.clone();
    let weak_root = root.downgrade();
    let ctx_done = ctx.clone();
    spawn_task(
        async move { api::get_recently_played_tracks(&client, 200).await },
        move |result| {
            if weak_root.upgrade().is_none() {
                return;
            }
            match result {
                Ok(tracks) => {
                    clear_box(&body);
                    if tracks.is_empty() {
                        subtitle.set_label("No listening history yet");
                        body.append(&message_label(
                            "Nothing played yet. Start a record and it will appear here.",
                        ));
                        return;
                    }
                    subtitle.set_label(&format!("Last {} tracks", tracks.len()));
                    let tracks = Rc::new(tracks);

                    let play = Button::with_label("Play all");
                    play.add_css_class("jg-btn");
                    play.add_css_class("jg-btn-primary");
                    {
                        let controller = ctx_done.controller.clone();
                        let tracks = tracks.clone();
                        play.connect_clicked(move |_| {
                            controller.play_tracks(tracks.as_slice(), 0);
                        });
                    }
                    let queue = Button::with_label("Add to queue");
                    queue.add_css_class("jg-btn");
                    {
                        let controller = ctx_done.controller.clone();
                        let tracks = tracks.clone();
                        queue.connect_clicked(move |_| {
                            controller.add_tracks_to_queue(tracks.as_slice());
                        });
                    }
                    actions.append(&play);
                    actions.append(&queue);

                    let recent_albums = unique_recent_albums(tracks.as_slice(), 12);
                    if !recent_albums.is_empty() {
                        let (header, _) =
                            section_header("Recent Albums", Some(recent_albums.len()));
                        body.append(&header);
                        let shelf = GtkBox::new(Orientation::Horizontal, 12);
                        shelf.add_css_class("jg-shelf");
                        for album in &recent_albums {
                            shelf.append(&components::album_ref_card(&ctx_done, album, 142));
                        }
                        body.append(&hscroll(&shelf));
                    }

                    let (header, _) = section_header("Recent Tracks", Some(tracks.len()));
                    body.append(&header);
                    let list =
                        build_track_list(&ctx_done, (*tracks).clone(), TrackListOptions::mixed());
                    body.append(&list);
                }
                Err(err) => {
                    if err.downcast_ref::<Unauthorized>().is_some() {
                        (ctx_done.on_logout)();
                        return;
                    }
                    clear_box(&body);
                    body.append(&message_label(&format!(
                        "Could not load listening history: {err:#}"
                    )));
                }
            }
        },
    );
    root
}

// ---------------------------------------------------------------------------
// Liked Songs
// ---------------------------------------------------------------------------

const TRACK_SORT_KEYS: &[SortKey] = &[
    SortKey {
        id: "title",
        label: "Title",
    },
    SortKey {
        id: "artist",
        label: "Artist",
    },
    SortKey {
        id: "album",
        label: "Album",
    },
    SortKey {
        id: "duration",
        label: "Duration",
    },
    SortKey {
        id: "date",
        label: "Date added",
    },
];

/// Maps a track sort choice onto Jellyfin's `SortBy` keys.
fn track_sort(choice: SortChoice) -> api::Sort {
    let by = match choice.key {
        "artist" => "Artist",
        "album" => "Album",
        "duration" => "Runtime",
        "date" => "DateCreated",
        _ => "SortName",
    };
    api::Sort::new(by, choice.ascending)
}

fn liked_songs_page(ctx: &UiContext) -> ScrolledWindow {
    const PAGE: &str = "liked-songs";
    const DEFAULT: SortChoice = SortChoice::new("date", false);

    let PageShell {
        root,
        header: PageHeader {
            actions, subtitle, ..
        },
        body,
    } = page_shell(ctx, "Liked Songs", "Songs you've marked as favorites");
    body.append(&message_label("Gathering your liked songs…"));

    // The loaded songs in display order; rows removed by the list are mirrored
    // here so a later re-sort cannot bring them back.
    let items: Rc<RefCell<Vec<Track>>> = Rc::new(RefCell::new(Vec::new()));

    let empty = message_label("No liked songs yet.");
    empty.set_visible(false);

    let options = TrackListOptions {
        remove_on_unfavorite: true,
        on_track_removed: Some(Rc::new({
            let items = items.clone();
            let subtitle = subtitle.downgrade();
            let empty = empty.downgrade();
            move |index| {
                let mut items = items.borrow_mut();
                if index < items.len() {
                    items.remove(index);
                }
                let len = items.len();
                drop(items);
                if let Some(subtitle) = subtitle.upgrade() {
                    subtitle.set_label(&format!("{len} song{}", if len == 1 { "" } else { "s" }));
                }
                if let Some(empty) = empty.upgrade() {
                    empty.set_visible(len == 0);
                }
            }
        })),
        ..TrackListOptions::mixed()
    };

    let render: Rc<dyn Fn()> = {
        let body = body.clone();
        let subtitle = subtitle.clone();
        let empty = empty.clone();
        let items = items.clone();
        let options = options.clone();
        let ctx = ctx.clone();
        Rc::new(move || {
            let tracks = items.borrow().clone();
            clear_box(&body);
            subtitle.set_label(&format!(
                "{} song{}",
                tracks.len(),
                if tracks.len() == 1 { "" } else { "s" }
            ));
            if !tracks.is_empty() {
                body.append(&build_track_list(&ctx, tracks, options.clone()));
            }
            body.append(&empty);
            empty.set_visible(items.borrow().is_empty());
        })
    };

    let play = Button::with_label("Play all");
    play.add_css_class("jg-btn");
    play.add_css_class("jg-btn-primary");
    {
        let controller = ctx.controller.clone();
        let items = items.clone();
        play.connect_clicked(move |_| {
            controller.play_tracks(&items.borrow(), 0);
        });
    }
    let queue = Button::with_label("Add to queue");
    queue.add_css_class("jg-btn");
    {
        let controller = ctx.controller.clone();
        let items = items.clone();
        queue.connect_clicked(move |_| {
            controller.add_tracks_to_queue(&items.borrow());
        });
    }
    actions.append(&play);
    actions.append(&queue);
    let load: Rc<dyn Fn()> = {
        let ctx = ctx.clone();
        let items = items.clone();
        let render = render.clone();
        Rc::new(move || {
            let sort = track_sort(ctx.nav.sort_choice(PAGE, DEFAULT));
            let client = ctx.client.clone();
            let ctx_done = ctx.clone();
            let items_done = items.clone();
            let render_done = render.clone();
            let body_done = body.clone();
            spawn_task(
                async move { api::get_favorite_tracks(&client, &sort).await },
                move |result| match result {
                    Ok(tracks) => {
                        *items_done.borrow_mut() = tracks;
                        render_done();
                    }
                    Err(err) => {
                        if err.downcast_ref::<Unauthorized>().is_some() {
                            (ctx_done.on_logout)();
                            return;
                        }
                        clear_box(&body_done);
                        body_done.append(&message_label(&format!(
                            "Could not load liked songs: {err:#}"
                        )));
                    }
                },
            );
        })
    };
    actions.append(&sorting::sort_control(
        TRACK_SORT_KEYS,
        ctx.nav.sort_choice(PAGE, DEFAULT),
        {
            let nav = ctx.nav.clone();
            let load = load.clone();
            move |choice| {
                nav.set_sort_choice(PAGE, choice);
                load();
            }
        },
    ));
    load();
    root
}

// ---------------------------------------------------------------------------
// Liked Albums
// ---------------------------------------------------------------------------

fn liked_albums_page(ctx: &UiContext) -> ScrolledWindow {
    const PAGE: &str = "liked-albums";
    const DEFAULT: SortChoice = SortChoice::new("date", false);
    let PageShell {
        root,
        header: PageHeader {
            actions, subtitle, ..
        },
        body,
    } = page_shell(ctx, "Liked Albums", "Albums you've marked as favorites");
    body.append(&message_label("Gathering your liked albums…"));

    let load: Rc<dyn Fn()> = {
        let ctx = ctx.clone();
        let body = body.clone();
        let subtitle = subtitle.clone();
        Rc::new(move || {
            let sort = album_sort(ctx.nav.sort_choice(PAGE, DEFAULT));
            clear_box(&body);
            body.append(&message_label("Gathering your liked albums…"));
            let client = ctx.client.clone();
            let ctx_done = ctx.clone();
            let body = body.clone();
            let subtitle = subtitle.clone();
            spawn_task(
                async move { api::get_favorite_albums(&client, &sort).await },
                move |result| {
                    clear_box(&body);
                    match result {
                        Ok(albums) => {
                            subtitle.set_label(&format!("{} albums", albums.len()));
                            if albums.is_empty() {
                                body.append(&message_label(
                                    "No liked albums yet. Tap the heart on an album page.",
                                ));
                            } else {
                                body.append(&album_grid(&ctx_done, &albums, 150));
                            }
                        }
                        Err(err) => {
                            if err.downcast_ref::<Unauthorized>().is_some() {
                                (ctx_done.on_logout)();
                                return;
                            }
                            body.append(&message_label(&format!(
                                "Could not load liked albums: {err:#}"
                            )));
                        }
                    }
                },
            );
        })
    };
    actions.append(&sorting::sort_control(
        ALBUM_SORT_KEYS,
        ctx.nav.sort_choice(PAGE, DEFAULT),
        {
            let nav = ctx.nav.clone();
            let load = load.clone();
            move |choice| {
                nav.set_sort_choice(PAGE, choice);
                load();
            }
        },
    ));
    load();
    root
}

// ---------------------------------------------------------------------------
// Artists / Albums
// ---------------------------------------------------------------------------

const ARTIST_SORT_KEYS: &[SortKey] = &[
    SortKey {
        id: "name",
        label: "Name",
    },
    SortKey {
        id: "date",
        label: "Date added",
    },
];

fn artists_page(ctx: &UiContext) -> ScrolledWindow {
    const PAGE: &str = "artists";
    const DEFAULT: SortChoice = SortChoice::new("date", false);
    let PageShell {
        root,
        header: PageHeader {
            actions, subtitle, ..
        },
        body,
    } = page_shell(ctx, "Artists", "Every voice in the archive");
    body.append(&message_label("Consulting the archive…"));

    let load: Rc<dyn Fn()> = {
        let ctx = ctx.clone();
        let body = body.clone();
        let subtitle = subtitle.clone();
        Rc::new(move || {
            let choice = ctx.nav.sort_choice(PAGE, DEFAULT);
            let sort = match choice.key {
                "date" => api::Sort::new("DateCreated", choice.ascending),
                _ => api::Sort::new("SortName", choice.ascending),
            };
            clear_box(&body);
            body.append(&message_label("Consulting the archive…"));
            let client = ctx.client.clone();
            let ctx_done = ctx.clone();
            let body = body.clone();
            let subtitle = subtitle.clone();
            spawn_task(
                async move { api::get_artists(&client, &sort).await },
                move |result| {
                    clear_box(&body);
                    match result {
                        Ok(artists) => {
                            subtitle.set_label(&format!("{} artists", artists.len()));
                            if artists.is_empty() {
                                body.append(&message_label("No artists in this archive."));
                            } else {
                                body.append(&artist_grid(&ctx_done, &artists));
                            }
                        }
                        Err(err) => {
                            if err.downcast_ref::<Unauthorized>().is_some() {
                                (ctx_done.on_logout)();
                                return;
                            }
                            body.append(&message_label(&format!(
                                "Could not load artists: {err:#}"
                            )));
                        }
                    }
                },
            );
        })
    };
    actions.append(&sorting::sort_control(
        ARTIST_SORT_KEYS,
        ctx.nav.sort_choice(PAGE, DEFAULT),
        {
            let nav = ctx.nav.clone();
            let load = load.clone();
            move |choice| {
                nav.set_sort_choice(PAGE, choice);
                load();
            }
        },
    ));
    load();
    root
}

/// Sort keys for any album grid.
const ALBUM_SORT_KEYS: &[SortKey] = &[
    SortKey {
        id: "title",
        label: "Title",
    },
    SortKey {
        id: "artist",
        label: "Artist",
    },
    SortKey {
        id: "year",
        label: "Release year",
    },
    SortKey {
        id: "date",
        label: "Date added",
    },
];

/// Maps an album sort choice onto Jellyfin's `SortBy` keys.
fn album_sort(choice: SortChoice) -> api::Sort {
    let by = match choice.key {
        "artist" => "AlbumArtist",
        "year" => "ProductionYear",
        "date" => "DateCreated",
        _ => "SortName",
    };
    api::Sort::new(by, choice.ascending)
}

fn albums_page(ctx: &UiContext) -> ScrolledWindow {
    const PAGE: &str = "albums";
    const DEFAULT: SortChoice = SortChoice::new("date", false);
    let PageShell {
        root,
        header: PageHeader {
            actions, subtitle, ..
        },
        body,
    } = page_shell(ctx, "Albums", "The complete record collection");
    body.append(&message_label("Consulting the archive…"));

    let load: Rc<dyn Fn()> = {
        let ctx = ctx.clone();
        let body = body.clone();
        let subtitle = subtitle.clone();
        Rc::new(move || {
            let sort = album_sort(ctx.nav.sort_choice(PAGE, DEFAULT));
            clear_box(&body);
            body.append(&message_label("Consulting the archive…"));
            let client = ctx.client.clone();
            let ctx_done = ctx.clone();
            let body = body.clone();
            let subtitle = subtitle.clone();
            spawn_task(
                async move { api::get_all_albums(&client, &sort).await },
                move |result| {
                    clear_box(&body);
                    match result {
                        Ok(albums) => {
                            subtitle.set_label(&format!("{} albums", albums.len()));
                            if albums.is_empty() {
                                body.append(&message_label("No albums in this archive."));
                            } else {
                                body.append(&album_grid(&ctx_done, &albums, 148));
                            }
                        }
                        Err(err) => {
                            if err.downcast_ref::<Unauthorized>().is_some() {
                                (ctx_done.on_logout)();
                                return;
                            }
                            body.append(&message_label(&format!("Could not load albums: {err:#}")));
                        }
                    }
                },
            );
        })
    };
    actions.append(&sorting::sort_control(
        ALBUM_SORT_KEYS,
        ctx.nav.sort_choice(PAGE, DEFAULT),
        {
            let nav = ctx.nav.clone();
            let load = load.clone();
            move |choice| {
                nav.set_sort_choice(PAGE, choice);
                load();
            }
        },
    ));
    load();
    root
}

// ---------------------------------------------------------------------------
// Artist detail
// ---------------------------------------------------------------------------

fn artist_page(ctx: &UiContext, artist_id: &str, name: &str) -> ScrolledWindow {
    let title = if name.trim().is_empty() {
        "Artist"
    } else {
        name
    };
    let PageShell {
        root,
        header: PageHeader { subtitle, .. },
        body,
    } = page_shell(ctx, title, "Artist");
    body.append(&message_label("Looking up albums…"));

    let client = ctx.client.clone();
    let artist_id = artist_id.to_string();
    let weak_root = root.downgrade();
    let ctx_done = ctx.clone();
    spawn_task(
        async move { api::get_albums_for_artist(&client, &artist_id).await },
        move |result| {
            if weak_root.upgrade().is_none() {
                return;
            }
            match result {
                Ok(albums) => {
                    clear_box(&body);
                    subtitle.set_label(&format!("{} albums", albums.len()));
                    if albums.is_empty() {
                        body.append(&message_label("No albums for this artist."));
                    } else {
                        body.append(&album_grid(&ctx_done, &albums, 150));
                    }
                }
                Err(err) => {
                    if err.downcast_ref::<Unauthorized>().is_some() {
                        (ctx_done.on_logout)();
                        return;
                    }
                    clear_box(&body);
                    body.append(&message_label(&format!("Could not load albums: {err:#}")));
                }
            }
        },
    );
    root
}

// ---------------------------------------------------------------------------
// Album detail
// ---------------------------------------------------------------------------

fn album_page(ctx: &UiContext, album_ref: &AlbumRef) -> ScrolledWindow {
    let scroll = ScrolledWindow::new();
    scroll.set_policy(PolicyType::Never, PolicyType::Automatic);
    scroll.set_hexpand(true);
    scroll.set_vexpand(true);
    scroll.add_css_class("jg-page-scroll");

    let content = GtkBox::new(Orientation::Vertical, 16);
    content.add_css_class("jg-page-content");

    if ctx.nav.can_back() {
        let top = GtkBox::new(Orientation::Horizontal, 8);
        top.add_css_class("jg-detail-top");
        top.append(&back_button(ctx));
        content.append(&top);
    }

    let hero = GtkBox::new(Orientation::Horizontal, 20);
    hero.add_css_class("jg-album-hero");
    let cover = components::art_picture(
        &ctx.art,
        &ctx.client,
        Some(&album_ref.id),
        176,
        "jg-hero-cover",
    );

    let title_label = Label::builder()
        .label(&album_ref.name)
        .xalign(0.0)
        .wrap(true)
        .build();
    title_label.add_css_class("jg-hero-title");

    let initial_meta = components::join_meta(&[
        album_ref.artist.as_str(),
        album_ref
            .year
            .map(|year| year.to_string())
            .as_deref()
            .unwrap_or(""),
    ]);
    let meta_label = Label::builder()
        .label(&initial_meta)
        .xalign(0.0)
        .wrap(true)
        .build();
    meta_label.add_css_class("jg-page-subtitle");

    let actions = GtkBox::new(Orientation::Horizontal, 8);
    actions.add_css_class("jg-hero-actions");

    let status = message_label("Loading the album…");

    let text = GtkBox::new(Orientation::Vertical, 6);
    text.set_hexpand(true);
    text.set_valign(gtk4::Align::Center);
    text.append(&title_label);
    text.append(&meta_label);
    text.append(&actions);
    text.append(&status);

    hero.append(&cover);
    hero.append(&text);
    content.append(&hero);

    let tracks_holder = GtkBox::new(Orientation::Vertical, 8);
    tracks_holder.add_css_class("jg-album-tracks");
    content.append(&tracks_holder);

    scroll.set_child(Some(&content));

    let client = ctx.client.clone();
    let album_id = album_ref.id.clone();
    let weak_scroll = scroll.downgrade();
    let ctx_done = ctx.clone();
    spawn_task(
        async move {
            tokio::try_join!(
                api::get_album(&client, &album_id),
                api::get_tracks(&client, &album_id),
            )
        },
        move |result| {
            if weak_scroll.upgrade().is_none() {
                return;
            }
            match result {
                Ok((album, tracks)) => {
                    let artist_name = album.artist_name();
                    title_label.set_label(&album.name);
                    status.set_visible(false);
                    clear_box(&actions);
                    clear_box(&tracks_holder);

                    let context = AlbumContext {
                        album_id: album.id.clone(),
                        album_name: album.name.clone(),
                        artist_name: artist_name.clone(),
                    };
                    let year = album
                        .production_year
                        .map(|year| year.to_string())
                        .unwrap_or_default();

                    let heart = favorite_button(
                        &ctx_done,
                        &album.id,
                        album.is_favorite(),
                        "Liked Albums",
                        |_| {},
                    );
                    actions.append(&heart);

                    if tracks.is_empty() {
                        meta_label.set_label(&components::join_meta(&[
                            artist_name.as_str(),
                            year.as_str(),
                            "0 tracks",
                        ]));
                        tracks_holder.append(&message_label("No tracks in this album."));
                        return;
                    }

                    let count = format!("{} tracks", tracks.len());
                    meta_label.set_label(&components::join_meta(&[
                        artist_name.as_str(),
                        year.as_str(),
                        count.as_str(),
                    ]));

                    let tracks = Rc::new(tracks);

                    let play = Button::with_label("Play album");
                    play.add_css_class("jg-btn");
                    play.add_css_class("jg-btn-primary");
                    {
                        let controller = ctx_done.controller.clone();
                        let context = context.clone();
                        let tracks = tracks.clone();
                        play.connect_clicked(move |_| {
                            controller.play_album(&context, tracks.as_slice(), 0);
                        });
                    }
                    let queue = Button::with_label("Add to queue");
                    queue.add_css_class("jg-btn");
                    {
                        let controller = ctx_done.controller.clone();
                        let context = context.clone();
                        let tracks = tracks.clone();
                        queue.connect_clicked(move |_| {
                            controller.add_to_queue(&context, tracks.as_slice());
                        });
                    }
                    actions.append(&play);
                    actions.append(&queue);
                    actions.append(&download_button(
                        &ctx_done.downloads,
                        &ctx_done.client,
                        tracks.clone(),
                    ));

                    let list = build_track_list(
                        &ctx_done,
                        (*tracks).clone(),
                        TrackListOptions::album(context),
                    );
                    tracks_holder.append(&list);
                }
                Err(err) => {
                    if err.downcast_ref::<Unauthorized>().is_some() {
                        (ctx_done.on_logout)();
                        return;
                    }
                    status.set_label(&format!("Could not load this album: {err:#}"));
                    status.set_visible(true);
                }
            }
        },
    );

    scroll
}

// ---------------------------------------------------------------------------
// Playlist detail
// ---------------------------------------------------------------------------

fn playlist_page(ctx: &UiContext, playlist: &PlaylistRef) -> ScrolledWindow {
    let title = if playlist.name.trim().is_empty() {
        "Playlist"
    } else {
        playlist.name.as_str()
    };
    let PageShell {
        root,
        header: PageHeader {
            actions, subtitle, ..
        },
        body,
    } = page_shell(ctx, title, "Playlist");
    body.append(&message_label("Loading playlist…"));

    let client = ctx.client.clone();
    let playlist_id = playlist.id.clone();
    // Owned copy for the completion handler: the borrowed `playlist` must not
    // escape into the 'static callback.
    let entry_playlist_id = playlist.id.clone();
    let weak_root = root.downgrade();
    let ctx_done = ctx.clone();
    spawn_task(
        async move { api::get_playlist_items(&client, &playlist_id).await },
        move |result| {
            if weak_root.upgrade().is_none() {
                return;
            }
            match result {
                Ok(tracks) => {
                    clear_box(&body);
                    if tracks.is_empty() {
                        subtitle.set_label("No audio tracks");
                        body.append(&message_label("This playlist has no audio tracks."));
                        return;
                    }
                    let total = tracks.len();
                    subtitle.set_label(&format!(
                        "{total} track{}",
                        if total == 1 { "" } else { "s" }
                    ));
                    let tracks = Rc::new(tracks);

                    let play = Button::with_label("Play all");
                    play.add_css_class("jg-btn");
                    play.add_css_class("jg-btn-primary");
                    {
                        let controller = ctx_done.controller.clone();
                        let tracks = tracks.clone();
                        play.connect_clicked(move |_| {
                            controller.play_tracks(tracks.as_slice(), 0);
                        });
                    }
                    let queue = Button::with_label("Add to queue");
                    queue.add_css_class("jg-btn");
                    {
                        let controller = ctx_done.controller.clone();
                        let tracks = tracks.clone();
                        queue.connect_clicked(move |_| {
                            controller.add_tracks_to_queue(tracks.as_slice());
                        });
                    }
                    actions.append(&play);
                    actions.append(&queue);
                    actions.append(&download_button(
                        &ctx_done.downloads,
                        &ctx_done.client,
                        tracks.clone(),
                    ));

                    let delete = Button::with_label("Delete playlist");
                    delete.add_css_class("jg-btn");
                    {
                        let ctx_done = ctx_done.clone();
                        let playlist_id = entry_playlist_id.clone();
                        delete.connect_clicked(move |_| {
                            let client = ctx_done.client.clone();
                            let playlist_id = playlist_id.clone();
                            let ctx_done = ctx_done.clone();
                            spawn_task(
                                async move { api::delete_playlist(&client, &playlist_id).await },
                                move |result| match result {
                                    Ok(()) => {
                                        ctx_done.nav.refresh_playlists();
                                        ctx_done.back();
                                    }
                                    Err(err) => {
                                        if err.downcast_ref::<Unauthorized>().is_some() {
                                            (ctx_done.on_logout)();
                                        } else {
                                            let message =
                                                format!("Could not delete playlist: {err:#}");
                                            (ctx_done.notice)(Some(&message));
                                        }
                                    }
                                },
                            );
                        });
                    }
                    actions.append(&delete);

                    let mut options = TrackListOptions::mixed();
                    {
                        let client = ctx_done.client.clone();
                        let playlist_id = entry_playlist_id.clone();
                        let ctx_remove = ctx_done.clone();
                        options.on_remove = Some(Rc::new(move |track: Track| {
                            let Some(entry_id) = track.playlist_item_id.clone() else {
                                return;
                            };
                            let client = client.clone();
                            let playlist_id = playlist_id.clone();
                            let ctx_remove = ctx_remove.clone();
                            spawn_task(
                                async move {
                                    api::remove_from_playlist(&client, &playlist_id, &[entry_id])
                                        .await
                                },
                                move |result| {
                                    if let Err(err) = result {
                                        if err.downcast_ref::<Unauthorized>().is_some() {
                                            (ctx_remove.on_logout)();
                                        } else {
                                            let message =
                                                format!("Could not remove from playlist: {err:#}");
                                            (ctx_remove.notice)(Some(&message));
                                        }
                                    }
                                },
                            );
                        }));
                    }
                    let list = build_track_list(&ctx_done, (*tracks).clone(), options);
                    body.append(&list);
                }
                Err(err) => {
                    if err.downcast_ref::<Unauthorized>().is_some() {
                        (ctx_done.on_logout)();
                        return;
                    }
                    clear_box(&body);
                    body.append(&message_label(&format!(
                        "Could not load this playlist: {err:#}"
                    )));
                }
            }
        },
    );
    root
}

// ---------------------------------------------------------------------------
// Search
// ---------------------------------------------------------------------------

fn search_page(ctx: &UiContext) -> ScrolledWindow {
    let PageShell {
        root,
        header: PageHeader {
            actions, subtitle, ..
        },
        body,
    } = page_shell(ctx, "Search", "Artists, albums, tracks, and playlists");
    let _ = (actions, subtitle);

    let status = message_label("Search artists, albums, tracks, and playlists.");
    body.append(&status);
    let results = GtkBox::new(Orientation::Vertical, 18);
    body.append(&results);

    let generation = Rc::new(Cell::new(0u64));
    let search = ctx.search.clone();

    let weak_root = root.downgrade();
    let weak_results = results.downgrade();
    let weak_status = status.downgrade();
    let ctx_sub = ctx.clone();
    let generation_sub = generation.clone();
    let sub_id = search.subscribe(move |text| {
        let term = text.trim().to_string();
        let gen = generation_sub.get().wrapping_add(1);
        generation_sub.set(gen);

        if term.is_empty() {
            if let Some(results) = weak_results.upgrade() {
                clear_box(&results);
            }
            if let Some(status) = weak_status.upgrade() {
                status.set_label("Search artists, albums, tracks, and playlists.");
                status.set_visible(true);
            }
            return;
        }

        let ctx_task = ctx_sub.clone();
        let root_timer = weak_root.clone();
        let results_timer = weak_results.clone();
        let status_timer = weak_status.clone();
        let generation_timer = generation_sub.clone();
        glib::timeout_add_local_once(Duration::from_millis(220), move || {
            if generation_timer.get() != gen || root_timer.upgrade().is_none() {
                return;
            }
            spawn_search(
                ctx_task.clone(),
                root_timer.clone(),
                results_timer.clone(),
                status_timer.clone(),
                generation_timer.clone(),
                gen,
                term.clone(),
            );
        });
    });

    {
        let search = search.clone();
        root.connect_destroy(move |_| search.unsubscribe(sub_id));
    }

    let initial = search.text();
    if initial.trim().is_empty() {
        status.set_label("Search artists, albums, tracks, and playlists.");
        status.set_visible(true);
    } else {
        let gen = generation.get().wrapping_add(1);
        generation.set(gen);
        spawn_search(
            ctx.clone(),
            root.downgrade(),
            results.downgrade(),
            status.downgrade(),
            generation.clone(),
            gen,
            initial.trim().to_string(),
        );
    }

    root
}

#[allow(clippy::too_many_arguments)]
fn spawn_search(
    ctx: UiContext,
    root_weak: glib::WeakRef<ScrolledWindow>,
    results_weak: glib::WeakRef<GtkBox>,
    status_weak: glib::WeakRef<Label>,
    generation: Rc<Cell<u64>>,
    gen: u64,
    term: String,
) {
    let Some(_root) = root_weak.upgrade() else {
        return;
    };
    if let Some(status) = status_weak.upgrade() {
        status.set_label(&format!("Searching for “{term}”…"));
        status.set_visible(true);
    }
    if let Some(results) = results_weak.upgrade() {
        clear_box(&results);
    }
    let client = ctx.client.clone();
    let term_task = term.clone();
    let ctx_done = ctx.clone();
    spawn_task(
        async move { api::search(&client, &term_task).await },
        move |result| {
            if generation.get() != gen {
                return;
            }
            let Some(results) = results_weak.upgrade() else {
                return;
            };
            let Some(status) = status_weak.upgrade() else {
                return;
            };
            match result {
                Ok(data) => render_search_results(&ctx_done, &results, &status, &term, data),
                Err(err) => {
                    if err.downcast_ref::<Unauthorized>().is_some() {
                        (ctx_done.on_logout)();
                        return;
                    }
                    clear_box(&results);
                    status.set_label(&format!("Search failed: {err:#}"));
                    status.set_visible(true);
                }
            }
        },
    );
}

fn render_search_results(
    ctx: &UiContext,
    results: &GtkBox,
    status: &Label,
    term: &str,
    data: SearchResults,
) {
    clear_box(results);
    if data.artists.is_empty()
        && data.albums.is_empty()
        && data.tracks.is_empty()
        && data.playlists.is_empty()
    {
        status.set_label(&format!("No matches for “{term}”."));
        status.set_visible(true);
        return;
    }
    status.set_visible(false);

    if !data.artists.is_empty() {
        let (header, _) = section_header("Artists", Some(data.artists.len()));
        results.append(&header);
        results.append(&artist_grid(ctx, &data.artists));
    }
    if !data.albums.is_empty() {
        let (header, _) = section_header("Albums", Some(data.albums.len()));
        results.append(&header);
        results.append(&album_grid(ctx, &data.albums, 128));
    }
    if !data.tracks.is_empty() {
        let (header, _) = section_header("Tracks", Some(data.tracks.len()));
        results.append(&header);
        let list = build_track_list(ctx, data.tracks, TrackListOptions::mixed());
        results.append(&list);
    }
    if !data.playlists.is_empty() {
        let (header, _) = section_header("Playlists", Some(data.playlists.len()));
        results.append(&header);
        let list = GtkBox::new(Orientation::Vertical, 2);
        for playlist in &data.playlists {
            let subtitle = playlist
                .child_count
                .map(|count| format!("{count} tracks"))
                .unwrap_or_default();
            list.append(&playlist_row(ctx, &playlist.id, &playlist.name, &subtitle));
        }
        results.append(&list);
    }
}
