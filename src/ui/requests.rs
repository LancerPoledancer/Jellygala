//! Requests: Lidarr's download queue with progress and controls.
//!
//! The queue is polled every second while the page is alive; rows are updated
//! in place so progress moves without rebuilding the buttons under the
//! pointer. Each entry can be stopped (removed from the download client) or
//! blocklisted and searched again.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use gtk4::prelude::*;
use gtk4::{Box as GtkBox, Button, Label, Orientation, PolicyType, ProgressBar, ScrolledWindow};

use crate::config;
use crate::lidarr::{self, QueueRecord};
use crate::ui::components;
use crate::ui::nav::UiContext;
use crate::ui::{spawn_background, spawn_task};

const REFRESH: Duration = Duration::from_secs(1);
/// How often Lidarr is asked to refresh its own queue, in seconds. Every
/// poll would flood its command queue.
const LIDARR_REFRESH_SECS: u32 = 10;

/// The live widgets of one queue entry, kept so polls can update them.
struct QueueRow {
    root: GtkBox,
    bar: ProgressBar,
    percent: Label,
}

impl QueueRow {
    fn update(&self, record: &QueueRecord) {
        self.bar.set_fraction(record.progress());
        let mut label = format!("{:.0}%", record.progress() * 100.0);
        if let Some(eta) = record.eta() {
            label.push_str(&format!(" · {eta} left"));
        }
        if self.percent.label() != label {
            self.percent.set_label(&label);
        }
    }
}

/// The rows currently shown, in queue order.
type Rows = Rc<RefCell<Vec<(i64, QueueRow)>>>;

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

    let rows: Rows = Rc::new(RefCell::new(Vec::new()));
    let busy = Rc::new(Cell::new(false));

    // Nudges Lidarr to re-read its download clients, like its own refresh.
    let refresh_lidarr: Rc<dyn Fn()> = {
        let client = client.clone();
        Rc::new(move || {
            let client = client.clone();
            spawn_background(async move {
                if let Err(err) = client.refresh_downloads().await {
                    eprintln!("warning: could not refresh Lidarr downloads: {err:#}");
                }
            });
        })
    };

    // First load, then keep the progress moving while the page exists.
    load_queue(ctx, &client, &body, &scroll, &rows, &busy);
    refresh_lidarr();
    {
        let ctx = ctx.clone();
        let client = client.clone();
        let body = body.clone();
        let rows = rows.clone();
        let busy = busy.clone();
        let refresh_lidarr = refresh_lidarr.clone();
        let ticks = Rc::new(Cell::new(0u32));
        let scroll = scroll.downgrade();
        glib::timeout_add_local(REFRESH, move || {
            let Some(scroll) = scroll.upgrade() else {
                return glib::ControlFlow::Break;
            };
            let tick = ticks.get().wrapping_add(1);
            ticks.set(tick);
            if tick % LIDARR_REFRESH_SECS == 0 {
                refresh_lidarr();
            }
            load_queue(&ctx, &client, &body, &scroll, &rows, &busy);
            glib::ControlFlow::Continue
        });
    }

    scroll.upcast()
}

