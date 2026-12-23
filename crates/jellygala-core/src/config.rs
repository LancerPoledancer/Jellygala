use std::fs;
use std::io::Write;
#[cfg(unix)]
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::PathBuf;
use std::sync::OnceLock;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

/// A logged-in Jellyfin session persisted at `~/.config/jellygala/session.toml`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Session {
    pub server_url: String,
    pub access_token: String,
    pub user_id: String,
    #[serde(default)]
    pub server_id: String,
    #[serde(default)]
    pub username: String,
}

/// Look and feel preferences, persisted at `~/.config/jellygala/settings.toml`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Settings {
    #[serde(default = "default_skin")]
    pub skin: String,
    #[serde(default = "default_volume")]
    pub volume: f64,
    /// Budget for the replay cache in MiB. The cache is disposable; explicit
    /// downloads are stored separately and are never pruned by this limit.
    #[serde(default = "default_cache_limit_mb")]
    pub cache_limit_mb: u64,
    /// Report plays to Jellyfin (now playing, progress, scrobbles).
    #[serde(default = "default_true")]
    pub scrobble: bool,
    /// Restore the queue and position on the next launch.
    #[serde(default = "default_true")]
    pub remember_session: bool,
    /// Fade-out/fade-in length between tracks, in seconds (0 = off).
    #[serde(default)]
    pub crossfade_secs: u64,
    /// Display name of the chosen audio output device (empty = system default).
    #[serde(default)]
    pub audio_device: String,
    /// Download bitrate: `original`, or a kbps value (`320`, `192`, `128`).
    #[serde(default = "default_download_quality")]
    pub download_quality: String,
    /// Lidarr connection used by the Discover page (empty = not configured).
    #[serde(default)]
    pub lidarr_url: String,
    #[serde(default)]
    pub lidarr_api_key: String,
    /// Lidarr library defaults applied when a requested album is added.
    #[serde(default)]
    pub lidarr_root_folder: String,
    #[serde(default)]
    pub lidarr_quality_profile: i64,
    #[serde(default)]
    pub lidarr_metadata_profile: i64,
}

fn default_true() -> bool {
    true
}

fn default_download_quality() -> String {
    "original".to_string()
}

/// Smallest cache budget the settings accept: below this the cache would
/// thrash (one track could evict the next).
pub const MIN_CACHE_LIMIT_MB: u64 = 128;
/// Largest accepted cache budget (100 GiB).
pub const MAX_CACHE_LIMIT_MB: u64 = 102_400;

fn default_skin() -> String {
    "gala-dark".to_string()
}

fn default_volume() -> f64 {
    1.0
}

fn default_cache_limit_mb() -> u64 {
    2048
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            skin: default_skin(),
            volume: default_volume(),
            cache_limit_mb: default_cache_limit_mb(),
            scrobble: true,
            remember_session: true,
            crossfade_secs: 0,
            audio_device: String::new(),
            download_quality: default_download_quality(),
            lidarr_url: String::new(),
            lidarr_api_key: String::new(),
            lidarr_root_folder: String::new(),
            lidarr_quality_profile: 0,
            lidarr_metadata_profile: 0,
        }
    }
}

impl Settings {
    /// Fills in values that were stored out of range or left empty.
    pub fn sanitized(mut self) -> Self {
        if self.skin.trim().is_empty() {
            self.skin = default_skin();
        }
        self.volume = if self.volume.is_finite() {
            self.volume.clamp(0.0, 1.0)
        } else {
            default_volume()
        };
        self.cache_limit_mb = self
            .cache_limit_mb
            .clamp(MIN_CACHE_LIMIT_MB, MAX_CACHE_LIMIT_MB);
        self.crossfade_secs = self.crossfade_secs.min(10);
        self.audio_device = self.audio_device.trim().to_string();
        if !matches!(
            self.download_quality.as_str(),
            "original" | "320" | "192" | "128"
        ) {
            self.download_quality = default_download_quality();
        }
        self.lidarr_url = self.lidarr_url.trim().to_string();
        self.lidarr_api_key = self.lidarr_api_key.trim().to_string();
        self.lidarr_root_folder = self.lidarr_root_folder.trim().to_string();
        self
    }

    /// Whether the Discover page can talk to Lidarr.
    pub fn lidarr_configured(&self) -> bool {
        !self.lidarr_url.is_empty() && !self.lidarr_api_key.is_empty()
    }
}

/// Bitrate in bits per second for a download quality setting, or `None` to
/// download the original file.
pub fn download_bitrate(quality: &str) -> Option<u32> {
    match quality {
        "320" => Some(320_000),
        "192" => Some(192_000),
        "128" => Some(128_000),
        _ => None,
    }
}

pub fn config_dir() -> PathBuf {
    directories::ProjectDirs::from("dev", "grayson", "jellygala")
        .map(|dirs| dirs.config_dir().to_path_buf())
        .unwrap_or_else(|| {
            PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| ".".to_string()))
                .join(".config")
                .join("jellygala")
        })
}

