//! Discover: search MusicBrainz through Lidarr and request downloads.
//!
//! Results already in the Jellyfin library link to their album page; the rest
//! can be requested, which adds the artist/album to Lidarr (when needed) and
//! starts a download search.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::time::Duration;

use gtk4::prelude::*;
use gtk4::{Box as GtkBox, Button, Entry, Image, Label, Orientation, PolicyType, ScrolledWindow};

use crate::config;
use crate::jellyfin::api::{self, Album};
use crate::lidarr::{self, AlbumState, LookupAlbum, RequestDefaults};
use crate::ui::components;
use crate::ui::nav::{AlbumRef, Route, UiContext};
use crate::ui::spawn_task;

const COVER_SIZE: i32 = 48;
const SEARCH_DEBOUNCE: Duration = Duration::from_millis(400);

type CoverCache = Rc<RefCell<HashMap<String, gtk4::gdk::Texture>>>;

pub fn build(ctx: &UiContext) -> gtk4::Widget {
    let scroll = ScrolledWindow::new();
    scroll.set_policy(PolicyType::Never, PolicyType::Automatic);
    scroll.set_hexpand(true);
    scroll.set_vexpand(true);
    scroll.add_css_class("jg-page-scroll");

    let content = GtkBox::new(Orientation::Vertical, 16);
    content.add_css_class("jg-page-content");

    let header = components::page_header(
        ctx,
        "Discover",
        "Search MusicBrainz and request downloads through Lidarr",
    );
    content.append(&header.root);

    let body = GtkBox::new(Orientation::Vertical, 12);
    body.add_css_class("jg-page-body");
    content.append(&body);

    let search = Entry::new();
    search.set_placeholder_text(Some("Search an album or artist…"));
    search.add_css_class("jg-discover-search");
    search.set_hexpand(true);
    body.append(&search);

    let status = Label::builder().label("").xalign(0.0).wrap(true).build();
    status.add_css_class("jg-empty");
    status.set_visible(false);
    body.append(&status);

    let results = GtkBox::new(Orientation::Vertical, 2);
    results.add_css_class("jg-discover-results");
    body.append(&results);

    scroll.set_child(Some(&content));

    // ----- search wiring -----
    let generation = Rc::new(Cell::new(0u64));
    let pending: Rc<RefCell<Option<glib::SourceId>>> = Rc::new(RefCell::new(None));
    let cover_cache: CoverCache = Rc::new(RefCell::new(HashMap::new()));
    {
        let ctx = ctx.clone();
        let results = results.clone();
        let status = status.clone();
        let generation = generation.clone();
        let pending = pending.clone();
        let cover_cache = cover_cache.clone();
        let scroll_weak = scroll.downgrade();
        search.connect_changed(move |entry| {
            let term = entry.text().trim().to_string();
            if let Some(source) = pending.borrow_mut().take() {
                source.remove();
            }
            let ctx = ctx.clone();
            let results = results.clone();
            let status = status.clone();
            let generation = generation.clone();
            let cover_cache = cover_cache.clone();
            let scroll_weak = scroll_weak.clone();
            let pending_for_timeout = pending.clone();
            let id = glib::timeout_add_local(SEARCH_DEBOUNCE, move || {
                // The source is gone once this runs; forgetting the id here
                // would make the next keystroke remove a dead source, which
                // panics.
                pending_for_timeout.borrow_mut().take();
                run_search(
                    &ctx,
                    &term,
                    &results,
                    &status,
                    &generation,
                    &cover_cache,
                    &scroll_weak,
                );
                glib::ControlFlow::Break
            });
            *pending.borrow_mut() = Some(id);
        });
    }

    scroll.upcast()
}

