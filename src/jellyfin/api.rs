use anyhow::Result;
use serde::{Deserialize, Serialize};

use super::client::Client;

/// Per-user metadata returned by Jellyfin when `EnableUserData` is active
/// (the default for item queries).
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct UserData {
    #[serde(default)]
    pub is_favorite: bool,
    /// The thumbs rating: `Some(true)` liked, `Some(false)` disliked,
    /// `None` unrated.
    #[serde(default)]
    pub likes: Option<bool>,
}

/// Server-side ordering for item queries (`SortBy`/`SortOrder`).
#[derive(Clone, Debug)]
pub struct Sort {
    pub by: String,
    pub order: String,
}

impl Sort {
    pub fn new(by: &str, ascending: bool) -> Self {
        Self {
            by: by.to_string(),
            order: if ascending { "Ascending" } else { "Descending" }.to_string(),
        }
    }

    /// The `SortBy`/`SortOrder` query pair.
    pub fn params(&self) -> [(&'static str, String); 2] {
        [
            ("SortBy", self.by.clone()),
            ("SortOrder", self.order.clone()),
        ]
    }
}

impl Default for Sort {
    fn default() -> Self {
        Self::new("SortName", true)
    }
}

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
    #[serde(default)]
    pub album_artist: Option<String>,
    #[serde(default)]
    pub artists: Vec<String>,
    #[serde(default)]
    pub user_data: UserData,
    /// External ids such as `MusicBrainzAlbum`, used to match Lidarr lookup
    /// results against the library.
    #[serde(default)]
    pub provider_ids: std::collections::HashMap<String, String>,
}

impl Album {
    pub fn artist_name(&self) -> String {
        if let Some(artist) = self
            .album_artist
            .as_deref()
            .filter(|artist| !artist.trim().is_empty())
        {
            return artist.to_string();
        }
        if let Some(artist) = self.artists.iter().find(|artist| !artist.trim().is_empty()) {
            return artist.clone();
        }
        "Unknown Artist".to_string()
    }

