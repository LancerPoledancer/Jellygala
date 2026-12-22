use anyhow::{anyhow, Context, Result};
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use reqwest::{Method, StatusCode};
use serde::de::DeserializeOwned;
use serde::Serialize;

use crate::config::Session;

const CLIENT_NAME: &str = "Jellygala";
const CLIENT_VERSION: &str = env!("CARGO_PKG_VERSION");

/// The server rejected the access token (401/403); the UI should return to login.
#[derive(Debug)]
pub struct Unauthorized;

impl std::fmt::Display for Unauthorized {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "the server rejected the session")
    }
}

impl std::error::Error for Unauthorized {}

/// Accepts URLs with or without a scheme and drops trailing slashes.
/// Returns an empty string when the input has no host at all.
pub fn normalize_server_url(input: &str) -> String {
    let trimmed = input.trim().trim_end_matches('/');
    if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        trimmed.to_string()
    } else if trimmed.is_empty()
        || trimmed.eq_ignore_ascii_case("http:")
        || trimmed.eq_ignore_ascii_case("https:")
    {
        String::new()
    } else {
        format!("http://{trimmed}")
    }
}

#[derive(Debug, Clone)]
pub struct Client {
    http: reqwest::Client,
    base_url: String,
    authorization: String,
    user_id: Option<String>,
}

/// Builds the modern `Authorization: MediaBrowser ...` header value.
///
/// Jellyfin 12 disables legacy auth (`X-Emby-Token`, `?api_key=`) by default
/// and rejects requests carrying two auth mechanisms, so the token belongs in
/// this header and nowhere else. The same format is accepted by Jellyfin 10.8+
/// and Emby.
fn authorization_header(token: Option<&str>) -> Result<String> {
    let device_id = crate::config::device_id()?;
    let mut value = format!(
        "MediaBrowser Client=\"{CLIENT_NAME}\", Device=\"Linux\", DeviceId=\"{device_id}\", Version=\"{CLIENT_VERSION}\""
    );
    if let Some(token) = token {
        if token.is_empty() || token.chars().any(|ch| ch == '"' || ch.is_control()) {
            return Err(anyhow!("access token contains invalid header characters"));
        }
        value.push_str(&format!(", Token=\"{token}\""));
    }
    Ok(value)
}

impl Client {
    pub fn new(base_url: &str, token: Option<&str>, user_id: Option<&str>) -> Result<Self> {
        let authorization = authorization_header(token)?;
        let mut headers = HeaderMap::new();
        headers.insert(
            HeaderName::from_static("authorization"),
            HeaderValue::from_str(&authorization).context("building authorization header")?,
        );

        let http = reqwest::Client::builder()
            .default_headers(headers)
            .user_agent(format!("{CLIENT_NAME}/{CLIENT_VERSION}"))
            .build()
            .context("building HTTP client")?;

        Ok(Self {
            http,
            base_url: normalize_server_url(base_url),
            authorization,
            user_id: user_id.map(str::to_string),
        })
    }

    pub fn from_session(session: &Session) -> Result<Self> {
        Self::new(
            &session.server_url,
            Some(&session.access_token),
            Some(&session.user_id),
        )
    }

    /// The full `Authorization` header value, including the access token when
    /// one was supplied. Used for media streams outside reqwest.
    pub fn authorization_header(&self) -> &str {
        &self.authorization
    }

    pub fn user_id(&self) -> Result<&str> {
        self.user_id
            .as_deref()
            .ok_or_else(|| anyhow!("no user id in session"))
    }

    /// Direct-stream URL for a track. `static=true` serves the original file
    /// with a known length and range support, so GStreamer can report a
    /// duration and seek; without it Jellyfin transcodes to a chunked stream
    /// whose duration is unknown and which cannot be seeked.
    pub fn stream_url(&self, item_id: &str) -> String {
        format!("{}/audio/{}/stream?static=true", self.base_url, item_id)
    }

    /// Downloads a track's direct stream to `destination`, creating its
    /// parent directory. Used to fill the local playback cache. `progress`
    /// tracks the transferred bytes for the seek rail's loaded indicator.
    pub async fn download_stream(
        &self,
        item_id: &str,
        destination: &std::path::Path,
        progress: &crate::audio_cache::DownloadProgress,
    ) -> Result<()> {
        self.download_stream_at(item_id, destination, progress, None)
            .await
    }

    /// Like [`download_stream`](Self::download_stream), but when `bitrate` is
    /// set the server transcodes to MP3 at that bitrate instead of sending the
    /// original file. Used for space-saving offline downloads.
    pub async fn download_stream_at(
        &self,
        item_id: &str,
        destination: &std::path::Path,
        progress: &crate::audio_cache::DownloadProgress,
        bitrate: Option<u32>,
    ) -> Result<()> {
        use tokio::io::AsyncWriteExt;

        if let Some(parent) = destination.parent() {
            tokio::fs::create_dir_all(parent)
                .await
                .with_context(|| format!("creating {}", parent.display()))?;
        }
        let url = match bitrate {
            Some(bps) => format!(
                "{}/audio/{}/stream?static=false&audioCodec=mp3&audioBitrate={bps}",
                self.base_url, item_id
            ),
            None => self.stream_url(item_id),
        };
        let mut response = self
            .http
            .get(&url)
            .send()
            .await
            .with_context(|| format!("requesting the stream for {item_id}"))?;
        let status = response.status();
        if status == StatusCode::UNAUTHORIZED || status == StatusCode::FORBIDDEN {
            return Err(Unauthorized.into());
        }
        if !status.is_success() {
            return Err(anyhow!(
                "streaming {item_id} returned HTTP {}",
                status.as_u16()
            ));
        }
        if let Some(total) = response.content_length() {
            progress.set_total(total);
        }

        let mut file = tokio::fs::File::create(destination)
            .await
            .with_context(|| format!("creating {}", destination.display()))?;
        while let Some(chunk) = response
            .chunk()
            .await
            .with_context(|| format!("reading the stream for {item_id}"))?
        {
            file.write_all(&chunk)
                .await
                .with_context(|| format!("writing {}", destination.display()))?;
            progress.add(chunk.len() as u64);
        }
        file.flush()
            .await
            .with_context(|| format!("writing {}", destination.display()))?;
        Ok(())
    }

