use std::cell::Cell;
use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::unix::fs::PermissionsExt;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use crate::config::{self, Session};
use crate::jellyfin::api;
use crate::jellyfin::auth;
use crate::jellyfin::client::{Client, Unauthorized};
use crate::playback_controller::{AlbumContext, PlaybackController};
use crate::player::Player;

const TEST_TOKEN: &str = "tok";

/// GStreamer bus watches and GLib timeouts both live on the global default
/// main context, and bus watch closures are thread-bound. Tests that create a
/// player therefore have to run one at a time, or one test's loop could
/// dispatch another test's watch from the wrong thread.
static AUDIO_TEST_LOCK: Mutex<()> = Mutex::new(());

fn audio_test_guard() -> std::sync::MutexGuard<'static, ()> {
    AUDIO_TEST_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

// 1x1 red PNG.
const PNG_1X1: &[u8] = &[
    0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1f, 0x15, 0xc4,
    0x89, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9c, 0x63, 0xf8, 0xcf, 0xc0, 0xf0,
    0x1f, 0x00, 0x05, 0x00, 0x01, 0xff, 0x89, 0x99, 0x3d, 0x1d, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45,
    0x4e, 0x44, 0xae, 0x42, 0x60, 0x82,
];

#[derive(Debug, Clone)]
struct Request {
    method: String,
    target: String,
    headers: HashMap<String, String>,
    body: Vec<u8>,
}

impl Request {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .get(&name.to_ascii_lowercase())
            .map(String::as_str)
    }

    fn path(&self) -> &str {
        self.target
            .split('?')
            .next()
            .unwrap_or(self.target.as_str())
    }

    fn query(&self, key: &str) -> Option<String> {
        let (_, query) = self.target.split_once('?')?;
        for pair in query.split('&') {
            let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
            if k.eq_ignore_ascii_case(key) {
                return Some(percent_decode(v));
            }
        }
        None
    }
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'%' if i + 2 < bytes.len() => {
                if let Ok(byte) = u8::from_str_radix(&input[i + 1..i + 3], 16) {
                    out.push(byte);
                    i += 3;
                } else {
                    out.push(b'%');
                    i += 1;
                }
            }
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            byte => {
                out.push(byte);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[derive(Clone)]
struct MockServer {
    port: u16,
    requests: Arc<Mutex<Vec<Request>>>,
}

impl MockServer {
    fn start(
        handler: impl Fn(&Request) -> (u16, &'static str, Vec<u8>) + Send + Sync + 'static,
    ) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock server");
        let port = listener.local_addr().unwrap().port();
        let requests: Arc<Mutex<Vec<Request>>> = Arc::new(Mutex::new(Vec::new()));
        let requests_thread = requests.clone();
        let handler = Arc::new(handler);

        thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { break };
                let Some(request) = read_request(&mut stream) else {
                    continue;
                };
                let (status, content_type, body) = handler(&request);
                // Emulate a real media server: honour byte ranges so a
                // seeking source can reopen the stream mid-file.
                let range = request
                    .header("range")
                    .and_then(parse_byte_range)
                    .filter(|_| status == 200);
                let (status, body, content_range) = match range {
                    Some((start, end)) if start < body.len() => {
                        let end = end.unwrap_or(body.len() - 1).min(body.len() - 1);
                        let total = body.len();
                        (
                            206,
                            body[start..=end].to_vec(),
                            Some(format!("bytes {start}-{end}/{total}")),
                        )
                    }
                    _ => (status, body, None),
                };
                requests_thread.lock().unwrap().push(request);

                let reason = match status {
                    200 => "OK",
                    204 => "No Content",
                    206 => "Partial Content",
                    401 => "Unauthorized",
                    403 => "Forbidden",
                    404 => "Not Found",
                    _ => "Error",
                };
                let extra = match &content_range {
                    Some(range) => format!("Content-Range: {range}\r\nAccept-Ranges: bytes\r\n"),
                    None => String::new(),
                };
                let head = format!(
                    "HTTP/1.1 {status} {reason}\r\nContent-Type: {content_type}\r\n{extra}Content-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(head.as_bytes());
                let _ = stream.write_all(&body);
                let _ = stream.flush();
                let _ = stream.shutdown(std::net::Shutdown::Both);
            }
        });

        Self { port, requests }
    }

    fn base_url(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }

    fn requests(&self) -> Vec<Request> {
        self.requests.lock().unwrap().clone()
    }
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

/// Parses a `Range: bytes=start-end` header. `end` is `None` for an
/// open-ended range.
fn parse_byte_range(value: &str) -> Option<(usize, Option<usize>)> {
    let spec = value.trim().strip_prefix("bytes=")?;
    let (start, end) = spec.split_once('-')?;
    let start: usize = start.trim().parse().ok()?;
    let end = end.trim();
    let end = if end.is_empty() {
        None
    } else {
        Some(end.parse().ok()?)
    };
    Some((start, end))
}

fn read_request(stream: &mut TcpStream) -> Option<Request> {
    stream.set_read_timeout(Some(Duration::from_secs(5))).ok()?;
    let mut buffer = Vec::new();
    let mut chunk = [0u8; 4096];
    let header_end = loop {
        if let Some(position) = find_subslice(&buffer, b"\r\n\r\n") {
            break position;
        }
        let read = stream.read(&mut chunk).ok()?;
        if read == 0 {
            return None;
        }
        buffer.extend_from_slice(&chunk[..read]);
    };

    let head = String::from_utf8_lossy(&buffer[..header_end]).into_owned();
    let mut lines = head.split("\r\n");
    let mut request_line = lines.next()?.split_whitespace();
    let method = request_line.next()?.to_string();
    let target = request_line.next()?.to_string();

    let mut headers = HashMap::new();
    for line in lines {
        if let Some((name, value)) = line.split_once(':') {
            headers.insert(name.trim().to_ascii_lowercase(), value.trim().to_string());
        }
    }

    let content_length = headers
        .get("content-length")
        .and_then(|value| value.parse::<usize>().ok())
        .unwrap_or(0);
    let mut body = buffer[(header_end + 4).min(buffer.len())..].to_vec();
    while body.len() < content_length {
        let read = stream.read(&mut chunk).ok()?;
        if read == 0 {
            break;
        }
        body.extend_from_slice(&chunk[..read]);
    }
    body.truncate(content_length);

    Some(Request {
        method,
        target,
        headers,
        body,
    })
}

fn make_wav(seconds: f32) -> Vec<u8> {
    let sample_rate = 44_100u32;
    let samples = (sample_rate as f32 * seconds) as u32;
    let data_len = samples * 2;
    let mut buffer = Vec::with_capacity(44 + data_len as usize);
    buffer.extend_from_slice(b"RIFF");
    buffer.extend_from_slice(&(36 + data_len).to_le_bytes());
    buffer.extend_from_slice(b"WAVE");
    buffer.extend_from_slice(b"fmt ");
    buffer.extend_from_slice(&16u32.to_le_bytes());
    buffer.extend_from_slice(&1u16.to_le_bytes()); // PCM
    buffer.extend_from_slice(&1u16.to_le_bytes()); // mono
    buffer.extend_from_slice(&sample_rate.to_le_bytes());
    buffer.extend_from_slice(&(sample_rate * 2).to_le_bytes());
    buffer.extend_from_slice(&2u16.to_le_bytes());
    buffer.extend_from_slice(&16u16.to_le_bytes());
    buffer.extend_from_slice(b"data");
    buffer.extend_from_slice(&data_len.to_le_bytes());
    for sample in 0..samples {
        let t = sample as f32 / sample_rate as f32;
        let value = ((t * 440.0 * 2.0 * std::f32::consts::PI).sin() * 8000.0) as i16;
        buffer.extend_from_slice(&value.to_le_bytes());
    }
    buffer
}