/// Where user-provided skins live: `~/.config/jellygala/skins/<id>/`.
pub fn skins_dir() -> PathBuf {
    config_dir().join("skins")
}

/// Optional user overrides, loaded above the active skin.
pub fn custom_css_path() -> PathBuf {
    config_dir().join("custom.css")
}

fn session_path() -> PathBuf {
    config_dir().join("session.toml")
}

fn settings_path() -> PathBuf {
    config_dir().join("settings.toml")
}

/// A stable identifier for this installation, sent to the server as the
/// DeviceId. Prefers `/etc/machine-id` so the device looks consistent to the
/// server; otherwise generates a random UUID once and persists it under the
/// config dir.
pub fn device_id() -> Result<String> {
    static DEVICE_ID: OnceLock<String> = OnceLock::new();

    let id = DEVICE_ID.get_or_init(|| {
        // A previously persisted random id wins over generating a new one.
        if let Ok(saved) = fs::read_to_string(config_dir().join("device-id")) {
            let trimmed = saved.trim();
            if !trimmed.is_empty() {
                return trimmed.to_string();
            }
        }
        // Prefer the machine ID when present; it is stable across boots.
        if let Ok(machine_id) = fs::read_to_string("/etc/machine-id") {
            let trimmed = machine_id.trim();
            if !trimmed.is_empty() {
                return format!("jellygala-{trimmed}");
            }
        }
        // Fall back to a generated UUID and persist it so the id stays stable.
        let id = uuid_fallback();
        let _ = save_device_id(&id);
        id
    });

    Ok(id.clone())
}

fn uuid_fallback() -> String {
    use std::io::Read;
    use std::time::{SystemTime, UNIX_EPOCH};

    // Draw 16 random bytes and shape them into a UUID v4 (RFC 4122). If
    // /dev/urandom is somehow unavailable, degrade to time + pid.
    let mut bytes = [0u8; 16];
    let ok = fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut bytes))
        .is_ok();
    if ok {
        bytes[6] = (bytes[6] & 0x0f) | 0x40;
        bytes[8] = (bytes[8] & 0x3f) | 0x80;
        let hex: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
        return format!(
            "{}-{}-{}-{}-{}",
            &hex[0..8],
            &hex[8..12],
            &hex[12..16],
            &hex[16..20],
            &hex[20..32]
        );
    }

    let timestamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    format!("jellygala-{}-{}", timestamp, std::process::id())
}

fn save_device_id(device_id: &str) -> Result<()> {
    let dir = config_dir();
    fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
    let path = dir.join("device-id");
    fs::write(&path, device_id).with_context(|| format!("writing {}", path.display()))?;
    Ok(())
}

pub fn load_session() -> Option<Session> {
    let text = fs::read_to_string(session_path()).ok()?;
    let session: Session = toml::from_str(&text).ok()?;
    if session.server_url.is_empty()
        || session.access_token.is_empty()
        || session.user_id.is_empty()
    {
        return None;
    }
    Some(session)
}

/// Writes the session file with mode 0600 (owner read/write only) on Unix.
pub fn save_session(session: &Session) -> Result<()> {
    let dir = config_dir();
    fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
    #[cfg(unix)]
    let _ = fs::set_permissions(&dir, fs::Permissions::from_mode(0o700));

    let path = session_path();
    let text = toml::to_string_pretty(session).context("serializing session")?;
    let mut options = fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    options.mode(0o600);
    let mut file = options
        .open(&path)
        .with_context(|| format!("opening {}", path.display()))?;
    file.write_all(text.as_bytes())?;
    // The mode passed to open() only applies when the file is newly created.
    #[cfg(unix)]
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600))
        .with_context(|| format!("securing {}", path.display()))?;
    Ok(())
}

pub fn clear_session() {
    let _ = fs::remove_file(session_path());
}

/// Reads the settings file, falling back to defaults for anything missing or
/// unreadable. A corrupt file is ignored rather than blocking startup.
pub fn load_settings() -> Settings {
    fs::read_to_string(settings_path())
        .ok()
        .and_then(|text| toml::from_str::<Settings>(&text).ok())
        .unwrap_or_default()
        .sanitized()
}

pub fn save_settings(settings: &Settings) -> Result<()> {
    let dir = config_dir();
    fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
    let path = settings_path();
    let text =
        toml::to_string_pretty(&settings.clone().sanitized()).context("serializing settings")?;
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(&path)
        .with_context(|| format!("opening {}", path.display()))?;
    file.write_all(text.as_bytes())?;
    Ok(())
}

/// Re-reads the settings file, applies `update` to the fresh contents, and
/// writes them back, returning the stored result. Every writer goes through
/// here so no writer can clobber fields another writer owns (e.g. a stale
/// in-memory copy reverting a volume change made elsewhere).
pub fn update_settings(update: impl FnOnce(&mut Settings)) -> Result<Settings> {
    let mut settings = load_settings();
    update(&mut settings);
    save_settings(&settings)?;
    Ok(settings)
}
