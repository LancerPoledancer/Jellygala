use std::cell::RefCell;
use std::rc::Rc;

use gtk4::prelude::*;
use gtk4::{
    Box as GtkBox, Button, Label, ListBox, ListBoxRow, Orientation, Picture, PolicyType, Revealer,
    RevealerTransitionType, ScrolledWindow, SelectionMode,
};

use crate::jellyfin::client::Client;
use crate::playback_controller::{PlaybackController, PlaybackSnapshot};
use crate::queue::QueueItem;
use crate::ui::art::ArtCache;
use crate::ui::SnapshotBus;

/// Queue artwork load resolution: 2x the 48px edge drawn in the row.
const THUMB_SIZE: u32 = 96;

/// Slide-over queue ledger.
pub struct QueuePanel {
    pub revealer: Revealer,
    pub scrim: GtkBox,
    heading_count: Label,
    list: ListBox,
    signature: RefCell<(Vec<u64>, Option<usize>)>,
    client: Client,
    art: ArtCache,
}

/// Queue size caption. Counts stay numeric up to three digits; beyond that
/// the exact number gets unwieldy, so it collapses to an infinity mark.
fn queue_label(len: usize) -> String {
    if len > 999 {
        "∞ In Queue".to_string()
    } else {
        format!("{len} In Queue")
    }
}

impl QueuePanel {
    pub fn new(
        controller: Rc<PlaybackController>,
        client: Client,
        bus: &SnapshotBus,
        art: &ArtCache,
        on_close: Rc<dyn Fn()>,
    ) -> Rc<Self> {
        let panel = GtkBox::new(Orientation::Vertical, 0);
        panel.add_css_class("jg-queue-panel");
        panel.set_size_request(192, -1);
        panel.set_vexpand(true);

        let heading_count = Label::builder()
            .label("0 In Queue")
            .xalign(0.0)
            .hexpand(true)
            .build();
        heading_count.add_css_class("jg-queue-heading");

        let close = Button::builder()
            .icon_name("window-close-symbolic")
            .tooltip_text("Close the queue")
            .build();
        close.add_css_class("jg-icon-btn");

        let header = GtkBox::new(Orientation::Horizontal, 8);
        header.add_css_class("jg-queue-header");
        header.append(&heading_count);
        header.append(&close);

        let rule = GtkBox::new(Orientation::Horizontal, 0);
        rule.add_css_class("jg-rule");
        rule.set_size_request(-1, 1);

        let list = ListBox::builder()
            .selection_mode(SelectionMode::None)
            .build();
        list.add_css_class("jg-queue-list");
        let scrolled = ScrolledWindow::builder()
            .hscrollbar_policy(PolicyType::Never)
            .vexpand(true)
            .child(&list)
            .build();

        let clear = Button::with_label("Clear upcoming");
        clear.add_css_class("jg-btn");
        clear.set_hexpand(true);
        let footer = GtkBox::new(Orientation::Vertical, 0);
        footer.add_css_class("jg-queue-footer");
        footer.append(&clear);

        panel.append(&header);
        panel.append(&rule);
        panel.append(&scrolled);
        panel.append(&footer);

        let revealer = Revealer::new();
        revealer.set_transition_type(RevealerTransitionType::SlideRight);
        revealer.set_transition_duration(280);
        revealer.set_halign(gtk4::Align::End);
        revealer.set_valign(gtk4::Align::Fill);
        revealer.set_child(Some(&panel));

        let scrim = GtkBox::new(Orientation::Vertical, 0);
        scrim.add_css_class("jg-scrim");
        scrim.set_hexpand(true);
        scrim.set_vexpand(true);
        scrim.set_visible(false);

        {
            let on_close = on_close.clone();
            close.connect_clicked(move |_| on_close());
        }

        {
            let on_close = on_close.clone();
            let click = gtk4::GestureClick::new();
            click.connect_released(move |_, _, _, _| on_close());
            scrim.add_controller(click);
        }

        {
            let controller = controller.clone();
            clear.connect_clicked(move |_| controller.clear_upcoming());
        }

        let panel = Rc::new(Self {
            revealer,
            scrim,
            heading_count,
            list,
            signature: RefCell::new((Vec::new(), None)),
            client,
            art: art.clone(),
        });

        panel.rebuild(&controller.snapshot(), &controller);
        {
            let weak = Rc::downgrade(&panel);
            let weak_controller = Rc::downgrade(&controller);
            bus.subscribe(move |snapshot| {
                if let Some(panel) = weak.upgrade() {
                    if let Some(controller) = weak_controller.upgrade() {
                        panel.rebuild(snapshot, &controller);
                    }
                }
            });
        }

        panel
    }

