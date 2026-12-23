//! Shared widgets used by the Home feed and library pages: album cards,
//! playable track lists, favorite toggles, headers, and loading helpers.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use gtk4::prelude::*;
use gtk4::{
    Align, Box as GtkBox, Button, Entry, EventControllerMotion, EventControllerScroll,
    EventControllerScrollFlags, FlowBox, GestureClick, Image, Label, ListBox, ListBoxRow,
    Orientation, Overlay, Picture, PolicyType, ScrolledWindow, SelectionMode,
};

use crate::jellyfin::api::{self, Album, Artist, Track};
use crate::jellyfin::client::Unauthorized;
use crate::playback_controller::AlbumContext;
use crate::ui::nav::{AlbumRef, Route, Section, UiContext};
use crate::ui::spawn_task;
use crate::ui::track_menu::TrackMenu;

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

/// A horizontal shelf with no visible scrollbar. Chevron buttons overlay the
/// row edges while the pointer hovers it, scrolling one page per click.
pub fn hscroll(content: &impl IsA<gtk4::Widget>) -> gtk4::Widget {
    let scroll = ScrolledWindow::new();
    scroll.set_policy(PolicyType::Automatic, PolicyType::Never);
    scroll.set_propagate_natural_height(true);
    scroll.set_hexpand(true);
    scroll.add_css_class("jg-shelf-scroll");
    scroll.set_child(Some(content));

    let overlay = Overlay::new();
    overlay.set_child(Some(&scroll));
    overlay.set_hexpand(true);

    // The row pages only through its arrows: wheel notches and trackpad
    // swipes over it go to the page instead of nudging the shelf sideways.
    {
        let wheel = EventControllerScroll::new(EventControllerScrollFlags::BOTH_AXES);
        wheel.set_propagation_phase(gtk4::PropagationPhase::Capture);
        let overlay_weak = overlay.downgrade();
        wheel.connect_scroll(move |_controller, dx, dy| {
            if dx.abs() <= dy.abs() {
                if let Some(page) = overlay_weak
                    .upgrade()
                    .and_then(|overlay| overlay.ancestor(ScrolledWindow::static_type()))
                    .and_downcast::<ScrolledWindow>()
                {
                    let adjustment = page.vadjustment();
                    let max = (adjustment.upper() - adjustment.page_size()).max(adjustment.lower());
                    adjustment
                        .set_value((adjustment.value() + dy * 50.0).clamp(adjustment.lower(), max));
                }
            }
            gtk4::glib::Propagation::Stop
        });
        overlay.add_controller(wheel);
    }

    let adjustment = scroll.hadjustment();

    let arrow = |icon_name: &str, align: Align| {
        let image = Image::from_icon_name(icon_name);
        let button = Button::new();
        button.add_css_class("jg-shelf-arrow");
        button.set_halign(align);
        button.set_valign(Align::Center);
        button.set_margin_start(8);
        button.set_margin_end(8);
        button.set_visible(false);
        button.set_child(Some(&image));
        button
    };
    let left = arrow("go-previous-symbolic", Align::Start);
    let right = arrow("go-next-symbolic", Align::End);
    overlay.add_overlay(&left);
    overlay.add_overlay(&right);

    // One easing tick callback per shelf: clicks only move the target, so
    // repeated clicks never start competing animations.
    let target = Rc::new(Cell::new(adjustment.value()));
    let ticking = Rc::new(Cell::new(false));
    let scroll_by: Rc<dyn Fn(f64)> = {
        let overlay = overlay.clone();
        let adjustment = adjustment.clone();
        let target = target.clone();
        let ticking = ticking.clone();
        Rc::new(move |direction: f64| {
            let step = (adjustment.page_size() * 0.8).max(140.0);
            let max = (adjustment.upper() - adjustment.page_size()).max(adjustment.lower());
            target.set((target.get() + direction * step).clamp(adjustment.lower(), max));
            if ticking.replace(true) {
                return;
            }
            let adjustment = adjustment.clone();
            let target = target.clone();
            let ticking = ticking.clone();
            overlay.add_tick_callback(move |_widget, _clock| {
                let goal = target.get();
                let delta = goal - adjustment.value();
                if delta.abs() < 0.5 && goal == target.get() {
                    adjustment.set_value(goal);
                    ticking.set(false);
                    return gtk4::glib::ControlFlow::Break;
                }
                adjustment.set_value(adjustment.value() + delta * 0.3);
                gtk4::glib::ControlFlow::Continue
            });
        })
    };
    for (button, direction) in [(&left, -1.0), (&right, 1.0)] {
        let scroll_by = scroll_by.clone();
        button.connect_clicked(move |_| scroll_by(direction));
    }

    // Arrows show only while hovering, and only where there is more to see.
    let hovered = Rc::new(Cell::new(false));
    let update = {
        let left = left.clone();
        let right = right.clone();
        let adjustment = adjustment.clone();
        let hovered = hovered.clone();
        Rc::new(move || {
            let lower = adjustment.lower();
            let max = (adjustment.upper() - adjustment.page_size()).max(lower);
            let value = adjustment.value();
            let scrollable = max > lower + 1.0;
            let hovered = hovered.get();
            left.set_visible(hovered && scrollable && value > lower + 1.0);
            right.set_visible(hovered && scrollable && value < max - 1.0);
        })
    };
    {
        let motion = EventControllerMotion::new();
        {
            let hovered = hovered.clone();
            let update = update.clone();
            motion.connect_enter(move |_, _, _| {
                hovered.set(true);
                update();
            });
        }
        {
            let hovered = hovered.clone();
            let update = update.clone();
            motion.connect_leave(move |_| {
                hovered.set(false);
                update();
            });
        }
        overlay.add_controller(motion);
    }
    {
        let update = update.clone();
        adjustment.connect_value_changed(move |_| update());
    }
    {
        let update = update.clone();
        adjustment.connect_changed(move |_| update());
    }

    overlay.upcast()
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

fn update_heart(button: &Button, active: bool, collection: &str) {
    if let Some(label) = button
        .child()
        .and_then(|child| child.downcast::<Label>().ok())
    {
        label.set_label(if active { "♥" } else { "♡" });
    }
    if active {
        button.add_css_class("active");
        button.set_tooltip_text(Some(&format!("Remove from {collection}")));
    } else {
        button.remove_css_class("active");
        button.set_tooltip_text(Some(&format!("Add to {collection}")));
    }
}

/// Creates a heart toggle backed by Jellyfin favorites. `collection` names the
/// liked list the item belongs to (e.g. "Liked Songs", "Liked Albums") for the
/// tooltip. The button disables itself while the request is in flight and only
/// mutates the local state after the server confirms the change.
pub fn favorite_button<F>(
    ctx: &UiContext,
    item_id: &str,
    initial: bool,
    collection: &str,
    on_toggled: F,
) -> Button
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
    update_heart(&button, initial, collection);

    let state = Rc::new(Cell::new(initial));
    let pending = Rc::new(Cell::new(false));
    let on_toggled = Rc::new(on_toggled);

    let collection = collection.to_string();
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
        let collection = collection.clone();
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
                        update_heart(&button, next, &collection);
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

/// Finds the row showing a track, by the item id stored in its widget name.
fn row_for_track(list: &ListBox, track_id: &str) -> Option<ListBoxRow> {
    let mut child = list.first_child();
    while let Some(widget) = child {
        let next = widget.next_sibling();
        if let Some(row) = widget.downcast_ref::<ListBoxRow>() {
            if row.widget_name() == track_id {
                return Some(row.clone());
            }
        }
        child = next;
    }
    None
}

/// Fills or dims the little heart next to a row's duration.
fn set_row_liked(row: &ListBoxRow, liked: bool) {
    fn find(widget: &gtk4::Widget) -> Option<Button> {
        if widget.has_css_class("jg-row-like") {
            return widget.clone().downcast::<Button>().ok();
        }
        let mut child = widget.first_child();
        while let Some(node) = child {
            if let Some(found) = find(&node) {
                return Some(found);
            }
            child = node.next_sibling();
        }
        None
    }
    if let Some(heart) = row.child().and_then(|body| find(&body)) {
        if liked {
            heart.add_css_class("liked");
        } else {
            heart.remove_css_class("liked");
        }
        heart.set_tooltip_text(Some(if liked { "Unlike" } else { "Like" }));
    }
}

/// Toggles the like for the track at `index`: the Liked Songs favorite and
/// the thumbs rating move together, and every heart for the track updates.
fn toggle_like(
    ctx: &UiContext,
    list: &ListBox,
    tracks: &Rc<RefCell<Vec<Track>>>,
    options: &TrackListOptions,
    index: usize,
) {
    let Some(track) = tracks.borrow().get(index).cloned() else {
        return;
    };
    let next = !track.is_favorite();
    let rating = if next { Some(true) } else { None };
    let item_id = track.id.clone();
    let client = ctx.client.clone();
    let ctx_done = ctx.clone();
    let tracks = tracks.clone();
    let list = list.clone();
    let options = options.clone();
    spawn_task(
        async move { api::set_liked(&client, &track.id, next).await },
        move |result| match result {
            Ok(()) => {
                if let Some(track) = tracks.borrow_mut().get_mut(index) {
                    track.user_data.is_favorite = next;
                    track.user_data.likes = rating;
                }
                ctx_done.liked.set(&item_id, next);
                if !next && options.remove_on_unfavorite {
                    if let Some(row) = list.row_at_index(index as i32) {
                        list.remove(&row);
                    }
                    {
                        let mut tracks = tracks.borrow_mut();
                        if index < tracks.len() {
                            tracks.remove(index);
                        }
                    }
                    if let Some(callback) = &options.on_track_removed {
                        callback(index);
                    }
                }
            }
            Err(err) => report_action_error(&ctx_done, "update the like", &err),
        },
    );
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
    /// Called with the row index after a track was unliked and removed.
    pub on_track_removed: Option<Rc<dyn Fn(usize)>>,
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
            on_track_removed: None,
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
            on_track_removed: None,
            on_remove: None,
        }
    }

    /// A local-only list: no server-backed menu entries.
    pub fn offline() -> Self {
        Self {
            thumbnails: false,
            offline: true,
            ..Self::mixed()
        }
    }
}

