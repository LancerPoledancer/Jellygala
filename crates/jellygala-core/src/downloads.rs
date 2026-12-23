//! Persistent offline downloads.
//!
//! Unlike the replay cache, downloads are explicit: the user asks for a song,
//! album, or playlist and those files stay on disk until removed. They live in
//! the data directory (not the cache), so clearing the cache or tightening its
//! budget never touches them. Playback prefers a download over both the cache
//! and the network stream, which is what makes downloaded music work offline.
//!
//! The manifest (`manifest.toml`) records the metadata needed to list and play
//! the files without contacting the server.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashSet, VecDeque};
use std::fs;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::rc::{Rc, Weak};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::Result;
use serde::{Deserialize, Serialize};

use crate::jellyfin::api::{Track, UserData};
use crate::jellyfin::client::Client;
use crate::Notice;

/// A transfer future handed to the app's async runtime.
pub type Transfer = Pin<Box<dyn Future<Output = Result<()>> + Send>>;

/// Runs a transfer and delivers its result on the main thread. The frontend
/// installs this, so the core does not pick a runtime or an event loop.
pub type Spawner = Rc<dyn Fn(Transfer, Box<dyn FnOnce(Result<()>)>)>;

/// How many tracks download at the same time. The rest wait in the queue so a
/// whole album does not open dozens of parallel connections.
const MAX_PARALLEL_DOWNLOADS: usize = 3;
const MANIFEST_NAME: &str = "manifest.toml";

/// One downloaded track, with the metadata needed to show and play it offline.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DownloadEntry {
    pub id: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub artist: String,
    #[serde(default)]
    pub album: String,
    #[serde(default)]
    pub album_id: Option<String>,
    #[serde(default)]
    pub duration_ticks: Option<u64>,
    #[serde(default)]
    pub number: Option<i32>,
    #[serde(default)]
    pub bytes: u64,
    /// Unix seconds, used to order entries that share an album.
    #[serde(default)]
    pub downloaded_at: u64,
}