/// Looks the term up in Lidarr and the Jellyfin library, then fills the list.
fn run_search(
    ctx: &UiContext,
    term: &str,
    results: &GtkBox,
    status: &Label,
    generation: &Rc<Cell<u64>>,
    cover_cache: &CoverCache,
    scroll: &glib::WeakRef<ScrolledWindow>,
) {
    components::clear_box(results);
    if term.is_empty() {
        status.set_visible(false);
        return;
    }
    let settings = config::load_settings();
    let Some(client) = lidarr::Client::from_settings(&settings) else {
        status.set_label("Connect Lidarr in Settings → Music requests to search for downloads.");
        status.set_visible(true);
        return;
    };

    let gen = generation.get().wrapping_add(1);
    generation.set(gen);
    status.set_label("Searching…");
    status.set_visible(true);

    let jf_client = ctx.client.clone();
    let term_owned = term.to_string();
    let generation_done = generation.clone();
    let results_done = results.clone();
    let status_done = status.clone();
    let ctx_done = ctx.clone();
    let cover_cache = cover_cache.clone();
    let scroll = scroll.clone();
    spawn_task(
        async move {
            let lidarr_result = client.album_lookup(&term_owned).await;
            let library_result = api::search_albums(&jf_client, &term_owned).await;
            // What Lidarr already has or is fetching, so the buttons can say so.
            let states = match &lidarr_result {
                Ok(albums) => lidarr::album_states(&client, albums).await,
                Err(_) => std::collections::HashMap::new(),
            };
            (lidarr_result, library_result, states)
        },
        move |(lidarr_result, library_result, states)| {
            if generation_done.get() != gen || scroll.upgrade().is_none() {
                return;
            }
            let library = library_result.unwrap_or_default();
            match lidarr_result {
                Ok(albums) => {
                    if albums.is_empty() {
                        status_done.set_label("No matches in MusicBrainz.");
                        status_done.set_visible(true);
                        return;
                    }
                    status_done.set_visible(false);
                    let lidarr_ready =
                        RequestDefaults::from_settings(&config::load_settings()).is_some();
                    for album in albums {
                        let matched = library_match(&library, &album);
                        let state = states
                            .get(&album.foreign_album_id)
                            .copied()
                            .unwrap_or(AlbumState::New);
                        let row = result_row(
                            &ctx_done,
                            &album,
                            matched.as_ref(),
                            state,
                            lidarr_ready,
                            &cover_cache,
                        );
                        results_done.append(&row);
                    }
                }
                Err(err) => {
                    status_done.set_label(&format!("Could not search Lidarr: {err:#}"));
                    status_done.set_visible(true);
                }
            }
        },
    );
}

/// One lookup result: cover, title, artist, and either an "In library" link
/// or a Request button.
fn result_row(
    ctx: &UiContext,
    album: &LookupAlbum,
    library: Option<&Album>,
    state: AlbumState,
    lidarr_ready: bool,
    cover_cache: &CoverCache,
) -> GtkBox {
    let row = GtkBox::new(Orientation::Horizontal, 10);
    row.add_css_class("jg-discover-row");

    let cover = Image::new();
    cover.set_pixel_size(COVER_SIZE);
    cover.set_valign(gtk4::Align::Center);
    cover.add_css_class("jg-discover-cover");
    if let Some(url) = album.cover_url() {
        load_cover(&cover, url, cover_cache);
    }
    row.append(&cover);

    let text = GtkBox::new(Orientation::Vertical, 1);
    text.set_hexpand(true);
    text.set_valign(gtk4::Align::Center);

    let title = Label::builder()
        .label(&album.title)
        .xalign(0.0)
        .ellipsize(gtk4::pango::EllipsizeMode::End)
        .build();
    title.add_css_class("jg-discover-title");
    text.append(&title);

    let mut meta_parts: Vec<String> = Vec::new();
    if !album.artist_name().is_empty() {
        meta_parts.push(album.artist_name().to_string());
    }
    if let Some(year) = album.year() {
        meta_parts.push(year.to_string());
    }
    if !album.album_type.is_empty() {
        meta_parts.push(album.album_type.clone());
    }
    if !album.disambiguation.is_empty() {
        meta_parts.push(format!("({})", album.disambiguation));
    }
    let meta = Label::builder()
        .label(meta_parts.join("  ·  "))
        .xalign(0.0)
        .ellipsize(gtk4::pango::EllipsizeMode::End)
        .build();
    meta.add_css_class("jg-discover-meta");
    text.append(&meta);
    row.append(&text);

    let action = Button::with_label("Request");
    action.add_css_class("jg-btn");
    match library {
        Some(existing) => {
            action.set_label("In library");
            action.add_css_class("jg-btn-primary");
            let ctx = ctx.clone();
            let album = existing.clone();
            action.connect_clicked(move |_| {
                ctx.navigate(Route::Album(AlbumRef::from_album(&album)));
            });
        }
        None => match state {
            AlbumState::Downloaded => {
                action.set_label("Downloaded");
                action.set_sensitive(false);
                action.set_tooltip_text(Some("Lidarr already has every track"));
            }
            AlbumState::Downloading => {
                action.set_label("Downloading");
                action.set_sensitive(false);
                action.set_tooltip_text(Some("Lidarr is downloading this album"));
            }
            AlbumState::Monitored | AlbumState::New => {
                if state == AlbumState::Monitored {
                    action.set_label("Search");
                    action.set_tooltip_text(Some("Already in Lidarr - search again"));
                }
                if !lidarr_ready {
                    action.set_sensitive(false);
                    action.set_tooltip_text(Some(
                        "Choose a root folder and profiles in Settings → Music requests",
                    ));
                } else {
                    let ctx = ctx.clone();
                    let album = album.clone();
                    action.connect_clicked(move |button| {
                        request(ctx.clone(), album.clone(), button);
                    });
                }
            }
        },
    }
    row.append(&action);
    row
}

