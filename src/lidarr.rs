//! Minimal Lidarr client for music requests.
//!
//! The Discover page searches Lidarr's album lookup - which proxies
//! MusicBrainz - and can ask Lidarr to add the artist/album and start a
//! download search. Lidarr's API is the same REST style as Jellyfin's, but
//! authenticated with an `X-Api-Key` header.

use std::time::Duration;

use anyhow::{anyhow, Context, Result};
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use reqwest::{Method, StatusCode};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::jellyfin::client::normalize_server_url;

const API: &str = "/api/v1";

/// The API key was rejected (401/403); the settings need a valid key.
#[derive(Debug)]
pub struct Unauthorized;

impl std::fmt::Display for Unauthorized {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Lidarr rejected the API key")
    }
}

impl std::error::Error for Unauthorized {}

#[derive(Debug, Clone)]
pub struct Client {
    http: reqwest::Client,
    base_url: String,
}

impl Client {
    pub fn new(base_url: &str, api_key: &str) -> Result<Self> {
        let base_url = normalize_server_url(base_url);
        if base_url.is_empty() {
            return Err(anyhow!("no Lidarr URL configured"));
        }
        let mut headers = HeaderMap::new();
        headers.insert(
            HeaderName::from_static("x-api-key"),
            HeaderValue::from_str(api_key.trim()).context("invalid Lidarr API key")?,
        );
        let http = reqwest::Client::builder()
            .default_headers(headers)
            .user_agent(concat!("Jellygala/", env!("CARGO_PKG_VERSION")))
            .build()
            .context("building the Lidarr HTTP client")?;
        Ok(Self { http, base_url })
    }

    /// The client for the saved settings, or `None` when Lidarr is not
    /// configured (or the URL/key is unusable).
    pub fn from_settings(settings: &crate::config::Settings) -> Option<Self> {
        if !settings.lidarr_configured() {
            return None;
        }
        match Self::new(&settings.lidarr_url, &settings.lidarr_api_key) {
            Ok(client) => Some(client),
            Err(err) => {
                eprintln!("warning: could not set up the Lidarr client: {err:#}");
                None
            }
        }
    }

    async fn get<T: DeserializeOwned>(&self, path: &str, query: &[(&str, String)]) -> Result<T> {
        let url = format!("{}{}{}", self.base_url, API, path);
        let mut request = self.http.request(Method::GET, &url);
        if !query.is_empty() {
            request = request.query(query);
        }
        let response = request
            .send()
            .await
            .with_context(|| format!("request to Lidarr {path} failed"))?;
        self.finish(path, response).await
    }

    async fn post<B: Serialize, T: DeserializeOwned>(&self, path: &str, body: &B) -> Result<T> {
        let url = format!("{}{}{}", self.base_url, API, path);
        let response = self
            .http
            .post(&url)
            .json(body)
            .send()
            .await
            .with_context(|| format!("request to Lidarr {path} failed"))?;
        self.finish(path, response).await
    }

    async fn put<B: Serialize, T: DeserializeOwned>(&self, path: &str, body: &B) -> Result<T> {
        let url = format!("{}{}{}", self.base_url, API, path);
        let response = self
            .http
            .put(&url)
            .json(body)
            .send()
            .await
            .with_context(|| format!("request to Lidarr {path} failed"))?;
        self.finish(path, response).await
    }

    async fn finish<T: DeserializeOwned>(
        &self,
        path: &str,
        response: reqwest::Response,
    ) -> Result<T> {
        let status = response.status();
        if status == StatusCode::UNAUTHORIZED || status == StatusCode::FORBIDDEN {
            return Err(Unauthorized.into());
        }
        if !status.is_success() {
            let body = response.text().await.unwrap_or_default();
            return Err(anyhow!(
                "Lidarr {path} returned HTTP {}: {}",
                status.as_u16(),
                body.trim()
            ));
        }
        response
            .json::<T>()
            .await
            .with_context(|| format!("decoding the Lidarr response from {path}"))
    }

