use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::{Duration, Instant};

use gtk4::prelude::*;
use gtk4::{Align, Box as GtkBox, Button, CheckButton, Image, Label, Orientation, Popover, Scale};

use crate::config;
use crate::jellyfin::api;
use crate::jellyfin::client::Client;
use crate::playback_controller::{PlaybackController, PlaybackSnapshot};
use crate::queue::RepeatMode;
use crate::ui::art::ArtCache;
use crate::ui::likes::LikedState;
use crate::ui::marquee::{self, MarqueeState};
use crate::ui::sigil_slider::{self, SigilKind};
use crate::ui::{spawn_task, Notice, SnapshotBus};

const ART_SIZE: u32 = 96;

/// Speeds offered by the transport menu.
const SPEEDS: [f64; 6] = [0.5, 0.75, 1.0, 1.25, 1.5, 2.0];

/// Two-row transport console at the bottom of the browse view.
pub struct PlaybackBar {
    pub root: GtkBox,
}

/// Widget handles kept weak so the snapshot subscription does not keep the
/// transport widgets (and through their signal handlers, the controller) alive
/// after the browse page is torn down.
#[derive(Clone)]
struct PlaybackBarView {
    title: std::rc::Weak<MarqueeState>,
    artist: std::rc::Weak<MarqueeState>,
    cover: glib::WeakRef<Image>,
    shuffle: glib::WeakRef<Button>,
    repeat: glib::WeakRef<Button>,
    speed: glib::WeakRef<Button>,
    volume: glib::WeakRef<Scale>,
    mute: glib::WeakRef<Button>,
    like: glib::WeakRef<Button>,
    client: Client,
    cover_album: Rc<RefCell<Option<String>>>,
    // The current track's liked state, overridden locally after a toggle so
    // stale queue snapshots cannot undo the change.
    liked_now: Rc<RefCell<Option<(String, bool)>>>,
    updating_volume: Rc<Cell<bool>>,
    art: ArtCache,
}