fn has_token_auth(request: &Request, token: &str) -> bool {
    request.header("x-emby-token").is_none()
        && request
            .header("authorization")
            .map(|value| value.contains(&format!("Token=\"{token}\"")))
            .unwrap_or(false)
}

fn mock_handler(request: &Request) -> (u16, &'static str, Vec<u8>) {
    const JSON: &str = "application/json";
    let path = request.path();

    match (request.method.as_str(), path) {
        ("POST", "/Users/AuthenticateByName") => {
            let body = String::from_utf8_lossy(&request.body);
            let authorized = request
                .header("authorization")
                .map(|value| value.starts_with("MediaBrowser Client=\"Jellygala\""))
                .unwrap_or(false);
            if authorized
                && body.contains("\"Username\":\"alice\"")
                && body.contains("\"Pw\":\"secret\"")
            {
                (
                    200,
                    JSON,
                    br#"{"AccessToken":"tok","ServerId":"srv-1","User":{"Id":"user-1","Name":"alice"}}"#
                        .to_vec(),
                )
            } else {
                (401, JSON, Vec::new())
            }
        }
        ("GET", "/Artists") => {
            if !has_token_auth(request, TEST_TOKEN) {
                return (401, JSON, Vec::new());
            }
            (
                200,
                JSON,
                br#"{"Items":[{"Id":"artist-1","Name":"The Testers"}],"TotalRecordCount":1}"#
                    .to_vec(),
            )
        }
        ("GET", "/Items") => {
            if !has_token_auth(request, TEST_TOKEN) {
                return (401, JSON, Vec::new());
            }
            const FAVORITE_ALBUM: &[u8] = br#"{"Items":[{"Id":"album-1","Name":"Test Album","ProductionYear":2024,"AlbumArtist":"The Testers","Artists":["The Testers"],"UserData":{"IsFavorite":true}}],"TotalRecordCount":1}"#;
            const TRACKS: &[u8] = br#"{"Items":[{"Id":"track-1","Name":"First Song","IndexNumber":1,"RunTimeTicks":1230000000,"Album":"Test Album","AlbumId":"album-1","AlbumArtist":"The Testers","Artists":["The Testers"],"Type":"Audio"},{"Id":"track-2","Name":"Second Song","IndexNumber":2,"RunTimeTicks":1230000000,"Album":"Test Album","AlbumId":"album-1","AlbumArtist":"The Testers","Artists":["The Testers"],"Type":"Audio"}],"TotalRecordCount":2}"#;
            const FAVORITE_TRACKS: &[u8] = br#"{"Items":[{"Id":"track-1","Name":"First Song","IndexNumber":1,"RunTimeTicks":1230000000,"Album":"Test Album","AlbumId":"album-1","AlbumArtist":"The Testers","Artists":["The Testers"],"Type":"Audio","UserData":{"IsFavorite":true}}],"TotalRecordCount":1}"#;
            const RECENT_TRACKS: &[u8] = br#"{"Items":[{"Id":"track-2","Name":"Second Song","IndexNumber":2,"RunTimeTicks":1230000000,"Album":"Test Album","AlbumId":"album-1","AlbumArtist":"The Testers","Artists":["The Testers"],"Type":"Audio","UserData":{"IsFavorite":false,"PlayCount":3,"LastPlayedDate":"2026-01-01T00:00:00Z"}}],"TotalRecordCount":1}"#;
            const PLAYLISTS: &[u8] = br#"{"Items":[{"Id":"playlist-1","Name":"Road Trip","ChildCount":2,"MediaType":"Audio"}],"TotalRecordCount":1}"#;

            let item_type = request.query("IncludeItemTypes").unwrap_or_default();
            let filters = request.query("Filters").unwrap_or_default();
            let sort_by = request.query("SortBy").unwrap_or_default();
            let search = request.query("SearchTerm");
            let body: Vec<u8> = if search.is_some() {
                match item_type.as_str() {
                    "MusicArtist" => {
                        br#"{"Items":[{"Id":"artist-1","Name":"The Testers"}]}"#.to_vec()
                    }
                    "MusicAlbum" => {
                        br#"{"Items":[{"Id":"album-1","Name":"Test Album","ProductionYear":2024,"AlbumArtist":"The Testers","Artists":["The Testers"],"UserData":{"IsFavorite":true}}]}"#.to_vec()
                    }
                    "Audio" => {
                        br#"{"Items":[{"Id":"track-1","Name":"First Song","IndexNumber":1,"RunTimeTicks":1230000000,"Album":"Test Album","AlbumId":"album-1","AlbumArtist":"The Testers","Artists":["The Testers"],"Type":"Audio"}]}"#.to_vec()
                    }
                    "Playlist" => PLAYLISTS.to_vec(),
                    _ => br#"{"Items":[]}"#.to_vec(),
                }
            } else if filters == "IsFavorite" && item_type == "MusicAlbum" {
                FAVORITE_ALBUM.to_vec()
            } else if filters == "IsFavorite" && item_type == "Audio" {
                FAVORITE_TRACKS.to_vec()
            } else if sort_by == "DatePlayed" && item_type == "Audio" {
                RECENT_TRACKS.to_vec()
            } else {
                match item_type.as_str() {
                    "MusicAlbum" => {
                        br#"{"Items":[{"Id":"album-1","Name":"Test Album","ProductionYear":2024,"AlbumArtist":"The Testers","Artists":["The Testers"]}],"TotalRecordCount":1}"#.to_vec()
                    }
                    "Audio" => TRACKS.to_vec(),
                    "Playlist" => PLAYLISTS.to_vec(),
                    _ => br#"{"Items":[]}"#.to_vec(),
                }
            };
            (200, JSON, body)
        }
        ("GET", "/Users/user-1/Items/album-1") => {
            if !has_token_auth(request, TEST_TOKEN) {
                return (401, JSON, Vec::new());
            }
            (
                200,
                JSON,
                br#"{"Id":"album-1","Name":"Test Album","ProductionYear":2024,"AlbumArtist":"The Testers","Artists":["The Testers"],"UserData":{"IsFavorite":true}}"#.to_vec(),
            )
        }
        ("GET", "/Playlists/playlist-1/Items") => {
            if !has_token_auth(request, TEST_TOKEN) {
                return (401, JSON, Vec::new());
            }
            (
                200,
                JSON,
                br#"{"Items":[{"Id":"track-1","Name":"First Song","IndexNumber":1,"RunTimeTicks":1230000000,"Album":"Test Album","AlbumId":"album-1","AlbumArtist":"The Testers","Artists":["The Testers"],"Type":"Audio"},{"Id":"folder-1","Name":"Interlude","Type":"Folder"}]}"#.to_vec(),
            )
        }
        ("GET", "/Items/album-1/Images/Primary") => {
            if !has_token_auth(request, TEST_TOKEN) {
                return (401, "image/png", Vec::new());
            }
            (200, "image/png", PNG_1X1.to_vec())
        }
        ("POST", "/Sessions/Playing")
        | ("POST", "/Sessions/Playing/Progress")
        | ("POST", "/Sessions/Playing/Stopped") => {
            if !has_token_auth(request, TEST_TOKEN) {
                return (401, JSON, Vec::new());
            }
            (204, JSON, Vec::new())
        }
        _ if (request.method == "POST" || request.method == "DELETE")
            && path.starts_with("/UserFavoriteItems/") =>
        {
            if !has_token_auth(request, TEST_TOKEN) {
                return (401, JSON, Vec::new());
            }
            (204, JSON, Vec::new())
        }
        _ if {
            let lower = path.to_ascii_lowercase();
            lower.starts_with("/audio/") && lower.ends_with("/stream")
        } =>
        {
            if !has_token_auth(request, TEST_TOKEN) {
                return (401, "audio/wav", Vec::new());
            }
            if path.contains("track-long") {
                return (200, "audio/wav", make_wav(8.0));
            }
            (200, "audio/wav", make_wav(1.5))
        }
        _ => (404, JSON, b"{}".to_vec()),
    }
}