    /// Cheap connectivity and key check.
    pub async fn system_status(&self) -> Result<SystemStatus> {
        self.get("/system/status", &[]).await
    }

    /// Album search through Lidarr's MusicBrainz metadata proxy.
    pub async fn album_lookup(&self, term: &str) -> Result<Vec<LookupAlbum>> {
        self.get("/album/lookup", &[("term", term.to_string())])
            .await
    }

    pub async fn root_folders(&self) -> Result<Vec<RootFolder>> {
        self.get("/rootfolder", &[]).await
    }

    pub async fn quality_profiles(&self) -> Result<Vec<Profile>> {
        self.get("/qualityprofile", &[]).await
    }

    pub async fn metadata_profiles(&self) -> Result<Vec<Profile>> {
        self.get("/metadataprofile", &[]).await
    }

    /// Every artist already in the Lidarr library.
    pub async fn artists(&self) -> Result<Vec<Artist>> {
        self.get("/artist", &[]).await
    }

    /// Adds an artist. `monitor` is a Lidarr `MonitorTypes` name (`None`,
    /// `All`, `Missing`, ...).
    pub async fn add_artist(&self, artist: &AddArtist) -> Result<Artist> {
        self.post("/artist", artist).await
    }

    /// An artist's albums as raw JSON: the full resource round-trips through
    /// `PUT /album/{id}` unchanged, so unknown fields are preserved.
    pub async fn artist_albums(&self, artist_id: i64) -> Result<Vec<serde_json::Value>> {
        self.get("/album", &[("artistId", artist_id.to_string())])
            .await
    }

    pub async fn update_album(&self, album: &serde_json::Value) -> Result<serde_json::Value> {
        let id = album_id(album).ok_or_else(|| anyhow!("album without an id"))?;
        self.put(&format!("/album/{id}"), album).await
    }