/// Builds a playable list of tracks with artwork, now-playing highlighting,
/// and a per-row options button (also on right-click): the like toggle, queue
/// actions, playlist and download.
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

    // ----- shared row menu: right-click and the row's … button -----
    // The menu is a layer in the window overlay; the page host gives it a
    // stable coordinate space to anchor to.
    let anchor: gtk4::Widget = ctx
        .nav
        .host_widget()
        .map(|host| host.upcast())
        .unwrap_or_else(|| list.clone().upcast());
    let menu_box = GtkBox::new(Orientation::Vertical, 2);
    // Handlers stored inside the menu hold it weakly: the menu owns them.
    let menu_weak = ctx.track_menu.downgrade();
    let close_menu: Rc<dyn Fn()> = {
        let menu_weak = menu_weak.clone();
        Rc::new(move || {
            if let Some(menu) = menu_weak.upgrade() {
                menu.close();
            }
        })
    };

    let target: Rc<RefCell<Option<usize>>> = Rc::new(RefCell::new(None));

    let play_next = menu_item("Play next");
    let add_queue = menu_item("Add to queue");
    let add_playlist = menu_item("Add to playlist…");
    let download = menu_item("Download");
    let like = menu_item("Like");

    // The like toggle leads the menu; the other actions follow it.
    // Server-backed actions have no meaning on the downloads page.
    if !options.offline {
        menu_box.append(&like);
        menu_box.append(&menu_rule());
    }
    menu_box.append(&play_next);
    menu_box.append(&add_queue);
    if !options.offline {
        menu_box.append(&add_playlist);
        menu_box.append(&download);
    }

    {
        let controller = ctx.controller.clone();
        let options = options.clone();
        let tracks = tracks.clone();
        let target = target.clone();
        let close_menu = close_menu.clone();
        play_next.connect_clicked(move |_| {
            close_menu();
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
        let close_menu = close_menu.clone();
        add_queue.connect_clicked(move |_| {
            close_menu();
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
        let menu_weak = menu_weak.clone();
        let menu_box = menu_box.clone();
        add_playlist.connect_clicked(move |_| {
            let Some(index) = *target.borrow() else {
                return;
            };
            let track = tracks.borrow().get(index).cloned();
            if let (Some(track), Some(menu)) = (track, menu_weak.upgrade()) {
                show_playlist_chooser(&ctx, &menu, &menu_box, &track);
            }
        });
    }
    {
        let ctx = ctx.clone();
        let tracks = tracks.clone();
        let target = target.clone();
        let close_menu = close_menu.clone();
        download.connect_clicked(move |_| {
            close_menu();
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
    {
        let ctx = ctx.clone();
        let tracks = tracks.clone();
        let target = target.clone();
        let close_menu = close_menu.clone();
        let list = list.clone();
        let options = options.clone();
        like.connect_clicked(move |_| {
            close_menu();
            let Some(index) = *target.borrow() else {
                return;
            };
            toggle_like(&ctx, &list, &tracks, &options, index);
        });
    }

    // Labels reflect the track the menu was opened on.
    let sync: Rc<dyn Fn()> = {
        let target = target.clone();
        let tracks = tracks.clone();
        let like = like.clone();
        Rc::new(move || {
            let Some(index) = *target.borrow() else {
                return;
            };
            let tracks = tracks.borrow();
            let Some(track) = tracks.get(index) else {
                return;
            };
            like.set_label(if track.is_favorite() {
                "Unlike"
            } else {
                "Like"
            });
        })
    };

    // ----- rows -----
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

            // Quick like toggle next to the duration: filled when the track
            // is liked, translucent when not.
            let like_mark = Button::new();
            like_mark.add_css_class("jg-row-like");
            like_mark.set_valign(Align::Center);
            like_mark.set_tooltip_text(Some(if track.is_favorite() {
                "Unlike"
            } else {
                "Like"
            }));
            let like_glyph = Label::new(Some("♥"));
            like_glyph.add_css_class("jg-row-like-glyph");
            like_mark.set_child(Some(&like_glyph));
            if track.is_favorite() {
                like_mark.add_css_class("liked");
            }
            body.append(&like_mark);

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

            let options_button = track_menu_button();
            body.append(&options_button);

            let remove_button = if let Some(on_remove) = options.on_remove.clone() {
                let remove = Button::with_label("×");
                remove.add_css_class("jg-queue-remove");
                remove.set_tooltip_text(Some("Remove from the playlist"));
                body.append(&remove);
                Some((remove, on_remove))
            } else {
                None
            };

            let row = ListBoxRow::new();
            row.add_css_class("jg-row");
            row.set_widget_name(&track.id);
            row.set_child(Some(&body));

            if let Some((remove, on_remove)) = remove_button {
                let row = row.downgrade();
                let list = list.clone();
                let track = track.clone();
                remove.connect_clicked(move |_| {
                    if let Some(row) = row.upgrade() {
                        if row.parent().is_some() {
                            list.remove(&row);
                        }
                    }
                    on_remove(track.clone());
                });
            }

            {
                let row = row.downgrade();
                let ctx = ctx.clone();
                let list = list.clone();
                let tracks = tracks.clone();
                let options = options.clone();
                like_mark.connect_clicked(move |_| {
                    if let Some(row) = row.upgrade() {
                        let index = row.index();
                        if index >= 0 {
                            toggle_like(&ctx, &list, &tracks, &options, index as usize);
                        }
                    }
                });
            }

            {
                let row = row.downgrade();
                let menu_weak = menu_weak.clone();
                let menu_box = menu_box.clone();
                let target = target.clone();
                let anchor = anchor.clone();
                let sync = sync.clone();
                options_button.connect_clicked(move |button| {
                    let Some(row) = row.upgrade() else {
                        return;
                    };
                    let index = row.index();
                    if index < 0 {
                        return;
                    }
                    *target.borrow_mut() = Some(index as usize);
                    sync();
                    if let (Some(menu), Some(bounds)) =
                        (menu_weak.upgrade(), button.compute_bounds(&anchor))
                    {
                        menu.open(
                            &anchor,
                            f64::from(bounds.x()),
                            f64::from(bounds.y()) + f64::from(bounds.height()),
                            &menu_box,
                        );
                    }
                });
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

    // Right-click opens the same menu at the pointer.
    {
        let menu_weak = menu_weak.clone();
        let menu_box = menu_box.clone();
        let target = target.clone();
        let sync = sync.clone();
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
            *target.borrow_mut() = Some(row.index() as usize);
            sync();
            if let Some(menu) = menu_weak.upgrade() {
                menu.open(&anchor, px, py, &menu_box);
            }
        });
        list.add_controller(gesture);
    }

    // A torn-down list must not leave its menu in the overlay.
    {
        let menu_weak = menu_weak.clone();
        let menu_box = menu_box.clone();
        list.connect_destroy(move |_| {
            if let Some(menu) = menu_weak.upgrade() {
                menu.release(menu_box.upcast_ref());
            }
        });
    }

    // Keep the little hearts in sync with likes toggled anywhere (the
    // transport bar, another list).
    {
        let list_weak = list.downgrade();
        let id = ctx.liked.subscribe(move |track_id, liked| {
            if let Some(list) = list_weak.upgrade() {
                if let Some(row) = row_for_track(&list, track_id) {
                    set_row_liked(&row, liked);
                }
            }
        });
        let liked = ctx.liked.clone();
        list.connect_destroy(move |_| liked.unsubscribe(id));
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

fn menu_item(label: &str) -> Button {
    let button = Button::with_label(label);
    button.add_css_class("jg-menu-item");
    button.set_halign(Align::Fill);
    button
}

fn menu_rule() -> GtkBox {
    let rule = GtkBox::new(Orientation::Horizontal, 0);
    rule.add_css_class("jg-rule");
    rule.set_size_request(-1, 1);
    rule
}

/// The ellipsis that opens a track's options menu.
fn track_menu_button() -> Button {
    let button = Button::new();
    button.add_css_class("jg-track-menu-btn");
    button.set_valign(Align::Center);
    button.set_tooltip_text(Some("Track options"));
    let glyph = Label::new(Some("…"));
    glyph.add_css_class("jg-track-menu-glyph");
    button.set_child(Some(&glyph));
    button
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

fn report_action_error(ctx: &UiContext, action: &str, err: &anyhow::Error) {
    if err.downcast_ref::<Unauthorized>().is_some() {
        (ctx.on_logout)();
    } else {
        let message = format!("Could not {action}: {err:#}");
        (ctx.notice)(Some(&message));
    }
}

/// Replaces the track context menu with a Jellyfin playlist picker for
/// `track`: create a new playlist seeded with it, or append it to one.
fn show_playlist_chooser(ctx: &UiContext, menu: &TrackMenu, menu_box: &GtkBox, track: &Track) {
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
                menu.close();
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
                    Err(err) => report_action_error(&ctx_done, "create playlist", &err),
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
                                    menu.close();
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
                                            report_action_error(&ctx_done, "add to playlist", &err);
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
                    report_action_error(&ctx_done, "load playlists", &err);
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
