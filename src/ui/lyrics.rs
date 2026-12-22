//! Lyrics panel shown on the right side of the turntable.
//!
//! Fetches lyrics for the currently playing track from Jellyfin and, when
//! they carry timestamps, highlights the line matching the playback position.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use gtk4::prelude::*;
use gtk4::{glib, Align, Box as GtkBox, Label, Orientation, PolicyType, ScrolledWindow};

use crate::jellyfin::api;
use crate::jellyfin::client::Client;
use crate::playback_controller::PlaybackController;
use crate::ui::snapshots::SnapshotBus;
use crate::ui::spawn_task;

/// One rendered lyric line, with its start time in seconds when synced.
struct Line {
    label: Label,
    start_secs: Option<u64>,
}

fn clear_list(list: &GtkBox) {
    while let Some(child) = list.first_child() {
        list.remove(&child);
    }
}

/// Scrolls the active line into a comfortable spot instead of snapping it to
/// the very edge of the viewport.
fn scroll_to_line(scroll: &ScrolledWindow, label: &Label) {
    let adjustment = scroll.vadjustment();
    let y = f64::from(label.allocation().y());
    let height = f64::from(label.allocation().height());
    let page = adjustment.page_size();
    let target = (y + height / 2.0 - page * 0.35).clamp(0.0, (adjustment.upper() - page).max(0.0));
    adjustment.set_value(target);
}

/// Builds the lyrics panel. It fills the right side of the turntable and
/// follows the playback snapshot bus.
pub fn build(controller: &Rc<PlaybackController>, client: &Client, bus: &SnapshotBus) -> GtkBox {
    let root = GtkBox::new(Orientation::Vertical, 8);
    root.add_css_class("jg-lyrics");
    root.set_size_request(300, -1);
    root.set_valign(Align::Fill);
    root.set_halign(Align::End);

    let heading = Label::builder().label("Lyrics").xalign(0.0).build();
    heading.add_css_class("jg-panel-title");
    root.append(&heading);

    let track = Label::builder()
        .label("")
        .xalign(0.0)
        .ellipsize(gtk4::pango::EllipsizeMode::End)
        .build();
    track.add_css_class("jg-lyrics-track");
    root.append(&track);

    let scroll = ScrolledWindow::builder()
        .hscrollbar_policy(PolicyType::Never)
        .vscrollbar_policy(PolicyType::Automatic)
        .vexpand(true)
        .build();
    scroll.add_css_class("jg-lyrics-scroll");
    let list = GtkBox::new(Orientation::Vertical, 6);
    list.add_css_class("jg-lyrics-lines");
    scroll.set_child(Some(&list));
    root.append(&scroll);

    let lines: Rc<RefCell<Vec<Line>>> = Rc::new(RefCell::new(Vec::new()));
    let active = Rc::new(Cell::new(-1i64));
    let current_track = Rc::new(RefCell::new(String::new()));
    let generation = Rc::new(Cell::new(0u64));

    // Highlight the line matching the playback position. The panel lives for
    // the whole shell, so strong references here are safe: the timer stops
    // (and releases them) once the scroll area is gone.
    {
        let controller = controller.clone();
        let lines = lines.clone();
        let active = active.clone();
        let scroll_weak = scroll.downgrade();
        glib::timeout_add_local(Duration::from_millis(400), move || {
            let Some(scroll) = scroll_weak.upgrade() else {
                return glib::ControlFlow::Break;
            };
            let Some(position) = controller.position_secs() else {
                return glib::ControlFlow::Continue;
            };
            let lines = lines.borrow();
            let mut index = -1i64;
            for (i, line) in lines.iter().enumerate() {
                match line.start_secs {
                    Some(start) if start <= position => index = i as i64,
                    Some(_) => break,
                    None => {}
                }
            }
            if index != active.get() {
                if let Some(old) = usize::try_from(active.get()).ok().and_then(|i| lines.get(i)) {
                    old.label.remove_css_class("active");
                }
                if let Some(line) = usize::try_from(index).ok().and_then(|i| lines.get(i)) {
                    line.label.add_css_class("active");
                    scroll_to_line(&scroll, &line.label);
                }
                active.set(index);
            }
            glib::ControlFlow::Continue
        });
    }

    // Follow track changes and fetch the matching lyrics.
    {
        let lines = lines.clone();
        let active = active.clone();
        let current_track = current_track.clone();
        let generation = generation.clone();
        let client = client.clone();
        let list_weak = list.downgrade();
        let track_weak = track.downgrade();
        bus.subscribe(move |snapshot| {
            let Some(item) = snapshot.current_item() else {
                current_track.borrow_mut().clear();
                generation.set(generation.get().wrapping_add(1));
                if let Some(track) = track_weak.upgrade() {
                    track.set_label("");
                }
                if let Some(list) = list_weak.upgrade() {
                    clear_list(&list);
                }
                lines.borrow_mut().clear();
                return;
            };
            let id = item.track.track_id.clone();
            if *current_track.borrow() == id {
                return;
            }
            *current_track.borrow_mut() = id.clone();
            if let Some(track) = track_weak.upgrade() {
                track.set_label(&format!("{} — {}", item.track.title, item.track.artist));
            }

            let generation_done = generation.clone();
            let gen = generation.get().wrapping_add(1);
            generation.set(gen);
            let client = client.clone();
            let lines = lines.clone();
            let active = active.clone();
            let list_weak = list_weak.clone();
            spawn_task(
                async move { api::lyrics(&client, &id).await },
                move |result| {
                    if generation_done.get() != gen {
                        return;
                    }
                    let Some(list) = list_weak.upgrade() else {
                        return;
                    };
                    clear_list(&list);
                    active.set(-1);
                    let mut rendered = Vec::new();
                    if let Ok(data) = result {
                        for line in &data.lyrics {
                            let label = Label::builder()
                                .label(&line.text)
                                .xalign(0.0)
                                .wrap(true)
                                .build();
                            label.add_css_class("jg-lyrics-line");
                            list.append(&label);
                            rendered.push(Line {
                                label,
                                start_secs: line.start_secs(),
                            });
                        }
                    }
                    if rendered.is_empty() {
                        let placeholder = Label::builder()
                            .label("No lyrics for this track.")
                            .xalign(0.0)
                            .wrap(true)
                            .build();
                        placeholder.add_css_class("jg-lyrics-empty");
                        list.append(&placeholder);
                    }
                    *lines.borrow_mut() = rendered;
                },
            );
        });
    }

    root
}