impl PlaybackBar {
    pub fn new(
        controller: Rc<PlaybackController>,
        client: Client,
        bus: &SnapshotBus,
        art: &ArtCache,
        notice: Notice,
        liked: &LikedState,
        on_queue: Rc<dyn Fn()>,
        on_turntable: Rc<dyn Fn()>,
    ) -> Self {
        let root = GtkBox::new(Orientation::Vertical, 6);
        root.add_css_class("jg-transport");

        // ----- first row: track, transport, volume, queue -----

        // GtkImage with a fixed pixel size: unlike GtkPicture it never reports
        // the texture's natural size, so the transport keeps its default height.
        let cover = Image::new();
        cover.set_pixel_size(46);
        cover.set_valign(Align::Center);
        // The square is reserved even with no artwork, so the transport keeps
        // the same height whether or not something is playing.
        cover.set_size_request(46, 46);
        cover.add_css_class("jg-transport-cover");

        // The artwork doubles as the turntable toggle, like the button.
        let cover_button = Button::new();
        cover_button.add_css_class("jg-transport-cover-btn");
        cover_button.set_valign(Align::Center);
        cover_button.set_tooltip_text(Some("Turntable"));
        cover_button.set_child(Some(&cover));

        // The now-playing lines are fixed-width marquees: long names never
        // reflow the transport, they scroll through after a pause.
        let (title, title_state) = marquee::marquee(260, "jg-transport-title");
        let (artist, artist_state) = marquee::marquee(260, "jg-transport-artist");
        title_state.set_text("Nothing playing");
        artist_state.set_text("Choose a track from the archive");

        let text = GtkBox::new(Orientation::Vertical, 1);
        text.set_hexpand(true);
        text.set_valign(Align::Center);
        text.append(&title);
        text.append(&artist);

        // Quick like toggle for the current track: filled when liked,
        // translucent when not.
        let like = Button::new();
        like.add_css_class("jg-transport-like");
        like.set_valign(Align::Center);
        like.set_tooltip_text(Some("Like"));
        like.set_sensitive(false);
        let like_glyph = Label::new(Some("♥"));
        like_glyph.add_css_class("jg-transport-like-glyph");
        like.set_child(Some(&like_glyph));
        let liked_now: Rc<RefCell<Option<(String, bool)>>> = Rc::new(RefCell::new(None));

        let shuffle = icon_button("media-playlist-shuffle-symbolic", "Shuffle");
        let previous = icon_button("media-skip-backward-symbolic", "Previous");
        let play = Button::builder()
            .icon_name("media-playback-start-symbolic")
            .tooltip_text("Play / Pause")
            .build();
        play.add_css_class("jg-play");
        // Keep the disc circular: without this the button stretches to the
        // row height and border-radius: 999px turns it into a pill.
        play.set_valign(Align::Center);
        play.set_halign(Align::Center);
        let next = icon_button("media-skip-forward-symbolic", "Next");
        let repeat = icon_button("media-playlist-repeat-symbolic", "Repeat: off");

        // Speed menu: the button shows the current speed, the popover offers
        // the presets as a radio group.
        let speed = Button::with_label(&format_speed(1.0));
        speed.add_css_class("jg-icon-btn");
        speed.add_css_class("jg-speed-btn");
        speed.set_valign(Align::Center);
        speed.set_tooltip_text(Some("Playback speed"));
        let speed_popover = Popover::new();
        speed_popover.add_css_class("jg-menu");
        speed_popover.set_has_arrow(false);
        let speed_menu = GtkBox::new(Orientation::Vertical, 2);
        let speed_heading = Label::builder().label("Speed").xalign(0.0).build();
        speed_heading.add_css_class("jg-menu-heading");
        speed_menu.append(&speed_heading);
        let mut speed_group: Option<CheckButton> = None;
        for value in SPEEDS {
            let check = CheckButton::with_label(&format_speed(value));
            check.add_css_class("jg-menu-check");
            if let Some(first) = &speed_group {
                check.set_group(Some(first));
            } else {
                speed_group = Some(check.clone());
            }
            check.set_active((value - 1.0).abs() < f64::EPSILON);
            let controller = controller.clone();
            check.connect_toggled(move |check| {
                if check.is_active() {
                    controller.set_speed(value);
                }
            });
            speed_menu.append(&check);
        }
        speed_popover.set_child(Some(&speed_menu));
        speed_popover.set_parent(&speed);
        speed.connect_clicked(move |_| speed_popover.popup());

        let mute = icon_button("audio-volume-high-symbolic", "Mute");
        let volume = Scale::with_range(Orientation::Horizontal, 0.0, 1.0, 0.01);
        volume.set_draw_value(false);
        volume.set_valign(Align::Center);
        volume.add_css_class("jg-volume");
        let volume_rail = sigil_slider::wrap(&volume, SigilKind::Volume);
        volume_rail.widget.set_size_request(112, 42);
        volume_rail.widget.set_valign(Align::Center);

        let turntable_button = Button::builder()
            .icon_name("media-optical-symbolic")
            .tooltip_text("Turntable")
            .build();
        turntable_button.add_css_class("jg-icon-btn");

        let queue_button = Button::builder()
            .icon_name("view-list-symbolic")
            .tooltip_text("Queue")
            .build();
        queue_button.add_css_class("jg-icon-btn");
        let queue_box = GtkBox::new(Orientation::Horizontal, 4);
        queue_box.set_valign(Align::Center);
        queue_box.append(&queue_button);

        let row1 = GtkBox::new(Orientation::Horizontal, 8);
        row1.append(&cover_button);
        row1.append(&text);
        row1.append(&like);
        row1.append(&shuffle);
        row1.append(&previous);
        row1.append(&play);
        row1.append(&next);
        row1.append(&repeat);
        row1.append(&mute);
        row1.append(&volume_rail.widget);
        row1.append(&speed);
        row1.append(&turntable_button);
        row1.append(&queue_box);

        // ----- second row: elapsed time and seek rail -----

        let time = Label::builder()
            .label("0:00 / 0:00")
            .width_chars(13)
            .xalign(0.0)
            .build();
        time.add_css_class("jg-transport-time");

        let seek = Scale::with_range(Orientation::Horizontal, 0.0, 1.0, 1.0);
        seek.set_draw_value(false);
        seek.set_hexpand(true);
        seek.set_sensitive(false);
        seek.add_css_class("jg-seek");
        let seek_rail = sigil_slider::wrap(&seek, SigilKind::Seek);
        seek_rail.widget.set_hexpand(true);
        seek_rail.widget.set_size_request(-1, 42);
        seek_rail.widget.set_valign(Align::Center);

        let row2 = GtkBox::new(Orientation::Horizontal, 10);
        row2.append(&time);
        row2.append(&seek_rail.widget);

        root.append(&row1);
        root.append(&row2);

        let seeking_until: Rc<Cell<Option<Instant>>> = Rc::new(Cell::new(None));
        let updating_volume: Rc<Cell<bool>> = Rc::new(Cell::new(false));
        let volume_save: Rc<Cell<Option<glib::SourceId>>> = Rc::new(Cell::new(None));
        let unmute_volume: Rc<Cell<f64>> = Rc::new(Cell::new(controller.volume().max(0.7)));

        {
            let controller = controller.clone();
            play.connect_clicked(move |_| controller.toggle());
        }
        {
            let controller = controller.clone();
            previous.connect_clicked(move |_| controller.previous());
        }
        {
            let controller = controller.clone();
            next.connect_clicked(move |_| controller.next());
        }
        {
            let controller = controller.clone();
            shuffle.connect_clicked(move |_| controller.toggle_shuffle());
        }
        {
            let controller = controller.clone();
            repeat.connect_clicked(move |_| controller.cycle_repeat());
        }
        {
            let client = client.clone();
            let liked_now = liked_now.clone();
            let liked = liked.clone();
            let notice = notice.clone();
            like.connect_clicked(move |_| {
                let Some((track_id, current)) = liked_now.borrow().clone() else {
                    return;
                };
                let next = !current;
                let client = client.clone();
                let item_id = track_id.clone();
                let liked = liked.clone();
                let notice = notice.clone();
                spawn_task(
                    async move { api::set_liked(&client, &item_id, next).await },
                    move |result| match result {
                        Ok(()) => liked.set(&track_id, next),
                        Err(err) => {
                            let message = format!("Could not update the like: {err:#}");
                            notice(Some(&message));
                        }
                    },
                );
            });
        }
        queue_button.connect_clicked(move |_| on_queue());
        {
            let on_turntable = on_turntable.clone();
            cover_button.connect_clicked(move |_| on_turntable());
        }
        turntable_button.connect_clicked(move |_| on_turntable());

        {
            let controller = controller.clone();
            let seeking_until = seeking_until.clone();
            seek.connect_change_value(move |_scale, _scroll, value| {
                if value >= 0.0 {
                    controller.seek(value as u64);
                }
                seeking_until.set(Some(Instant::now() + Duration::from_millis(800)));
                glib::Propagation::Proceed
            });
        }

        {
            let controller = controller.clone();
            let updating_volume = updating_volume.clone();
            let volume_save = volume_save.clone();
            let unmute_volume = unmute_volume.clone();
            volume.connect_value_changed(move |scale| {
                if updating_volume.get() {
                    return;
                }
                let value = scale.value();
                controller.set_volume(value);
                if value > 0.001 {
                    unmute_volume.set(value);
                }
                persist_volume(&volume_save, value);
            });
        }
        {
            let controller = controller.clone();
            let volume = volume.clone();
            let mute = mute.clone();
            let unmute_volume = unmute_volume.clone();
            let updating_volume = updating_volume.clone();
            let volume_save = volume_save.clone();
            mute.connect_clicked(move |_| {
                let current = controller.volume();
                let target = if current > 0.001 {
                    unmute_volume.set(current);
                    0.0
                } else {
                    unmute_volume.get().max(0.1)
                };
                controller.set_volume(target);
                updating_volume.set(true);
                volume.set_value(target);
                updating_volume.set(false);
                persist_volume(&volume_save, target);
            });
        }

        let cover_album = Rc::new(RefCell::new(None));
        let view = PlaybackBarView {
            title: Rc::downgrade(&title_state),
            artist: Rc::downgrade(&artist_state),
            cover: cover.downgrade(),
            shuffle: shuffle.downgrade(),
            repeat: repeat.downgrade(),
            speed: speed.downgrade(),
            volume: volume.downgrade(),
            mute: mute.downgrade(),
            like: like.downgrade(),
            client,
            cover_album,
            liked_now,
            updating_volume,
            art: art.clone(),
        };

        view.update(&controller.snapshot());

        {
            let view = view.clone();
            bus.subscribe(move |snapshot| view.update(snapshot));
        }
        {
            // Likes toggled elsewhere (row menus) update the transport heart.
            let view = view.clone();
            let liked_owner = liked.clone();
            let id = liked.subscribe(move |track_id, liked| view.apply_liked(track_id, liked));
            root.connect_destroy(move |_| liked_owner.unsubscribe(id));
        }

        // Position and play/pause state are polled; queue changes arrive on
        // the snapshot bus. The handles are weak so the repeating timer ends
        // once the browse page (and its controller) is gone.
        {
            let weak_controller = Rc::downgrade(&controller);
            let play = play.downgrade();
            let seek = seek.downgrade();
            let time = time.downgrade();
            let seeking_until = seeking_until.clone();
            let seek_rail = seek_rail.clone();
            glib::timeout_add_local(Duration::from_millis(250), move || {
                let Some(controller) = weak_controller.upgrade() else {
                    return glib::ControlFlow::Break;
                };
                let (Some(play), Some(seek), Some(time)) =
                    (play.upgrade(), seek.upgrade(), time.upgrade())
                else {
                    return glib::ControlFlow::Break;
                };
                let icon = if controller.is_playing() {
                    "media-playback-pause-symbolic"
                } else {
                    "media-playback-start-symbolic"
                };
                if play.icon_name().as_deref() != Some(icon) {
                    play.set_icon_name(icon);
                }

                let duration = controller.duration_secs();
                // Ticks give a sub-second slider position instead of a jump
                // once per second.
                let position = controller.position_ticks();
                let position_secs = position.map(|ticks| ticks / 10_000_000);
                let active = controller.has_track() && (duration.is_some() || position.is_some());
                seek.set_sensitive(active);
                seek_rail.set_buffered(controller.cache_fraction().unwrap_or(0.0));

                let max = duration.unwrap_or(1).max(1) as f64;
                let adjustment = seek.adjustment();
                if (adjustment.upper() - max).abs() > f64::EPSILON {
                    adjustment.set_upper(max);
                }

                let user_seeking = seeking_until
                    .get()
                    .map(|until| Instant::now() < until)
                    .unwrap_or(false);
                if active && !user_seeking {
                    let pos = position
                        .map(|ticks| ticks as f64 / 10_000_000.0)
                        .unwrap_or(0.0);
                    if (seek.value() - pos).abs() > 0.05 {
                        seek.set_value(pos);
                    }
                }

                let total = duration.unwrap_or(0);
                let current = position_secs.map(|pos| pos.min(total)).unwrap_or(0);
                time.set_label(&format!(
                    "{} / {}",
                    format_time(current),
                    format_time(total)
                ));
                glib::ControlFlow::Continue
            });
        }

        Self { root }
    }
}