/// Fetches the queue and reconciles the list. Re-entrant on purpose: row
/// actions call it again once Lidarr confirms them.
fn load_queue(
    ctx: &UiContext,
    client: &lidarr::Client,
    body: &GtkBox,
    scroll: &ScrolledWindow,
    rows: &Rows,
    busy: &Rc<Cell<bool>>,
) {
    // A slow server must not pile up overlapping polls.
    if busy.get() {
        return;
    }
    busy.set(true);
    let ctx = ctx.clone();
    let client = client.clone();
    let client_for_load = client.clone();
    let body = body.clone();
    let rows = rows.clone();
    let busy = busy.clone();
    let scroll = scroll.downgrade();
    spawn_task(
        async move { client_for_load.queue().await },
        move |result| {
            busy.set(false);
            let Some(scroll) = scroll.upgrade() else {
                return;
            };
            match result {
                Ok(page) => apply_queue(&ctx, &client, &body, &scroll, &rows, &busy, page.records),
                Err(err) => {
                    while let Some(child) = body.first_child() {
                        body.remove(&child);
                    }
                    rows.borrow_mut().clear();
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

/// Updates rows in place while the queue keeps the same entries, and rebuilds
/// only when entries appear, disappear, or reorder.
fn apply_queue(
    ctx: &UiContext,
    client: &lidarr::Client,
    body: &GtkBox,
    scroll: &ScrolledWindow,
    rows: &Rows,
    busy: &Rc<Cell<bool>>,
    records: Vec<QueueRecord>,
) {
    let ids: Vec<i64> = records.iter().map(|record| record.id).collect();
    let shown: Vec<i64> = rows.borrow().iter().map(|(id, _)| *id).collect();

    if ids != shown {
        while let Some(child) = body.first_child() {
            body.remove(&child);
        }
        rows.borrow_mut().clear();
        if records.is_empty() {
            let empty = Label::builder()
                .label("Nothing is downloading right now.")
                .xalign(0.0)
                .wrap(true)
                .build();
            empty.add_css_class("jg-empty");
            body.append(&empty);
            return;
        }
        for record in &records {
            let row = queue_row(ctx, client, body, scroll, rows, busy, record.clone());
            body.append(&row.root);
            rows.borrow_mut().push((record.id, row));
        }
    } else {
        for ((_, row), record) in rows.borrow().iter().zip(&records) {
            row.update(record);
        }
    }
}

fn queue_row(
    ctx: &UiContext,
    client: &lidarr::Client,
    body: &GtkBox,
    scroll: &ScrolledWindow,
    rows: &Rows,
    busy: &Rc<Cell<bool>>,
    record: QueueRecord,
) -> QueueRow {
    let container = GtkBox::new(Orientation::Horizontal, 12);
    container.add_css_class("jg-request-row");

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
    container.append(&text);

    let progress = GtkBox::new(Orientation::Vertical, 2);
    progress.set_valign(gtk4::Align::Center);
    progress.set_size_request(160, -1);
    let bar = ProgressBar::new();
    bar.set_fraction(record.progress());
    bar.add_css_class("jg-request-progress");
    let percent = Label::builder().label("").xalign(0.0).build();
    percent.add_css_class("jg-request-percent");
    progress.append(&bar);
    progress.append(&percent);
    container.append(&progress);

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
        let rows = Rc::downgrade(rows);
        let busy = busy.clone();
        let id = record.id;
        stop.connect_clicked(move |button| {
            button.set_sensitive(false);
            let client = client.clone();
            let ctx_done = ctx.clone();
            let client_done = client.clone();
            let body_done = body.clone();
            let scroll_done = scroll.clone();
            let rows_done = rows.clone();
            let busy_done = busy.clone();
            spawn_task(
                async move { client.remove_queue(id, false).await },
                move |result| {
                    if let Some(rows) = rows_done.upgrade() {
                        load_queue(
                            &ctx_done,
                            &client_done,
                            &body_done,
                            &scroll_done,
                            &rows,
                            &busy_done,
                        );
                    }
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
        let rows = Rc::downgrade(rows);
        let busy = busy.clone();
        let id = record.id;
        let album_id = record.album_id;
        blocklist.connect_clicked(move |button| {
            button.set_sensitive(false);
            let client = client.clone();
            let ctx_done = ctx.clone();
            let client_done = client.clone();
            let body_done = body.clone();
            let scroll_done = scroll.clone();
            let rows_done = rows.clone();
            let busy_done = busy.clone();
            spawn_task(
                async move {
                    client.remove_queue(id, true).await?;
                    if let Some(album_id) = album_id {
                        client.album_search(&[album_id]).await?;
                    }
                    Ok(())
                },
                move |result: anyhow::Result<()>| {
                    if let Some(rows) = rows_done.upgrade() {
                        load_queue(
                            &ctx_done,
                            &client_done,
                            &body_done,
                            &scroll_done,
                            &rows,
                            &busy_done,
                        );
                    }
                    if let Err(err) = result {
                        let message = format!("Could not blocklist the download: {err:#}");
                        (ctx_done.notice)(Some(&message));
                    }
                },
            );
        });
    }
    actions.append(&blocklist);
    container.append(&actions);

    let row = QueueRow {
        root: container,
        bar,
        percent,
    };
    row.update(&record);
    row
}