fn block_on<F: std::future::Future>(future: F) -> F::Output {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(future)
}

#[test]
fn auth_login_success_and_failure() {
    let server = MockServer::start(mock_handler);
    let host = server.base_url().replace("http://", "");

    let session = block_on(auth::login(&host, "alice", "secret")).expect("login should succeed");
    assert_eq!(session.server_url, server.base_url());
    assert_eq!(session.access_token, TEST_TOKEN);
    assert_eq!(session.user_id, "user-1");
    assert_eq!(session.server_id, "srv-1");
    assert_eq!(session.username, "alice");

    let error = block_on(auth::login(&host, "alice", "wrong")).unwrap_err();
    assert_eq!(format!("{error:#}"), "Incorrect username or password.");

    let error = block_on(auth::login("http://", "alice", "secret")).unwrap_err();
    assert_eq!(format!("{error:#}"), "Enter a valid server URL.");
}

/// End-to-end login against a live Jellyfin server. Credentials are never
/// hardcoded: set `JELLYGALA_LIVE_SERVER` (defaults to
/// http://localhost:8096), `JELLYGALA_LIVE_USER` and
/// `JELLYGALA_LIVE_PASSWORD`, then run:
///
/// ```text
/// JELLYGALA_LIVE_USER=… JELLYGALA_LIVE_PASSWORD=… \
///   cargo test live_login -- --ignored
/// ```
#[test]
#[ignore = "requires a live Jellyfin server (JELLYGALA_LIVE_* env vars)"]
fn live_login_against_real_server() {
    let server = std::env::var("JELLYGALA_LIVE_SERVER")
        .unwrap_or_else(|_| "http://localhost:8096".to_string());
    let username = std::env::var("JELLYGALA_LIVE_USER").expect("set JELLYGALA_LIVE_USER");
    let password = std::env::var("JELLYGALA_LIVE_PASSWORD").expect("set JELLYGALA_LIVE_PASSWORD");

    let error = block_on(auth::login(&server, &username, "definitely-wrong-password"))
        .expect_err("a wrong password must be rejected");
    assert!(
        format!("{error:#}").contains("Incorrect username or password"),
        "unexpected error for wrong password: {error:#}"
    );

    let session = block_on(auth::login(&server, &username, &password))
        .expect("correct credentials should log in");
    assert!(
        !session.access_token.is_empty(),
        "session should carry a token"
    );
    assert!(
        !session.user_id.is_empty(),
        "session should carry a user id"
    );
    assert_eq!(session.username, username);
}

#[test]
fn album_art_bytes_decode_to_a_texture() {
    let bytes = glib::Bytes::from_owned(PNG_1X1.to_vec());
    let result = gtk4::gdk::Texture::from_bytes(&bytes);
    assert!(
        result.is_ok(),
        "album art response should decode as a GDK texture: {:?}",
        result.err()
    );
}

#[test]
fn browse_endpoints_and_token_auth() {
    let server = MockServer::start(mock_handler);
    let session = Session {
        server_url: server.base_url(),
        access_token: TEST_TOKEN.to_string(),
        user_id: "user-1".to_string(),
        server_id: "srv-1".to_string(),
        username: "alice".to_string(),
    };
    let client = Client::from_session(&session).unwrap();

    let artists = block_on(api::get_artists(&client, &api::Sort::default())).expect("artists");
    assert_eq!(artists.len(), 1);
    assert_eq!(artists[0].id, "artist-1");
    assert_eq!(artists[0].name, "The Testers");

    let albums = block_on(api::get_albums_for_artist(&client, "artist-1")).expect("albums");
    assert_eq!(albums.len(), 1);
    assert_eq!(albums[0].id, "album-1");
    assert_eq!(albums[0].name, "Test Album");
    assert_eq!(albums[0].production_year, Some(2024));

    let tracks = block_on(api::get_tracks(&client, "album-1")).expect("tracks");
    assert_eq!(tracks.len(), 2);
    assert_eq!(tracks[0].id, "track-1");
    assert_eq!(tracks[0].name, "First Song");
    assert_eq!(tracks[0].index_number, Some(1));
    assert_eq!(tracks[0].album.as_deref(), Some("Test Album"));
    assert_eq!(tracks[0].duration_secs(), Some(123));
    assert_eq!(tracks[1].id, "track-2");
    assert_eq!(tracks[1].name, "Second Song");

    let image = block_on(client.get_bytes("/Items/album-1/Images/Primary")).expect("image");
    assert_eq!(image, PNG_1X1);

    // A stale token surfaces as Unauthorized so the UI can return to login.
    let stale = Client::new(&server.base_url(), Some("stale"), Some("user-1")).unwrap();
    let error = block_on(api::get_artists(&stale, &api::Sort::default())).unwrap_err();
    assert!(error.downcast_ref::<Unauthorized>().is_some());

    let requests = server.requests();
    let artists_request = requests
        .iter()
        .find(|request| request.path() == "/Artists")
        .expect("artists request");
    assert_eq!(artists_request.header("x-emby-token"), None);
    let authorization = artists_request
        .header("authorization")
        .expect("browse requests should send an authorization header");
    assert!(
        authorization.starts_with("MediaBrowser Client=\"Jellygala\""),
        "browse requests should identify the client: {authorization}"
    );
    assert!(
        authorization.contains("DeviceId=\"") && authorization.contains("Version=\""),
        "authorization header should carry the device identity: {authorization}"
    );
    assert!(
        authorization.contains(&format!("Token=\"{TEST_TOKEN}\"")),
        "authorization header should carry the access token: {authorization}"
    );
    assert_eq!(artists_request.query("UserId").as_deref(), Some("user-1"));

    let albums_request = requests
        .iter()
        .find(|request| request.query("IncludeItemTypes").as_deref() == Some("MusicAlbum"))
        .expect("albums request");
    assert_eq!(
        albums_request.query("ArtistIds").as_deref(),
        Some("artist-1")
    );
    assert_eq!(albums_request.query("Recursive").as_deref(), Some("true"));

    let tracks_request = requests
        .iter()
        .find(|request| request.query("IncludeItemTypes").as_deref() == Some("Audio"))
        .expect("tracks request");
    assert_eq!(tracks_request.query("ParentId").as_deref(), Some("album-1"));
    assert_eq!(
        tracks_request.query("SortBy").as_deref(),
        Some("IndexNumber,SortName")
    );
}