impl PlaybackBarView {
    fn update(&self, snapshot: &PlaybackSnapshot) {
        let (Some(title), Some(artist)) = (self.title.upgrade(), self.artist.upgrade()) else {
            return;
        };
        let (
            Some(cover),
            Some(shuffle),
            Some(repeat),
            Some(speed),
            Some(volume),
            Some(mute),
            Some(like),
        ) = (
            self.cover.upgrade(),
            self.shuffle.upgrade(),
            self.repeat.upgrade(),
            self.speed.upgrade(),
            self.volume.upgrade(),
            self.mute.upgrade(),
            self.like.upgrade(),
        )
        else {
            return;
        };

        match snapshot.current_item() {
            Some(item) => {
                title.set_text(&item.track.title);
                artist.set_text(&format!("{} — {}", item.track.artist, item.track.album));
                match &item.track.album_id {
                    Some(album_id) => {
                        let changed = self.cover_album.borrow().as_deref() != Some(album_id);
                        if changed {
                            *self.cover_album.borrow_mut() = Some(album_id.clone());
                            cover.set_paintable(None::<&gtk4::gdk::Texture>);
                            let cover_for_load = cover.clone();
                            self.art
                                .load(&self.client, album_id, ART_SIZE, move |texture| {
                                    if let Some(texture) = texture {
                                        cover_for_load.set_paintable(Some(&texture));
                                    }
                                });
                        }
                    }
                    None => {
                        *self.cover_album.borrow_mut() = None;
                        cover.set_paintable(None::<&gtk4::gdk::Texture>);
                    }
                }

                // Adopt the queue's liked state when the track changes; keep
                // the local override while the same track keeps playing.
                let mut state = self.liked_now.borrow_mut();
                let same = state
                    .as_ref()
                    .map(|(id, _)| id == &item.track.track_id)
                    .unwrap_or(false);
                if !same {
                    *state = Some((item.track.track_id.clone(), item.track.is_favorite));
                }
                let liked = state.as_ref().map(|(_, liked)| *liked).unwrap_or(false);
                drop(state);
                set_transport_liked(&like, liked);
                like.set_sensitive(true);
            }
            None => {
                title.set_text("Nothing playing");
                artist.set_text("Choose a track from the archive");
                *self.cover_album.borrow_mut() = None;
                cover.set_paintable(None::<&gtk4::gdk::Texture>);
                *self.liked_now.borrow_mut() = None;
                set_transport_liked(&like, false);
                like.set_sensitive(false);
            }
        }

        if snapshot.shuffle {
            shuffle.add_css_class("active");
        } else {
            shuffle.remove_css_class("active");
        }

        let repeat_icon = match snapshot.repeat {
            RepeatMode::One => "media-playlist-repeat-song-symbolic",
            _ => "media-playlist-repeat-symbolic",
        };
        repeat.set_icon_name(repeat_icon);
        if snapshot.repeat.is_active() {
            repeat.add_css_class("active");
        } else {
            repeat.remove_css_class("active");
        }
        repeat.set_tooltip_text(Some(snapshot.repeat.label()));

        let speed_label = format_speed(snapshot.speed);
        if speed.label().as_deref() != Some(speed_label.as_str()) {
            speed.set_label(&speed_label);
        }
        if (snapshot.speed - 1.0).abs() > f64::EPSILON {
            speed.add_css_class("active");
        } else {
            speed.remove_css_class("active");
        }
        speed.set_tooltip_text(Some(&format!(
            "Playback speed: {}",
            format_speed(snapshot.speed)
        )));

        if (volume.value() - snapshot.volume).abs() > 0.002 {
            self.updating_volume.set(true);
            volume.set_value(snapshot.volume);
            self.updating_volume.set(false);
        }
        let muted = snapshot.volume <= 0.001;
        let icon = if muted {
            "audio-volume-muted-symbolic"
        } else {
            "audio-volume-high-symbolic"
        };
        if mute.icon_name().as_deref() != Some(icon) {
            mute.set_icon_name(icon);
        }
        mute.set_tooltip_text(Some(if muted { "Unmute" } else { "Mute" }));
    }