    /// Starts a search for the given album ids (Lidarr's `AlbumSearch`).
    pub async fn album_search(&self, album_ids: &[i64]) -> Result<()> {
        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct Command<'a> {
            name: &'a str,
            album_ids: &'a [i64],
        }
        let _: serde_json::Value = self
            .post(
                "/command",
                &Command {
                    name: "AlbumSearch",
                    album_ids,
                },
            )
            .await?;
        Ok(())
    }

    /// Asks Lidarr to refresh one artist's metadata (used while waiting for a
    /// freshly added artist's albums to appear).
    pub async fn refresh_artist(&self, artist_id: i64) -> Result<()> {
        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct Command<'a> {
            name: &'a str,
            artist_ids: &'a [i64],
        }
        let _: serde_json::Value = self
            .post(
                "/command",
                &Command {
                    name: "RefreshArtist",
                    artist_ids: &[artist_id],
                },
            )
            .await?;
        Ok(())
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SystemStatus {
    #[serde(default)]
    pub version: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Profile {
    #[serde(default)]
    pub id: i64,
    #[serde(default)]
    pub name: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RootFolder {
    #[serde(default)]
    pub path: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Artist {
    #[serde(default)]
    pub id: i64,
    #[serde(default)]
    pub foreign_artist_id: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ArtistRef {
    #[serde(default)]
    pub artist_name: String,
    #[serde(default)]
    pub foreign_artist_id: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Image {
    #[serde(default)]
    pub remote_url: String,
}

/// One album from `GET /album/lookup`.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LookupAlbum {
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub disambiguation: String,
    #[serde(default)]
    pub album_type: String,
    /// ISO timestamp such as `2013-05-17T00:00:00Z`.
    #[serde(default)]
    pub release_date: Option<String>,
    #[serde(default)]
    pub foreign_album_id: String,
    #[serde(default)]
    pub images: Vec<Image>,
    #[serde(default)]
    pub artist: Option<ArtistRef>,
    #[serde(default)]
    pub remote_cover: String,
}

impl LookupAlbum {
    pub fn artist_name(&self) -> &str {
        self.artist
            .as_ref()
            .map(|artist| artist.artist_name.as_str())
            .unwrap_or("")
    }

    pub fn artist_mbid(&self) -> Option<&str> {
        self.artist
            .as_ref()
            .map(|artist| artist.foreign_artist_id.as_str())
            .filter(|id| !id.is_empty())
    }

    pub fn year(&self) -> Option<i32> {
        self.release_date
            .as_deref()
            .and_then(|date| date.get(0..4))
            .and_then(|year| year.parse().ok())
    }

    /// The best cover URL: Lidarr's remote cover, else the first image that
    /// has a remote URL.
    pub fn cover_url(&self) -> Option<&str> {
        let remote = self.remote_cover.trim();
        if !remote.is_empty() {
            return Some(remote);
        }
        self.images
            .iter()
            .map(|image| image.remote_url.trim())
            .find(|url| !url.is_empty())
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AddArtist {
    pub artist_name: String,
    pub foreign_artist_id: String,
    pub quality_profile_id: i64,
    pub metadata_profile_id: i64,
    pub root_folder_path: String,
    pub monitored: bool,
    pub add_options: AddArtistOptions,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AddArtistOptions {
    /// A Lidarr `MonitorTypes` name: `None`, `All`, `Missing`, ...
    pub monitor: String,
    pub albums_to_monitor: Vec<String>,
    pub monitored: bool,
    pub search_for_missing_albums: bool,
}

/// Library defaults applied when a request has to create the artist.
#[derive(Debug, Clone)]
pub struct RequestDefaults {
    pub root_folder: String,
    pub quality_profile: i64,
    pub metadata_profile: i64,
}

impl RequestDefaults {
    /// The Lidarr defaults from the saved settings, if the connection and the
    /// library defaults are all configured.
    pub fn from_settings(settings: &crate::config::Settings) -> Option<Self> {
        if !settings.lidarr_configured() || settings.lidarr_root_folder.is_empty() {
            return None;
        }
        Some(Self {
            root_folder: settings.lidarr_root_folder.clone(),
            quality_profile: settings.lidarr_quality_profile,
            metadata_profile: settings.lidarr_metadata_profile,
        })
    }
}

fn album_id(album: &serde_json::Value) -> Option<i64> {
    album.get("id").and_then(serde_json::Value::as_i64)
}

fn album_foreign_id(album: &serde_json::Value) -> Option<&str> {
    album
        .get("foreignAlbumId")
        .and_then(serde_json::Value::as_str)
}

fn album_monitored(album: &serde_json::Value) -> bool {
    album
        .get("monitored")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false)
}

/// How long to wait for Lidarr to list a freshly added artist's albums.
const ALBUM_WAIT: Duration = Duration::from_millis(500);
const ALBUM_WAIT_STEPS: u32 = 30;

/// Ensures `album` is monitored in Lidarr and starts its download search.
///
/// The artist is added first when it is not in the library yet; Lidarr then
/// refreshes its albums in the background, which is why the album list is
/// polled for a while.
pub async fn request_album(
    client: &Client,
    album: &LookupAlbum,
    defaults: &RequestDefaults,
) -> Result<()> {
    if album.foreign_album_id.is_empty() {
        return Err(anyhow!("the lookup result has no MusicBrainz album id"));
    }
    let artist_mbid = album
        .artist_mbid()
        .ok_or_else(|| anyhow!("the lookup result has no MusicBrainz artist id"))?;

    let existing = client
        .artists()
        .await?
        .into_iter()
        .find(|artist| artist.foreign_artist_id == artist_mbid);

    let artist = match existing {
        Some(artist) => artist,
        None => {
            let added = client
                .add_artist(&AddArtist {
                    artist_name: album.artist_name().to_string(),
                    foreign_artist_id: artist_mbid.to_string(),
                    quality_profile_id: defaults.quality_profile,
                    metadata_profile_id: defaults.metadata_profile,
                    root_folder_path: defaults.root_folder.clone(),
                    monitored: true,
                    add_options: AddArtistOptions {
                        // Only the requested album gets monitored below.
                        monitor: "None".to_string(),
                        albums_to_monitor: Vec::new(),
                        monitored: true,
                        search_for_missing_albums: false,
                    },
                })
                .await?;
            // Nudge the metadata refresh that fills in the album list.
            let _ = client.refresh_artist(added.id).await;
            added
        }
    };

    let mut found = None;
    for _ in 0..ALBUM_WAIT_STEPS {
        if let Some(album) = client
            .artist_albums(artist.id)
            .await?
            .into_iter()
            .find(|candidate| album_foreign_id(candidate) == Some(&album.foreign_album_id))
        {
            found = Some(album);
            break;
        }
        tokio::time::sleep(ALBUM_WAIT).await;
    }
    let Some(mut album_resource) = found else {
        return Err(anyhow!(
            "Lidarr is still refreshing the artist - try the request again in a moment"
        ));
    };

    if !album_monitored(&album_resource) {
        album_resource["monitored"] = serde_json::Value::Bool(true);
        album_resource = client.update_album(&album_resource).await?;
    }
    let id = album_id(&album_resource)
        .ok_or_else(|| anyhow!("Lidarr returned an album without an id"))?;
    client.album_search(&[id]).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_album_lookup() {
        let json = r#"[
            {
                "title": "Random Access Memories",
                "disambiguation": "",
                "albumType": "Album",
                "releaseDate": "2013-05-17T00:00:00Z",
                "foreignAlbumId": "4e696e08-9d0c-4e0c-a9b8-3e58f0f5f8a1",
                "monitored": false,
                "id": 0,
                "images": [
                    { "coverType": "cover", "url": "", "remoteUrl": "https://coverartarchive.org/cover.jpg" }
                ],
                "artist": {
                    "artistName": "Daft Punk",
                    "foreignArtistId": "056e4f3e-d505-4dad-8ec1-d04f521cbb56"
                }
            }
        ]"#;
        let albums: Vec<LookupAlbum> = serde_json::from_str(json).unwrap();
        assert_eq!(albums.len(), 1);
        let album = &albums[0];
        assert_eq!(album.title, "Random Access Memories");
        assert_eq!(album.artist_name(), "Daft Punk");
        assert_eq!(
            album.artist_mbid(),
            Some("056e4f3e-d505-4dad-8ec1-d04f521cbb56")
        );
        assert_eq!(album.year(), Some(2013));
        assert_eq!(
            album.cover_url(),
            Some("https://coverartarchive.org/cover.jpg")
        );
    }

    #[test]
    fn tolerates_missing_lookup_fields() {
        let albums: Vec<LookupAlbum> = serde_json::from_str(r#"[{ "title": "Mystery" }]"#).unwrap();
        let album = &albums[0];
        assert_eq!(album.title, "Mystery");
        assert_eq!(album.artist_name(), "");
        assert_eq!(album.artist_mbid(), None);
        assert_eq!(album.year(), None);
        assert_eq!(album.cover_url(), None);
    }

    #[test]
    fn reads_album_resources() {
        let album: serde_json::Value = serde_json::from_str(
            r#"{ "id": 12, "foreignAlbumId": "abc", "monitored": false, "title": "T" }"#,
        )
        .unwrap();
        assert_eq!(album_id(&album), Some(12));
        assert_eq!(album_foreign_id(&album), Some("abc"));
        assert!(!album_monitored(&album));
    }

    #[test]
    fn remote_cover_wins_over_images() {
        let album = LookupAlbum {
            remote_cover: "https://lidarr/cover.jpg".to_string(),
            images: vec![Image {
                remote_url: "https://coverartarchive/other.jpg".to_string(),
            }],
            ..LookupAlbum::default()
        };
        assert_eq!(album.cover_url(), Some("https://lidarr/cover.jpg"));
    }
}