/// Sends a download request for one album, reflecting progress on the button.
fn request(ctx: UiContext, album: LookupAlbum, button: &Button) {
    let settings = config::load_settings();
    let Some(client) = lidarr::Client::from_settings(&settings) else {
        (ctx.notice)(Some("Connect Lidarr in Settings → Music requests."));
        return;
    };
    let Some(defaults) = RequestDefaults::from_settings(&settings) else {
        (ctx.notice)(Some(
            "Choose a root folder and profiles in Settings → Music requests.",
        ));
        return;
    };

    button.set_sensitive(false);
    button.set_label("Requesting…");
    let button_done = button.downgrade();
    let ctx_done = ctx.clone();
    spawn_task(
        async move { lidarr::request_album(&client, &album, &defaults).await },
        move |result| match result {
            Ok(()) => {
                if let Some(button) = button_done.upgrade() {
                    button.set_label("Requested");
                }
            }
            Err(err) => {
                if let Some(button) = button_done.upgrade() {
                    button.set_label("Request");
                    button.set_sensitive(true);
                }
                let message = format!("Could not request the album: {err:#}");
                (ctx_done.notice)(Some(&message));
            }
        },
    );
}

/// A Jellyfin album matching a lookup result: by MusicBrainz id when the
/// library has one, else by normalized title and artist.
fn library_match(library: &[Album], result: &LookupAlbum) -> Option<Album> {
    library
        .iter()
        .find(|album| {
            if let Some(mbid) = album.provider_ids.get("MusicBrainzAlbum") {
                if !result.foreign_album_id.is_empty() && *mbid == result.foreign_album_id {
                    return true;
                }
            }
            let title = normalize(&album.name);
            if title.is_empty() || title != normalize(&result.title) {
                return false;
            }
            let artist = normalize(&album.artist_name());
            let wanted = normalize(result.artist_name());
            wanted.is_empty() || artist.contains(&wanted) || wanted.contains(&artist)
        })
        .cloned()
}

fn normalize(text: &str) -> String {
    text.chars()
        .filter(|ch| ch.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

/// Loads a remote cover, caching the decoded texture per URL.
fn load_cover(image: &Image, url: &str, cache: &CoverCache) {
    if let Some(texture) = cache.borrow().get(url) {
        image.set_paintable(Some(texture));
        return;
    }
    let url = url.to_string();
    let weak = image.downgrade();
    let cache = cache.clone();
    spawn_task(
        async move {
            // Decoding happens on the main thread: GDK textures are not Send.
            let bytes = match reqwest::get(&url).await {
                Ok(response) if response.status().is_success() => {
                    response.bytes().await.ok().map(|bytes| bytes.to_vec())
                }
                _ => None,
            };
            (url, bytes)
        },
        move |(url, bytes)| {
            let Some(bytes) = bytes else {
                return;
            };
            let Ok(texture) = gtk4::gdk::Texture::from_bytes(&glib::Bytes::from(&bytes)) else {
                return;
            };
            cache.borrow_mut().insert(url, texture.clone());
            if let Some(image) = weak.upgrade() {
                image.set_paintable(Some(&texture));
            }
        },
    );
}
