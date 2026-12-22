//! Downloads page: everything stored for offline listening.
//!
//! The page reads only the local manifest, so it keeps working when the
//! server is unreachable. It groups tracks by album and reuses the shared
//! track list in its offline mode (no favorite hearts or server actions).

use std::rc::Rc;

use gtk4::prelude::*;
use gtk4::{Box as GtkBox, Button, Label, Orientation, PolicyType, ScrolledWindow};

use crate::downloads::DownloadEntry;
use crate::ui::components::{self, build_track_list, clear_box, TrackListOptions};
use crate::ui::nav::UiContext;

fn message_label(text: &str) -> Label {
    let label = Label::builder().label(text).xalign(0.0).wrap(true).build();
    label.add_css_class("jg-empty");
    label
}

/// `1.4 GB`-style size, matching how the settings window reports usage.
pub fn format_size(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["B", "KiB", "MiB", "GiB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

pub fn build(ctx: &UiContext) -> ScrolledWindow {
    let scroll = ScrolledWindow::new();
    scroll.set_policy(PolicyType::Never, PolicyType::Automatic);
    scroll.set_hexpand(true);
    scroll.set_vexpand(true);
    scroll.add_css_class("jg-page-scroll");

    let content = GtkBox::new(Orientation::Vertical, 16);
    content.add_css_class("jg-page-content");

    let header = components::page_header(ctx, "Downloads", "Stored for offline listening");
    content.append(&header.root);

    let body = GtkBox::new(Orientation::Vertical, 18);
    body.add_css_class("jg-page-body");
    content.append(&body);

    scroll.set_child(Some(&content));
    render(ctx, &body, &header.subtitle, &header.actions);
    scroll
}

fn render(ctx: &UiContext, body: &GtkBox, subtitle: &Label, actions: &GtkBox) {
    clear_box(body);
    clear_box(actions);

    let entries = ctx.downloads.entries();
    let (bytes, _) = ctx.downloads.usage();
    if entries.is_empty() {
        subtitle.set_label("Nothing downloaded yet");
        body.append(&message_label(
            "No downloads yet. Use Download on an album, playlist, or track and it will appear here.",
        ));
        return;
    }
    subtitle.set_label(&format!(
        "{} track{} · {}",
        entries.len(),
        if entries.len() == 1 { "" } else { "s" },
        format_size(bytes)
    ));

    let all_tracks: Vec<crate::jellyfin::api::Track> =
        entries.iter().map(DownloadEntry::as_track).collect();
    let play = Button::with_label("Play all");
    play.add_css_class("jg-btn");
    play.add_css_class("jg-btn-primary");
    {
        let controller = ctx.controller.clone();
        play.connect_clicked(move |_| controller.play_tracks(&all_tracks, 0));
    }
    let folder = Button::with_label("Open folder");
    folder.add_css_class("jg-btn");
    {
        let downloads = ctx.downloads.clone();
        folder.connect_clicked(move |_| downloads.open_folder());
    }
    actions.append(&play);
    actions.append(&folder);

    // `entries` is sorted by album, so equal albums are adjacent.
    let mut groups: Vec<(String, Vec<DownloadEntry>)> = Vec::new();
    for entry in entries {
        let key = entry
            .album_id
            .clone()
            .unwrap_or_else(|| entry.album.clone());
        match groups.last_mut() {
            Some((last, items)) if *last == key => items.push(entry),
            _ => groups.push((key, vec![entry])),
        }
    }

    for (_, items) in groups {
        let album = items
            .first()
            .map(|entry| entry.album.clone())
            .unwrap_or_default();
        let artist = items
            .first()
            .map(|entry| entry.artist.clone())
            .unwrap_or_default();

        let header = GtkBox::new(Orientation::Horizontal, 8);
        header.add_css_class("jg-section-header");
        let title = Label::builder()
            .label(if album.is_empty() {
                "Unknown Album"
            } else {
                album.as_str()
            })
            .xalign(0.0)
            .build();
        title.add_css_class("jg-section-title");
        let sub = Label::builder()
            .label(if artist.is_empty() {
                format!("{} tracks", items.len())
            } else {
                format!("{artist} · {} tracks", items.len())
            })
            .xalign(0.0)
            .hexpand(true)
            .ellipsize(gtk4::pango::EllipsizeMode::End)
            .build();
        sub.add_css_class("jg-row-sub");
        header.append(&title);
        header.append(&sub);
        body.append(&header);

        let tracks: Vec<crate::jellyfin::api::Track> =
            items.iter().map(DownloadEntry::as_track).collect();
        let downloads = ctx.downloads.clone();
        let subtitle = subtitle.downgrade();
        let options = TrackListOptions {
            on_remove: Some(Rc::new(move |track| {
                downloads.remove(&track.id);
                if let Some(subtitle) = subtitle.upgrade() {
                    let (bytes, _) = downloads.usage();
                    let count = downloads.entries().len();
                    subtitle.set_label(&format!(
                        "{count} track{} · {}",
                        if count == 1 { "" } else { "s" },
                        format_size(bytes)
                    ));
                }
            })),
            ..TrackListOptions::offline()
        };
        body.append(&build_track_list(ctx, tracks, options));
    }
}

#[cfg(test)]
mod tests {
    use super::format_size;

    #[test]
    fn sizes_are_human_readable() {
        assert_eq!(format_size(0), "0 B");
        assert_eq!(format_size(512), "512 B");
        assert_eq!(format_size(2048), "2.0 KiB");
        assert_eq!(format_size(3 * 1024 * 1024), "3.0 MiB");
        assert_eq!(format_size(1536 * 1024 * 1024), "1.5 GiB");
    }
}
