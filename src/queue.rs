//! Playback queue model.
//!
//! The queue owns the ordered list of tracks that can be played, the current
//! position inside that list, and the shuffle/repeat modes. It is pure state:
//! no GTK or GStreamer types, so the sequencing rules are unit-testable.

use std::collections::HashMap;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

/// Metadata needed to display and play one track.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrackInfo {
    pub track_id: String,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub album_id: Option<String>,
    pub duration_secs: Option<u64>,
    /// Runtime in Jellyfin ticks (100 ns units), when known.
    pub duration_ticks: Option<u64>,
    pub number: Option<i32>,
    /// Whether the track was liked when it entered the queue.
    #[serde(default)]
    pub is_favorite: bool,
}

/// A track in the queue with a stable identity used by shuffle bookkeeping.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueueItem {
    pub uid: u64,
    pub track: TrackInfo,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum RepeatMode {
    #[default]
    Off,
    All,
    One,
}

impl RepeatMode {
    pub fn cycle(self) -> Self {
        match self {
            Self::Off => Self::All,
            Self::All => Self::One,
            Self::One => Self::Off,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Off => "Repeat: off",
            Self::All => "Repeat: all",
            Self::One => "Repeat: one",
        }
    }

    /// Whether any repetition is enabled (all or one).
    pub fn is_active(self) -> bool {
        !matches!(self, Self::Off)
    }
}

/// What the controller should do when the current track reaches its end.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AutoAdvance {
    Play(QueueItem),
    Replay(QueueItem),
    Finished,
}

/// Result of removing a queue entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Removal {
    pub item: QueueItem,
    /// Whether the removed item was the one that was playing.
    pub was_current: bool,
    /// If the current item was removed and the queue is not empty, the item
    /// that took its place.
    pub next: Option<QueueItem>,
}

/// Serialized queue contents, persisted with the playback session.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct QueueState {
    #[serde(default)]
    pub items: Vec<QueueItem>,
    #[serde(default)]
    pub current: Option<usize>,
    #[serde(default)]
    pub shuffle: bool,
    #[serde(default)]
    pub saved_order: Vec<u64>,
    #[serde(default)]
    pub repeat: RepeatMode,
    #[serde(default)]
    pub next_uid: u64,
}

#[derive(Debug, Clone)]
pub struct Queue {
    items: Vec<QueueItem>,
    current: Option<usize>,
    shuffle: bool,
    /// Order of uids before shuffling, used to restore the original order.
    saved_order: Vec<u64>,
    repeat: RepeatMode,
    next_uid: u64,
    rng_state: u64,
}

impl Default for Queue {
    fn default() -> Self {
        Self::new()
    }
}

impl Queue {
    pub fn new() -> Self {
        Self {
            items: Vec::new(),
            current: None,
            shuffle: false,
            saved_order: Vec::new(),
            repeat: RepeatMode::Off,
            next_uid: 0,
            rng_state: seed(),
        }
    }

    /// A serializable snapshot, used to restore the queue on the next launch.
    pub fn state(&self) -> QueueState {
        QueueState {
            items: self.items.clone(),
            current: self.current,
            shuffle: self.shuffle,
            saved_order: self.saved_order.clone(),
            repeat: self.repeat,
            next_uid: self.next_uid,
        }
    }

    /// Replaces the queue with a previously saved snapshot. Out-of-range
    /// indices and stale shuffle bookkeeping are dropped rather than trusted
    /// (the file may have been edited by hand).
    pub fn restore_state(&mut self, state: QueueState) {
        self.items = state.items;
        let len = self.items.len();
        self.current =
            state
                .current
                .filter(|index| *index < len)
                .or(if len == 0 { None } else { Some(0) });
        self.shuffle = state.shuffle;
        self.repeat = state.repeat;

        let uids: Vec<u64> = self.items.iter().map(|item| item.uid).collect();
        self.saved_order = state
            .saved_order
            .into_iter()
            .filter(|uid| uids.contains(uid))
            .collect();
        if self.saved_order.len() != uids.len() {
            self.saved_order = uids;
        }
        self.next_uid = self
            .items
            .iter()
            .map(|item| item.uid)
            .max()
            .unwrap_or(0)
            .max(state.next_uid);
    }

    fn make_item(&mut self, track: TrackInfo) -> QueueItem {
        self.next_uid = self.next_uid.wrapping_add(1);
        QueueItem {
            uid: self.next_uid,
            track,
        }
    }

