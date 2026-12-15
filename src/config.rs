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

fn config_dir() -> PathBuf {
    directories::ProjectDirs::from("dev", "grayson", "jellygala")
        .map(|dirs| dirs.config_dir().to_path_buf())
        .unwrap_or_else(|| {
            PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| ".".to_string()))
                .join(".config")
                .join("jellygala")
        })
}

fn session_path() -> PathBuf {
    config_dir().join("session.toml")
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
