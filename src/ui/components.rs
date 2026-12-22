//! Shared widgets used by the Home feed and library pages: album cards,
//! playable track lists, favorite toggles, headers, and loading helpers.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use gtk4::prelude::*;
use gtk4::{
    Align, Box as GtkBox, Button, Entry, FlowBox, GestureClick, Label, ListBox, ListBoxRow,
    Orientation, Picture, PolicyType, Popover, ScrolledWindow, SelectionMode,
};

use crate::jellyfin::api::{self, Album, Artist, Track};
use crate::jellyfin::client::Unauthorized;
use crate::playback_controller::AlbumContext;
use crate::ui::nav::{AlbumRef, Route, Section, UiContext};
use crate::ui::spawn_task;

pub fn format_time(seconds: u64) -> String {
    let minutes = seconds / 60;
    let secs = seconds % 60;
    format!("{minutes}:{secs:02}")
}

pub fn join_meta(parts: &[&str]) -> String {
    parts
        .iter()
        .filter(|part| !part.is_empty())
        .copied()
        .collect::<Vec<_>>()
        .join("  ·  ")
}

pub fn clear_box(container: &GtkBox) {
    while let Some(child) = container.first_child() {
        container.remove(&child);
    }
}

pub fn back_button(ctx: &UiContext) -> Button {
    let button = Button::builder()
        .icon_name("go-previous-symbolic")
        .tooltip_text("Back")
        .build();
    button.add_css_class("jg-icon-btn");
    button.add_css_class("jg-back-btn");
    button.set_valign(Align::Center);
    let ctx = ctx.clone();
    button.connect_clicked(move |_| ctx.back());
    button
}

pub struct PageHeader {
    pub root: GtkBox,
    pub actions: GtkBox,
    pub subtitle: Label,
}

pub fn page_header(ctx: &UiContext, title: &str, subtitle: &str) -> PageHeader {
    let root = GtkBox::new(Orientation::Horizontal, 12);
    root.add_css_class("jg-page-header");
    root.set_valign(Align::Center);

    if ctx.nav.can_back() {
        root.append(&back_button(ctx));
    }

    let title_label = Label::builder()
        .label(title)
        .xalign(0.0)
        .ellipsize(gtk4::pango::EllipsizeMode::End)
        .build();
    title_label.add_css_class("jg-page-title");

    let subtitle_label = Label::builder()
        .label(subtitle)
        .xalign(0.0)
        .ellipsize(gtk4::pango::EllipsizeMode::End)
        .visible(!subtitle.is_empty())
        .build();
    subtitle_label.add_css_class("jg-page-subtitle");

    let text = GtkBox::new(Orientation::Vertical, 2);
    text.set_hexpand(true);
    text.set_valign(Align::Center);
    text.append(&title_label);
    text.append(&subtitle_label);
    root.append(&text);

    let actions = GtkBox::new(Orientation::Horizontal, 8);
    actions.add_css_class("jg-page-actions");
    actions.set_valign(Align::Center);
    root.append(&actions);

    PageHeader {
        root,
        actions,
        subtitle: subtitle_label,
    }
}

pub fn section_header(title: &str, count: Option<usize>) -> (GtkBox, Label) {
    let title_label = Label::builder().label(title).xalign(0.0).build();
    title_label.add_css_class("jg-section-title");
    finish_section_header(&title_label, count)
}

/// Like [`section_header`], but the title itself is a button that navigates
/// to `route`, replacing a separate "See all" link.
pub fn linked_section_header(
    ctx: &UiContext,
    title: &str,
    count: Option<usize>,
    route: Route,
    section: Section,
) -> (GtkBox, Label) {
    let title_button = Button::with_label(title);
    title_button.add_css_class("jg-section-title");
    title_button.add_css_class("jg-section-link");
    title_button.set_halign(Align::Start);
    title_button.set_valign(Align::Center);
    {
        let nav = ctx.nav.clone();
        title_button.connect_clicked(move |_| nav.open_root(route.clone(), section.clone()));
    }
    finish_section_header(&title_button, count)
}