#[test]
fn favorites_recent_search_playlists_and_toggles() {
    let server = MockServer::start(mock_handler);
    let session = Session {
        server_url: server.base_url(),
        access_token: TEST_TOKEN.to_string(),
        user_id: "user-1".to_string(),
        server_id: "srv-1".to_string(),
        username: "alice".to_string(),
    };
    let client = Client::from_session(&session).unwrap();

    let albums = block_on(api::get_favorite_albums(&client, &api::Sort::default()))
        .expect("favorite albums");
    assert_eq!(albums.len(), 1);
    assert_eq!(albums[0].id, "album-1");
    assert_eq!(albums[0].artist_name(), "The Testers");
    assert!(albums[0].is_favorite());

    let album = block_on(api::get_album(&client, "album-1")).expect("album detail");
    assert_eq!(album.name, "Test Album");
    assert!(album.is_favorite());
    assert_eq!(album.artist_name(), "The Testers");

    let tracks = block_on(api::get_favorite_tracks(&client, &api::Sort::default()))
        .expect("favorite tracks");
    assert_eq!(tracks.len(), 1);
    assert_eq!(tracks[0].id, "track-1");
    assert!(tracks[0].is_favorite());
    assert_eq!(tracks[0].album_id.as_deref(), Some("album-1"));
    assert_eq!(tracks[0].artist_name(), "The Testers");
    assert_eq!(tracks[0].album_name(), "Test Album");

    let recent = block_on(api::get_recently_played_tracks(&client, 25)).expect("recent tracks");
    assert_eq!(recent.len(), 1);
    assert_eq!(recent[0].id, "track-2");

    let playlists = block_on(api::get_playlists(&client)).expect("playlists");
    assert_eq!(playlists.len(), 1);
    assert_eq!(playlists[0].id, "playlist-1");
    assert_eq!(playlists[0].name, "Road Trip");
    assert_eq!(playlists[0].child_count, Some(2));

    let items = block_on(api::get_playlist_items(&client, "playlist-1")).expect("playlist items");
    assert_eq!(items.len(), 1, "non-audio playlist entries are ignored");
    assert_eq!(items[0].id, "track-1");

    let results = block_on(api::search(&client, "test")).expect("search");
    assert_eq!(results.artists.len(), 1);
    assert_eq!(results.albums.len(), 1);
    assert_eq!(results.tracks.len(), 1);
    assert_eq!(results.playlists.len(), 1);
    assert_eq!(results.tracks[0].album_id.as_deref(), Some("album-1"));

    block_on(api::set_favorite(&client, "track-1", true)).expect("favorite");
    block_on(api::set_favorite(&client, "track-1", false)).expect("unfavorite");

    let requests = server.requests();

    let favorite_albums_request = requests
        .iter()
        .find(|request| {
            request.path() == "/Items"
                && request.query("IncludeItemTypes").as_deref() == Some("MusicAlbum")
                && request.query("Filters").as_deref() == Some("IsFavorite")
        })
        .expect("favorite albums request");
    assert_eq!(
        favorite_albums_request.query("Recursive").as_deref(),
        Some("true")
    );
    assert_eq!(
        favorite_albums_request.query("UserId").as_deref(),
        Some("user-1")
    );

    let recent_request = requests
        .iter()
        .find(|request| {
            request.path() == "/Items" && request.query("SortBy").as_deref() == Some("DatePlayed")
        })
        .expect("recent tracks request");
    assert_eq!(recent_request.query("Filters").as_deref(), Some("IsPlayed"));
    assert_eq!(
        recent_request.query("SortOrder").as_deref(),
        Some("Descending")
    );
    assert_eq!(recent_request.query("Limit").as_deref(), Some("25"));

    let playlist_request = requests
        .iter()
        .find(|request| {
            request.path() == "/Items"
                && request.query("IncludeItemTypes").as_deref() == Some("Playlist")
                && request.query("SearchTerm").is_none()
        })
        .expect("playlists request");
    assert_eq!(playlist_request.query("Recursive").as_deref(), Some("true"));

    for item_type in ["MusicArtist", "MusicAlbum", "Audio", "Playlist"] {
        let search_request = requests
            .iter()
            .find(|request| {
                request.path() == "/Items"
                    && request.query("SearchTerm").as_deref() == Some("test")
                    && request.query("IncludeItemTypes").as_deref() == Some(item_type)
            })
            .unwrap_or_else(|| panic!("search request for {item_type}"));
        assert!(has_token_auth(search_request, TEST_TOKEN));
    }

    let favorite_post = requests
        .iter()
        .find(|request| request.method == "POST" && request.path() == "/UserFavoriteItems/track-1")
        .expect("favorite POST");
    assert_eq!(favorite_post.query("UserId").as_deref(), Some("user-1"));
    assert!(has_token_auth(favorite_post, TEST_TOKEN));

    let favorite_delete = requests
        .iter()
        .find(|request| {
            request.method == "DELETE" && request.path() == "/UserFavoriteItems/track-1"
        })
        .expect("unfavorite DELETE");
    assert_eq!(favorite_delete.query("UserId").as_deref(), Some("user-1"));
    assert!(has_token_auth(favorite_delete, TEST_TOKEN));
}

