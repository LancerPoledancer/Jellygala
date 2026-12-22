//! Lyrics panel shown on the right side of the turntable.
//!
//! Fetches lyrics for the currently playing track from Jellyfin and follows
//! the song: the line matching the playback position is highlighted and kept
//! centered. Lyrics without timestamps are spread across the track duration
//! so they still scroll along instead of forcing a manual read.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use gtk4::prelude::*;
use gtk4::{glib, Align, Box as GtkBox, Label, Orientation, PolicyType, ScrolledWindow};

use crate::jellyfin::api;
use crate::jellyfin::client::Client;
use crate::playback_controller::PlaybackController;
use crate::ui::components;
use crate::ui::snapshots::SnapshotBus;
use crate::ui::spawn_task;

/// One rendered lyric line, with its start time in seconds when known.
struct Line {
    label: Label,
    start_secs: Option<u64>,
}

/// Eases the viewport towards `target` instead of snapping, so the lyrics
/// glide along with the song. A newer target cancels the running animation.
fn animate_scroll(scroll: &ScrolledWindow, target: f64, generation: &Rc<Cell<u64>>) {
    let gen = generation.get().wrapping_add(1);
    generation.set(gen);
    let scroll_weak = scroll.downgrade();
    let generation = generation.clone();
    glib::timeout_add_local(Duration::from_millis(16), move || {
        if generation.get() != gen {
            return glib::ControlFlow::Break;
        }
        let Some(scroll) = scroll_weak.upgrade() else {
            return glib::ControlFlow::Break;
        };
        let adjustment = scroll.vadjustment();
        let current = adjustment.value();
        let delta = target - current;
        if delta.abs() < 1.0 {
            adjustment.set_value(target);
            return glib::ControlFlow::Break;
        }
        adjustment.set_value(current + delta * 0.22);
        glib::ControlFlow::Continue
    });
}