fn finish_section_header(title: &impl IsA<gtk4::Widget>, count: Option<usize>) -> (GtkBox, Label) {
    let row = GtkBox::new(Orientation::Horizontal, 8);
    row.add_css_class("jg-section-header");
    row.set_valign(Align::Center);

    row.append(title);

    let count_label = Label::new(None);
    count_label.add_css_class("jg-section-count");
    if let Some(count) = count {
        count_label.set_label(&count.to_string());
        count_label.set_visible(true);
    } else {
        count_label.set_visible(false);
    }
    row.append(&count_label);

    let spacer = GtkBox::new(Orientation::Horizontal, 0);
    spacer.set_hexpand(true);
    row.append(&spacer);

    (row, count_label)
}

pub fn hscroll(content: &impl IsA<gtk4::Widget>) -> ScrolledWindow {
    let scroll = ScrolledWindow::new();
    scroll.set_policy(PolicyType::Automatic, PolicyType::Never);
    scroll.set_propagate_natural_height(true);
    scroll.set_hexpand(true);
    scroll.add_css_class("jg-shelf-scroll");
    scroll.set_child(Some(content));
    scroll
}

/// Loads album artwork through the shared cache without keeping the widget
/// alive through the async callback.
pub fn art_picture(
    art: &crate::ui::art::ArtCache,
    client: &crate::jellyfin::client::Client,
    album_id: Option<&str>,
    size: u32,
    class: &str,
) -> Picture {
    let picture = Picture::new();
    picture.set_content_fit(gtk4::ContentFit::Cover);
    picture.set_can_shrink(true);
    picture.set_size_request(size as i32, size as i32);
    picture.set_halign(Align::Center);
    picture.set_valign(Align::Center);
    picture.add_css_class("jg-cover");
    if !class.is_empty() {
        picture.add_css_class(class);
    }

    if let Some(album_id) = album_id.filter(|id| !id.is_empty()) {
        if let Some(texture) = art.cached(album_id, size) {
            picture.set_paintable(Some(&texture));
        } else {
            let weak = picture.downgrade();
            art.load(client, album_id, size, move |texture| {
                if let (Some(picture), Some(texture)) = (weak.upgrade(), texture) {
                    picture.set_paintable(Some(&texture));
                }
            });
        }
    }
    picture
}

fn update_heart(button: &Button, active: bool) {
    if let Some(label) = button
        .child()
        .and_then(|child| child.downcast::<Label>().ok())
    {
        label.set_label(if active { "♥" } else { "♡" });
    }
    if active {
        button.add_css_class("active");
        button.set_tooltip_text(Some("Remove from Liked Songs"));
    } else {
        button.remove_css_class("active");
        button.set_tooltip_text(Some("Add to Liked Songs"));
    }
}

/// Creates a heart toggle backed by Jellyfin favorites. The button disables
/// itself while the request is in flight and only mutates the local state
/// after the server confirms the change.
pub fn favorite_button<F>(ctx: &UiContext, item_id: &str, initial: bool, on_toggled: F) -> Button
where
    F: Fn(bool) + 'static,
{
    let button = Button::new();
    button.add_css_class("jg-heart-btn");
    button.set_valign(Align::Center);
    button.set_focus_on_click(false);

    let glyph = Label::new(Some(if initial { "♥" } else { "♡" }));
    glyph.add_css_class("jg-heart-glyph");
    button.set_child(Some(&glyph));
    update_heart(&button, initial);

    let state = Rc::new(Cell::new(initial));
    let pending = Rc::new(Cell::new(false));
    let on_toggled = Rc::new(on_toggled);

    let item_id = item_id.to_string();
    let ctx_click = ctx.clone();
    button.connect_clicked(move |clicked| {
        if pending.get() {
            return;
        }
        let next = !state.get();
        pending.set(true);
        clicked.set_sensitive(false);

        let client = ctx_click.client.clone();
        let id = item_id.clone();
        let weak_button = clicked.downgrade();
        let state = state.clone();
        let pending = pending.clone();
        let on_toggled = on_toggled.clone();
        let ctx_done = ctx_click.clone();

        spawn_task(
            async move { api::set_favorite(&client, &id, next).await },
            move |result| {
                pending.set(false);
                let Some(button) = weak_button.upgrade() else {
                    return;
                };
                button.set_sensitive(true);
                match result {
                    Ok(()) => {
                        state.set(next);
                        update_heart(&button, next);
                        on_toggled(next);
                    }
                    Err(err) => {
                        if err.downcast_ref::<Unauthorized>().is_some() {
                            (ctx_done.on_logout)();
                        } else {
                            let message = format!("Could not update favorite: {err:#}");
                            (ctx_done.notice)(Some(&message));
                        }
                    }
                }
            },
        );
    });

    button
}