    pub fn is_favorite(&self) -> bool {
        self.user_data.is_favorite
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct Playlist {
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub child_count: Option<u32>,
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
    #[serde(default)]
    pub album_id: Option<String>,
    #[serde(default)]
    pub album_artist: Option<String>,
    #[serde(default)]
    pub artists: Vec<String>,
    #[serde(default)]
    pub user_data: UserData,
    #[serde(rename = "Type", default)]
    pub item_type: Option<String>,
    /// Jellyfin's id for this track's entry inside a playlist. Only present
    /// when the track came from a playlist query; needed to remove it again.
    #[serde(default)]
    pub playlist_item_id: Option<String>,
}

impl Track {
    pub fn duration_secs(&self) -> Option<u64> {
        self.run_time_ticks.map(|ticks| ticks / 10_000_000)
    }

    pub fn artist_name(&self) -> String {
        if let Some(artist) = self
            .album_artist
            .as_deref()
            .filter(|artist| !artist.trim().is_empty())
        {
            return artist.to_string();
        }
        if let Some(artist) = self.artists.iter().find(|artist| !artist.trim().is_empty()) {
            return artist.clone();
        }
        "Unknown Artist".to_string()
    }

    pub fn album_name(&self) -> String {
        self.album
            .as_deref()
            .filter(|album| !album.trim().is_empty())
            .unwrap_or("Unknown Album")
            .to_string()
    }

    pub fn is_favorite(&self) -> bool {
        self.user_data.is_favorite
    }
}

#[derive(Debug, Clone, Default)]
pub struct SearchResults {
    pub artists: Vec<Artist>,
    pub albums: Vec<Album>,
    pub tracks: Vec<Track>,
    pub playlists: Vec<Playlist>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "PascalCase", bound(deserialize = "T: Deserialize<'de>"))]
struct QueryResult<T> {
    #[serde(default)]
    items: Vec<T>,
}

/// `GET /Artists`
pub async fn get_artists(client: &Client, sort: &Sort) -> Result<Vec<Artist>> {
    let mut query = vec![
        ("UserId", client.user_id()?.to_string()),
        ("Limit", "2000".to_string()),
    ];
    query.extend(sort.params());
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

/// `GET /Users/{userId}/Items/{itemId}` for album metadata (including favorites).
pub async fn get_album(client: &Client, album_id: &str) -> Result<Album> {
    let path = format!("/Users/{}/Items/{album_id}", client.user_id()?);
    client.get_json(&path, &[]).await
}

/// `GET /Items` for every music album in the archive.
pub async fn get_all_albums(client: &Client, sort: &Sort) -> Result<Vec<Album>> {
    let mut query = vec![
        ("UserId", client.user_id()?.to_string()),
        ("IncludeItemTypes", "MusicAlbum".to_string()),
        ("Recursive", "true".to_string()),
        ("Limit", "2000".to_string()),
    ];
    query.extend(sort.params());
    let result: QueryResult<Album> = client.get_json("/Items", &query).await?;
    Ok(result.items)
}

/// Albums the user has marked as favorites in Jellyfin.
pub async fn get_favorite_albums(client: &Client, sort: &Sort) -> Result<Vec<Album>> {
    let mut query = vec![
        ("UserId", client.user_id()?.to_string()),
        ("IncludeItemTypes", "MusicAlbum".to_string()),
        ("Filters", "IsFavorite".to_string()),
        ("Recursive", "true".to_string()),
        ("Limit", "2000".to_string()),
    ];
    query.extend(sort.params());
    let result: QueryResult<Album> = client.get_json("/Items", &query).await?;
    Ok(result.items)
}

/// Tracks the user has marked as favorites in Jellyfin, ordered by name.
pub async fn get_favorite_tracks(client: &Client, sort: &Sort) -> Result<Vec<Track>> {
    let mut query = vec![
        ("UserId", client.user_id()?.to_string()),
        ("IncludeItemTypes", "Audio".to_string()),
        ("Filters", "IsFavorite".to_string()),
        ("Recursive", "true".to_string()),
        ("Limit", "2000".to_string()),
    ];
    query.extend(sort.params());
    let result: QueryResult<Track> = client.get_json("/Items", &query).await?;
    Ok(result.items)
}

/// Most recently played tracks (`DatePlayed`, descending, played only).
pub async fn get_recently_played_tracks(client: &Client, limit: usize) -> Result<Vec<Track>> {
    let query = [
        ("UserId", client.user_id()?.to_string()),
        ("IncludeItemTypes", "Audio".to_string()),
        ("Filters", "IsPlayed".to_string()),
        ("Recursive", "true".to_string()),
        ("SortBy", "DatePlayed".to_string()),
        ("SortOrder", "Descending".to_string()),
        ("Limit", limit.max(1).to_string()),
    ];
    let result: QueryResult<Track> = client.get_json("/Items", &query).await?;
    Ok(result.items)
}

/// Music playlists visible to the user.
pub async fn get_playlists(client: &Client) -> Result<Vec<Playlist>> {
    let query = [
        ("UserId", client.user_id()?.to_string()),
        ("IncludeItemTypes", "Playlist".to_string()),
        ("Recursive", "true".to_string()),
        ("SortBy", "SortName".to_string()),
        ("SortOrder", "Ascending".to_string()),
        ("Limit", "1000".to_string()),
    ];
    let result: QueryResult<Playlist> = client.get_json("/Items", &query).await?;
    Ok(result.items)
}

/// Ordered audio entries of a playlist. Non-audio entries are ignored.
pub async fn get_playlist_items(client: &Client, playlist_id: &str) -> Result<Vec<Track>> {
    let query = [
        ("UserId", client.user_id()?.to_string()),
        ("Fields", "PlaylistItemId".to_string()),
        ("Limit", "2000".to_string()),
    ];
    let path = format!("/Playlists/{playlist_id}/Items");
    let result: QueryResult<Track> = client.get_json(&path, &query).await?;
    Ok(result
        .items
        .into_iter()
        .filter(|item| item.item_type.as_deref() == Some("Audio"))
        .collect())
}

#[derive(serde::Deserialize)]
struct CreatedPlaylist {
    #[serde(rename = "Id")]
    id: String,
}

/// Creates a playlist on the server, optionally seeded with tracks.
pub async fn create_playlist(client: &Client, name: &str, track_ids: &[String]) -> Result<String> {
    #[derive(serde::Serialize)]
    struct CreatePlaylist<'a> {
        #[serde(rename = "Name")]
        name: &'a str,
        #[serde(rename = "Ids")]
        ids: &'a [String],
        #[serde(rename = "MediaType")]
        media_type: &'a str,
    }
    let body = CreatePlaylist {
        name,
        ids: track_ids,
        media_type: "Audio",
    };
    let created: CreatedPlaylist = client.post_json("/Playlists", &body).await?;
    Ok(created.id)
}

/// Appends tracks to an existing playlist.
pub async fn add_to_playlist(
    client: &Client,
    playlist_id: &str,
    track_ids: &[String],
) -> Result<()> {
    if track_ids.is_empty() {
        return Ok(());
    }
    let path = format!("/Playlists/{playlist_id}/Items");
    let query = [("Ids", track_ids.join(","))];
    client.post_no_content_query(&path, &query).await
}

/// Removes entries from a playlist. `entry_ids` are Jellyfin playlist entry
/// ids (`PlaylistItemId`), not track ids.
pub async fn remove_from_playlist(
    client: &Client,
    playlist_id: &str,
    entry_ids: &[String],
) -> Result<()> {
    if entry_ids.is_empty() {
        return Ok(());
    }
    let path = format!("/Playlists/{playlist_id}");
    let query = [("EntryIds", entry_ids.join(","))];
    client.delete_no_content(&path, &query).await
}

/// Deletes a playlist from the server.
pub async fn delete_playlist(client: &Client, playlist_id: &str) -> Result<()> {
    // Playlists are library items: Jellyfin only exposes POST on
    // /Playlists/{id} (for updates); deletion goes through /Items/{id}.
    let path = format!("/Items/{playlist_id}");
    client.delete_no_content(&path, &[]).await
}

async fn search_type<T: serde::de::DeserializeOwned>(
    client: &Client,
    item_type: &str,
    term: &str,
) -> Result<Vec<T>> {
    let query = [
        ("UserId", client.user_id()?.to_string()),
        ("SearchTerm", term.to_string()),
        ("IncludeItemTypes", item_type.to_string()),
        ("Recursive", "true".to_string()),
        ("Limit", "12".to_string()),
    ];
    let result: QueryResult<T> = client.get_json("/Items", &query).await?;
    Ok(result.items)
}

/// Searches only albums; used by Discover to tell which Lidarr results are
/// already in the library.
pub async fn search_albums(client: &Client, term: &str) -> Result<Vec<Album>> {
    let term = term.trim();
    if term.is_empty() {
        return Ok(Vec::new());
    }
    search_type::<Album>(client, "MusicAlbum", term).await
}

/// Searches artists, albums, tracks, and playlists in parallel.
pub async fn search(client: &Client, term: &str) -> Result<SearchResults> {
    let term = term.trim();
    if term.is_empty() {
        return Ok(SearchResults::default());
    }
    let (artists, albums, tracks, playlists) = tokio::try_join!(
        search_type::<Artist>(client, "MusicArtist", term),
        search_type::<Album>(client, "MusicAlbum", term),
        search_type::<Track>(client, "Audio", term),
        search_type::<Playlist>(client, "Playlist", term),
    )?;
    Ok(SearchResults {
        artists,
        albums,
        tracks,
        playlists,
    })
}

/// Lyrics for one track, as returned by `GET /Audio/{id}/Lyrics`.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct Lyrics {
    #[serde(default)]
    pub lyrics: Vec<LyricLine>,
}

