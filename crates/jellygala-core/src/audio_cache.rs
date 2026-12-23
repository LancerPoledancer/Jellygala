//! On-disk cache for streamed tracks.
//!
//! Playing from a local file makes seeking and speed changes reliable: a
//! network stream can refuse or stall a rate seek, while a local file cannot.
//! Cached tracks are also replayed without touching the server.
//!
//! Entries are evicted least-recently-used once the cache exceeds its budget.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::SystemTime;

use anyhow::{Context, Result};

/// Shared byte counter for an in-flight cache download, used to draw the
/// "loaded" portion of the seek rail.
#[derive(Debug, Default)]
pub struct DownloadProgress {
    downloaded: AtomicU64,
    total: AtomicU64,
}

impl DownloadProgress {
    pub fn set_total(&self, total: u64) {
        self.total.store(total, Ordering::Relaxed);
    }

    pub fn add(&self, bytes: u64) {
        self.downloaded.fetch_add(bytes, Ordering::Relaxed);
    }

    /// Fraction downloaded, when the server sent a content length.
    pub fn fraction(&self) -> Option<f64> {
        let total = self.total.load(Ordering::Relaxed);
        if total == 0 {
            return None;
        }
        let done = self.downloaded.load(Ordering::Relaxed).min(total);
        Some(done as f64 / total as f64)
    }
}

#[derive(Debug, Clone)]
pub struct AudioCache {
    root: PathBuf,
    /// Shared so every clone (the controller, the settings window) sees a
    /// budget change immediately.
    max_bytes: Arc<AtomicU64>,
}

/// Removes half-written downloads left behind by an interrupted run. Only
/// safe at startup, before any download can be in flight.
pub fn remove_partial_files(root: &Path) {
    let Ok(entries) = fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path
            .file_name()
            .map(|name| name.to_string_lossy().ends_with(".part"))
            .unwrap_or(false)
        {
            let _ = fs::remove_file(&path);
        }
    }
}

impl AudioCache {
    pub fn new() -> Self {
        let root = directories::ProjectDirs::from("dev", "grayson", "jellygala")
            .map(|dirs| dirs.cache_dir().join("audio"))
            .unwrap_or_else(|| std::env::temp_dir().join("jellygala-audio"));
        remove_partial_files(&root);
        let max_bytes = crate::config::load_settings()
            .cache_limit_mb
            .saturating_mul(1024 * 1024);
        Self {
            root,
            max_bytes: Arc::new(AtomicU64::new(max_bytes)),
        }
    }

    /// A cache at an explicit directory and budget, instead of the user's
    /// cache directory (tests and custom setups).
    pub fn with_root(root: PathBuf, max_bytes: u64) -> Self {
        Self {
            root,
            max_bytes: Arc::new(AtomicU64::new(max_bytes)),
        }
    }

    /// Directory holding the cached streams.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Current budget in bytes.
    pub fn max_bytes(&self) -> u64 {
        self.max_bytes.load(Ordering::Relaxed)
    }

    /// Changes the budget and evicts anything above it right away.
    pub fn set_max_bytes(&self, max_bytes: u64) {
        self.max_bytes.store(max_bytes, Ordering::Relaxed);
        self.prune();
    }

    /// Bytes and file count currently stored (in-flight `.part` files are not
    /// counted: they are not usable cache entries).
    pub fn usage(&self) -> (u64, usize) {
        let Ok(entries) = fs::read_dir(&self.root) else {
            return (0, 0);
        };
        let mut bytes = 0u64;
        let mut files = 0usize;
        for entry in entries.flatten() {
            let path = entry.path();
            if path
                .file_name()
                .map(|name| name.to_string_lossy().ends_with(".part"))
                .unwrap_or(false)
            {
                continue;
            }
            let Ok(metadata) = entry.metadata() else {
                continue;
            };
            if metadata.is_file() {
                bytes += metadata.len();
                files += 1;
            }
        }
        (bytes, files)
    }

    /// Removes every completed cache entry. In-flight downloads keep their
    /// `.part` files and land normally when they finish.
    pub fn clear(&self) -> usize {
        let Ok(entries) = fs::read_dir(&self.root) else {
            return 0;
        };
        let mut removed = 0;
        for entry in entries.flatten() {
            let path = entry.path();
            if path
                .file_name()
                .map(|name| name.to_string_lossy().ends_with(".part"))
                .unwrap_or(false)
            {
                continue;
            }
            if path.is_file() && fs::remove_file(&path).is_ok() {
                removed += 1;
            }
        }
        removed
    }