    pub async fn get_json<T: DeserializeOwned>(
        &self,
        path: &str,
        query: &[(&str, String)],
    ) -> Result<T> {
        let url = format!("{}{}", self.base_url, path);
        let mut request = self.http.request(Method::GET, &url);
        if !query.is_empty() {
            request = request.query(query);
        }
        let response = request
            .send()
            .await
            .with_context(|| format!("request to {path} failed"))?;
        let status = response.status();
        if status == StatusCode::UNAUTHORIZED || status == StatusCode::FORBIDDEN {
            return Err(Unauthorized.into());
        }
        if !status.is_success() {
            return Err(anyhow!(
                "{path} returned HTTP {}: {}",
                status.as_u16(),
                error_body(response).await
            ));
        }
        response
            .json::<T>()
            .await
            .with_context(|| format!("decoding response from {path}"))
    }

    pub async fn post_json<B: Serialize, T: DeserializeOwned>(
        &self,
        path: &str,
        body: &B,
    ) -> Result<T> {
        let url = format!("{}{}", self.base_url, path);
        let response = self
            .http
            .post(&url)
            .json(body)
            .send()
            .await
            .with_context(|| format!("request to {path} failed"))?;
        let status = response.status();
        if status == StatusCode::UNAUTHORIZED || status == StatusCode::FORBIDDEN {
            return Err(Unauthorized.into());
        }
        if !status.is_success() {
            return Err(anyhow!(
                "{path} returned HTTP {}: {}",
                status.as_u16(),
                error_body(response).await
            ));
        }
        response
            .json::<T>()
            .await
            .with_context(|| format!("decoding response from {path}"))
    }

    /// POSTs JSON without decoding a response body (Jellyfin playback reports
    /// return `204 No Content`).
    pub async fn post_no_content<B: Serialize>(&self, path: &str, body: &B) -> Result<()> {
        let url = format!("{}{}", self.base_url, path);
        let response = self
            .http
            .post(&url)
            .json(body)
            .send()
            .await
            .with_context(|| format!("request to {path} failed"))?;
        self.finish_no_content(path, response).await
    }

    /// POSTs without a request body, passing query parameters.
    pub async fn post_no_content_query(&self, path: &str, query: &[(&str, String)]) -> Result<()> {
        let url = format!("{}{}", self.base_url, path);
        let mut request = self.http.post(&url);
        if !query.is_empty() {
            request = request.query(query);
        }
        let response = request
            .send()
            .await
            .with_context(|| format!("request to {path} failed"))?;
        self.finish_no_content(path, response).await
    }

    /// Sends an empty DELETE request with query parameters.
    pub async fn delete_no_content(&self, path: &str, query: &[(&str, String)]) -> Result<()> {
        let url = format!("{}{}", self.base_url, path);
        let mut request = self.http.delete(&url);
        if !query.is_empty() {
            request = request.query(query);
        }
        let response = request
            .send()
            .await
            .with_context(|| format!("request to {path} failed"))?;
        self.finish_no_content(path, response).await
    }

    async fn finish_no_content(&self, path: &str, response: reqwest::Response) -> Result<()> {
        let status = response.status();
        if status == StatusCode::UNAUTHORIZED || status == StatusCode::FORBIDDEN {
            return Err(Unauthorized.into());
        }
        if !status.is_success() {
            return Err(anyhow!(
                "{path} returned HTTP {}: {}",
                status.as_u16(),
                error_body(response).await
            ));
        }
        Ok(())
    }

    /// Fetches raw bytes from a path (which may already contain a query string).
    pub async fn get_bytes(&self, path_and_query: &str) -> Result<Vec<u8>> {
        let url = format!("{}{}", self.base_url, path_and_query);
        let response = self
            .http
            .get(&url)
            .send()
            .await
            .with_context(|| format!("request to {path_and_query} failed"))?;
        let status = response.status();
        if status == StatusCode::UNAUTHORIZED || status == StatusCode::FORBIDDEN {
            return Err(Unauthorized.into());
        }
        if !status.is_success() {
            return Err(anyhow!(
                "{path_and_query} returned HTTP {}: {}",
                status.as_u16(),
                error_body(response).await
            ));
        }
        let bytes = response
            .bytes()
            .await
            .with_context(|| format!("reading response from {path_and_query}"))?;
        Ok(bytes.to_vec())
    }
}

async fn error_body(response: reqwest::Response) -> String {
    match response.text().await {
        Ok(text) => {
            let trimmed = text.trim();
            if trimmed.is_empty() {
                String::from("(empty response)")
            } else {
                trimmed.chars().take(300).collect()
            }
        }
        Err(_) => String::from("(unreadable response)"),
    }
}
