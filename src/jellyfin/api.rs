use anyhow::Result;
use serde::{Deserialize, Serialize};

use super::client::Client;

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct Artist {
    pub id: String,
    #[serde(default)]
    pub name: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct Album {
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub production_year: Option<i32>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct Track {
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub index_number: Option<i32>,
    #[serde(default)]
    pub run_time_ticks: Option<u64>,
    #[serde(default)]
    pub album: Option<String>,
}

impl Track {
    #[allow(dead_code)]
    pub fn duration_secs(&self) -> Option<u64> {
        self.run_time_ticks.map(|ticks| ticks / 10_000_000)
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "PascalCase", bound(deserialize = "T: Deserialize<'de>"))]
struct QueryResult<T> {
    #[serde(default)]
    items: Vec<T>,
}

/// `GET /Artists`
pub async fn get_artists(client: &Client) -> Result<Vec<Artist>> {
    let query = [
        ("UserId", client.user_id()?.to_string()),
        ("SortBy", "SortName".to_string()),
        ("SortOrder", "Ascending".to_string()),
        ("Limit", "2000".to_string()),
    ];
    let result: QueryResult<Artist> = client.get_json("/Artists", &query).await?;
    Ok(result.items)
}

/// `GET /Items` with `IncludeItemTypes=MusicAlbum` scoped to one artist.
pub async fn get_albums_for_artist(client: &Client, artist_id: &str) -> Result<Vec<Album>> {
    let query = [
        ("UserId", client.user_id()?.to_string()),
        ("ArtistIds", artist_id.to_string()),
        ("IncludeItemTypes", "MusicAlbum".to_string()),
        ("Recursive", "true".to_string()),
        ("SortBy", "ProductionYear,SortName".to_string()),
        ("SortOrder", "Ascending".to_string()),
        ("Limit", "1000".to_string()),
    ];
    let result: QueryResult<Album> = client.get_json("/Items", &query).await?;
    Ok(result.items)
}

/// `GET /Items` with `IncludeItemTypes=Audio` inside one album.
pub async fn get_tracks(client: &Client, album_id: &str) -> Result<Vec<Track>> {
    let query = [
        ("UserId", client.user_id()?.to_string()),
        ("ParentId", album_id.to_string()),
        ("IncludeItemTypes", "Audio".to_string()),
        ("Recursive", "true".to_string()),
        ("SortBy", "IndexNumber,SortName".to_string()),
        ("SortOrder", "Ascending".to_string()),
        ("Limit", "1000".to_string()),
    ];
    let result: QueryResult<Track> = client.get_json("/Items", &query).await?;
    Ok(result.items)
}

/// `POST /Sessions/Playing` — starts reporting a playback session.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "PascalCase")]
pub struct PlaybackStartReport {
    pub can_seek: bool,
    pub item_id: String,
    pub is_paused: bool,
    pub is_muted: bool,
    pub position_ticks: u64,
    pub play_method: &'static str,
    pub play_session_id: String,
    pub volume_level: i32,
}

/// `POST /Sessions/Playing/Progress` — periodic or event-driven progress.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "PascalCase")]
pub struct PlaybackProgressReport {
    pub can_seek: bool,
    pub item_id: String,
    pub is_paused: bool,
    pub is_muted: bool,
    pub position_ticks: u64,
    pub play_method: &'static str,
    pub play_session_id: String,
    pub volume_level: i32,
}

/// `POST /Sessions/Playing/Stopped` — final position for scrobbling/resume.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "PascalCase")]
pub struct PlaybackStopReport {
    pub item_id: String,
    pub position_ticks: u64,
    pub failed: bool,
    pub play_method: &'static str,
    pub play_session_id: String,
}

pub async fn report_playback_started(client: &Client, report: &PlaybackStartReport) -> Result<()> {
    client.post_no_content("/Sessions/Playing", report).await
}

pub async fn report_playback_progress(
    client: &Client,
    report: &PlaybackProgressReport,
) -> Result<()> {
    client
        .post_no_content("/Sessions/Playing/Progress", report)
        .await
}

pub async fn report_playback_stopped(client: &Client, report: &PlaybackStopReport) -> Result<()> {
    client
        .post_no_content("/Sessions/Playing/Stopped", report)
        .await
}