/// Builds the lyrics panel. It fills the right side of the turntable and
/// follows the playback snapshot bus.
pub fn build(controller: &Rc<PlaybackController>, client: &Client, bus: &SnapshotBus) -> GtkBox {
    let root = GtkBox::new(Orientation::Vertical, 8);
    root.add_css_class("jg-lyrics");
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

    // The scrollbar stays functional but is hidden in CSS (see base.css):
    // with PolicyType::Never the viewport stops following the adjustment,
    // which also breaks the follow-along scrolling.
    let scroll = ScrolledWindow::builder()
        .hscrollbar_policy(PolicyType::Never)
        .vscrollbar_policy(PolicyType::Automatic)
        .vexpand(true)
        .build();
    scroll.add_css_class("jg-lyrics-scroll");
    let list = GtkBox::new(Orientation::Vertical, 12);
    list.add_css_class("jg-lyrics-lines");
    scroll.set_child(Some(&list));
    root.append(&scroll);

    let lines: Rc<RefCell<Vec<Line>>> = Rc::new(RefCell::new(Vec::new()));
    let active = Rc::new(Cell::new(-1i64));
    // Set whenever the highlight must be re-applied and re-centered, even if
    // the active index itself did not change (panel just became visible, the
    // lyrics were not laid out yet, the track was seeked, ...).
    let resync = Rc::new(Cell::new(true));
    let current_track = Rc::new(RefCell::new(String::new()));
    let generation = Rc::new(Cell::new(0u64));
    let scroll_anim = Rc::new(Cell::new(0u64));

    // Follow the playback position: highlight the current line and keep it
    // centered. The panel lives for the whole shell, so strong references
    // here are safe; the timer stops once the scroll area is gone.
    {
        let controller = controller.clone();
        let lines = lines.clone();
        let active = active.clone();
        let resync = resync.clone();
        let scroll_anim = scroll_anim.clone();
        let scroll_weak = scroll.downgrade();
        glib::timeout_add_local(Duration::from_millis(250), move || {
            let Some(scroll) = scroll_weak.upgrade() else {
                return glib::ControlFlow::Break;
            };
            // While the turntable is hidden there is no allocation to scroll
            // to. Drop the active mark so the first visible tick re-syncs.
            if !scroll.is_mapped() {
                if active.get() != -1 {
                    let lines = lines.borrow();
                    if let Some(old) = usize::try_from(active.get())
                        .ok()
                        .and_then(|i| lines.get(i))
                    {
                        old.label.remove_css_class("active");
                    }
                    drop(lines);
                    active.set(-1);
                }
                resync.set(true);
                return glib::ControlFlow::Continue;
            }
            let Some(position) = controller.position_secs() else {
                return glib::ControlFlow::Continue;
            };
            let lines = lines.borrow();
            if lines.is_empty() {
                return glib::ControlFlow::Continue;
            }
            let index = if lines.iter().any(|line| line.start_secs.is_some()) {
                let mut index = -1i64;
                for (i, line) in lines.iter().enumerate() {
                    match line.start_secs {
                        Some(start) if start <= position => index = i as i64,
                        Some(_) => break,
                        None => {}
                    }
                }
                index
            } else {
                // Unsynced lyrics: spread the lines across the track duration.
                match controller.duration_secs() {
                    Some(duration) if duration > 0 => {
                        let index =
                            (position as f64 / duration as f64 * lines.len() as f64) as usize;
                        index.min(lines.len() - 1) as i64
                    }
                    _ => -1,
                }
            };
            if index != active.get() {
                if let Some(old) = usize::try_from(active.get())
                    .ok()
                    .and_then(|i| lines.get(i))
                {
                    old.label.remove_css_class("active");
                }
                active.set(index);
                resync.set(true);
            }
            if resync.get() {
                if let Some(line) = usize::try_from(index).ok().and_then(|i| lines.get(i)) {
                    // Wait for the first real allocation: right after the
                    // panel is shown the viewport may still be zero-sized,
                    // which would compute a bogus scroll target.
                    if line.label.allocation().height() == 0 {
                        return glib::ControlFlow::Continue;
                    }
                    line.label.add_css_class("active");
                    let adjustment = scroll.vadjustment();
                    let page = adjustment.page_size();
                    let target = (f64::from(line.label.allocation().y())
                        + f64::from(line.label.allocation().height()) / 2.0
                        - page / 2.0)
                        .clamp(0.0, (adjustment.upper() - page).max(0.0));
                    animate_scroll(&scroll, target, &scroll_anim);
                }
                resync.set(false);
            }
            glib::ControlFlow::Continue
        });
    }

    // Follow track changes and fetch the matching lyrics.
    {
        let lines = lines.clone();
        let active = active.clone();
        let resync = resync.clone();
        let current_track = current_track.clone();
        let generation = generation.clone();
        let scroll_anim = scroll_anim.clone();
        let client = client.clone();
        let list_weak = list.downgrade();
        let track_weak = track.downgrade();
        let scroll_weak = scroll.downgrade();
        bus.subscribe(move |snapshot| {
            let Some(item) = snapshot.current_item() else {
                current_track.borrow_mut().clear();
                generation.set(generation.get().wrapping_add(1));
                if let Some(track) = track_weak.upgrade() {
                    track.set_label("");
                }
                if let Some(list) = list_weak.upgrade() {
                    components::clear_box(&list);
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
            let resync = resync.clone();
            let list_weak = list_weak.clone();
            let scroll_weak = scroll_weak.clone();
            let scroll_anim = scroll_anim.clone();
            spawn_task(
                async move { api::lyrics(&client, &id).await },
                move |result| {
                    if generation_done.get() != gen {
                        return;
                    }
                    let Some(list) = list_weak.upgrade() else {
                        return;
                    };
                    components::clear_box(&list);
                    active.set(-1);
                    scroll_anim.set(scroll_anim.get().wrapping_add(1));
                    if let Some(scroll) = scroll_weak.upgrade() {
                        scroll.vadjustment().set_value(0.0);
                    }
                    let mut rendered = Vec::new();
                    if let Ok(data) = result {
                        for line in &data.lyrics {
                            // Jellyfin often returns blank spacer lines; they
                            // would otherwise become invisible "active" lines.
                            if line.text.trim().is_empty() {
                                continue;
                            }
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
                    resync.set(true);
                },
            );
        });
    }

    root
}
