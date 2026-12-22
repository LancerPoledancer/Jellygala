//! Shared liked state.
//!
//! The transport heart and the little hearts beside track rows all reflect
//! the same server state. Toggling one of them announces the change here so
//! every other heart for that track updates without a page reload.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

type Listener = Rc<dyn Fn(&str, bool)>;

#[derive(Clone)]
pub struct LikedState {
    inner: Rc<Inner>,
}

struct Inner {
    listeners: RefCell<Vec<(u64, Listener)>>,
    next_id: Cell<u64>,
}

impl LikedState {
    pub fn new() -> Self {
        Self {
            inner: Rc::new(Inner {
                listeners: RefCell::new(Vec::new()),
                next_id: Cell::new(1),
            }),
        }
    }

    /// Announces a like change for `track_id` to every interested widget.
    pub fn set(&self, track_id: &str, liked: bool) {
        // Clone first: a listener may unsubscribe while being notified.
        let listeners = self.inner.listeners.borrow().clone();
        for (_, listener) in listeners {
            listener(track_id, liked);
        }
    }

    pub fn subscribe(&self, listener: impl Fn(&str, bool) + 'static) -> u64 {
        let id = self.inner.next_id.get();
        self.inner.next_id.set(id + 1);
        self.inner
            .listeners
            .borrow_mut()
            .push((id, Rc::new(listener)));
        id
    }

    pub fn unsubscribe(&self, id: u64) {
        self.inner
            .listeners
            .borrow_mut()
            .retain(|(listener_id, _)| *listener_id != id);
    }
}

impl Default for LikedState {
    fn default() -> Self {
        Self::new()
    }
}
