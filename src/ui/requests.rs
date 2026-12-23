//! Requests: Lidarr's download queue with progress and controls.
//!
//! The queue is polled while the page is alive; each entry can be stopped
//! (removed from the download client) or blocklisted and searched again.

use std::time::Duration;

use gtk4::prelude::*;
use gtk4::{Box as GtkBox, Button, Label, Orientation, PolicyType, ProgressBar, ScrolledWindow};

use crate::config;
use crate::lidarr::{self, QueueRecord};
use crate::ui::components;
use crate::ui::nav::UiContext;
use crate::ui::spawn_task;

const REFRESH: Duration = Duration::from_secs(10);

pub fn build(ctx: &UiContext) -> gtk4::Widget {
    let scroll = ScrolledWindow::new();
    scroll.set_policy(PolicyType::Never, PolicyType::Automatic);
    scroll.set_hexpand(true);
    scroll.set_vexpand(true);
    scroll.add_css_class("jg-page-scroll");

    let content = GtkBox::new(Orientation::Vertical, 16);
    content.add_css_class("jg-page-content");

    let header = components::page_header(ctx, "Requests", "Lidarr's download queue");
    content.append(&header.root);

    let body = GtkBox::new(Orientation::Vertical, 8);
    body.add_css_class("jg-page-body");
    content.append(&body);
    scroll.set_child(Some(&content));

    let settings = config::load_settings();
    let Some(client) = lidarr::Client::from_settings(&settings) else {
        let note = Label::builder()
            .label("Connect Lidarr in Settings → Music requests.")
            .xalign(0.0)
            .wrap(true)
            .build();
        note.add_css_class("jg-empty");
        body.append(&note);
        return scroll.upcast();
    };

    let refresh = Button::with_label("Refresh");
    refresh.add_css_class("jg-btn");
    {
        let ctx = ctx.clone();
        let client = client.clone();
        let body = body.clone();
        let scroll = scroll.clone();
        refresh.connect_clicked(move |_| load_queue(&ctx, &client, &body, &scroll));
    }
    header.actions.append(&refresh);

    // First load, then keep progress moving while the page exists.
    load_queue(ctx, &client, &body, &scroll);
    {
        let ctx = ctx.clone();
        let client = client.clone();
        let body = body.clone();
        let scroll = scroll.downgrade();
        glib::timeout_add_local(REFRESH, move || {
            let Some(scroll) = scroll.upgrade() else {
                return glib::ControlFlow::Break;
            };
            load_queue(&ctx, &client, &body, &scroll);
            glib::ControlFlow::Continue
        });
    }

    scroll.upcast()
}

/// Fetches the queue and rebuilds the list. Re-entrant on purpose: row actions
/// call it again once Lidarr confirms them.
fn load_queue(ctx: &UiContext, client: &lidarr::Client, body: &GtkBox, scroll: &ScrolledWindow) {
    let ctx = ctx.clone();
    let client = client.clone();
    let client_for_load = client.clone();
    let body = body.clone();
    let scroll = scroll.downgrade();
    spawn_task(
        async move { client_for_load.queue().await },
        move |result| {
            let Some(scroll) = scroll.upgrade() else {
                return;
            };
            while let Some(child) = body.first_child() {
                body.remove(&child);
            }
            match result {
                Ok(page) if page.records.is_empty() => {
                    let empty = Label::builder()
                        .label("Nothing is downloading right now.")
                        .xalign(0.0)
                        .wrap(true)
                        .build();
                    empty.add_css_class("jg-empty");
                    body.append(&empty);
                }
                Ok(page) => {
                    for record in page.records {
                        body.append(&queue_row(&ctx, &client, &body, &scroll, record));
                    }
                }
                Err(err) => {
                    let label = Label::builder()
                        .label(format!("Could not load the Lidarr queue: {err:#}"))
                        .xalign(0.0)
                        .wrap(true)
                        .build();
                    label.add_css_class("jg-empty");
                    body.append(&label);
                }
            }
        },
    );
}