    /// Stable cache file for a track id. Jellyfin ids are hex-ish, but any
    /// character that could escape the cache directory is replaced.
    pub fn path_for(&self, track_id: &str) -> PathBuf {
        let safe: String = track_id
            .chars()
            .map(|ch| {
                if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
                    ch
                } else {
                    '_'
                }
            })
            .collect();
        self.root.join(safe)
    }

    /// In-progress download file. Unique per attempt so a stale download
    /// cannot clobber a fresh one.
    pub fn part_path_for(&self, track_id: &str, attempt: u64) -> PathBuf {
        let mut path = self.path_for(track_id);
        let name = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        path.set_file_name(format!("{name}.{attempt}.part"));
        path
    }

    /// Returns the cached file for a track, marking it as recently used.
    pub fn get(&self, track_id: &str) -> Option<PathBuf> {
        let path = self.path_for(track_id);
        if !path.is_file() {
            return None;
        }
        // Touch for LRU eviction; a failure just keeps the old timestamp.
        if let Ok(file) = fs::OpenOptions::new().write(true).open(&path) {
            let _ = file.set_modified(SystemTime::now());
        }
        Some(path)
    }

    /// Moves a completed download into the cache and prunes old entries.
    pub fn insert(&self, track_id: &str, downloaded: &Path) -> Result<PathBuf> {
        fs::create_dir_all(&self.root)
            .with_context(|| format!("creating {}", self.root.display()))?;
        let path = self.path_for(track_id);
        fs::rename(downloaded, &path).with_context(|| {
            format!(
                "moving {} into the cache at {}",
                downloaded.display(),
                path.display()
            )
        })?;
        self.prune();
        Ok(path)
    }

    /// Removes least-recently-used entries until the cache fits its budget.
    pub fn prune(&self) {
        let Ok(entries) = fs::read_dir(&self.root) else {
            return;
        };
        let mut files: Vec<(SystemTime, u64, PathBuf)> = Vec::new();
        let mut total = 0u64;
        for entry in entries.flatten() {
            let path = entry.path();
            let name = path.file_name().map(|name| name.to_string_lossy());
            if name.as_deref().is_some_and(|name| name.ends_with(".part")) {
                continue;
            }
            let Ok(metadata) = entry.metadata() else {
                continue;
            };
            if !metadata.is_file() {
                continue;
            }
            let used = metadata.modified().unwrap_or(SystemTime::UNIX_EPOCH);
            total += metadata.len();
            files.push((used, metadata.len(), path));
        }
        files.sort_by_key(|(used, ..)| *used);
        let max_bytes = self.max_bytes();
        for (_, len, path) in files {
            if total <= max_bytes {
                break;
            }
            if fs::remove_file(&path).is_ok() {
                total = total.saturating_sub(len);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::time::Duration;

    fn temp_root(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("jellygala-cache-{}-{}", name, std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write_file(path: &std::path::Path, len: usize, age: Duration) {
        let mut file = fs::File::create(path).unwrap();
        file.write_all(&vec![0u8; len]).unwrap();
        file.set_modified(SystemTime::now() - age).unwrap();
    }

    #[test]
    fn ids_cannot_escape_the_cache_root() {
        let cache = AudioCache::with_root(PathBuf::from("/tmp/jg-cache"), 1024);
        let path = cache.path_for("../../etc/passwd");
        assert_eq!(path.parent().unwrap(), Path::new("/tmp/jg-cache"));
        assert!(!path.to_string_lossy().contains(".."));
    }

    #[test]
    fn entries_insert_get_and_evict() {
        let root = temp_root("evict");
        let cache = AudioCache::with_root(root.clone(), 100);

        let part = root.join("download.part");
        write_file(&part, 60, Duration::ZERO);
        let first = cache.insert("track-1", &part).unwrap();
        assert_eq!(cache.get("track-1").as_deref(), Some(first.as_path()));

        // Make track-2 the newest, then overflow the budget with a third.
        std::thread::sleep(Duration::from_millis(20));
        let part = root.join("download2.part");
        write_file(&part, 60, Duration::ZERO);
        cache.insert("track-2", &part).unwrap();
        std::thread::sleep(Duration::from_millis(20));
        let part = root.join("download3.part");
        write_file(&part, 60, Duration::ZERO);
        cache.insert("track-3", &part).unwrap();

        // Budget is 100 bytes: only the newest file may remain.
        assert!(
            cache.get("track-1").is_none(),
            "oldest entry should be evicted"
        );
        assert!(
            cache.get("track-2").is_none(),
            "second entry should be evicted"
        );
        assert!(cache.get("track-3").is_some());

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn partial_downloads_are_ignored_by_pruning() {
        let root = temp_root("parts");
        let cache = AudioCache::with_root(root.clone(), 10);
        let part = root.join("track-1.7.part");
        write_file(&part, 1000, Duration::ZERO);
        cache.prune();
        assert!(part.is_file(), "an in-flight download must not be pruned");

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn usage_counts_completed_entries_only() {
        let root = temp_root("usage");
        let cache = AudioCache::with_root(root.clone(), 1024);
        write_file(&root.join("track-1"), 100, Duration::ZERO);
        write_file(&root.join("track-2"), 200, Duration::ZERO);
        write_file(&root.join("track-3.1.part"), 999, Duration::ZERO);

        assert_eq!(cache.usage(), (300, 2));
        assert_eq!(cache.clear(), 2, "clear removes completed entries");
        assert_eq!(cache.usage(), (0, 0));
        assert!(
            root.join("track-3.1.part").is_file(),
            "an in-flight download survives a cache clear"
        );

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn lowering_the_budget_evicts_immediately() {
        let root = temp_root("budget");
        let cache = AudioCache::with_root(root.clone(), 10_000);
        write_file(&root.join("old"), 400, Duration::from_secs(100));
        write_file(&root.join("new"), 400, Duration::ZERO);
        assert_eq!(cache.usage(), (800, 2));

        // The budget is shared with clones, and the eviction is immediate.
        let clone = cache.clone();
        cache.set_max_bytes(500);
        assert_eq!(clone.max_bytes(), 500);
        assert_eq!(cache.usage(), (400, 1));
        assert!(!root.join("old").is_file(), "the oldest entry goes first");
        assert!(root.join("new").is_file());

        let _ = fs::remove_dir_all(&root);
    }
}