    /// Applies a like change announced elsewhere, when it is the current
    /// track.
    fn apply_liked(&self, track_id: &str, liked: bool) {
        let mut state = self.liked_now.borrow_mut();
        let matches = state
            .as_ref()
            .map(|(id, _)| id == track_id)
            .unwrap_or(false);
        if !matches {
            return;
        }
        *state = Some((track_id.to_string(), liked));
        drop(state);
        if let Some(button) = self.like.upgrade() {
            set_transport_liked(&button, liked);
        }
    }
}

/// Fills or dims the transport heart and updates its tooltip.
fn set_transport_liked(button: &Button, liked: bool) {
    if liked {
        button.add_css_class("liked");
    } else {
        button.remove_css_class("liked");
    }
    button.set_tooltip_text(Some(if liked { "Unlike" } else { "Like" }));
}

fn icon_button(icon: &str, tooltip: &str) -> Button {
    let button = Button::builder()
        .icon_name(icon)
        .tooltip_text(tooltip)
        .build();
    button.add_css_class("jg-icon-btn");
    button.set_valign(Align::Center);
    button
}

fn persist_volume(slot: &Rc<Cell<Option<glib::SourceId>>>, value: f64) {
    schedule_volume_save(slot, Duration::from_millis(500), move || {
        let mut settings = config::load_settings();
        settings.volume = value;
        if let Err(err) = config::save_settings(&settings) {
            eprintln!("warning: could not save the volume: {err:#}");
        }
    });
}