/// One line of lyrics. `Start` is only present when the lyrics are synced.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct LyricLine {
    #[serde(default)]
    pub text: String,
    /// Start time in Jellyfin ticks (100 ns units).
    pub start: Option<u64>,
}

impl LyricLine {
    /// Start time in whole seconds, when the lyrics are synced.
    pub fn start_secs(&self) -> Option<u64> {
        self.start.map(|ticks| ticks / 10_000_000)
    }
}

/// `GET /Audio/{itemId}/Lyrics`. Servers without lyrics support answer 404,
/// which surfaces as an error just like a track that has no lyrics.
pub async fn lyrics(client: &Client, item_id: &str) -> Result<Lyrics> {
    let path = format!("/Audio/{item_id}/Lyrics");
    client.get_json(&path, &[]).await
}

/// Sets the user's thumbs rating for an item: `Some(true)` like,
/// `Some(false)` dislike, `None` clears it.
pub async fn set_rating(client: &Client, item_id: &str, likes: Option<bool>) -> Result<()> {
    let user_id = client.user_id()?;
    let path = format!("/Users/{user_id}/Items/{item_id}/Rating");
    match likes {
        Some(likes) => {
            client
                .post_no_content_query(&path, &[("likes", likes.to_string())])
                .await
        }
        None => client.delete_no_content(&path, &[]).await,
    }
}

/// Adds or removes an item from the user's Jellyfin favorites.
pub async fn set_favorite(client: &Client, item_id: &str, favorite: bool) -> Result<()> {
    let query = [("UserId", client.user_id()?.to_string())];
    let path = format!("/UserFavoriteItems/{item_id}");
    if favorite {
        client.post_no_content_query(&path, &query).await
    } else {
        client.delete_no_content(&path, &query).await
    }
}

/// Sets the app-wide "liked" state: the Liked Songs favorite and the thumbs
/// rating together. The rating mirrors the favorite and is best-effort - a
/// rating failure must not undo the favorite.
pub async fn set_liked(client: &Client, item_id: &str, liked: bool) -> Result<()> {
    set_favorite(client, item_id, liked).await?;
    let rating = if liked { Some(true) } else { None };
    let _ = set_rating(client, item_id, rating).await;
    Ok(())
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