pub fn mark_now_playing(list: &ListBox, track_id: Option<&str>) {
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

/// How a track list turns row activations and queue actions into playback.
#[derive(Clone)]
pub enum PlaybackSource {
    Mixed,
    Album(AlbumContext),
}

impl PlaybackSource {
    pub fn play(
        &self,
        controller: &crate::playback_controller::PlaybackController,
        tracks: &[Track],
        start: usize,
    ) {
        match self {
            Self::Mixed => controller.play_tracks(tracks, start),
            Self::Album(context) => controller.play_album(context, tracks, start),
        }
    }

    pub fn add_to_queue(
        &self,
        controller: &crate::playback_controller::PlaybackController,
        tracks: &[Track],
    ) {
        match self {
            Self::Mixed => controller.add_tracks_to_queue(tracks),
            Self::Album(context) => controller.add_to_queue(context, tracks),
        }
    }

    pub fn play_next(
        &self,
        controller: &crate::playback_controller::PlaybackController,
        track: &Track,
    ) {
        match self {
            Self::Mixed => controller.play_next_track(track),
            Self::Album(context) => controller.play_next(context, track),
        }
    }
}

#[derive(Clone)]
pub struct TrackListOptions {
    pub show_album: bool,
    pub show_artist: bool,
    pub thumbnails: bool,
    pub remove_on_unfavorite: bool,
    /// Hides the favorite heart and server-only actions, for lists that must
    /// keep working without a connection (the downloads page).
    pub offline: bool,
    pub source: PlaybackSource,
    pub on_tracks_changed: Option<Rc<dyn Fn(usize)>>,
    /// When set, every row gets a remove button that drops the row and hands
    /// the track to this callback (for example, to remove it server-side).
    pub on_remove: Option<Rc<dyn Fn(Track)>>,
}

impl TrackListOptions {
    pub fn mixed() -> Self {
        Self {
            show_album: true,
            show_artist: true,
            thumbnails: true,
            remove_on_unfavorite: false,
            offline: false,
            source: PlaybackSource::Mixed,
            on_tracks_changed: None,
            on_remove: None,
        }
    }

    pub fn album(context: AlbumContext) -> Self {
        Self {
            show_album: false,
            show_artist: false,
            thumbnails: false,
            remove_on_unfavorite: false,
            offline: false,
            source: PlaybackSource::Album(context),
            on_tracks_changed: None,
            on_remove: None,
        }
    }

    /// A local-only list: no hearts, no server-side menu entries.
    pub fn offline() -> Self {
        Self {
            thumbnails: false,
            offline: true,
            ..Self::mixed()
        }
    }
}

/// Builds a playable list of tracks with per-row hearts, artwork, now-playing
/// highlighting, and a right-click Play next / Add to queue menu.
pub fn build_track_list(
    ctx: &UiContext,
    initial_tracks: Vec<Track>,
    options: TrackListOptions,
) -> ListBox {
    let list = ListBox::builder()
        .selection_mode(SelectionMode::Single)
        .build();
    list.add_css_class("jg-list");
    list.add_css_class("jg-track-list");

    let tracks: Rc<RefCell<Vec<Track>>> = Rc::new(RefCell::new(initial_tracks));

    {
        let initial = tracks.borrow().clone();
        for (position, track) in initial.iter().enumerate() {
            let marker = GtkBox::new(Orientation::Vertical, 0);
            marker.add_css_class("jg-row-marker");
            marker.set_size_request(3, 16);
            marker.set_valign(Align::Center);

            let body = GtkBox::new(Orientation::Horizontal, 8);
            body.add_css_class("jg-row-box");

            let index_text = track
                .index_number
                .unwrap_or((position + 1) as i32)
                .to_string();
            let index = Label::builder().label(&index_text).xalign(0.0).build();
            index.add_css_class("jg-row-index");

            let title_label = Label::builder()
                .label(&track.name)
                .xalign(0.0)
                .hexpand(true)
                .ellipsize(gtk4::pango::EllipsizeMode::End)
                .build();
            title_label.add_css_class("jg-row-title");

            let mut secondary_parts: Vec<String> = Vec::new();
            if options.show_artist {
                secondary_parts.push(track.artist_name());
            }
            if options.show_album {
                secondary_parts.push(track.album_name());
            }
            let secondary = if secondary_parts.is_empty() {
                String::new()
            } else {
                secondary_parts.join("  ·  ")
            };

            let text = GtkBox::new(Orientation::Vertical, 0);
            text.set_hexpand(true);
            text.set_valign(Align::Center);
            text.append(&title_label);
            if !secondary.is_empty() {
                let sub = Label::builder()
                    .label(&secondary)
                    .xalign(0.0)
                    .ellipsize(gtk4::pango::EllipsizeMode::End)
                    .build();
                sub.add_css_class("jg-row-sub");
                text.append(&sub);
            }

            body.append(&marker);
            body.append(&index);
            if options.thumbnails {
                let picture = art_picture(
                    &ctx.art,
                    &ctx.client,
                    track.album_id.as_deref(),
                    42,
                    "jg-row-cover",
                );
                picture.set_valign(Align::Center);
                body.append(&picture);
            }
            body.append(&text);

            if let Some(seconds) = track.duration_secs() {
                let duration = Label::builder()
                    .label(format_time(seconds))
                    .xalign(1.0)
                    .width_chars(5)
                    .build();
                duration.add_css_class("jg-row-duration");
                duration.set_valign(Align::Center);
                body.append(&duration);
            }

            let row = ListBoxRow::new();
            row.add_css_class("jg-row");
            row.set_widget_name(&track.id);
            row.set_child(Some(&body));

            if !options.offline {
                let tracks_fav = tracks.clone();
                let row_weak = row.downgrade();
                let list_weak = list.downgrade();
                let options_fav = options.clone();
                let heart = favorite_button(ctx, &track.id, track.is_favorite(), move |favorite| {
                    let Some(row) = row_weak.upgrade() else {
                        return;
                    };
                    let index = row.index();
                    if index < 0 {
                        return;
                    }
                    let index = index as usize;
                    {
                        let mut tracks = tracks_fav.borrow_mut();
                        if let Some(track) = tracks.get_mut(index) {
                            track.user_data.is_favorite = favorite;
                        }
                    }
                    if !favorite && options_fav.remove_on_unfavorite {
                        if let Some(list) = list_weak.upgrade() {
                            if row.parent().is_some() {
                                list.remove(&row);
                            }
                        }
                        {
                            let mut tracks = tracks_fav.borrow_mut();
                            if index < tracks.len() {
                                tracks.remove(index);
                            }
                        }
                        let len = tracks_fav.borrow().len();
                        if let Some(callback) = &options_fav.on_tracks_changed {
                            callback(len);
                        }
                    }
                });
                body.append(&heart);
            }

            if let Some(on_remove) = options.on_remove.clone() {
                let remove = Button::with_label("×");
                remove.add_css_class("jg-queue-remove");
                remove.set_tooltip_text(Some("Remove from the playlist"));
                {
                    let row_weak = row.downgrade();
                    let list_weak = list.downgrade();
                    let track = track.clone();
                    remove.connect_clicked(move |_| {
                        if let (Some(row), Some(list)) = (row_weak.upgrade(), list_weak.upgrade()) {
                            if row.parent().is_some() {
                                list.remove(&row);
                            }
                        }
                        on_remove(track.clone());
                    });
                }
                body.append(&remove);
            }

            list.append(&row);
        }
    }

    // Row activation starts playback of the whole list from that position.
    {
        let tracks = tracks.clone();
        let options = options.clone();
        let controller = ctx.controller.clone();
        list.connect_row_activated(move |_list, row| {
            let index = row.index() as usize;
            let tracks = tracks.borrow();
            if index < tracks.len() {
                options.source.play(&controller, &tracks, index);
            }
        });
    }

    // Right-click: Play next / Add to queue.
    {
        let menu = Popover::new();
        menu.add_css_class("jg-menu");
        menu.set_has_arrow(false);
        // Anchor the menu to the page host instead of the list: a popover
        // parented inside a scrolled area drags the scroll position along
        // when its content changes (e.g. the playlist chooser appearing).
        let anchor: gtk4::Widget = ctx
            .nav
            .host_widget()
            .map(|host| host.upcast())
            .unwrap_or_else(|| list.clone().upcast());
        menu.set_parent(&anchor);
        let menu_box = GtkBox::new(Orientation::Vertical, 2);
        menu.set_child(Some(&menu_box));

        let play_next = Button::with_label("Play next");
        play_next.add_css_class("jg-menu-item");
        let add_queue = Button::with_label("Add to queue");
        add_queue.add_css_class("jg-menu-item");
        let add_playlist = Button::with_label("Add to playlist…");
        add_playlist.add_css_class("jg-menu-item");
        let download = Button::with_label("Download");
        download.add_css_class("jg-menu-item");
        menu_box.append(&play_next);
        menu_box.append(&add_queue);
        // Server-backed actions have no meaning on the downloads page.
        if !options.offline {
            menu_box.append(&add_playlist);
            menu_box.append(&download);
        }

        let target: Rc<RefCell<Option<usize>>> = Rc::new(RefCell::new(None));

        {
            let menu = menu.clone();
            let target = target.clone();
            let list_for_click = list.clone();
            let anchor = anchor.clone();
            let gesture = GestureClick::new();
            gesture.set_button(3);
            gesture.connect_pressed(move |_, _, x, y| {
                let Some(row) = list_for_click.row_at_y(y as i32) else {
                    return;
                };
                // The gesture reports coordinates inside the list; the menu is
                // anchored to the host, so translate across the hierarchy.
                let (px, py) = list_for_click
                    .compute_bounds(&anchor)
                    .map(|bounds| (f64::from(bounds.x()) + x, f64::from(bounds.y()) + y))
                    .unwrap_or((x, y));
                let rect = gtk4::gdk::Rectangle::new(px as i32, py as i32, 1, 1);
                menu.set_pointing_to(Some(&rect));
                *target.borrow_mut() = Some(row.index() as usize);
                menu.popup();
            });
            list.add_controller(gesture);
        }

        // The menu is no longer a child of the list, so tear it down with it.
        {
            let menu = menu.clone();
            list.connect_destroy(move |_| {
                menu.popdown();
                menu.unparent();
            });
        }

        {
            let controller = ctx.controller.clone();
            let options = options.clone();
            let tracks = tracks.clone();
            let target = target.clone();
            let menu = menu.clone();
            play_next.connect_clicked(move |_| {
                menu.popdown();
                let Some(index) = *target.borrow() else {
                    return;
                };
                let tracks = tracks.borrow();
                if let Some(track) = tracks.get(index) {
                    options.source.play_next(&controller, track);
                }
            });
        }
        {
            let controller = ctx.controller.clone();
            let options = options.clone();
            let tracks = tracks.clone();
            let target = target.clone();
            let menu = menu.clone();
            add_queue.connect_clicked(move |_| {
                menu.popdown();
                let Some(index) = *target.borrow() else {
                    return;
                };
                let tracks = tracks.borrow();
                if let Some(track) = tracks.get(index) {
                    options
                        .source
                        .add_to_queue(&controller, std::slice::from_ref(track));
                }
            });
        }
        {
            let ctx = ctx.clone();
            let tracks = tracks.clone();
            let target = target.clone();
            let menu = menu.clone();
            let menu_box = menu_box.clone();
            add_playlist.connect_clicked(move |_| {
                let Some(index) = *target.borrow() else {
                    return;
                };
                let track = tracks.borrow().get(index).cloned();
                if let Some(track) = track {
                    show_playlist_chooser(&ctx, &menu, &menu_box, &track);
                }
            });
        }
        {
            let ctx = ctx.clone();
            let tracks = tracks.clone();
            let target = target.clone();
            let menu = menu.clone();
            download.connect_clicked(move |_| {
                menu.popdown();
                let Some(index) = *target.borrow() else {
                    return;
                };
                let track = tracks.borrow().get(index).cloned();
                if let Some(track) = track {
                    let client = ctx.client.clone();
                    ctx.downloads
                        .download_tracks(&client, std::slice::from_ref(&track));
                }
            });
        }
    }

    // Now-playing highlight.
    let weak_list = list.downgrade();
    ctx.bus.subscribe(move |snapshot| {
        if let Some(list) = weak_list.upgrade() {
            mark_now_playing(
                &list,
                snapshot
                    .current_item()
                    .map(|item| item.track.track_id.as_str()),
            );
        }
    });
    mark_now_playing(
        &list,
        ctx.controller
            .snapshot()
            .current_item()
            .map(|item| item.track.track_id.as_str()),
    );

    list
}

/// Downloads every track in `tracks` and reflects the store's live state:
/// "Download", "Downloading… done/total", or "Downloaded".
pub fn download_button(
    downloads: &Rc<crate::downloads::Downloads>,
    client: &crate::jellyfin::client::Client,
    tracks: Rc<Vec<Track>>,
) -> Button {
    let button = Button::with_label("Download");
    button.add_css_class("jg-btn");
    button.add_css_class("jg-download-btn");

    let update = {
        let button = button.downgrade();
        let downloads = downloads.clone();
        let tracks = tracks.clone();
        move || {
            let Some(button) = button.upgrade() else {
                return;
            };
            let total = tracks.len();
            let done = tracks
                .iter()
                .filter(|track| downloads.is_downloaded(&track.id))
                .count();
            let active = tracks.iter().any(|track| downloads.is_active(&track.id));
            let (label, sensitive) = if total > 0 && done == total {
                ("Downloaded".to_string(), false)
            } else if active {
                (format!("Downloading… {done}/{total}"), false)
            } else if done > 0 {
                (format!("Download ({done}/{total})"), true)
            } else {
                ("Download".to_string(), true)
            };
            button.set_label(&label);
            button.set_sensitive(sensitive);
        }
    };
    update();
    let watch = downloads.watch(update);
    // The subscription lives exactly as long as the button.
    let watch_slot = Rc::new(RefCell::new(Some(watch)));
    button.connect_destroy(move |_| {
        watch_slot.borrow_mut().take();
    });

    {
        let downloads = downloads.clone();
        let client = client.clone();
        button.connect_clicked(move |_| {
            downloads.download_tracks(&client, tracks.as_slice());
        });
    }
    button
}

fn report_playlist_error(ctx: &UiContext, action: &str, err: &anyhow::Error) {
    if err.downcast_ref::<Unauthorized>().is_some() {
        (ctx.on_logout)();
    } else {
        let message = format!("Could not {action}: {err:#}");
        (ctx.notice)(Some(&message));
    }
}

/// Replaces the track context menu with a Jellyfin playlist picker for
/// `track`: create a new playlist seeded with it, or append it to one.
fn show_playlist_chooser(ctx: &UiContext, menu: &Popover, menu_box: &GtkBox, track: &Track) {
    while let Some(child) = menu_box.first_child() {
        menu_box.remove(&child);
    }

    let heading = Label::builder()
        .label("Add to playlist")
        .xalign(0.0)
        .build();
    heading.add_css_class("jg-menu-heading");
    menu_box.append(&heading);

    let entry = Entry::new();
    entry.set_placeholder_text(Some("New playlist name"));
    entry.set_hexpand(true);
    let create = Button::with_label("Create");
    create.add_css_class("jg-menu-item");
    let new_row = GtkBox::new(Orientation::Horizontal, 6);
    new_row.append(&entry);
    new_row.append(&create);
    menu_box.append(&new_row);

    let track_id = track.id.clone();

    {
        let ctx = ctx.clone();
        let menu = menu.downgrade();
        let track_id = track_id.clone();
        create.connect_clicked(move |_| {
            let name = entry.text().to_string();
            let name = name.trim().to_string();
            if name.is_empty() {
                return;
            }
            if let Some(menu) = menu.upgrade() {
                menu.popdown();
            }
            let client = ctx.client.clone();
            let ctx_done = ctx.clone();
            let track_id = track_id.clone();
            spawn_task(
                async move {
                    api::create_playlist(&client, &name, std::slice::from_ref(&track_id)).await
                },
                move |result| match result {
                    Ok(_) => ctx_done.nav.refresh_playlists(),
                    Err(err) => report_playlist_error(&ctx_done, "create playlist", &err),
                },
            );
        });
    }

    let client = ctx.client.clone();
    let ctx_done = ctx.clone();
    let weak_box = menu_box.downgrade();
    let weak_menu = menu.downgrade();
    spawn_task(
        async move { api::get_playlists(&client).await },
        move |result| {
            let Some(menu_box) = weak_box.upgrade() else {
                return;
            };
            match result {
                Ok(playlists) => {
                    if playlists.is_empty() {
                        let empty = Label::builder()
                            .label("No playlists yet")
                            .xalign(0.0)
                            .build();
                        empty.add_css_class("jg-empty");
                        menu_box.append(&empty);
                    }
                    for playlist in playlists {
                        let button = Button::with_label(&playlist.name);
                        button.add_css_class("jg-menu-item");
                        button.set_halign(Align::Fill);
                        {
                            let ctx = ctx_done.clone();
                            let weak_menu = weak_menu.clone();
                            let track_id = track_id.clone();
                            let playlist_id = playlist.id.clone();
                            button.connect_clicked(move |_| {
                                if let Some(menu) = weak_menu.upgrade() {
                                    menu.popdown();
                                }
                                let client = ctx.client.clone();
                                let ctx_done = ctx.clone();
                                let track_id = track_id.clone();
                                let playlist_id = playlist_id.clone();
                                spawn_task(
                                    async move {
                                        api::add_to_playlist(
                                            &client,
                                            &playlist_id,
                                            std::slice::from_ref(&track_id),
                                        )
                                        .await
                                    },
                                    move |result| {
                                        if let Err(err) = result {
                                            report_playlist_error(
                                                &ctx_done,
                                                "add to playlist",
                                                &err,
                                            );
                                        }
                                    },
                                );
                            });
                        }
                        menu_box.append(&button);
                    }
                }
                Err(err) => {
                    let label = Label::builder()
                        .label("Could not load playlists")
                        .xalign(0.0)
                        .build();
                    label.add_css_class("jg-empty");
                    menu_box.append(&label);
                    report_playlist_error(&ctx_done, "load playlists", &err);
                }
            }
        },
    );
}

pub fn album_ref_card(ctx: &UiContext, album: &AlbumRef, size: u32) -> Button {
    let button = Button::new();
    button.add_css_class("jg-album-card");
    button.set_valign(Align::Start);
    button.set_tooltip_text(Some(&format!("{} — {}", album.name, album.artist)));

    let body = GtkBox::new(Orientation::Vertical, 6);
    body.add_css_class("jg-card-box");
    let cover = art_picture(
        &ctx.art,
        &ctx.client,
        Some(&album.id),
        size,
        "jg-card-cover",
    );
    body.append(&cover);

    // Captions sit centered under the artwork and are capped to roughly the
    // cover width: without a cap, one very long album title widens every card
    // (the grid is homogeneous) and only two fit per row.
    let title = Label::builder()
        .label(&album.name)
        .xalign(0.5)
        .ellipsize(gtk4::pango::EllipsizeMode::End)
        .max_width_chars(((size / 7).max(10)) as i32)
        .build();
    title.add_css_class("jg-card-title");
    let artist = Label::builder()
        .label(&album.artist)
        .xalign(0.5)
        .ellipsize(gtk4::pango::EllipsizeMode::End)
        .max_width_chars(((size / 6).max(10)) as i32)
        .build();
    artist.add_css_class("jg-card-artist");
    body.append(&title);
    body.append(&artist);
    button.set_child(Some(&body));

    let ctx_click = ctx.clone();
    let album = album.clone();
    button.connect_clicked(move |_| ctx_click.navigate(Route::Album(album.clone())));
    button
}

pub fn album_card(ctx: &UiContext, album: &Album, size: u32) -> Button {
    album_ref_card(ctx, &AlbumRef::from_album(album), size)
}

pub fn album_grid(ctx: &UiContext, albums: &[Album], size: u32) -> FlowBox {
    let grid = FlowBox::new();
    grid.add_css_class("jg-card-grid");
    grid.set_selection_mode(SelectionMode::None);
    grid.set_homogeneous(true);
    grid.set_min_children_per_line(2);
    grid.set_max_children_per_line(6);
    grid.set_column_spacing(14);
    grid.set_row_spacing(14);
    grid.set_valign(Align::Start);
    for album in albums {
        grid.append(&album_card(ctx, album, size));
    }
    grid
}

pub fn artist_tile(ctx: &UiContext, artist: &Artist) -> Button {
    let button = Button::new();
    button.add_css_class("jg-artist-tile");
    button.set_tooltip_text(Some(&artist.name));
    button.set_valign(Align::Start);

    let body = GtkBox::new(Orientation::Vertical, 6);
    body.add_css_class("jg-artist-tile-box");
    let avatar = GtkBox::new(Orientation::Vertical, 0);
    avatar.add_css_class("jg-artist-avatar");
    avatar.set_size_request(104, 104);
    avatar.set_halign(Align::Center);
    avatar.set_valign(Align::Center);
    let icon = gtk4::Image::from_icon_name("system-users-symbolic");
    icon.add_css_class("jg-artist-icon");
    icon.set_size_request(38, 38);
    avatar.append(&icon);

    // Artists are Jellyfin items too, so the shared art cache can fetch their
    // primary image; the silhouette stays when the server has none.
    {
        let avatar_weak = avatar.downgrade();
        ctx.art.load(&ctx.client, &artist.id, 208, move |texture| {
            let (Some(avatar), Some(texture)) = (avatar_weak.upgrade(), texture) else {
                return;
            };
            while let Some(child) = avatar.first_child() {
                avatar.remove(&child);
            }
            let photo = gtk4::Image::from_paintable(Some(&texture));
            photo.set_pixel_size(104);
            photo.add_css_class("jg-artist-photo");
            avatar.append(&photo);
        });
    }
    body.append(&avatar);

    let name = Label::builder()
        .label(&artist.name)
        .xalign(0.5)
        .ellipsize(gtk4::pango::EllipsizeMode::End)
        .max_width_chars(16)
        .build();
    name.add_css_class("jg-artist-name");
    body.append(&name);
    button.set_child(Some(&body));

    let ctx_click = ctx.clone();
    let id = artist.id.clone();
    let name = artist.name.clone();
    button.connect_clicked(move |_| {
        ctx_click.navigate(Route::Artist {
            id: id.clone(),
            name: name.clone(),
        })
    });
    button
}

pub fn artist_grid(ctx: &UiContext, artists: &[Artist]) -> FlowBox {
    let grid = FlowBox::new();
    grid.add_css_class("jg-card-grid");
    grid.set_selection_mode(SelectionMode::None);
    grid.set_homogeneous(true);
    grid.set_min_children_per_line(2);
    grid.set_max_children_per_line(5);
    grid.set_column_spacing(14);
    grid.set_row_spacing(14);
    grid.set_valign(Align::Start);
    for artist in artists {
        grid.append(&artist_tile(ctx, artist));
    }
    grid
}

pub fn playlist_row(ctx: &UiContext, id: &str, name: &str, subtitle: &str) -> Button {
    let button = Button::new();
    button.add_css_class("jg-result-btn");
    button.set_halign(Align::Fill);

    let body = GtkBox::new(Orientation::Horizontal, 9);
    let icon = gtk4::Image::from_icon_name("view-list-symbolic");
    icon.add_css_class("jg-nav-icon");
    let text = GtkBox::new(Orientation::Vertical, 0);
    text.set_hexpand(true);
    let title = Label::builder()
        .label(if name.trim().is_empty() {
            "Untitled playlist"
        } else {
            name
        })
        .xalign(0.0)
        .ellipsize(gtk4::pango::EllipsizeMode::End)
        .build();
    title.add_css_class("jg-result-title");
    text.append(&title);
    if !subtitle.is_empty() {
        let sub = Label::builder()
            .label(subtitle)
            .xalign(0.0)
            .ellipsize(gtk4::pango::EllipsizeMode::End)
            .build();
        sub.add_css_class("jg-result-sub");
        text.append(&sub);
    }
    body.append(&icon);
    body.append(&text);
    button.set_child(Some(&body));

    let ctx_click = ctx.clone();
    let route_id = id.to_string();
    let route_name = if name.trim().is_empty() {
        "Untitled playlist".to_string()
    } else {
        name.to_string()
    };
    button.connect_clicked(move |_| {
        ctx_click.navigate(Route::Playlist(crate::ui::nav::PlaylistRef {
            id: route_id.clone(),
            name: route_name.clone(),
        }))
    });
    button
}

pub fn unique_recent_albums(tracks: &[Track], max: usize) -> Vec<AlbumRef> {
    let mut seen = std::collections::HashSet::new();
    let mut albums = Vec::new();
    for track in tracks {
        let Some(album) = AlbumRef::from_track(track) else {
            continue;
        };
        if seen.insert(album.id.clone()) {
            albums.push(album);
            if albums.len() >= max {
                break;
            }
        }
    }
    albums
}