/// Debounces `save` using a one-shot GLib timeout stored in `slot`.
///
/// The slot must be cleared when the timeout fires: the source no longer
/// exists in the main context afterwards, so calling `SourceId::remove()` on a
/// fired source panics.
pub(crate) fn schedule_volume_save(
    slot: &Rc<Cell<Option<glib::SourceId>>>,
    delay: Duration,
    save: impl FnOnce() + 'static,
) {
    if let Some(source) = slot.take() {
        source.remove();
    }
    let slot_inner = slot.clone();
    let source = glib::timeout_add_local_once(delay, move || {
        slot_inner.set(None);
        save();
    });
    slot.set(Some(source));
}

fn format_time(seconds: u64) -> String {
    let hours = seconds / 3600;
    let minutes = (seconds % 3600) / 60;
    let secs = seconds % 60;
    if hours > 0 {
        format!("{hours}:{minutes:02}:{secs:02}")
    } else {
        format!("{minutes}:{secs:02}")
    }
}

/// Compact speed label: `1×`, `0.75×`, `1.5×`.
fn format_speed(speed: f64) -> String {
    if speed.fract().abs() < f64::EPSILON {
        format!("{}×", speed as i64)
    } else {
        format!("{speed}×")
    }
}

#[cfg(test)]
mod tests {
    use super::format_speed;

    #[test]
    fn speed_labels_are_compact() {
        assert_eq!(format_speed(1.0), "1×");
        assert_eq!(format_speed(2.0), "2×");
        assert_eq!(format_speed(0.5), "0.5×");
        assert_eq!(format_speed(0.75), "0.75×");
        assert_eq!(format_speed(1.25), "1.25×");
    }
}