#[test]
fn session_file_is_private_and_round_trips() {
    let temp_dir = std::env::temp_dir().join(format!("jellygala-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&temp_dir);
    std::env::set_var("XDG_CONFIG_HOME", &temp_dir);

    let session = Session {
        server_url: "http://example.test:8096".to_string(),
        access_token: "secret-token".to_string(),
        user_id: "user-1".to_string(),
        server_id: "srv-1".to_string(),
        username: "alice".to_string(),
    };
    config::save_session(&session).expect("save session");

    let path = temp_dir.join("jellygala").join("session.toml");
    let metadata = std::fs::metadata(&path).expect("session file exists");
    assert_eq!(metadata.permissions().mode() & 0o777, 0o600);

    let loaded = config::load_session().expect("load session");
    assert_eq!(loaded.server_url, session.server_url);
    assert_eq!(loaded.access_token, session.access_token);
    assert_eq!(loaded.user_id, session.user_id);
    assert_eq!(loaded.username, session.username);

    config::clear_session();
    assert!(config::load_session().is_none());

    // Settings live in the same config dir, so round-trip them here too.
    let defaults = config::load_settings();
    assert_eq!(defaults.skin, "gala-dark");
    assert!((defaults.volume - 1.0).abs() < f64::EPSILON);

    let settings = config::Settings {
        skin: "aurora".to_string(),
        volume: 0.37,
        cache_limit_mb: 512,
        ..config::Settings::default()
    };
    config::save_settings(&settings).expect("save settings");
    let loaded = config::load_settings();
    assert_eq!(loaded.skin, "aurora");
    assert!((loaded.volume - 0.37).abs() < 1e-9);
    assert_eq!(loaded.cache_limit_mb, 512);

    // Out-of-range values are clamped rather than trusted.
    config::save_settings(&config::Settings {
        skin: "  ".to_string(),
        volume: 4.0,
        cache_limit_mb: 1,
        ..config::Settings::default()
    })
    .expect("save settings");
    let loaded = config::load_settings();
    assert_eq!(loaded.skin, "gala-dark");
    assert!((loaded.volume - 1.0).abs() < f64::EPSILON);
    assert_eq!(
        loaded.cache_limit_mb,
        config::MIN_CACHE_LIMIT_MB,
        "a tiny cache budget is raised to the minimum"
    );

    let settings_path = temp_dir.join("jellygala").join("settings.toml");
    std::fs::write(&settings_path, "not toml at all").expect("corrupt settings");
    let loaded = config::load_settings();
    assert_eq!(loaded.skin, "gala-dark");

    let _ = std::fs::remove_dir_all(&temp_dir);
}

#[test]
fn player_streams_with_auth_header_and_controls() {
    let _audio = audio_test_guard();
    let _ = gstreamer::init();
    let server = MockServer::start(mock_handler);
    let player = Player::new().expect("create player");

    let test_client = Client::new(&server.base_url(), Some(TEST_TOKEN), Some("user-1")).unwrap();
    let uri = test_client.stream_url("track-1");
    player
        .play(&uri, test_client.authorization_header())
        .expect("start playback");

    let deadline = Instant::now() + Duration::from_secs(10);
    let mut saw_header = false;
    let mut ready = false;
    while Instant::now() < deadline {
        let requests = server.requests();
        if requests.iter().any(|request| {
            request.path() == "/audio/track-1/stream"
                && request.query("static").as_deref() == Some("true")
                && has_token_auth(request, TEST_TOKEN)
        }) {
            saw_header = true;
        }
        if player.position_secs().is_some() && player.duration_secs().is_some() {
            ready = true;
            break;
        }
        thread::sleep(Duration::from_millis(100));
    }

    assert!(
        saw_header,
        "stream request should carry the Authorization header with the token"
    );
    assert!(
        ready,
        "playback should report position and duration (position={:?}, duration={:?})",
        player.position_secs(),
        player.duration_secs()
    );
    assert!(player.is_playing());

    player.pause();
    assert!(!player.is_playing());
    player.resume();
    assert!(player.is_playing(), "resume should restart a paused track");

    // Audio sinks quantise the volume property, so compare loosely.
    player.set_volume(0.42);
    assert!(
        (player.volume() - 0.42).abs() < 0.01,
        "volume should round-trip: got {}",
        player.volume()
    );
    player.set_volume(2.0);
    assert!(
        (player.volume() - 1.0).abs() < 0.01,
        "volume is clamped to 1.0: got {}",
        player.volume()
    );

    player.seek(0);
    player.stop();
    assert!(!player.is_playing());
    assert!(!player.has_track());
}

/// Spins the shared main context for a while so GLib callbacks and GStreamer
/// bus watches can run.
fn run_main_loop_for(millis: u64) {
    let main_loop = glib::MainLoop::new(None, false);
    let quit = main_loop.clone();
    glib::timeout_add_local_once(Duration::from_millis(millis), move || quit.quit());
    main_loop.run();
}

#[test]
fn controller_caches_a_track_and_replays_it_from_disk() {
    let _audio = audio_test_guard();
    let _ = gstreamer::init();
    let server = MockServer::start(mock_handler);
    let session = Session {
        server_url: server.base_url(),
        access_token: TEST_TOKEN.to_string(),
        user_id: "user-1".to_string(),
        server_id: "srv-1".to_string(),
        username: "alice".to_string(),
    };
    let tracks = vec![api::Track {
        id: "track-1".to_string(),
        name: "First Song".to_string(),
        index_number: Some(1),
        run_time_ticks: Some(1_500_000_000),
        album: Some("Test Album".to_string()),
        album_id: Some("album-1".to_string()),
        album_artist: Some("The Testers".to_string()),
        artists: vec!["The Testers".to_string()],
        user_data: api::UserData::default(),
        item_type: Some("Audio".to_string()),
        playlist_item_id: None,
    }];
    let album = AlbumContext {
        album_id: "album-1".to_string(),
        album_name: "Test Album".to_string(),
        artist_name: "The Testers".to_string(),
    };

    let cache_root =
        std::env::temp_dir().join(format!("jellygala-controller-cache-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&cache_root);
    let cache = crate::audio_cache::AudioCache::with_root(cache_root.clone(), 10_000_000);
    let cached_path = cache.path_for("track-1");

    let client = Client::from_session(&session).unwrap();
    let player = Rc::new(Player::new().expect("create player"));
    let controller = Rc::new(PlaybackController::with_cache(player, client, cache));
    controller.install();
    controller.play_album(&album, &tracks, 0);

    let deadline = Instant::now() + Duration::from_secs(10);
    while !cached_path.is_file() && Instant::now() < deadline {
        run_main_loop_for(50);
    }
    assert!(cached_path.is_file(), "the track should be cached");

    let stream_requests = |server: &MockServer| {
        server
            .requests()
            .iter()
            .filter(|request| request.path() == "/audio/track-1/stream")
            .count()
    };
    controller.stop();
    let before = stream_requests(&server);

    controller.play_album(&album, &tracks, 0);
    run_main_loop_for(400);
    assert!(controller.has_track(), "the cached track should play");
    assert_eq!(
        stream_requests(&server),
        before,
        "replaying a cached track must not hit the stream endpoint"
    );
    controller.stop();

    let _ = std::fs::remove_dir_all(&cache_root);
}

#[test]
fn controller_advances_to_the_next_track_on_eos() {
    let _audio = audio_test_guard();
    let _ = gstreamer::init();
    let server = MockServer::start(mock_handler);
    let session = Session {
        server_url: server.base_url(),
        access_token: TEST_TOKEN.to_string(),
        user_id: "user-1".to_string(),
        server_id: "srv-1".to_string(),
        username: "alice".to_string(),
    };
    let tracks = vec![
        api::Track {
            id: "track-1".to_string(),
            name: "First Song".to_string(),
            index_number: Some(1),
            run_time_ticks: Some(1_500_000_000),
            album: Some("Test Album".to_string()),
            album_id: Some("album-1".to_string()),
            album_artist: Some("The Testers".to_string()),
            artists: vec!["The Testers".to_string()],
            user_data: api::UserData::default(),
            item_type: Some("Audio".to_string()),
            playlist_item_id: None,
        },
        api::Track {
            id: "track-2".to_string(),
            name: "Second Song".to_string(),
            index_number: Some(2),
            run_time_ticks: Some(1_500_000_000),
            album: Some("Test Album".to_string()),
            album_id: Some("album-1".to_string()),
            album_artist: Some("The Testers".to_string()),
            artists: vec!["The Testers".to_string()],
            user_data: api::UserData::default(),
            item_type: Some("Audio".to_string()),
            playlist_item_id: None,
        },
    ];
    let album = AlbumContext {
        album_id: "album-1".to_string(),
        album_name: "Test Album".to_string(),
        artist_name: "The Testers".to_string(),
    };

    let client = Client::from_session(&session).unwrap();
    let player = Rc::new(Player::new().expect("create player"));
    let controller = Rc::new(PlaybackController::new(player, client));
    controller.install();
    controller.play_album(&album, &tracks, 0);
    assert_eq!(controller.snapshot().current, Some(0));

    let main_loop = glib::MainLoop::new(None, false);
    let loop_for_timeout = main_loop.clone();
    let controller_for_timeout = controller.clone();
    let advanced = Rc::new(Cell::new(false));
    let advanced_for_timeout = advanced.clone();
    let started = Instant::now();
    glib::timeout_add_local(Duration::from_millis(100), move || {
        if controller_for_timeout.snapshot().current == Some(1) {
            advanced_for_timeout.set(true);
            loop_for_timeout.quit();
            return glib::ControlFlow::Break;
        }
        if started.elapsed() > Duration::from_secs(10) {
            loop_for_timeout.quit();
            return glib::ControlFlow::Break;
        }
        glib::ControlFlow::Continue
    });

    main_loop.run();
    controller.stop();

    assert!(
        advanced.get(),
        "reaching end-of-stream should advance the queue to track 2"
    );
}

#[test]
fn mixed_track_queue_keeps_per_track_album_context() {
    let _audio = audio_test_guard();
    let _ = gstreamer::init();
    let server = MockServer::start(mock_handler);
    let session = Session {
        server_url: server.base_url(),
        access_token: TEST_TOKEN.to_string(),
        user_id: "user-1".to_string(),
        server_id: "srv-1".to_string(),
        username: "alice".to_string(),
    };
    let tracks = vec![
        api::Track {
            id: "track-1".to_string(),
            name: "First Song".to_string(),
            index_number: Some(1),
            run_time_ticks: Some(1_500_000_000),
            album: Some("Album A".to_string()),
            album_id: Some("album-a".to_string()),
            album_artist: Some("Artist A".to_string()),
            artists: vec!["Artist A".to_string()],
            user_data: api::UserData::default(),
            item_type: Some("Audio".to_string()),
            playlist_item_id: None,
        },
        api::Track {
            id: "track-2".to_string(),
            name: "Second Song".to_string(),
            index_number: Some(2),
            run_time_ticks: Some(1_500_000_000),
            album: Some("Album B".to_string()),
            album_id: Some("album-b".to_string()),
            album_artist: Some("Artist B".to_string()),
            artists: vec!["Artist B".to_string()],
            user_data: api::UserData::default(),
            item_type: Some("Audio".to_string()),
            playlist_item_id: None,
        },
    ];
    let client = Client::from_session(&session).unwrap();
    let player = Rc::new(Player::new().expect("create player"));
    let controller = Rc::new(PlaybackController::new(player, client));
    controller.install();

    controller.play_tracks(&tracks, 1);
    let snapshot = controller.snapshot();
    assert_eq!(snapshot.current, Some(1));
    assert_eq!(snapshot.items.len(), 2);
    assert_eq!(snapshot.items[0].track.album_id.as_deref(), Some("album-a"));
    assert_eq!(snapshot.items[0].track.artist, "Artist A");
    assert_eq!(snapshot.items[0].track.album, "Album A");
    assert_eq!(snapshot.items[1].track.album_id.as_deref(), Some("album-b"));
    assert_eq!(snapshot.items[1].track.artist, "Artist B");
    assert_eq!(snapshot.items[1].track.album, "Album B");

    controller.add_tracks_to_queue(std::slice::from_ref(&tracks[0]));
    assert_eq!(controller.snapshot().items.len(), 3);
    assert_eq!(
        controller.snapshot().items[2].track.album_id.as_deref(),
        Some("album-a")
    );

    controller.play_next_track(&tracks[1]);
    assert_eq!(controller.snapshot().items.len(), 4);
    controller.stop();
}

#[test]
fn controller_reports_playback_and_scrobbles_completed_tracks() {
    let _audio = audio_test_guard();
    let _ = gstreamer::init();
    let server = MockServer::start(mock_handler);
    let session = Session {
        server_url: server.base_url(),
        access_token: TEST_TOKEN.to_string(),
        user_id: "user-1".to_string(),
        server_id: "srv-1".to_string(),
        username: "alice".to_string(),
    };
    let tracks = vec![
        api::Track {
            id: "track-1".to_string(),
            name: "First Song".to_string(),
            index_number: Some(1),
            run_time_ticks: Some(1_500_000_000),
            album: Some("Test Album".to_string()),
            album_id: Some("album-1".to_string()),
            album_artist: Some("The Testers".to_string()),
            artists: vec!["The Testers".to_string()],
            user_data: api::UserData::default(),
            item_type: Some("Audio".to_string()),
            playlist_item_id: None,
        },
        api::Track {
            id: "track-2".to_string(),
            name: "Second Song".to_string(),
            index_number: Some(2),
            run_time_ticks: Some(1_500_000_000),
            album: Some("Test Album".to_string()),
            album_id: Some("album-1".to_string()),
            album_artist: Some("The Testers".to_string()),
            artists: vec!["The Testers".to_string()],
            user_data: api::UserData::default(),
            item_type: Some("Audio".to_string()),
            playlist_item_id: None,
        },
    ];
    let album = AlbumContext {
        album_id: "album-1".to_string(),
        album_name: "Test Album".to_string(),
        artist_name: "The Testers".to_string(),
    };

    let client = Client::from_session(&session).unwrap();
    let player = Rc::new(Player::new().expect("create player"));
    let controller = Rc::new(PlaybackController::new(player, client));
    controller.install();
    controller.play_album(&album, &tracks, 0);
    // Emit pause/unpause progress events without waiting for the first track
    // to finish.
    controller.toggle();
    controller.toggle();

    let main_loop = glib::MainLoop::new(None, false);
    let loop_for_timeout = main_loop.clone();
    let controller_for_timeout = controller.clone();
    let server_for_timeout = server.clone();
    let advanced = Rc::new(Cell::new(false));
    let advanced_for_timeout = advanced.clone();
    let started = Instant::now();
    glib::timeout_add_local(Duration::from_millis(100), move || {
        let requests = server_for_timeout.requests();
        let stopped_first = requests.iter().any(|request| {
            request.path() == "/Sessions/Playing/Stopped"
                && String::from_utf8_lossy(&request.body).contains("\"ItemId\":\"track-1\"")
        });
        let started_second = requests.iter().any(|request| {
            request.path() == "/Sessions/Playing"
                && String::from_utf8_lossy(&request.body).contains("\"ItemId\":\"track-2\"")
        });
        if stopped_first && started_second && controller_for_timeout.snapshot().current == Some(1) {
            advanced_for_timeout.set(true);
            loop_for_timeout.quit();
            return glib::ControlFlow::Break;
        }
        if started.elapsed() > Duration::from_secs(10) {
            loop_for_timeout.quit();
            return glib::ControlFlow::Break;
        }
        glib::ControlFlow::Continue
    });

    main_loop.run();
    assert!(
        advanced.get(),
        "EOS should report track 1 stopped and start track 2"
    );

    controller.stop();
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline {
        let stopped_second = server.requests().iter().any(|request| {
            request.path() == "/Sessions/Playing/Stopped"
                && String::from_utf8_lossy(&request.body).contains("\"ItemId\":\"track-2\"")
        });
        if stopped_second {
            break;
        }
        thread::sleep(Duration::from_millis(50));
    }

    let requests = server.requests();
    let started_first = requests
        .iter()
        .find(|request| {
            request.path() == "/Sessions/Playing"
                && String::from_utf8_lossy(&request.body).contains("\"ItemId\":\"track-1\"")
        })
        .expect("start report for track 1");
    assert_eq!(started_first.method, "POST");
    assert!(has_token_auth(started_first, TEST_TOKEN));
    let started_body = String::from_utf8_lossy(&started_first.body).into_owned();
    assert!(
        started_body.contains("\"PlayMethod\":\"DirectStream\"")
            && started_body.contains("\"PositionTicks\":0")
            && started_body.contains("\"CanSeek\":true"),
        "unexpected start report: {started_body}"
    );
    let session_id_1 = started_body
        .split("\"PlaySessionId\":\"")
        .nth(1)
        .and_then(|rest| rest.split('"').next())
        .expect("start report should carry a PlaySessionId")
        .to_string();

    let paused = requests.iter().any(|request| {
        request.path() == "/Sessions/Playing/Progress"
            && String::from_utf8_lossy(&request.body).contains("\"IsPaused\":true")
    });
    let resumed = requests.iter().any(|request| {
        request.path() == "/Sessions/Playing/Progress"
            && String::from_utf8_lossy(&request.body).contains("\"IsPaused\":false")
    });
    assert!(paused, "pausing should send a paused progress report");
    assert!(resumed, "resuming should send an unpaused progress report");

    let stopped_first = requests
        .iter()
        .find(|request| {
            request.path() == "/Sessions/Playing/Stopped"
                && String::from_utf8_lossy(&request.body).contains("\"ItemId\":\"track-1\"")
        })
        .expect("stop report for track 1");
    assert!(has_token_auth(stopped_first, TEST_TOKEN));
    let stopped_body = String::from_utf8_lossy(&stopped_first.body).into_owned();
    assert!(
        stopped_body.contains("\"PositionTicks\":1500000000")
            && stopped_body.contains("\"Failed\":false")
            && stopped_body.contains(&format!("\"PlaySessionId\":\"{session_id_1}\"")),
        "completed track should report its full duration for scrobbling: {stopped_body}"
    );

    let started_second = requests
        .iter()
        .find(|request| {
            request.path() == "/Sessions/Playing"
                && String::from_utf8_lossy(&request.body).contains("\"ItemId\":\"track-2\"")
        })
        .expect("start report for track 2");
    let started_second_body = String::from_utf8_lossy(&started_second.body);
    let session_id_2 = started_second_body
        .split("\"PlaySessionId\":\"")
        .nth(1)
        .and_then(|rest| rest.split('"').next())
        .expect("track 2 should have its own PlaySessionId");
    assert_ne!(session_id_1, session_id_2);

    let stopped_second = requests
        .iter()
        .find(|request| {
            request.path() == "/Sessions/Playing/Stopped"
                && String::from_utf8_lossy(&request.body).contains("\"ItemId\":\"track-2\"")
        })
        .expect("stopping playback should send a stop report for track 2");
    assert!(has_token_auth(stopped_second, TEST_TOKEN));
}

#[test]
fn volume_save_throttle_survives_a_fired_timeout() {
    let _audio = audio_test_guard();
    let slot: Rc<Cell<Option<glib::SourceId>>> = Rc::new(Cell::new(None));
    let hits = Rc::new(Cell::new(0usize));
    let loop_ = glib::MainLoop::new(None, false);

    // First save fires and completes.
    crate::ui::playback::schedule_volume_save(&slot, Duration::from_millis(20), {
        let hits = hits.clone();
        move || hits.set(hits.get() + 1)
    });
    let quit = loop_.clone();
    glib::timeout_add_local_once(Duration::from_millis(80), move || quit.quit());
    loop_.run();
    assert_eq!(hits.get(), 1);

    // A later save replaces the stale (fired) SourceId without panicking.
    // Two rapid calls in the same window debounce down to the last one.
    crate::ui::playback::schedule_volume_save(&slot, Duration::from_millis(30), {
        let hits = hits.clone();
        move || hits.set(hits.get() + 100)
    });
    crate::ui::playback::schedule_volume_save(&slot, Duration::from_millis(30), {
        let hits = hits.clone();
        move || hits.set(hits.get() + 1)
    });
    let quit = loop_.clone();
    glib::timeout_add_local_once(Duration::from_millis(100), move || quit.quit());
    loop_.run();
    assert_eq!(hits.get(), 2);
}

#[test]
fn speed_shortens_time_to_eos() {
    let _audio = audio_test_guard();
    let _ = gstreamer::init();
    let wav = std::env::temp_dir().join(format!("jellygala-eos-{}.wav", std::process::id()));
    std::fs::write(&wav, make_wav(8.0)).unwrap();
    let uri = format!("file://{}", wav.display());
    let player = Rc::new(Player::new().expect("create player"));
    let eos_at = Rc::new(Cell::new(None::<Instant>));
    {
        let eos_at = eos_at.clone();
        player.set_event_handler(move |event| {
            if matches!(event, crate::player::PlayerEvent::Eos) {
                eos_at.set(Some(Instant::now()));
            }
        });
    }
    player.play(&uri, "").expect("start playback");

    let main_loop = glib::MainLoop::new(None, false);
    let loop_for_timeout = main_loop.clone();
    let player_for_timeout = player.clone();
    let eos_for_timeout = eos_at.clone();
    let sped = Rc::new(Cell::new(false));
    let sped_for_timeout = sped.clone();
    let started = Instant::now();
    // A single source: every path must return Break so nothing keeps firing
    // in the shared default main context after this test.
    glib::timeout_add_local(Duration::from_millis(50), move || {
        if eos_for_timeout.get().is_some() || started.elapsed() > Duration::from_secs(12) {
            loop_for_timeout.quit();
            return glib::ControlFlow::Break;
        }
        let position = player_for_timeout.position_ticks().unwrap_or(0);
        if !sped_for_timeout.get() && position >= 10_000_000 {
            player_for_timeout.set_speed(2.0);
            player_for_timeout.sync_speed();
            sped_for_timeout.set(true);
        }
        glib::ControlFlow::Continue
    });

    main_loop.run();
    let elapsed = started.elapsed();
    player.stop();
    let _ = std::fs::remove_file(&wav);
    assert!(sped.get(), "speed should have been applied");
    assert!(
        elapsed < Duration::from_secs(6),
        "2x should finish the 8s file in about 4.5s, took {elapsed:?}"
    );
}

#[test]
fn seeking_moves_the_position() {
    let _audio = audio_test_guard();
    let _ = gstreamer::init();
    let wav = std::env::temp_dir().join(format!("jellygala-seek-{}.wav", std::process::id()));
    std::fs::write(&wav, make_wav(8.0)).unwrap();
    let uri = format!("file://{}", wav.display());
    let player = Rc::new(Player::new().expect("create player"));
    player.play(&uri, "").expect("start playback");

    let main_loop = glib::MainLoop::new(None, false);
    let loop_for_timeout = main_loop.clone();
    let player_for_timeout = player.clone();
    let sought = Rc::new(Cell::new(false));
    let sought_for_timeout = sought.clone();
    let started = Instant::now();
    glib::timeout_add_local(Duration::from_millis(50), move || {
        let position = player_for_timeout.position_ticks().unwrap_or(0);
        if !sought_for_timeout.get() && position >= 10_000_000 {
            sought_for_timeout.set(true);
            assert!(player_for_timeout.seek(5), "seek should be accepted");
        }
        if sought_for_timeout.get() && position >= 45_000_000 {
            loop_for_timeout.quit();
            return glib::ControlFlow::Break;
        }
        if started.elapsed() > Duration::from_secs(5) {
            loop_for_timeout.quit();
            return glib::ControlFlow::Break;
        }
        glib::ControlFlow::Continue
    });
    main_loop.run();
    let position = player.position_ticks().unwrap_or(0) / 10_000_000;
    player.stop();
    let _ = std::fs::remove_file(&wav);
    assert!(
        position >= 4,
        "seeking to 5s should move the position, got {position}s"
    );
}

#[test]
fn controller_speed_uses_the_cached_file() {
    let _audio = audio_test_guard();
    let _ = gstreamer::init();
    let server = MockServer::start(mock_handler);
    let session = Session {
        server_url: server.base_url(),
        access_token: TEST_TOKEN.to_string(),
        user_id: "user-1".to_string(),
        server_id: "srv-1".to_string(),
        username: "alice".to_string(),
    };
    let tracks = vec![api::Track {
        id: "track-long".to_string(),
        name: "Long Song".to_string(),
        index_number: Some(1),
        run_time_ticks: Some(8_000_000_000),
        album: Some("Test Album".to_string()),
        album_id: Some("album-1".to_string()),
        album_artist: Some("The Testers".to_string()),
        artists: vec!["The Testers".to_string()],
        user_data: api::UserData::default(),
        item_type: Some("Audio".to_string()),
        playlist_item_id: None,
    }];
    let album = AlbumContext {
        album_id: "album-1".to_string(),
        album_name: "Test Album".to_string(),
        artist_name: "The Testers".to_string(),
    };

    let cache_root =
        std::env::temp_dir().join(format!("jellygala-speed-cache-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&cache_root);
    let cache = crate::audio_cache::AudioCache::with_root(cache_root.clone(), 100_000_000);
    let cached_path = cache.path_for("track-long");

    let client = Client::from_session(&session).unwrap();
    let player = Rc::new(Player::new().expect("create player"));
    let controller = Rc::new(PlaybackController::with_cache(player, client, cache));
    controller.install();
    controller.play_album(&album, &tracks, 0);

    // Wait for the background download.
    let deadline = Instant::now() + Duration::from_secs(10);
    while !cached_path.is_file() && Instant::now() < deadline {
        run_main_loop_for(50);
    }
    assert!(cached_path.is_file(), "the track should be cached");

    let main_loop = glib::MainLoop::new(None, false);
    let loop_for_timeout = main_loop.clone();
    let controller_for_timeout = controller.clone();
    let changed_at = Rc::new(Cell::new(None::<Instant>));
    let sample = Rc::new(Cell::new(0u64));
    let changed_for_timeout = changed_at.clone();
    let sample_for_timeout = sample.clone();
    let started = Instant::now();
    glib::timeout_add_local(Duration::from_millis(25), move || {
        // Poll position like the transport bar does.
        let position = controller_for_timeout.position_ticks().unwrap_or(0);
        match changed_for_timeout.get() {
            None => {
                if position >= 10_000_000 {
                    controller_for_timeout.set_speed(1.5);
                    changed_for_timeout.set(Some(Instant::now()));
                }
            }
            Some(at) if at.elapsed() >= Duration::from_millis(500) => {
                if sample_for_timeout.get() == 0 {
                    sample_for_timeout.set(position);
                } else if at.elapsed() >= Duration::from_millis(1100) {
                    loop_for_timeout.quit();
                    return glib::ControlFlow::Break;
                }
            }
            Some(_) => {}
        }
        if started.elapsed() > Duration::from_secs(10) {
            loop_for_timeout.quit();
            return glib::ControlFlow::Break;
        }
        glib::ControlFlow::Continue
    });
    main_loop.run();
    let end = controller.position_ticks().unwrap_or(0);
    let began = sample.get();
    controller.stop();
    let _ = std::fs::remove_dir_all(&cache_root);

    assert!(changed_at.get().is_some(), "speed should have been set");
    assert!(began > 0, "position should be readable after the switch");
    assert!(
        end >= began + 7_500_000,
        "speed should apply on the cached file (was {began} ticks, now {end} ticks)"
    );
}

#[test]
fn seeking_over_http_moves_the_position() {
    let _audio = audio_test_guard();
    let _ = gstreamer::init();
    let server = MockServer::start(mock_handler);
    let player = Rc::new(Player::new().expect("create player"));
    let client = Client::new(&server.base_url(), Some(TEST_TOKEN), Some("user-1")).unwrap();
    player
        .play(
            &client.stream_url("track-long"),
            client.authorization_header(),
        )
        .expect("start playback");

    let main_loop = glib::MainLoop::new(None, false);
    let loop_for_timeout = main_loop.clone();
    let player_for_timeout = player.clone();
    let sought = Rc::new(Cell::new(false));
    let sought_for_timeout = sought.clone();
    let started = Instant::now();
    glib::timeout_add_local(Duration::from_millis(50), move || {
        let position = player_for_timeout.position_ticks().unwrap_or(0);
        if !sought_for_timeout.get() && position >= 10_000_000 {
            sought_for_timeout.set(true);
            assert!(player_for_timeout.seek(5), "seek should be accepted");
        }
        if sought_for_timeout.get() && position >= 45_000_000 {
            loop_for_timeout.quit();
            return glib::ControlFlow::Break;
        }
        if started.elapsed() > Duration::from_secs(5) {
            loop_for_timeout.quit();
            return glib::ControlFlow::Break;
        }
        glib::ControlFlow::Continue
    });
    main_loop.run();
    let position = player.position_ticks().unwrap_or(0) / 10_000_000;
    player.stop();
    assert!(
        position >= 4,
        "seeking to 5s over HTTP should move the position, got {position}s"
    );
}

/// Encodes a test tone as FLAC. Returns false when the encoder is unavailable.
///
/// FLAC matters for regression coverage: its parser is strict about seek
/// parameters in a way wavparse is not.
fn write_flac(path: &std::path::Path, seconds: u32) -> bool {
    use gstreamer as gst;
    use gstreamer::prelude::*;

    let buffers = seconds * 44_100 / 1024;
    let description = format!(
        "audiotestsrc num-buffers={buffers} ! audio/x-raw,rate=44100,channels=1 ! flacenc ! filesink location={}",
        path.display()
    );
    let Ok(element) = gst::parse::launch_full(&description, None, gst::ParseFlags::empty()) else {
        return false;
    };
    let Ok(pipeline) = element.downcast::<gst::Pipeline>() else {
        return false;
    };
    if pipeline.set_state(gst::State::Playing).is_err() {
        return false;
    }
    if let Some(bus) = pipeline.bus() {
        bus.timed_pop_filtered(
            gst::ClockTime::from_seconds(10),
            &[gst::MessageType::Eos, gst::MessageType::Error],
        );
    }
    let _ = pipeline.set_state(gst::State::Null);
    path.is_file()
}

#[test]
fn seeking_and_speeding_a_flac_track() {
    let _audio = audio_test_guard();
    let _ = gstreamer::init();
    let wav = std::env::temp_dir().join(format!("jellygala-flac-{}.flac", std::process::id()));
    let _ = std::fs::remove_file(&wav);
    if !write_flac(&wav, 12) {
        eprintln!("skipping: flacenc is unavailable");
        return;
    }
    let uri = format!("file://{}", wav.display());
    let player = Rc::new(Player::new().expect("create player"));
    player.play(&uri, "").expect("start playback");

    let main_loop = glib::MainLoop::new(None, false);
    let loop_for_timeout = main_loop.clone();
    let player_for_timeout = player.clone();
    // 0: waiting for playback, 1: seek issued, 2: speed set, 3: measuring.
    let phase = Rc::new(Cell::new(0u8));
    let began = Rc::new(Cell::new(0u64));
    let sped_at = Rc::new(Cell::new(None::<Instant>));
    let phase_for_timeout = phase.clone();
    let began_for_timeout = began.clone();
    let sped_for_timeout = sped_at.clone();
    let started = Instant::now();
    glib::timeout_add_local(Duration::from_millis(50), move || {
        player_for_timeout.sync_speed();
        let position = player_for_timeout.position_ticks().unwrap_or(0);
        match phase_for_timeout.get() {
            0 if position >= 10_000_000 => {
                assert!(player_for_timeout.seek(5), "FLAC seek should be accepted");
                phase_for_timeout.set(1);
            }
            1 if position >= 40_000_000 => {
                player_for_timeout.set_speed(2.0);
                sped_for_timeout.set(Some(Instant::now()));
                phase_for_timeout.set(2);
            }
            2 => {
                began_for_timeout.set(position);
                phase_for_timeout.set(3);
            }
            3 if sped_for_timeout.get().unwrap().elapsed() > Duration::from_millis(800) => {
                loop_for_timeout.quit();
                return glib::ControlFlow::Break;
            }
            _ => {}
        }
        if started.elapsed() > Duration::from_secs(10) {
            loop_for_timeout.quit();
            return glib::ControlFlow::Break;
        }
        glib::ControlFlow::Continue
    });
    main_loop.run();
    let end = player.position_ticks().unwrap_or(0);
    let began = began.get();
    player.stop();
    let _ = std::fs::remove_file(&wav);

    assert_eq!(
        phase.get(),
        3,
        "FLAC playback should reach the measuring phase"
    );
    assert!(
        end >= began + 7_500_000,
        "FLAC should play at 2x (was {began} ticks, now {end} ticks)"
    );
}
