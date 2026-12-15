use std::cell::Cell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gtk::prelude::*;
use gtk::{Box as GtkBox, Button, Label, Orientation, Scale};

use crate::player::{Player, PlayerEvent};

/// Transport bar shown at the bottom of the browse view.
#[derive(Clone)]
pub struct PlaybackBar {
    pub root: GtkBox,
    title: Label,
    play_button: Button,
}

impl PlaybackBar {
    pub fn new(player: Rc<Player>) -> Self {
        let root = GtkBox::new(Orientation::Horizontal, 12);
        root.set_margin_top(8);
        root.set_margin_bottom(8);
        root.set_margin_start(12);
        root.set_margin_end(12);

        let title = Label::builder()
            .label("Nothing playing")
            .xalign(0.0)
            .hexpand(true)
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .build();

        let scale = Scale::with_range(Orientation::Horizontal, 0.0, 1.0, 1.0);
        scale.set_draw_value(false);
        scale.set_hexpand(true);
        scale.set_sensitive(false);
        scale.set_width_request(180);

        let time_label = Label::builder()
            .label("0:00 / 0:00")
            .width_chars(11)
            .xalign(1.0)
            .build();

        let play_button = Button::builder()
            .icon_name("media-playback-start-symbolic")
            .tooltip_text("Play / Pause")
            .sensitive(false)
            .build();

        root.append(&title);
        root.append(&scale);
        root.append(&time_label);
        root.append(&play_button);

        let seeking_until: Rc<Cell<Option<Instant>>> = Rc::new(Cell::new(None));

        {
            let player = player.clone();
            play_button.connect_clicked(move |_| {
                player.toggle();
            });
        }

        {
            let player = player.clone();
            let seeking_until = seeking_until.clone();
            scale.connect_change_value(move |_scale, _scroll, value| {
                if value >= 0.0 {
                    player.seek(value as u64);
                }
                seeking_until.set(Some(Instant::now() + Duration::from_millis(800)));
                glib::Propagation::Proceed
            });
        }

        {
            let title_for_event = title.clone();
            player.set_event_handler(move |event| {
                if let PlayerEvent::Error(message) = event {
                    eprintln!("playback error: {message}");
                    title_for_event.set_label(&format!("Playback error: {message}"));
                }
            });
        }

        let source_id: Rc<Cell<Option<glib::SourceId>>> = Rc::new(Cell::new(None));
        {
            let player = player.clone();
            let play_button = play_button.clone();
            let scale = scale.clone();
            let time_label = time_label.clone();
            let seeking_until = seeking_until.clone();
            let id = glib::timeout_add_local(Duration::from_millis(250), move || {
                let playing = player.is_playing();
                let icon = if playing {
                    "media-playback-pause-symbolic"
                } else {
                    "media-playback-start-symbolic"
                };
                if play_button.icon_name().as_deref() != Some(icon) {
                    play_button.set_icon_name(icon);
                }

                let duration = player.duration_secs();
                let position = player.position_secs();
                let active = duration.is_some() || position.is_some();

                scale.set_sensitive(active);
                let max = duration.unwrap_or(1).max(1) as f64;
                let adjustment = scale.adjustment();
                if (adjustment.upper() - max).abs() > f64::EPSILON {
                    adjustment.set_upper(max);
                }

                let user_seeking = seeking_until
                    .get()
                    .map(|until| Instant::now() < until)
                    .unwrap_or(false);
                if active && !user_seeking {
                    let pos = position.unwrap_or(0) as f64;
                    if (scale.value() - pos).abs() > 0.5 {
                        scale.set_value(pos);
                    }
                }

                let total = duration.unwrap_or(0);
                let current = match position {
                    Some(pos) if total > 0 => pos.min(total),
                    Some(pos) => pos,
                    None => 0,
                };
                time_label.set_label(&format!(
                    "{} / {}",
                    format_time(current),
                    format_time(total)
                ));
                glib::ControlFlow::Continue
            });
            source_id.set(Some(id));
        }

        {
            let source_id = source_id.clone();
            root.connect_unrealize(move |_| {
                if let Some(id) = source_id.take() {
                    id.remove();
                }
            });
        }

        Self {
            root,
            title,
            play_button,
        }
    }

    pub fn set_track_title(&self, title: &str) {
        self.title.set_label(title);
        self.play_button.set_sensitive(true);
    }

    pub fn set_error(&self, message: &str) {
        self.title.set_label(message);
    }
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