fn queue_row(
    ctx: &UiContext,
    client: &lidarr::Client,
    body: &GtkBox,
    scroll: &ScrolledWindow,
    record: QueueRecord,
) -> GtkBox {
    let row = GtkBox::new(Orientation::Horizontal, 12);
    row.add_css_class("jg-request-row");

    let text = GtkBox::new(Orientation::Vertical, 1);
    text.set_hexpand(true);
    text.set_valign(gtk4::Align::Center);

    let title = Label::builder()
        .label(&record.title)
        .xalign(0.0)
        .ellipsize(gtk4::pango::EllipsizeMode::End)
        .build();
    title.add_css_class("jg-request-title");
    text.append(&title);

    let mut meta_parts: Vec<String> = Vec::new();
    if !record.album_title().is_empty() {
        meta_parts.push(record.album_title().to_string());
    }
    if !record.artist_name().is_empty() {
        meta_parts.push(record.artist_name().to_string());
    }
    if !record.indexer.is_empty() {
        meta_parts.push(record.indexer.clone());
    }
    if !record.status.is_empty() {
        meta_parts.push(record.status.clone());
    }
    let meta = Label::builder()
        .label(meta_parts.join("  ·  "))
        .xalign(0.0)
        .ellipsize(gtk4::pango::EllipsizeMode::End)
        .build();
    meta.add_css_class("jg-request-meta");
    if !record.error_message.is_empty() {
        meta.set_tooltip_text(Some(&record.error_message));
    }
    text.append(&meta);
    row.append(&text);

    let progress = GtkBox::new(Orientation::Vertical, 2);
    progress.set_valign(gtk4::Align::Center);
    progress.set_size_request(160, -1);
    let bar = ProgressBar::new();
    bar.set_fraction(record.progress());
    bar.add_css_class("jg-request-progress");
    let percent = Label::builder()
        .label(format!("{:.0}%", record.progress() * 100.0))
        .xalign(0.0)
        .build();
    percent.add_css_class("jg-request-percent");
    progress.append(&bar);
    if let Some(eta) = record.eta() {
        percent.set_label(&format!("{:.0}% · {eta} left", record.progress() * 100.0));
    }
    progress.append(&percent);
    row.append(&progress);

    let actions = GtkBox::new(Orientation::Horizontal, 6);
    actions.set_valign(gtk4::Align::Center);

    let stop = Button::with_label("Stop");
    stop.add_css_class("jg-btn");
    stop.set_tooltip_text(Some("Remove this download from the queue"));
    {
        let ctx = ctx.clone();
        let client = client.clone();
        let body = body.clone();
        let scroll = scroll.clone();
        let id = record.id;
        stop.connect_clicked(move |button| {
            button.set_sensitive(false);
            let client = client.clone();
            let ctx_done = ctx.clone();
            let client_done = client.clone();
            let body_done = body.clone();
            let scroll_done = scroll.clone();
            spawn_task(
                async move { client.remove_queue(id, false).await },
                move |result| {
                    load_queue(&ctx_done, &client_done, &body_done, &scroll_done);
                    if let Err(err) = result {
                        let message = format!("Could not stop the download: {err:#}");
                        (ctx_done.notice)(Some(&message));
                    }
                },
            );
        });
    }
    actions.append(&stop);

    let blocklist = Button::with_label("Blocklist");
    blocklist.add_css_class("jg-btn");
    blocklist.set_tooltip_text(Some("Blacklist this source and search for the album again"));
    {
        let ctx = ctx.clone();
        let client = client.clone();
        let body = body.clone();
        let scroll = scroll.clone();
        let id = record.id;
        let album_id = record.album_id;
        blocklist.connect_clicked(move |button| {
            button.set_sensitive(false);
            let client = client.clone();
            let ctx_done = ctx.clone();
            let client_done = client.clone();
            let body_done = body.clone();
            let scroll_done = scroll.clone();
            spawn_task(
                async move {
                    client.remove_queue(id, true).await?;
                    if let Some(album_id) = album_id {
                        client.album_search(&[album_id]).await?;
                    }
                    Ok(())
                },
                move |result: anyhow::Result<()>| {
                    load_queue(&ctx_done, &client_done, &body_done, &scroll_done);
                    if let Err(err) = result {
                        let message = format!("Could not blocklist the download: {err:#}");
                        (ctx_done.notice)(Some(&message));
                    }
                },
            );
        });
    }
    actions.append(&blocklist);
    row.append(&actions);

    row
}
