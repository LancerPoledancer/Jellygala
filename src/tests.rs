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
                requests_thread.lock().unwrap().push(request);

                let reason = match status {
                    200 => "OK",
                    204 => "No Content",
                    401 => "Unauthorized",
                    403 => "Forbidden",
                    404 => "Not Found",
                    _ => "Error",
                };
                let head = format!(
                    "HTTP/1.1 {status} {reason}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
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
            match request.query("IncludeItemTypes").as_deref() {
                Some("MusicAlbum") => (
                    200,
                    JSON,
                    br#"{"Items":[{"Id":"album-1","Name":"Test Album","ProductionYear":2024}],"TotalRecordCount":1}"#
                        .to_vec(),
                ),
                Some("Audio") => (
                    200,
                    JSON,
                    br#"{"Items":[{"Id":"track-1","Name":"First Song","IndexNumber":1,"RunTimeTicks":1230000000,"Album":"Test Album"},{"Id":"track-2","Name":"Second Song","IndexNumber":2,"RunTimeTicks":1230000000,"Album":"Test Album"}],"TotalRecordCount":2}"#
                        .to_vec(),
                ),
                _ => (200, JSON, br#"{"Items":[]}"#.to_vec()),
            }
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
        _ if {
            let lower = path.to_ascii_lowercase();
            lower.starts_with("/audio/") && lower.ends_with("/stream")
        } =>
        {
            if !has_token_auth(request, TEST_TOKEN) {
                return (401, "audio/wav", Vec::new());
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
    let result = gtk::gdk::Texture::from_bytes(&bytes);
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

    let artists = block_on(api::get_artists(&client)).expect("artists");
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
    let error = block_on(api::get_artists(&stale)).unwrap_err();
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
    assert_eq!(defaults.skin, "deco");
    assert_eq!(defaults.theme, config::ThemeMode::System);
    assert!((defaults.volume - 1.0).abs() < f64::EPSILON);

    let settings = config::Settings {
        skin: "glass".to_string(),
        theme: config::ThemeMode::Dark,
        volume: 0.37,
    };
    config::save_settings(&settings).expect("save settings");
    let loaded = config::load_settings();
    assert_eq!(loaded.skin, "glass");
    assert_eq!(loaded.theme, config::ThemeMode::Dark);
    assert!((loaded.volume - 0.37).abs() < 1e-9);

    // Out-of-range values are clamped rather than trusted.
    config::save_settings(&config::Settings {
        skin: "  ".to_string(),
        theme: config::ThemeMode::Light,
        volume: 4.0,
    })
    .expect("save settings");
    let loaded = config::load_settings();
    assert_eq!(loaded.skin, "deco");
    assert!((loaded.volume - 1.0).abs() < f64::EPSILON);

    let settings_path = temp_dir.join("jellygala").join("settings.toml");
    std::fs::write(&settings_path, "not toml at all").expect("corrupt settings");
    let loaded = config::load_settings();
    assert_eq!(loaded.skin, "deco");
    assert_eq!(loaded.theme, config::ThemeMode::System);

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
        },
        api::Track {
            id: "track-2".to_string(),
            name: "Second Song".to_string(),
            index_number: Some(2),
            run_time_ticks: Some(1_500_000_000),
            album: Some("Test Album".to_string()),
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
        },
        api::Track {
            id: "track-2".to_string(),
            name: "Second Song".to_string(),
            index_number: Some(2),
            run_time_ticks: Some(1_500_000_000),
            album: Some("Test Album".to_string()),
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
