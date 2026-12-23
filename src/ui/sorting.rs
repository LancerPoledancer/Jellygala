//! Sort controls shared by the library pages.
//!
//! Each page declares the keys it can sort by; the choice is kept in the
//! [`Navigator`] for the rest of the session, so it survives switching pages.

use std::cell::Cell;
use std::cmp::Ordering;
use std::rc::Rc;

use gtk4::prelude::*;
use gtk4::{Box as GtkBox, Button, DropDown, Orientation};

/// One sortable key a page offers.
#[derive(Clone, Copy)]
pub struct SortKey {
    pub id: &'static str,
    pub label: &'static str,
}

/// The chosen sort: a key id and a direction.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct SortChoice {
    pub key: &'static str,
    pub ascending: bool,
}

impl SortChoice {
    pub const fn new(key: &'static str, ascending: bool) -> Self {
        Self { key, ascending }
    }

    /// Applies the chosen direction to the key's ordering.
    pub fn apply(self, order: Ordering) -> Ordering {
        if self.ascending {
            order
        } else {
            order.reverse()
        }
    }
}

/// Case-insensitive text order, the way people read lists.
pub fn text_order(a: &str, b: &str) -> Ordering {
    a.to_lowercase().cmp(&b.to_lowercase())
}

/// A key dropdown plus a direction toggle.
pub fn sort_control(
    keys: &[SortKey],
    current: SortChoice,
    on_change: impl Fn(SortChoice) + 'static,
) -> GtkBox {
    let bar = GtkBox::new(Orientation::Horizontal, 4);
    bar.add_css_class("jg-sort");

    let labels: Vec<&str> = keys.iter().map(|key| key.label).collect();
    let dropdown = DropDown::from_strings(&labels);
    dropdown.add_css_class("jg-sort-key");
    dropdown.set_tooltip_text(Some("Sort by"));
    let selected = keys
        .iter()
        .position(|key| key.id == current.key)
        .unwrap_or(0);
    dropdown.set_selected(selected as u32);

    let direction = Button::with_label(if current.ascending { "↑" } else { "↓" });
    direction.add_css_class("jg-sort-dir");
    direction.set_tooltip_text(Some(if current.ascending {
        "Ascending"
    } else {
        "Descending"
    }));

    let state = Rc::new(Cell::new(current));
    let on_change = Rc::new(on_change);
    let keys = keys.to_vec();
    {
        let state = state.clone();
        let direction = direction.downgrade();
        let on_change = on_change.clone();
        dropdown.connect_selected_notify(move |dropdown| {
            let Some(key) = keys.get(dropdown.selected() as usize) else {
                return;
            };
            let mut choice = state.get();
            choice.key = key.id;
            state.set(choice);
            if let Some(direction) = direction.upgrade() {
                direction.set_label(if choice.ascending { "↑" } else { "↓" });
            }
            on_change(choice);
        });
    }
    {
        let state = state.clone();
        let on_change = on_change.clone();
        direction.connect_clicked(move |button| {
            let mut choice = state.get();
            choice.ascending = !choice.ascending;
            state.set(choice);
            button.set_label(if choice.ascending { "↑" } else { "↓" });
            button.set_tooltip_text(Some(if choice.ascending {
                "Ascending"
            } else {
                "Descending"
            }));
            on_change(choice);
        });
    }

    bar.append(&dropdown);
    bar.append(&direction);
    bar
}