    pub fn open(&self) {
        self.scrim.set_visible(true);
        self.revealer.set_reveal_child(true);
    }

    pub fn close(&self) {
        self.revealer.set_reveal_child(false);
        self.scrim.set_visible(false);
    }

    pub fn toggle(&self) {
        if self.revealer.reveals_child() {
            self.close();
        } else {
            self.open();
        }
    }

    fn rebuild(&self, snapshot: &PlaybackSnapshot, controller: &Rc<PlaybackController>) {
        self.heading_count
            .set_label(&queue_label(snapshot.items.len()));

        let signature = (
            snapshot
                .items
                .iter()
                .map(|item| item.uid)
                .collect::<Vec<_>>(),
            snapshot.current,
        );
        if *self.signature.borrow() == signature {
            return;
        }

        *self.signature.borrow_mut() = signature;

        while let Some(row) = self.list.row_at_index(0) {
            self.list.remove(&row);
        }

        if snapshot.items.is_empty() {
            let empty = Label::builder()
                .label("Nothing queued. Choose an album to begin.")
                .wrap(true)
                .xalign(0.0)
                .build();
            empty.add_css_class("jg-empty");
            let row = ListBoxRow::new();
            row.set_activatable(false);
            row.set_selectable(false);
            row.set_child(Some(&empty));
            self.list.append(&row);
            return;
        }

        for (index, item) in snapshot.items.iter().enumerate() {
            let current = snapshot.current == Some(index);
            let row = self.make_row(controller, index, item, current);
            self.list.append(&row);
        }
    }

    fn make_row(
        &self,
        controller: &Rc<PlaybackController>,
        index: usize,
        item: &QueueItem,
        current: bool,
    ) -> ListBoxRow {
        let number = Label::new(Some(&(index + 1).to_string()));
        number.add_css_class("jg-queue-number");
        number.set_width_chars(2);

        let cover = Picture::new();
        cover.set_content_fit(gtk4::ContentFit::Cover);
        cover.set_size_request(48, 48);
        cover.set_valign(gtk4::Align::Center);
        cover.add_css_class("jg-art");
        cover.set_visible(false);
        if let Some(album_id) = &item.track.album_id {
            let cover_ui = cover.clone();
            self.art
                .load(&self.client, album_id, THUMB_SIZE, move |texture| {
                    if let Some(texture) = texture {
                        cover_ui.set_paintable(Some(&texture));
                        cover_ui.set_visible(true);
                    }
                });
        }

        let title = Label::builder()
            .label(&item.track.title)
            .xalign(0.0)
            .ellipsize(gtk4::pango::EllipsizeMode::End)
            .build();
        title.add_css_class("jg-queue-title");

        let artist = Label::builder()
            .label(&item.track.artist)
            .xalign(0.0)
            .ellipsize(gtk4::pango::EllipsizeMode::End)
            .build();
        artist.add_css_class("jg-queue-artist");

        let text = GtkBox::new(Orientation::Vertical, 0);
        text.set_hexpand(true);
        text.set_valign(gtk4::Align::Center);
        text.append(&title);
        text.append(&artist);

        let remove = Button::with_label("×");
        remove.add_css_class("jg-queue-remove");
        remove.set_tooltip_text(Some("Remove from the queue"));
        {
            let controller = controller.clone();
            remove.connect_clicked(move |_| controller.remove(index));
        }

        let row_box = GtkBox::new(Orientation::Horizontal, 8);
        row_box.add_css_class("jg-row-box");
        row_box.append(&number);
        row_box.append(&cover);
        row_box.append(&text);
        row_box.append(&remove);

        let row = ListBoxRow::new();
        row.add_css_class("jg-queue-row");
        if current {
            row.add_css_class("jg-now-playing");
        }

        row.set_child(Some(&row_box));

        {
            let controller = controller.clone();
            let click = gtk4::GestureClick::new();
            click.connect_released(move |_, _, _, _| controller.jump(index));
            row.add_controller(click);
        }

        row
    }
}

#[cfg(test)]
mod tests {
    use super::queue_label;

    #[test]
    fn queue_label_switches_to_infinity_past_three_digits() {
        assert_eq!(queue_label(0), "0 In Queue");
        assert_eq!(queue_label(42), "42 In Queue");
        assert_eq!(queue_label(999), "999 In Queue");
        assert_eq!(queue_label(1000), "∞ In Queue");
    }
}