    /// Replaces the queue with `tracks`, selecting `start`.
    ///
    /// If shuffle is enabled, the selected track stays first and the tracks
    /// that follow it are shuffled.
    pub fn replace(&mut self, tracks: Vec<TrackInfo>, start: usize) {
        let mut uid = self.next_uid;
        let items: Vec<QueueItem> = tracks
            .into_iter()
            .map(|track| {
                uid = uid.wrapping_add(1);
                QueueItem { uid, track }
            })
            .collect();
        self.next_uid = uid;

        self.items = items;
        let len = self.items.len();
        self.current = if len == 0 {
            None
        } else {
            Some(start.min(len - 1))
        };
        self.saved_order = self.items.iter().map(|item| item.uid).collect();

        if self.shuffle {
            match self.current {
                Some(current) => shuffle_from(&mut self.items, current + 1, &mut self.rng_state),
                None => shuffle_from(&mut self.items, 0, &mut self.rng_state),
            }
        }
    }

    pub fn append(&mut self, track: TrackInfo) -> usize {
        let item = self.make_item(track);
        let index = self.items.len();
        if self.shuffle {
            self.saved_order.push(item.uid);
        }
        self.items.push(item);
        index
    }

    /// Inserts `track` directly after the current item (or at the end when
    /// nothing is selected).
    pub fn insert_next(&mut self, track: TrackInfo) -> usize {
        let item = self.make_item(track);
        let index = match self.current {
            Some(current) => (current + 1).min(self.items.len()),
            None => self.items.len(),
        };

        if self.shuffle {
            match self.current {
                Some(current) => {
                    let current_uid = self.items[current].uid;
                    let position = self
                        .saved_order
                        .iter()
                        .position(|uid| *uid == current_uid)
                        .map(|position| position + 1)
                        .unwrap_or(self.saved_order.len());
                    self.saved_order.insert(position, item.uid);
                }
                None => self.saved_order.push(item.uid),
            }
        }

        self.items.insert(index, item);
        index
    }

    pub fn remove(&mut self, index: usize) -> Option<Removal> {
        if index >= self.items.len() {
            return None;
        }

        let was_current = self.current == Some(index);
        let item = self.items.remove(index);
        self.saved_order.retain(|uid| *uid != item.uid);

        let next = match self.current {
            Some(current) if index < current => {
                self.current = Some(current - 1);
                None
            }
            Some(current) if index == current => {
                if self.items.is_empty() {
                    self.current = None;
                    None
                } else if index < self.items.len() {
                    // The following track took the removed item's place.
                    self.current = Some(index);
                    Some(self.items[index].clone())
                } else {
                    // The last item was removed: select the previous one but
                    // let the controller stop playback.
                    self.current = Some(self.items.len() - 1);
                    None
                }
            }
            _ => None,
        };

        Some(Removal {
            item,
            was_current,
            next,
        })
    }

    /// Removes everything after the current item. With nothing selected, the
    /// whole queue is cleared.
    pub fn clear_upcoming(&mut self) {
        match self.current {
            Some(current) => {
                self.items.truncate(current + 1);
                let keep: Vec<u64> = self.items.iter().map(|item| item.uid).collect();
                self.saved_order.retain(|uid| keep.contains(uid));
            }
            None => {
                self.items.clear();
                self.saved_order.clear();
            }
        }
    }

    pub fn clear(&mut self) {
        self.items.clear();
        self.current = None;
        self.saved_order.clear();
    }

    pub fn jump(&mut self, index: usize) -> Option<QueueItem> {
        let item = self.items.get(index)?.clone();
        self.current = Some(index);
        Some(item)
    }

    /// Manual "next". At the end this wraps only for repeat-all.
    pub fn next(&mut self) -> Option<QueueItem> {
        let current = self.current?;
        if current + 1 < self.items.len() {
            self.current = Some(current + 1);
            Some(self.items[current + 1].clone())
        } else if self.repeat == RepeatMode::All && !self.items.is_empty() {
            self.current = Some(0);
            Some(self.items[0].clone())
        } else {
            None
        }
    }

    /// Manual "previous". At the start this wraps only for repeat-all.
    pub fn previous(&mut self) -> Option<QueueItem> {
        let current = self.current?;
        if current > 0 {
            self.current = Some(current - 1);
            Some(self.items[current - 1].clone())
        } else if self.repeat == RepeatMode::All && !self.items.is_empty() {
            self.current = Some(self.items.len() - 1);
            Some(self.items[self.items.len() - 1].clone())
        } else {
            None
        }
    }

