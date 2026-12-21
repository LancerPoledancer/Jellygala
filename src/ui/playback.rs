use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::{Duration, Instant};

use gtk::prelude::*;
use gtk::{Align, Box as GtkBox, Button, Label, Orientation, Picture, Scale};

use crate::config;
use crate::jellyfin::client::Client;
use crate::playback_controller::{PlaybackController, PlaybackSnapshot};
use crate::queue::RepeatMode;
use crate::ui::art::ArtCache;
use crate::ui::SnapshotBus;

const ART_SIZE: u32 = 96;

/// Two-row transport console at the bottom of the browse view.
pub struct PlaybackBar {
    pub root: GtkBox,
    title: Label,
    artist: Label,
    cover: Picture,
    play: Button,
    shuffle: Button,
    repeat: Button,
    queue_count: Label,
    seek: Scale,
    time: Label,
    volume: Scale,
    mute: Button,
    client: Client,
    cover_album: RefCell<Option<String>>,
    updating_volume: Rc<Cell<bool>>,
}

impl PlaybackBar {
    pub fn new(
        controller: Rc<PlaybackController>,
        client: Client,
        bus: &SnapshotBus,
        art: &ArtCache,
        on_queue: Rc<dyn Fn()>,
    ) -> Rc<Self> {
        let root = GtkBox::new(Orientation::Vertical, 6);
        root.add_css_class("jg-transport");

        // ----- first row: track, transport, volume, queue -----

        let cover = Picture::new();
        cover.set_content_fit(gtk::ContentFit::Cover);
        cover.set_can_shrink(true);
        cover.set_size_request(46, 46);
        cover.set_valign(Align::Center);
        cover.set_visible(false);
        cover.add_css_class("jg-transport-cover");

        let title = Label::builder()
            .label("Nothing playing")
            .xalign(0.0)
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .build();
        title.add_css_class("jg-transport-title");

        let artist = Label::builder()
            .label("Choose a track from the archive")
            .xalign(0.0)
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .build();
        artist.add_css_class("jg-transport-artist");

        let text = GtkBox::new(Orientation::Vertical, 1);
        text.set_hexpand(true);
        text.set_valign(Align::Center);
        text.append(&title);
        text.append(&artist);

        let shuffle = icon_button("media-playlist-shuffle-symbolic", "Shuffle");
        let previous = icon_button("media-skip-backward-symbolic", "Previous");
        let play = Button::builder()
            .icon_name("media-playback-start-symbolic")
            .tooltip_text("Play / Pause")
            .build();
        play.add_css_class("jg-play");
        let next = icon_button("media-skip-forward-symbolic", "Next");
        let repeat = icon_button("media-playlist-repeat-symbolic", "Repeat: off");

        let mute = icon_button("audio-volume-high-symbolic", "Mute");
        let volume = Scale::with_range(Orientation::Horizontal, 0.0, 1.0, 0.01);
        volume.set_draw_value(false);
        volume.set_width_request(96);
        volume.set_valign(Align::Center);
        volume.add_css_class("jg-volume");

        let queue_button = Button::builder()
            .icon_name("view-list-symbolic")
            .tooltip_text("Queue")
            .build();
        queue_button.add_css_class("jg-icon-btn");
        let queue_count = Label::new(Some("0"));
        queue_count.add_css_class("jg-count");
        let queue_box = GtkBox::new(Orientation::Horizontal, 4);
        queue_box.set_valign(Align::Center);
        queue_box.append(&queue_button);
        queue_box.append(&queue_count);

        let row1 = GtkBox::new(Orientation::Horizontal, 8);
        row1.append(&cover);
        row1.append(&text);
        row1.append(&shuffle);
        row1.append(&previous);
        row1.append(&play);
        row1.append(&next);
        row1.append(&repeat);
        row1.append(&mute);
        row1.append(&volume);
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

        let row2 = GtkBox::new(Orientation::Horizontal, 10);
        row2.append(&time);
        row2.append(&seek);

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
        queue_button.connect_clicked(move |_| on_queue());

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

        let bar = Rc::new(Self {
            root,
            title,
            artist,
            cover,
            play,
            shuffle,
            repeat,
            queue_count,
            seek,
            time,
            volume,
            mute,
            client,
            cover_album: RefCell::new(None),
            updating_volume,
        });

        bar.update(&controller.snapshot(), art);

        {
            let weak = Rc::downgrade(&bar);
            let art = art.clone();
            bus.subscribe(move |snapshot| {
                if let Some(bar) = weak.upgrade() {
                    bar.update(snapshot, &art);
                }
            });
        }

        // Position and play/pause state are polled; queue changes arrive on
        // the snapshot bus.
        {
            let controller = controller.clone();
            let play = bar.play.clone();
            let seek = bar.seek.clone();
            let time = bar.time.clone();
            let seeking_until = seeking_until.clone();
            glib::timeout_add_local(Duration::from_millis(250), move || {
                let icon = if controller.is_playing() {
                    "media-playback-pause-symbolic"
                } else {
                    "media-playback-start-symbolic"
                };
                if play.icon_name().as_deref() != Some(icon) {
                    play.set_icon_name(icon);
                }

                let duration = controller.duration_secs();
                let position = controller.position_secs();
                let active = controller.has_track() && (duration.is_some() || position.is_some());
                seek.set_sensitive(active);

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
                    let pos = position.unwrap_or(0) as f64;
                    if (seek.value() - pos).abs() > 0.5 {
                        seek.set_value(pos);
                    }
                }

                let total = duration.unwrap_or(0);
                let current = position.map(|pos| pos.min(total)).unwrap_or(0);
                time.set_label(&format!(
                    "{} / {}",
                    format_time(current),
                    format_time(total)
                ));
                glib::ControlFlow::Continue
            });
        }

