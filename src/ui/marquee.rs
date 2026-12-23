//! A fixed-width single-line text ticker.
//!
//! Long text rests ellipsized, then after a pause scrolls to its end, holds,
//! scrolls back, and repeats - the classic now-playing marquee. Short text
//! never moves. The ticker only runs while it is actually scrolling, so an
//! idle transport costs nothing.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::{Duration, Instant};

use gtk4::prelude::*;
use gtk4::{glib, Adjustment, Label, PolicyType, ScrolledWindow};

/// Pause before each pass, and at each end of the text.
const HOLD: Duration = Duration::from_secs(2);
/// Scrolling speed in pixels per second.
const SPEED: f64 = 26.0;

/// Live state of one marquee. The widget tree keeps it alive through its tick
/// callbacks; pages keep a strong `Rc` only while they need to set the text.
pub struct MarqueeState {
    label: Label,
    adjustment: Adjustment,
    /// Width to assume before the widget has been allocated.
    fallback_width: i32,
    full: RefCell<String>,
    /// Bumped on every text change so stale timeouts and ticks bail out.
    generation: Cell<u64>,
}

impl MarqueeState {
    pub fn set_text(self: &Rc<Self>, text: &str) {
        let text = text.trim();
        if &*self.full.borrow() == text && !text.is_empty() {
            return;
        }
        *self.full.borrow_mut() = text.to_string();
        let generation = self.generation.get() + 1;
        self.generation.set(generation);
        self.adjustment.set_value(0.0);
        self.show_resting_text();
        if self.overflows() {
            hold_then(self.clone(), generation, true);
        }
    }

    fn width(&self) -> i32 {
        let page = self.adjustment.page_size();
        if page > 1.0 {
            page as i32
        } else {
            self.fallback_width
        }
    }

    fn overflows(&self) -> bool {
        text_width(&self.label, &self.full.borrow()) > self.width()
    }

    /// Ellipsized text while idle, the whole text while scrolling.
    fn show_resting_text(&self) {
        let full = self.full.borrow();
        let text = if text_width(&self.label, &full) > self.width() {
            ellipsize(&self.label, &full, self.width())
        } else {
            full.to_string()
        };
        self.label.set_label(&text);
    }
}

/// Builds the ticker widget. `width` is the fixed slot the text lives in.
pub fn marquee(width: i32, class: &str) -> (ScrolledWindow, Rc<MarqueeState>) {
    let label = Label::builder()
        .label("")
        .xalign(0.0)
        .single_line_mode(true)
        .build();
    label.add_css_class(class);

    let scroll = ScrolledWindow::new();
    scroll.set_policy(PolicyType::Automatic, PolicyType::Never);
    scroll.set_propagate_natural_height(true);
    // Keep the scroller from ever asking the transport row for the text's
    // full width: the row must not reflow when a long name comes in.
    scroll.set_max_content_width(width);
    scroll.set_size_request(width, -1);
    scroll.add_css_class("jg-marquee");
    scroll.set_child(Some(&label));

    let state = Rc::new(MarqueeState {
        adjustment: scroll.hadjustment(),
        label,
        fallback_width: width,
        full: RefCell::new(String::new()),
        generation: Cell::new(0),
    });
    {
        // Tie the state's lifetime to the widget: pages only keep a weak
        // handle, so nothing outlives the transport.
        let keep = state.clone();
        scroll.connect_destroy(move |_| {
            let _ = &keep;
        });
    }
    (scroll, state)
}

fn text_width(label: &Label, text: &str) -> i32 {
    let layout = label.layout().copy();
    layout.set_text(text);
    layout.pixel_size().0
}

fn ellipsize(label: &Label, text: &str, width: i32) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut low = 0;
    let mut high = chars.len();
    while low < high {
        let mid = (low + high + 1) / 2;
        let candidate: String = chars[..mid].iter().collect::<String>() + "…";
        if text_width(label, &candidate) <= width {
            low = mid;
        } else {
            high = mid - 1;
        }
    }
    let mut cut = low;
    while cut > 0 && chars[cut - 1] == ' ' {
        cut -= 1;
    }
    chars[..cut].iter().collect::<String>() + "…"
}

fn hold_then(state: Rc<MarqueeState>, generation: u64, forward: bool) {
    glib::timeout_add_local_once(HOLD, move || {
        if state.generation.get() != generation {
            return;
        }
        run_leg(state, generation, forward);
    });
}

fn run_leg(state: Rc<MarqueeState>, generation: u64, forward: bool) {
    if forward {
        state.label.set_label(&state.full.borrow());
        state.adjustment.set_value(0.0);
    }
    let last = Cell::new(Instant::now());
    let leg = state.clone();
    state.label.add_tick_callback(move |_widget, _clock| {
        if leg.generation.get() != generation {
            return glib::ControlFlow::Break;
        }
        let now = Instant::now();
        let dt = now.duration_since(last.get()).as_secs_f64().min(0.1);
        last.set(now);
        // The first frame after swapping in the full text can still see the
        // old layout; wait for the adjustment to catch up.
        let max = (leg.adjustment.upper() - leg.adjustment.page_size()).max(0.0);
        if max < 1.0 {
            return glib::ControlFlow::Continue;
        }
        let value = leg.adjustment.value();
        if forward {
            let value = (value + SPEED * dt).min(max);
            leg.adjustment.set_value(value);
            if value >= max - 0.5 {
                leg.adjustment.set_value(max);
                hold_then(leg.clone(), generation, false);
                return glib::ControlFlow::Break;
            }
        } else {
            let value = (value - SPEED * dt).max(0.0);
            leg.adjustment.set_value(value);
            if value <= 0.5 {
                leg.adjustment.set_value(0.0);
                leg.show_resting_text();
                hold_then(leg.clone(), generation, true);
                return glib::ControlFlow::Break;
            }
        }
        glib::ControlFlow::Continue
    });
}
