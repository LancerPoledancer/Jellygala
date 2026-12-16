use std::fs;
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::PathBuf;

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

/// Which theme variant a skin should render.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum ThemeMode {
    Light,
    Dark,
    #[default]
    System,
}

impl ThemeMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::Light => "Light",
            Self::Dark => "Dark",
            Self::System => "Follow system",
        }
    }
}

/// Look and feel preferences, persisted at `~/.config/jellygala/settings.toml`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Settings {
    #[serde(default = "default_skin")]
    pub skin: String,
    #[serde(default)]
    pub theme: ThemeMode,
    #[serde(default = "default_volume")]
    pub volume: f64,
}

fn default_skin() -> String {
    "deco".to_string()
}

fn default_volume() -> f64 {
    1.0
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            skin: default_skin(),
            theme: ThemeMode::default(),
            volume: default_volume(),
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
        self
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

/// Writes the session file with mode 0600 (owner read/write only).
pub fn save_session(session: &Session) -> Result<()> {
    let dir = config_dir();
    fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
    let _ = fs::set_permissions(&dir, fs::Permissions::from_mode(0o700));

    let path = session_path();
    let text = toml::to_string_pretty(session).context("serializing session")?;
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&path)
        .with_context(|| format!("opening {}", path.display()))?;
    file.write_all(text.as_bytes())?;
    // The mode passed to open() only applies when the file is newly created.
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