        bar
    }

    fn update(&self, snapshot: &PlaybackSnapshot, art: &ArtCache) {
        match snapshot.current_item() {
            Some(item) => {
                self.title.set_label(&item.track.title);
                self.artist
                    .set_label(&format!("{} — {}", item.track.artist, item.track.album));
                match &item.track.album_id {
                    Some(album_id) => {
                        let changed = self.cover_album.borrow().as_deref() != Some(album_id);
                        if changed {
                            *self.cover_album.borrow_mut() = Some(album_id.clone());
                            self.cover.set_visible(false);
                            let cover = self.cover.clone();
                            art.load(&self.client, album_id, ART_SIZE, move |texture| {
                                if let Some(texture) = texture {
                                    cover.set_paintable(Some(&texture));
                                    cover.set_visible(true);
                                }
                            });
                        }
                    }
                    None => {
                        *self.cover_album.borrow_mut() = None;
                        self.cover.set_visible(false);
                    }
                }
            }
            None => {
                self.title.set_label("Nothing playing");
                self.artist.set_label("Choose a track from the archive");
                *self.cover_album.borrow_mut() = None;
                self.cover.set_visible(false);
            }
        }

        if snapshot.shuffle {
            self.shuffle.add_css_class("active");
        } else {
            self.shuffle.remove_css_class("active");
        }

        let repeat_icon = match snapshot.repeat {
            RepeatMode::One => "media-playlist-repeat-song-symbolic",
            _ => "media-playlist-repeat-symbolic",
        };
        self.repeat.set_icon_name(repeat_icon);
        if snapshot.repeat.is_active() {
            self.repeat.add_css_class("active");
        } else {
            self.repeat.remove_css_class("active");
        }
        self.repeat.set_tooltip_text(Some(snapshot.repeat.label()));

        self.queue_count
            .set_label(&snapshot.items.len().to_string());

        if (self.volume.value() - snapshot.volume).abs() > 0.002 {
            self.updating_volume.set(true);
            self.volume.set_value(snapshot.volume);
            self.updating_volume.set(false);
        }
        let muted = snapshot.volume <= 0.001;
        let icon = if muted {
            "audio-volume-muted-symbolic"
        } else {
            "audio-volume-high-symbolic"
        };
        if self.mute.icon_name().as_deref() != Some(icon) {
            self.mute.set_icon_name(icon);
        }
        self.mute
            .set_tooltip_text(Some(if muted { "Unmute" } else { "Mute" }));
    }
}

fn icon_button(icon: &str, tooltip: &str) -> Button {
    let button = Button::builder()
        .icon_name(icon)
        .tooltip_text(tooltip)
        .build();
    button.add_css_class("jg-icon-btn");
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