impl DownloadEntry {
    /// Rebuilds the API track shape so shared track lists can render it.
    pub fn as_track(&self) -> Track {
        Track {
            id: self.id.clone(),
            name: self.title.clone(),
            index_number: self.number,
            run_time_ticks: self.duration_ticks,
            album: Some(self.album.clone()).filter(|album| !album.is_empty()),
            album_id: self.album_id.clone(),
            album_artist: Some(self.artist.clone()).filter(|artist| !artist.is_empty()),
            artists: vec![self.artist.clone()],
            user_data: UserData::default(),
            item_type: Some("Audio".to_string()),
            playlist_item_id: None,
        }
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct Manifest {
    #[serde(default)]
    tracks: BTreeMap<String, DownloadEntry>,
}

type DownloadListener = Rc<dyn Fn()>;

/// Keeps a listener registered until it is dropped (or the button it belongs
/// to is destroyed).
pub struct DownloadWatch {
    downloads: Weak<Downloads>,
    id: u64,
}

impl Drop for DownloadWatch {
    fn drop(&mut self) {
        if let Some(downloads) = self.downloads.upgrade() {
            downloads
                .listeners
                .borrow_mut()
                .retain(|(id, _)| *id != self.id);
        }
    }
}

pub struct Downloads {
    root: PathBuf,
    manifest: RefCell<Manifest>,
    /// Track ids currently downloading.
    active: RefCell<HashSet<String>>,
    /// Active downloads the user already removed: their files are discarded
    /// when the transfer finishes instead of being added back.
    discarding: RefCell<HashSet<String>>,
    /// Tracks waiting for a free download slot, with the client that will
    /// fetch them.
    pending: RefCell<VecDeque<(Track, Client)>>,
    running: Cell<usize>,
    /// Makes each `.part` file unique, even across restarts.
    attempt: Cell<u64>,
    listeners: RefCell<Vec<(u64, DownloadListener)>>,
    next_listener: Cell<u64>,
    on_notice: RefCell<Option<Notice>>,
    /// Runs transfers on the frontend's runtime, installed once at startup.
    spawner: RefCell<Option<Spawner>>,
}

impl Downloads {
    pub fn new(root: PathBuf) -> Rc<Self> {
        // No download can be in flight yet, so any `.part` file is a leftover
        // from an interrupted run.
        crate::audio_cache::remove_partial_files(&root);
        let manifest = load_manifest(&root);
        Rc::new(Self {
            root,
            manifest: RefCell::new(manifest),
            active: RefCell::new(HashSet::new()),
            discarding: RefCell::new(HashSet::new()),
            pending: RefCell::new(VecDeque::new()),
            running: Cell::new(0),
            attempt: Cell::new(0),
            listeners: RefCell::new(Vec::new()),
            next_listener: Cell::new(1),
            on_notice: RefCell::new(None),
            spawner: RefCell::new(None),
        })
    }

    /// The one downloads store shared by the browser, settings window, and
    /// downloads page. Main-thread only, like the rest of the UI.
    pub fn shared() -> Rc<Self> {
        thread_local! {
            static SHARED: RefCell<Option<Rc<Downloads>>> = const { RefCell::new(None) };
        }
        SHARED.with(|slot| {
            if let Some(existing) = slot.borrow().as_ref() {
                return existing.clone();
            }
            let root = directories::ProjectDirs::from("dev", "grayson", "jellygala")
                .map(|dirs| dirs.data_dir().join("downloads"))
                .unwrap_or_else(|| std::env::temp_dir().join("jellygala-downloads"));
            let created = Downloads::new(root);
            *slot.borrow_mut() = Some(created.clone());
            created
        })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn set_on_notice(&self, notice: Notice) {
        *self.on_notice.borrow_mut() = Some(notice);
    }

    /// Installs the runtime bridge used to run transfers.
    pub fn set_spawner(&self, spawner: Spawner) {
        *self.spawner.borrow_mut() = Some(spawner);
    }

    /// Surfaces a message in the shell's banner (or stderr before one exists).
    pub fn notify(&self, message: Option<&str>) {
        if let Some(message) = message {
            let handler = self.on_notice.borrow().clone();
            if let Some(handler) = handler {
                handler(Some(message));
            } else {
                eprintln!("downloads: {message}");
            }
        }
    }

    /// Local file for a downloaded track, if it is fully downloaded.
    pub fn path_for(&self, track_id: &str) -> Option<PathBuf> {
        let manifest = self.manifest.borrow();
        let entry = manifest.tracks.get(track_id)?;
        let path = self.root.join(&entry.id);
        path.is_file().then_some(path)
    }

    pub fn is_downloaded(&self, track_id: &str) -> bool {
        self.path_for(track_id).is_some()
    }

    pub fn is_active(&self, track_id: &str) -> bool {
        self.active.borrow().contains(track_id)
            || self
                .pending
                .borrow()
                .iter()
                .any(|(track, _)| track.id == track_id)
    }

    /// Number of tracks still downloading or waiting for a slot.
    pub fn active_count(&self) -> usize {
        self.active.borrow().len() + self.pending.borrow().len()
    }

    /// All completed downloads, grouped by album and ordered like a record:
    /// album, then track number, then title.
    pub fn entries(&self) -> Vec<DownloadEntry> {
        let mut entries: Vec<DownloadEntry> =
            self.manifest.borrow().tracks.values().cloned().collect();
        entries.sort_by_key(|entry| {
            (
                entry.album.to_lowercase(),
                entry.number.unwrap_or(i32::MAX),
                entry.title.to_lowercase(),
            )
        });
        entries
    }

    /// Stored bytes and track count of the completed downloads.
    pub fn usage(&self) -> (u64, usize) {
        let manifest = self.manifest.borrow();
        (
            manifest.tracks.values().map(|entry| entry.bytes).sum(),
            manifest.tracks.len(),
        )
    }

    pub fn watch<F>(self: &Rc<Self>, listener: F) -> DownloadWatch
    where
        F: Fn() + 'static,
    {
        let id = self.next_listener.get();
        self.next_listener.set(id + 1);
        self.listeners.borrow_mut().push((id, Rc::new(listener)));
        DownloadWatch {
            downloads: Rc::downgrade(self),
            id,
        }
    }

    fn emit(&self) {
        let listeners = self.listeners.borrow().clone();
        for (_, listener) in listeners {
            listener();
        }
    }

    /// Queues tracks for download. Already downloaded, queued, or active
    /// tracks are skipped, so asking for an album twice is harmless.
    pub fn download_tracks(self: &Rc<Self>, client: &Client, tracks: &[Track]) {
        // Collect first, then enqueue: `is_active` borrows the pending queue,
        // so it must not run while that queue is mutably borrowed. The local
        // set also deduplicates ids repeated inside one batch.
        let mut seen = HashSet::new();
        let fresh: Vec<(Track, Client)> = tracks
            .iter()
            .filter(|track| seen.insert(track.id.clone()))
            .filter(|track| !self.is_downloaded(&track.id) && !self.is_active(&track.id))
            .map(|track| (track.clone(), client.clone()))
            .collect();
        if fresh.is_empty() {
            return;
        }
        self.pending.borrow_mut().extend(fresh);
        self.pump();
        self.emit();
    }

    fn pump(self: &Rc<Self>) {
        while self.running.get() < MAX_PARALLEL_DOWNLOADS {
            let Some((track, client)) = self.pending.borrow_mut().pop_front() else {
                break;
            };
            self.running.set(self.running.get() + 1);
            self.active.borrow_mut().insert(track.id.clone());
            self.start(track, client);
        }
    }

    fn start(self: &Rc<Self>, track: Track, client: Client) {
        let attempt = self.attempt.get();
        self.attempt.set(attempt + 1);
        let part = self.root.join(format!("{}.{attempt}.part", track.id));
        if let Some(parent) = part.parent() {
            if let Err(err) = fs::create_dir_all(parent) {
                self.finish(&track, attempt, Err(err.into()));
                return;
            }
        }

        let bitrate =
            crate::config::download_bitrate(&crate::config::load_settings().download_quality);
        let Some(spawner) = self.spawner.borrow().clone() else {
            self.finish(
                &track,
                attempt,
                Err(anyhow::anyhow!("no async runtime installed")),
            );
            return;
        };
        let weak = Rc::downgrade(self);
        let progress = std::sync::Arc::new(crate::audio_cache::DownloadProgress::default());
        let track_for_task = track.clone();
        let transfer: Transfer = Box::pin(async move {
            client
                .download_stream_at(&track_for_task.id, &part, &progress, bitrate)
                .await
        });
        spawner(
            transfer,
            Box::new(move |result| {
                if let Some(downloads) = weak.upgrade() {
                    downloads.finish(&track, attempt, result);
                    downloads.pump();
                }
            }),
        );
    }

    fn finish(&self, track: &Track, attempt: u64, result: Result<()>) {
        self.active.borrow_mut().remove(&track.id);
        self.running.set(self.running.get().saturating_sub(1));

        let part = self.root.join(format!("{}.{attempt}.part", track.id));
        if self.discarding.borrow_mut().remove(&track.id) {
            // The user removed this download while it was still running.
            let _ = fs::remove_file(&part);
            self.emit();
            return;
        }
        if let Err(err) = result {
            let _ = fs::remove_file(&part);
            self.notify(Some(&format!(
                "Could not download `{}`: {err:#}",
                track.name
            )));
            self.emit();
            return;
        }

        let final_path = self.root.join(&track.id);
        if let Err(err) = fs::rename(&part, &final_path) {
            let _ = fs::remove_file(&part);
            self.notify(Some(&format!("Could not store `{}`: {err}", track.name)));
            self.emit();
            return;
        }
        let bytes = fs::metadata(&final_path).map(|m| m.len()).unwrap_or(0);
        let downloaded_at = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_secs())
            .unwrap_or(0);
        self.manifest.borrow_mut().tracks.insert(
            track.id.clone(),
            DownloadEntry {
                id: track.id.clone(),
                title: track.name.clone(),
                artist: track.artist_name(),
                album: track.album_name(),
                album_id: track.album_id.clone(),
                duration_ticks: track.run_time_ticks,
                number: track.index_number,
                bytes,
                downloaded_at,
            },
        );
        self.save();
        self.emit();
    }

    /// Deletes one completed download.
    pub fn remove(&self, track_id: &str) {
        if self.active.borrow().contains(track_id) {
            return;
        }
        let entry = self.manifest.borrow_mut().tracks.remove(track_id);
        if let Some(entry) = entry {
            let _ = fs::remove_file(self.root.join(&entry.id));
            self.save();
            self.emit();
        }
    }

    /// Deletes every download: queued transfers are dropped and running ones
    /// are discarded when they finish.
    pub fn clear(&self) {
        self.pending.borrow_mut().clear();
        {
            let active = self.active.borrow();
            self.discarding.borrow_mut().extend(active.iter().cloned());
        }
        let entries: Vec<DownloadEntry> = {
            let mut manifest = self.manifest.borrow_mut();
            let entries = manifest.tracks.values().cloned().collect();
            manifest.tracks.clear();
            entries
        };
        for entry in entries {
            let _ = fs::remove_file(self.root.join(&entry.id));
        }
        self.save();
        self.emit();
    }

    fn save(&self) {
        let manifest = self.manifest.borrow();
        let text = match toml::to_string_pretty(&*manifest) {
            Ok(text) => text,
            Err(err) => {
                eprintln!("warning: could not serialize the download manifest: {err}");
                return;
            }
        };
        if let Err(err) = fs::create_dir_all(&self.root) {
            eprintln!("warning: could not create {}: {err}", self.root.display());
            return;
        }
        let path = self.root.join(MANIFEST_NAME);
        let tmp = self.root.join(format!("{MANIFEST_NAME}.tmp"));
        if let Err(err) = fs::write(&tmp, text).and_then(|_| fs::rename(&tmp, &path)) {
            eprintln!(
                "warning: could not save the download manifest at {}: {err}",
                path.display()
            );
        }
    }
}

/// Reads the manifest, dropping entries whose file disappeared.
fn load_manifest(root: &Path) -> Manifest {
    let mut manifest: Manifest = fs::read_to_string(root.join(MANIFEST_NAME))
        .ok()
        .and_then(|text| toml::from_str(&text).ok())
        .unwrap_or_default();
    manifest
        .tracks
        .retain(|_, entry| root.join(&entry.id).is_file());
    manifest
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_root(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "jellygala-downloads-{}-{}",
            name,
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn entry(id: &str, album: &str, number: i32) -> DownloadEntry {
        DownloadEntry {
            id: id.to_string(),
            title: format!("Track {id}"),
            artist: "Artist".to_string(),
            album: album.to_string(),
            album_id: Some("album-1".to_string()),
            duration_ticks: Some(60_000_000),
            number: Some(number),
            bytes: 10,
            downloaded_at: 0,
        }
    }

    #[test]
    fn manifest_round_trips_and_orders_by_album() {
        let root = temp_root("manifest");
        for id in ["b", "a", "c"] {
            fs::write(root.join(id), b"data").unwrap();
        }
        {
            let downloads = Downloads::new(root.clone());
            let mut manifest = downloads.manifest.borrow_mut();
            manifest.tracks.insert("b".into(), entry("b", "Zeta", 2));
            manifest.tracks.insert("a".into(), entry("a", "Alpha", 2));
            manifest.tracks.insert("c".into(), entry("c", "Alpha", 1));
            drop(manifest);
            downloads.save();
        }

        let downloads = Downloads::new(root.clone());
        let titles: Vec<String> = downloads
            .entries()
            .iter()
            .map(|entry| entry.title.clone())
            .collect();
        // Alpha first, ordered by track number, then Zeta.
        assert_eq!(titles, vec!["Track c", "Track a", "Track b"]);
        assert_eq!(downloads.usage(), (30, 3));
        assert!(downloads.is_downloaded("a"));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn missing_files_are_forgotten_on_load() {
        let root = temp_root("missing");
        fs::write(root.join("gone"), b"data").unwrap();
        {
            let downloads = Downloads::new(root.clone());
            downloads
                .manifest
                .borrow_mut()
                .tracks
                .insert("gone".into(), entry("gone", "Album", 1));
            downloads.save();
        }
        fs::remove_file(root.join("gone")).unwrap();

        let downloads = Downloads::new(root.clone());
        assert_eq!(downloads.usage(), (0, 0));
        assert!(!downloads.is_downloaded("gone"));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn remove_and_clear_delete_files() {
        let root = temp_root("remove");
        for id in ["a", "b"] {
            fs::write(root.join(id), b"data").unwrap();
        }
        let downloads = Downloads::new(root.clone());
        {
            let mut manifest = downloads.manifest.borrow_mut();
            manifest.tracks.insert("a".into(), entry("a", "Album", 1));
            manifest.tracks.insert("b".into(), entry("b", "Album", 2));
        }
        downloads.save();

        downloads.remove("a");
        assert!(!root.join("a").exists());
        assert!(!downloads.is_downloaded("a"));
        assert!(downloads.is_downloaded("b"));

        downloads.clear();
        assert!(!root.join("b").exists());
        assert_eq!(downloads.usage(), (0, 0));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn clearing_discards_a_running_download_when_it_finishes() {
        let root = temp_root("discard");
        let downloads = Downloads::new(root.clone());
        let track = entry("live", "Album", 1).as_track();
        let part = root.join("live.0.part");
        fs::write(&part, b"partial").unwrap();
        downloads.active.borrow_mut().insert("live".into());

        downloads.clear();
        downloads.finish(&track, 0, Ok(()));

        assert!(!part.exists(), "the partial file is discarded");
        assert!(!downloads.is_downloaded("live"));
        assert_eq!(downloads.usage(), (0, 0));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn watchers_are_notified_until_dropped() {
        let root = temp_root("watch");
        fs::write(root.join("a"), b"data").unwrap();
        let downloads = Downloads::new(root.clone());
        let hits = Rc::new(Cell::new(0));
        let watch = {
            let hits = hits.clone();
            downloads.watch(move || hits.set(hits.get() + 1))
        };
        downloads
            .manifest
            .borrow_mut()
            .tracks
            .insert("a".into(), entry("a", "Album", 1));
        downloads.emit();
        assert_eq!(hits.get(), 1);

        drop(watch);
        downloads.emit();
        assert_eq!(hits.get(), 1, "a dropped watch stops listening");

        let _ = fs::remove_dir_all(&root);
    }
}
