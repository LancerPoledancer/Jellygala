//! Home feed: recently played albums, liked albums, liked songs, and the
//! cosmetic turntable panel.

use std::cell::Cell;
use std::rc::Rc;

use gtk4::prelude::*;
use gtk4::{Box as GtkBox, Label, Orientation, PolicyType, ScrolledWindow};

use crate::jellyfin::api::{self, Album, Track};
use crate::jellyfin::client::Unauthorized;
use crate::ui::components::{
    self, album_card, album_ref_card, build_track_list, hscroll, link_button, section_header,
    TrackListOptions,
};
use crate::ui::nav::{Route, Section, UiContext};
use crate::ui::{spawn_task};

pub fn build(ctx: &UiContext) -> GtkBox {
    let outer = GtkBox::new(Orientation::Horizontal, 18);
    outer.add_css_class("jg-home");
    outer.set_hexpand(true);
    outer.set_vexpand(true);

    let feed_scroll = ScrolledWindow::new();
    feed_scroll.set_policy(PolicyType::Never, PolicyType::Automatic);
    feed_scroll.set_hexpand(true);
    feed_scroll.set_vexpand(true);
    feed_scroll.add_css_class("jg-page-scroll");

    let feed = GtkBox::new(Orientation::Vertical, 22);
    feed.add_css_class("jg-home-feed");

    let header = components::page_header(
        ctx,
        "Home",
        "Recently played, favorites, and more from your archive",
    );
    feed.append(&header.root);

    let status = Label::builder()
        .label("Opening the archive…")
        .xalign(0.0)
        .wrap(true)
        .build();
    status.add_css_class("jg-empty");

    let content = GtkBox::new(Orientation::Vertical, 22);
    content.add_css_class("jg-home-sections");

    feed.append(&status);
    feed.append(&content);
    feed_scroll.set_child(Some(&feed));
    outer.append(&feed_scroll);

    let client = ctx.client.clone();
    let weak_content = content.downgrade();
    let weak_status = status.downgrade();
    let ctx_done = ctx.clone();
    spawn_task(
        async move {
            tokio::try_join!(
                api::get_recently_played_tracks(&client, 200),
                api::get_favorite_albums(&client),
                api::get_favorite_tracks(&client),
            )
        },
        move |result| {
            let Some(content) = weak_content.upgrade() else {
                return;
            };
            let Some(status) = weak_status.upgrade() else {
                return;
            };
            match result {
                Ok((recent_tracks, fav_albums, fav_tracks)) => {
                    status.set_visible(false);
                    build_sections(&ctx_done, &content, recent_tracks, fav_albums, fav_tracks);
                }
                Err(err) => {
                    if err.downcast_ref::<Unauthorized>().is_some() {
                        (ctx_done.on_logout)();
                        return;
                    }
                    status.set_label(&format!("Could not load your home feed: {err:#}"));
                    status.set_visible(true);
                }
            }
        },
    );

    outer
}

// The turntable panel was removed from here - it's now a persistent right-side toggle
// in the navigation shell.

fn build_sections(
    ctx: &UiContext,
    content: &GtkBox,
    recent_tracks: Vec<Track>,
    fav_albums: Vec<Album>,
    fav_tracks: Vec<Track>,
) {
    // ----- Recently Played -----
    let recent_albums = components::unique_recent_albums(&recent_tracks, 12);
    let (header, _) = section_header("Recently Played", None);
    header.append(&link_button(
        ctx,
        "See all",
        Route::RecentlyPlayed,
        Section::RecentlyPlayed,
    ));
    content.append(&header);
    if recent_albums.is_empty() {
        content.append(&empty_label("Nothing played yet. Start a record and it will appear here."));
    } else {
        let shelf = GtkBox::new(Orientation::Horizontal, 12);
        shelf.add_css_class("jg-shelf");
        for album in &recent_albums {
            shelf.append(&album_ref_card(ctx, album, 142));
        }
        content.append(&hscroll(&shelf));
    }

    // ----- Liked Albums -----
    let (header, _) = section_header("Liked Albums", Some(fav_albums.len()));
    header.append(&link_button(
        ctx,
        "See all",
        Route::LikedAlbums,
        Section::LikedAlbums,
    ));
    content.append(&header);
    if fav_albums.is_empty() {
        content.append(&empty_label("No liked albums yet."));
    } else {
        let shelf = GtkBox::new(Orientation::Horizontal, 12);
        shelf.add_css_class("jg-shelf");
        for album in &fav_albums {
            shelf.append(&album_card(ctx, album, 142));
        }
        content.append(&hscroll(&shelf));
    }

    // ----- Liked Songs -----
    let total_liked = fav_tracks.len();
    let (header, count_label) = section_header("Liked Songs", Some(total_liked));
    header.append(&link_button(
        ctx,
        "See all",
        Route::LikedSongs,
        Section::LikedSongs,
    ));
    content.append(&header);
    if fav_tracks.is_empty() {
        content.append(&empty_label("No liked songs yet. Tap a heart on any track."));
    } else {
        let count = Rc::new(Cell::new(total_liked));
        let count_weak = count_label.downgrade();
        let options = TrackListOptions {
            remove_on_unfavorite: true,
            on_tracks_changed: Some(Rc::new(move |_len| {
                let next = count.get().saturating_sub(1);
                count.set(next);
                if let Some(label) = count_weak.upgrade() {
                    label.set_label(&next.to_string());
                    label.set_visible(next > 0);
                }
            })),
            ..TrackListOptions::mixed()
        };
        let preview: Vec<Track> = fav_tracks.into_iter().take(10).collect();
        let list = build_track_list(ctx, preview, options);
        content.append(&list);

        if total_liked > 10 {
            let more = link_button(
                ctx,
                &format!("View all {total_liked} liked songs"),
                Route::LikedSongs,
                Section::LikedSongs,
            );
            more.set_halign(gtk4::Align::Start);
            content.append(&more);
        }
    }
}

fn empty_label(text: &str) -> Label {
    let label = Label::builder()
        .label(text)
        .xalign(0.0)
        .wrap(true)
        .build();
    label.add_css_class("jg-empty");
    label
}