    /// Automatic advance when a track ends.
    pub fn auto_advance(&mut self) -> AutoAdvance {
        let Some(current) = self.current else {
            return AutoAdvance::Finished;
        };

        if self.repeat == RepeatMode::One {
            return AutoAdvance::Replay(self.items[current].clone());
        }

        if current + 1 < self.items.len() {
            self.current = Some(current + 1);
            AutoAdvance::Play(self.items[current + 1].clone())
        } else if self.repeat == RepeatMode::All && !self.items.is_empty() {
            self.current = Some(0);
            AutoAdvance::Play(self.items[0].clone())
        } else {
            AutoAdvance::Finished
        }
    }

    /// Toggles shuffle. Turning it off restores the order from before it was
    /// enabled and keeps the current track selected.
    pub fn toggle_shuffle(&mut self) {
        self.shuffle = !self.shuffle;

        if self.shuffle {
            self.saved_order = self.items.iter().map(|item| item.uid).collect();
            match self.current {
                Some(current) => shuffle_from(&mut self.items, current + 1, &mut self.rng_state),
                None => shuffle_from(&mut self.items, 0, &mut self.rng_state),
            }
        } else {
            let current_uid = self
                .current
                .and_then(|current| self.items.get(current))
                .map(|item| item.uid);
            let mut by_uid: HashMap<u64, QueueItem> =
                self.items.drain(..).map(|item| (item.uid, item)).collect();

            let mut restored = Vec::with_capacity(by_uid.len());
            for uid in &self.saved_order {
                if let Some(item) = by_uid.remove(uid) {
                    restored.push(item);
                }
            }
            // Defensive: keep anything that was not part of the saved order.
            let mut leftovers: Vec<QueueItem> = by_uid.into_values().collect();
            leftovers.sort_by_key(|item| item.uid);
            restored.extend(leftovers);

            self.items = restored;
            self.saved_order.clear();
            self.current =
                current_uid.and_then(|uid| self.items.iter().position(|item| item.uid == uid));
        }
    }

    /// Used by tests and callers that set an explicit mode.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn set_repeat(&mut self, repeat: RepeatMode) {
        self.repeat = repeat;
    }

    pub fn cycle_repeat(&mut self) -> RepeatMode {
        self.repeat = self.repeat.cycle();
        self.repeat
    }

    pub fn repeat(&self) -> RepeatMode {
        self.repeat
    }

    pub fn shuffle(&self) -> bool {
        self.shuffle
    }

    pub fn items(&self) -> &[QueueItem] {
        &self.items
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn len(&self) -> usize {
        self.items.len()
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub fn current_index(&self) -> Option<usize> {
        self.current
    }

    pub fn current_item(&self) -> Option<QueueItem> {
        self.current
            .and_then(|index| self.items.get(index))
            .cloned()
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn item(&self, index: usize) -> Option<QueueItem> {
        self.items.get(index).cloned()
    }
}

fn seed() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos() as u64)
        .unwrap_or(0x9e37_79b9_7f4a_7c15)
        | 1
}

fn rng_next(state: &mut u64) -> u64 {
    let mut x = *state;
    if x == 0 {
        x = 0x9e37_79b9_7f4a_7c15;
    }
    x ^= x << 13;
    x ^= x >> 7;
    x ^= x << 17;
    *state = x;
    x
}

