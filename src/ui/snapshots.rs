//! Playback snapshot bus for broadcasting snapshots to UI components.

use std::cell::RefCell;
use std::rc::Rc;

use crate::playback_controller::PlaybackSnapshot;

/// Broadcasts playback snapshots to subscribers.
type Subscriber = Rc<dyn Fn(&PlaybackSnapshot)>;

#[derive(Clone, Default)]
pub struct SnapshotBus {
    subscribers: Rc<RefCell<Vec<Subscriber>>>,
}

impl SnapshotBus {
    /// Creates a new snapshot bus.
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers a callback that receives the current playback snapshot.
    pub fn subscribe<F>(&self, subscriber: F)
    where
        F: Fn(&PlaybackSnapshot) + 'static,
    {
        self.subscribers.borrow_mut().push(Rc::new(subscriber));
    }

    /// Emits the current playback snapshot to all subscribers.
    pub fn emit(&self, snapshot: &PlaybackSnapshot) {
        let subscribers = self.subscribers.borrow().clone();
        for subscriber in subscribers {
            subscriber(snapshot);
        }
    }
}
