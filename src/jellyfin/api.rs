use anyhow::Result;
use serde::Deserialize;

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