fn shuffle_from(items: &mut [QueueItem], start: usize, state: &mut u64) {
    if start >= items.len() {
        return;
    }
    let slice = &mut items[start..];
    for index in (1..slice.len()).rev() {
        let swap_with = (rng_next(state) as usize) % (index + 1);
        slice.swap(index, swap_with);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn track(id: &str) -> TrackInfo {
        TrackInfo {
            track_id: id.to_string(),
            title: format!("Title {id}"),
            artist: "Artist".to_string(),
            album: "Album".to_string(),
            album_id: Some("album-1".to_string()),
            duration_secs: Some(120),
            duration_ticks: Some(1_200_000_000),
            number: None,
            is_favorite: false,
        }
    }

    fn queue_of(ids: &[&str]) -> Queue {
        let mut queue = Queue::new();
        queue.replace(ids.iter().map(|id| track(id)).collect(), 0);
        queue
    }

    fn ids(queue: &Queue) -> Vec<String> {
        queue
            .items()
            .iter()
            .map(|item| item.track.track_id.clone())
            .collect()
    }

    #[test]
    fn replace_selects_start_and_clamps() {
        let mut queue = queue_of(&["a", "b", "c"]);
        assert_eq!(queue.current_index(), Some(0));
        assert_eq!(queue.current_item().unwrap().track.track_id, "a");

        queue.replace(vec![track("x"), track("y")], 9);
        assert_eq!(queue.current_index(), Some(1));
        assert_eq!(queue.len(), 2);

        queue.replace(Vec::new(), 0);
        assert!(queue.is_empty());
        assert_eq!(queue.current_index(), None);
        assert_eq!(queue.auto_advance(), AutoAdvance::Finished);
    }

    #[test]
    fn append_and_insert_next_follow_the_current_item() {
        let mut queue = queue_of(&["a", "b", "c"]);
        queue.jump(1);
        queue.append(track("end"));
        queue.insert_next(track("after-b"));
        assert_eq!(ids(&queue), vec!["a", "b", "after-b", "c", "end"]);
        assert_eq!(queue.current_index(), Some(1));

        let mut empty = Queue::new();
        empty.insert_next(track("only"));
        assert_eq!(empty.len(), 1);
        assert_eq!(empty.current_index(), None);
    }

    #[test]
    fn remove_adjusts_the_current_index() {
        let mut queue = queue_of(&["a", "b", "c", "d"]);
        queue.jump(2);
        let removal = queue.remove(0).unwrap();
        assert!(!removal.was_current);
        assert_eq!(queue.current_index(), Some(1));
        assert_eq!(ids(&queue), vec!["b", "c", "d"]);

        let removal = queue.remove(1).unwrap();
        assert!(removal.was_current);
        assert_eq!(removal.next.unwrap().track.track_id, "d");
        assert_eq!(queue.current_index(), Some(1));
        assert_eq!(ids(&queue), vec!["b", "d"]);

        let removal = queue.remove(1).unwrap();
        assert!(
            removal.was_current,
            "removing the last item is a current removal"
        );
        assert!(removal.next.is_none());
        assert_eq!(queue.current_index(), Some(0));
        assert_eq!(queue.current_item().unwrap().track.track_id, "b");

        assert!(queue.remove(99).is_none());
    }

    #[test]
    fn clear_upcoming_keeps_the_current_track() {
        let mut queue = queue_of(&["a", "b", "c", "d"]);
        queue.jump(1);
        queue.clear_upcoming();
        assert_eq!(ids(&queue), vec!["a", "b"]);
        assert_eq!(queue.current_index(), Some(1));

        queue.clear_upcoming();
        assert_eq!(ids(&queue), vec!["a", "b"]);

        let mut empty = Queue::new();
        empty.replace(vec![track("a")], 0);
        empty.clear_upcoming();
        assert_eq!(empty.len(), 1);
        empty.clear();
        assert!(empty.is_empty());
        assert_eq!(empty.current_index(), None);
    }

    #[test]
    fn repeat_modes_drive_auto_and_manual_advance() {
        let mut queue = queue_of(&["a", "b"]);
        queue.jump(1);

        // Repeat off: automatic advance stops at the end.
        assert_eq!(queue.auto_advance(), AutoAdvance::Finished);
        assert!(queue.next().is_none());
        assert_eq!(queue.current_index(), Some(1));

        // Repeat all: both wrap.
        queue.set_repeat(RepeatMode::All);
        assert_eq!(queue.next().unwrap().track.track_id, "a");
        assert_eq!(queue.previous().unwrap().track.track_id, "b");
        assert_eq!(
            queue.auto_advance(),
            AutoAdvance::Play(queue.item(0).unwrap())
        );

        // Repeat one: automatic replay, manual next still moves on.
        queue.set_repeat(RepeatMode::One);
        assert_eq!(queue.current_index(), Some(0));
        assert_eq!(
            queue.auto_advance(),
            AutoAdvance::Replay(queue.item(0).unwrap())
        );
        assert_eq!(queue.next().unwrap().track.track_id, "b");
        assert_eq!(queue.repeat().cycle(), RepeatMode::Off);
        assert_eq!(RepeatMode::Off.cycle(), RepeatMode::All);
        assert_eq!(RepeatMode::All.cycle(), RepeatMode::One);
        assert!(!RepeatMode::Off.is_active());
    }

    #[test]
    fn shuffle_preserves_current_and_restores_order() {
        let mut queue = Queue::new();
        queue.rng_state = 0x1234_5678_9abc_def0;
        queue.replace((0..12).map(|index| track(&format!("{index}"))).collect(), 4);
        let original = ids(&queue);
        let current_uid = queue.current_item().unwrap().uid;

        queue.toggle_shuffle();
        assert!(queue.shuffle());
        assert_eq!(queue.current_item().unwrap().uid, current_uid);
        // Shuffled order is a permutation of the original.
        let mut shuffled = ids(&queue);
        let mut sorted_original = original.clone();
        shuffled.sort();
        sorted_original.sort();
        assert_eq!(shuffled, sorted_original);
        // Everything before the current track is untouched.
        assert_eq!(ids(&queue)[..4], original[..4]);

        queue.toggle_shuffle();
        assert!(!queue.shuffle());
        assert_eq!(ids(&queue), original);
        assert_eq!(queue.current_item().unwrap().uid, current_uid);
    }

    #[test]
    fn edits_while_shuffled_survive_restore() {
        let mut queue = Queue::new();
        queue.rng_state = 42;
        queue.replace((0..8).map(|index| track(&format!("{index}"))).collect(), 2);
        queue.toggle_shuffle();
        queue.insert_next(track("play-next"));
        assert_eq!(queue.current_index(), Some(2));
        assert_eq!(
            queue.items()[3].track.track_id,
            "play-next",
            "play next lands directly after the current item"
        );

        let removed_index = queue
            .items()
            .iter()
            .position(|item| item.track.track_id == "7")
            .expect("track 7 in queue");
        queue.remove(removed_index);
        queue.append(track("appended"));
        assert_eq!(queue.current_index(), Some(2));

        queue.toggle_shuffle();
        let restored = ids(&queue);
        assert!(!restored.contains(&"7".to_string()));
        assert!(restored.contains(&"appended".to_string()));
        assert_eq!(
            restored.iter().position(|id| id == "play-next"),
            Some(3),
            "play-next should restore directly after the current track"
        );
        assert_eq!(queue.current_item().unwrap().track.track_id, "2");
    }

    #[test]
    fn clear_upcoming_while_shuffled_keeps_only_the_current_run() {
        let mut queue = Queue::new();
        queue.rng_state = 7;
        queue.replace((0..10).map(|index| track(&format!("{index}"))).collect(), 3);
        queue.toggle_shuffle();
        let current = queue.current_item().unwrap().uid;
        queue.clear_upcoming();
        assert_eq!(queue.len(), 4);
        assert_eq!(queue.current_item().unwrap().uid, current);

        queue.toggle_shuffle();
        assert_eq!(ids(&queue), vec!["0", "1", "2", "3"]);
    }

    #[test]
    fn removing_the_current_track_moves_to_the_next_one() {
        let mut queue = queue_of(&["a", "b", "c"]);
        queue.jump(0);
        let removal = queue.remove(0).unwrap();
        assert!(removal.was_current);
        assert_eq!(removal.next.unwrap().track.track_id, "b");
        assert_eq!(queue.current_item().unwrap().track.track_id, "b");

        let removal = queue.remove(0).unwrap();
        assert!(removal.was_current);
        assert_eq!(removal.next.unwrap().track.track_id, "c");

        let removal = queue.remove(0).unwrap();
        assert!(removal.was_current);
        assert!(removal.next.is_none());
        assert_eq!(queue.current_index(), None);
        assert!(queue.is_empty());
    }

    #[test]
    fn jump_is_bounds_checked() {
        let mut queue = queue_of(&["a", "b"]);
        assert!(queue.jump(5).is_none());
        assert_eq!(queue.current_index(), Some(0));
        assert_eq!(queue.jump(1).unwrap().track.track_id, "b");
    }

    #[test]
    fn state_round_trips_and_repairs_bad_indices() {
        let mut queue = Queue::new();
        queue.replace(vec![track("a"), track("b"), track("c")], 1);
        queue.toggle_shuffle();
        queue.cycle_repeat();
        let state = queue.state();

        let mut restored = Queue::new();
        restored.restore_state(state);
        assert_eq!(restored.items().len(), 3);
        assert_eq!(restored.current_index(), Some(1));
        assert!(restored.shuffle());
        assert_eq!(restored.repeat(), RepeatMode::All);

        // A hand-edited file with a stale index falls back to the first track.
        let mut broken = Queue::new();
        broken.replace(vec![track("a")], 0);
        let mut state = broken.state();
        state.current = Some(42);
        state.saved_order = vec![999];
        broken.restore_state(state);
        assert_eq!(broken.current_index(), Some(0));
        assert_eq!(broken.items()[0].track.track_id, "a");
    }
}
