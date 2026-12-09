#![cfg(feature = "web")]

use axum::{
    Router,
    extract::Request,
    http::{HeaderMap, StatusCode, header},
    response::IntoResponse,
    routing::get,
};
use moviebox_tui::{
    service::MovieBoxService,
    web::{self, WebState, proxy::Target, transcode::Options},
};
use std::sync::{Arc, Once};

static INIT: Once = Once::new();

/// Keeps favorites/history writes out of the real user data directory.
fn isolate() {
    INIT.call_once(|| {
        let dir = std::env::temp_dir().join(format!("moviebox-web-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        // SAFETY: set once before any test spawns work that reads it.
        unsafe {
            std::env::set_var("MOVIEBOX_DATA_DIR", &dir);
            std::env::set_var("MOVIEBOX_CONFIG_DIR", &dir);
            std::env::set_var("MOVIEBOX_CACHE_DIR", &dir);
        }
        let _ = rustls::crypto::ring::default_provider().install_default();
    });
}

const BODY: &[u8] = b"0123456789abcdefghijklmnopqrstuvwxyz";

async fn video(headers: HeaderMap) -> impl IntoResponse {
    if let Some(range) = headers.get(header::RANGE).and_then(|v| v.to_str().ok()) {
        let spec = range.trim_start_matches("bytes=");
        let (a, b) = spec.split_once('-').unwrap();
        let start: usize = a.parse().unwrap();
        let end: usize = b.parse().unwrap_or(BODY.len() - 1).min(BODY.len() - 1);
        return (
            StatusCode::PARTIAL_CONTENT,
            [
                (header::CONTENT_TYPE, "application/octet-stream".to_string()),
                (
                    header::CONTENT_RANGE,
                    format!("bytes {start}-{end}/{}", BODY.len()),
                ),
            ],
            BODY[start..=end].to_vec(),
        )
            .into_response();
    }
    (
        [(header::CONTENT_TYPE, "application/octet-stream")],
        BODY.to_vec(),
    )
        .into_response()
}

async fn guarded(req: Request) -> impl IntoResponse {
    let ok = req
        .headers()
        .get(header::REFERER)
        .and_then(|v| v.to_str().ok())
        == Some("https://host.example");
    if ok {
        (StatusCode::OK, "yes")
    } else {
        (StatusCode::FORBIDDEN, "no")
    }
}

async fn spawn_router(app: Router) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{addr}")
}

async fn upstream() -> String {
    spawn_router(
        Router::new()
            .route("/video.mp4", get(video))
            .route("/guarded.mp4", get(guarded))
            .route(
                "/sub.srt",
                get(|| async { "1\r\n00:00:01,000 --> 00:00:02,000\r\nHi\r\n" }),
            )
            .route(
                "/boom.mp4",
                get(|| async { StatusCode::INTERNAL_SERVER_ERROR }),
            )
            .route("/expired.mp4", get(|| async { StatusCode::GONE })),
    )
    .await
}

async fn app(token: Option<&str>) -> (String, Arc<WebState>) {
    isolate();
    let state = Arc::new(WebState::new(
        MovieBoxService::new(),
        token.map(str::to_string),
    ));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(web::serve_listener(listener, state.clone()));
    // Wait until it is serving, so conversions can read through it.
    for _ in 0..100 {
        if state.local_port() != 0 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    (format!("http://{addr}"), state)
}

async fn app_state() -> (String, Arc<WebState>) {
    app(None).await
}

fn client() -> reqwest::Client {
    reqwest::Client::builder().build().unwrap()
}

#[tokio::test]
async fn serves_the_app_shell_and_assets() {
    let (base, _) = app(None).await;
    let c = client();
    let index = c.get(&base).send().await.unwrap();
    assert_eq!(index.status(), 200);
    let html = index.text().await.unwrap();
    assert!(html.contains("<main id=\"main\""));
    for path in [
        "/app.js",
        "/style.css",
        "/manifest.webmanifest",
        "/icon.svg",
    ] {
        let r = c.get(format!("{base}{path}")).send().await.unwrap();
        assert_eq!(r.status(), 200, "{path}");
        assert!(!r.text().await.unwrap().is_empty(), "{path} empty");
    }
    let health: serde_json::Value = c
        .get(format!("{base}/api/health"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(health["ok"], true);
}

#[tokio::test]
async fn proxy_passes_full_and_ranged_requests() {
    let up = upstream().await;
    let (base, state) = app(None).await;
    let tok = state.register(Target {
        url: format!("{up}/video.mp4"),
        headers: vec![],
    });
    let c = client();

    let full = c.get(format!("{base}/stream/{tok}")).send().await.unwrap();
    assert_eq!(full.status(), 200);
    // octet-stream from the host is replaced so Safari accepts it.
    assert_eq!(full.headers()[header::CONTENT_TYPE], "video/mp4");
    assert_eq!(full.headers()[header::ACCEPT_RANGES], "bytes");
    assert_eq!(full.bytes().await.unwrap().as_ref(), BODY);

    let part = c
        .get(format!("{base}/stream/{tok}"))
        .header("Range", "bytes=10-14")
        .send()
        .await
        .unwrap();
    assert_eq!(part.status(), 206);
    assert_eq!(part.headers()[header::CONTENT_RANGE], "bytes 10-14/36");
    assert_eq!(part.bytes().await.unwrap().as_ref(), b"abcde");

    let open = c
        .get(format!("{base}/stream/{tok}"))
        .header("Range", "bytes=30-")
        .send()
        .await
        .unwrap();
    assert_eq!(open.status(), 206);
    assert_eq!(open.bytes().await.unwrap().as_ref(), b"uvwxyz");
}

#[tokio::test]
async fn proxy_forwards_required_headers() {
    let up = upstream().await;
    let (base, state) = app(None).await;
    let c = client();
    let with = state.register(Target {
        url: format!("{up}/guarded.mp4"),
        headers: vec![("Referer".into(), "https://host.example".into())],
    });
    assert_eq!(
        c.get(format!("{base}/stream/{with}"))
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    let without = state.register(Target {
        url: format!("{up}/guarded.mp4"),
        headers: vec![],
    });
    assert_eq!(
        c.get(format!("{base}/stream/{without}"))
            .send()
            .await
            .unwrap()
            .status(),
        502
    );
}

#[tokio::test]
async fn proxy_rejects_unknown_tokens_and_reports_upstream_failure() {
    let up = upstream().await;
    let (base, state) = app(None).await;
    let c = client();
    assert_eq!(
        c.get(format!("{base}/stream/nope"))
            .send()
            .await
            .unwrap()
            .status(),
        404
    );
    let tok = state.register(Target {
        url: format!("{up}/boom.mp4"),
        headers: vec![],
    });
    assert_eq!(
        c.get(format!("{base}/stream/{tok}"))
            .send()
            .await
            .unwrap()
            .status(),
        502
    );
    let dead = state.register(Target {
        url: "http://127.0.0.1:1/x.mp4".into(),
        headers: vec![],
    });
    assert_eq!(
        c.get(format!("{base}/stream/{dead}"))
            .send()
            .await
            .unwrap()
            .status(),
        502
    );
}

#[tokio::test]
async fn subtitles_are_converted_to_vtt() {
    let up = upstream().await;
    let (base, state) = app(None).await;
    let tok = state.register(Target {
        url: format!("{up}/sub.srt"),
        headers: vec![],
    });
    let r = client()
        .get(format!("{base}/sub/{tok}"))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    assert!(
        r.headers()[header::CONTENT_TYPE]
            .to_str()
            .unwrap()
            .starts_with("text/vtt")
    );
    let body = r.text().await.unwrap();
    assert!(body.starts_with("WEBVTT"));
    assert!(body.contains("00:00:01.000 --> 00:00:02.000"));
}

#[tokio::test]
async fn token_gate_blocks_then_sets_cookie() {
    let (base, _) = app(Some("s3cret")).await;
    let c = client();
    assert_eq!(
        c.get(format!("{base}/api/health"))
            .send()
            .await
            .unwrap()
            .status(),
        401
    );
    assert_eq!(
        c.get(format!("{base}/?token=wrong"))
            .send()
            .await
            .unwrap()
            .status(),
        401
    );

    let ok = c.get(format!("{base}/?token=s3cret")).send().await.unwrap();
    assert_eq!(ok.status(), 200);
    assert!(
        ok.headers()[header::SET_COOKIE]
            .to_str()
            .unwrap()
            .contains("mb_token=s3cret")
    );
    // The cookie now authorises plain requests, including media.
    let cookie = ok.headers()[header::SET_COOKIE]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_string();
    let with_cookie = c
        .get(format!("{base}/api/health"))
        .header("Cookie", cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(with_cookie.status(), 200);

    let bearer = client()
        .get(format!("{base}/api/health"))
        .bearer_auth("s3cret")
        .send()
        .await
        .unwrap();
    assert_eq!(bearer.status(), 200);
}

#[tokio::test]
async fn favorites_round_trip_and_flag_details() {
    let (base, _) = app(None).await;
    let c = client();
    let body = serde_json::json!({"provider":"moviebox","id":"fav-1","title":"Test Film","cover":null,"stype":1,"year":"2020"});

    let on: serde_json::Value = c
        .post(format!("{base}/api/favorites/toggle"))
        .json(&body)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(on["favorite"], true);
    let list: serde_json::Value = c
        .get(format!("{base}/api/favorites"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        list["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|i| i["id"] == "fav-1" && i["title"] == "Test Film")
    );

    let off: serde_json::Value = c
        .post(format!("{base}/api/favorites/toggle"))
        .json(&body)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(off["favorite"], false);
    let list: serde_json::Value = c
        .get(format!("{base}/api/favorites"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        !list["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|i| i["id"] == "fav-1")
    );
}

#[tokio::test]
async fn progress_shows_up_in_continue_watching() {
    let (base, _) = app(None).await;
    let c = client();
    let body = serde_json::json!({"provider":"moviebox","id":"hist-1","title":"Half Watched","stype":1,"year":"2021",
        "season":0,"episode":1,"progress":600,"duration":6000});
    let r = c
        .post(format!("{base}/api/progress"))
        .json(&body)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    let hist: serde_json::Value = c
        .get(format!("{base}/api/history"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let item = hist["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["id"] == "hist-1")
        .expect("in history");
    assert_eq!(item["progress"], 600);

    // Finishing the title removes it from continue-watching.
    let done = serde_json::json!({"provider":"moviebox","id":"hist-1","title":"Half Watched","stype":1,"year":"2021",
        "season":0,"episode":1,"progress":5900,"duration":6000});
    c.post(format!("{base}/api/progress"))
        .json(&done)
        .send()
        .await
        .unwrap();
    let hist: serde_json::Value = c
        .get(format!("{base}/api/history"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        !hist["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|i| i["id"] == "hist-1")
    );
}

#[tokio::test]
async fn bad_input_gets_clean_json_errors() {
    let (base, _) = app(None).await;
    let c = client();
    let r = c
        .get(format!("{base}/api/details?provider=nope&id=1"))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 400);
    let j: serde_json::Value = r.json().await.unwrap();
    assert!(j["error"].as_str().unwrap().contains("unknown provider"));
    let empty: serde_json::Value = c
        .get(format!("{base}/api/search?q=%20"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(empty["items"].as_array().unwrap().len(), 0);
}

// ---- ffmpeg conversion ------------------------------------------------------

fn have_ffmpeg() -> bool {
    std::process::Command::new("ffmpeg")
        .arg("-version")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

/// Makes a tiny MKV (H.264 + AAC) the way a browser can't play.
fn make_mkv(dir: &std::path::Path, vcodec: &str) -> Vec<u8> {
    let path = dir.join(format!("clip-{vcodec}.mkv"));
    let status = std::process::Command::new("ffmpeg")
        .args([
            "-loglevel",
            "error",
            "-y",
            "-f",
            "lavfi",
            "-i",
            "testsrc=duration=3:size=160x90:rate=10",
            "-f",
            "lavfi",
            "-i",
            "sine=duration=3",
            "-c:v",
            vcodec,
            "-pix_fmt",
            "yuv420p",
            "-c:a",
            "aac",
        ])
        .arg(&path)
        .status()
        .unwrap();
    assert!(status.success());
    std::fs::read(path).unwrap()
}

async fn serve_bytes(bytes: Vec<u8>) -> String {
    let bytes = Arc::new(bytes);
    let app = Router::new().route(
        "/clip.mkv",
        get(move |headers: HeaderMap| {
            let bytes = bytes.clone();
            async move {
                if let Some(r) = headers.get(header::RANGE).and_then(|v| v.to_str().ok()) {
                    let (a, b) = r.trim_start_matches("bytes=").split_once('-').unwrap();
                    let start: usize = a.parse().unwrap();
                    let end: usize = b.parse().unwrap_or(bytes.len() - 1).min(bytes.len() - 1);
                    return (
                        StatusCode::PARTIAL_CONTENT,
                        [
                            (
                                header::CONTENT_RANGE,
                                format!("bytes {start}-{end}/{}", bytes.len()),
                            ),
                            (header::ACCEPT_RANGES, "bytes".to_string()),
                        ],
                        bytes[start..=end].to_vec(),
                    )
                        .into_response();
                }
                ([(header::ACCEPT_RANGES, "bytes")], bytes.to_vec()).into_response()
            }
        }),
    );
    spawn_router(app).await
}

async fn convert_and_fetch(vcodec: &str) {
    if !have_ffmpeg() {
        eprintln!("ffmpeg not installed; skipping");
        return;
    }
    let (base, state) = app(None).await;
    let tmp = tempfile_dir(vcodec);
    let up = serve_bytes(make_mkv(&tmp, vcodec)).await;

    let (token, session) = state
        .start_transcode(&format!("{up}/clip.mkv"), &[], &Options::default())
        .await
        .expect("conversion starts");
    let c = client();
    let playlist = c
        .get(format!("{base}/hls/{token}/index.m3u8"))
        .send()
        .await
        .unwrap();
    assert_eq!(playlist.status(), 200);
    assert_eq!(
        playlist.headers()[header::CONTENT_TYPE],
        "application/vnd.apple.mpegurl"
    );
    let text = playlist.text().await.unwrap();
    assert!(text.starts_with("#EXTM3U"), "{text}");
    let seg = text
        .lines()
        .find(|l| l.ends_with(".ts"))
        .expect("segment listed");
    let seg_resp = c
        .get(format!("{base}/hls/{token}/{seg}"))
        .send()
        .await
        .unwrap();
    assert_eq!(seg_resp.status(), 200);
    assert_eq!(seg_resp.headers()[header::CONTENT_TYPE], "video/mp2t");
    assert_eq!(
        seg_resp.bytes().await.unwrap()[0],
        0x47,
        "MPEG-TS sync byte"
    );

    // Stopping removes the files and the route.
    let dir = session.dir.clone();
    drop(session);
    state.stop_transcode(&token);
    assert!(!dir.exists());
    assert_eq!(
        c.get(format!("{base}/hls/{token}/index.m3u8"))
            .send()
            .await
            .unwrap()
            .status(),
        404
    );
}

fn tempfile_dir(tag: &str) -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!("moviebox-web-clip-{}-{tag}", std::process::id()));
    std::fs::create_dir_all(&d).unwrap();
    d
}

#[tokio::test]
async fn converts_h264_mkv_by_copying_video() {
    convert_and_fetch("libx264").await;
}

#[tokio::test]
async fn converts_other_codecs_by_reencoding() {
    convert_and_fetch("mpeg4").await;
}

#[tokio::test]
async fn hls_route_rejects_unknown_sessions_and_traversal() {
    let (base, _) = app(None).await;
    let c = client();
    assert_eq!(
        c.get(format!("{base}/hls/nope/index.m3u8"))
            .send()
            .await
            .unwrap()
            .status(),
        404
    );
    assert_eq!(
        c.get(format!("{base}/hls/nope/..%2F..%2Fetc%2Fpasswd"))
            .send()
            .await
            .unwrap()
            .status(),
        404
    );
}

#[tokio::test]
async fn failed_conversion_reports_ffmpeg_error() {
    if !have_ffmpeg() {
        return;
    }
    let (_, state) = app(None).await;
    let err = state
        .start_transcode("http://127.0.0.1:1/missing.mkv", &[], &Options::default())
        .await
        .map(|_| ())
        .unwrap_err();
    assert!(err.contains("ffmpeg stopped"), "{err}");
}

/// First audio track is French at 22.05 kHz, second is English at 44.1 kHz, so
/// the sample rate of the converted audio shows which one was picked.
#[tokio::test]
async fn conversion_picks_the_english_audio_track() {
    if !have_ffmpeg() {
        return;
    }
    let tmp = tempfile_dir("two-audio");
    let path = tmp.join("two.mkv");
    let status = std::process::Command::new("ffmpeg")
        .args([
            "-loglevel",
            "error",
            "-y",
            "-f",
            "lavfi",
            "-i",
            "testsrc=duration=3:size=160x90:rate=10",
            "-f",
            "lavfi",
            "-i",
            "sine=duration=3:sample_rate=22050",
            "-f",
            "lavfi",
            "-i",
            "sine=duration=3:sample_rate=44100",
            "-map",
            "0",
            "-map",
            "1",
            "-map",
            "2",
            "-c:v",
            "libx264",
            "-pix_fmt",
            "yuv420p",
            "-c:a",
            "aac",
            "-metadata:s:a:0",
            "language=fre",
            "-metadata:s:a:1",
            "language=eng",
        ])
        .arg(&path)
        .status()
        .unwrap();
    assert!(status.success());
    let up = serve_bytes(std::fs::read(&path).unwrap()).await;
    let (base, state) = app(None).await;
    let (token, _session) = state
        .start_transcode(&format!("{up}/clip.mkv"), &[], &Options::default())
        .await
        .unwrap();

    let c = client();
    let text = c
        .get(format!("{base}/hls/{token}/index.m3u8"))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    let seg = text.lines().find(|l| l.ends_with(".ts")).unwrap();
    let bytes = c
        .get(format!("{base}/hls/{token}/{seg}"))
        .send()
        .await
        .unwrap()
        .bytes()
        .await
        .unwrap();
    let seg_path = tmp.join("seg.ts");
    std::fs::write(&seg_path, &bytes).unwrap();
    let out = std::process::Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-select_streams",
            "a",
            "-show_entries",
            "stream=sample_rate",
            "-of",
            "csv=p=0",
        ])
        .arg(&seg_path)
        .output()
        .unwrap();
    let rates = String::from_utf8_lossy(&out.stdout);
    let found: Vec<&str> = rates
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    assert!(
        !found.is_empty() && found.iter().all(|r| *r == "44100"),
        "expected the English track, got {rates:?}"
    );
}

// ---- seekable conversion, audio list, embedded subtitles ----------------------

/// 20 s MPEG-4 video (re-encoded, so seekable mode), French + English audio and
/// an English SRT subtitle.
fn make_full_mkv(dir: &std::path::Path) -> std::path::PathBuf {
    let srt = dir.join("s.srt");
    std::fs::write(&srt, "1\n00:00:01,000 --> 00:00:02,000\nHello there\n\n").unwrap();
    let path = dir.join("full.mkv");
    let status = std::process::Command::new("ffmpeg")
        .args([
            "-loglevel",
            "error",
            "-y",
            "-f",
            "lavfi",
            "-i",
            "testsrc=duration=20:size=160x90:rate=10",
            "-f",
            "lavfi",
            "-i",
            "sine=duration=20:sample_rate=22050",
            "-f",
            "lavfi",
            "-i",
            "sine=duration=20:sample_rate=44100",
            "-i",
        ])
        .arg(&srt)
        .args([
            "-map",
            "0",
            "-map",
            "1",
            "-map",
            "2",
            "-map",
            "3",
            "-c:v",
            "mpeg4",
            "-g",
            "10",
            "-c:a",
            "aac",
            "-c:s",
            "srt",
            "-metadata:s:a:0",
            "language=fre",
            "-metadata:s:a:1",
            "language=eng",
            "-metadata:s:s:0",
            "language=eng",
            "-metadata:s:s:0",
            "title=English",
        ])
        .arg(&path)
        .status()
        .unwrap();
    assert!(status.success());
    path
}

fn segment_duration(bytes: &[u8], dir: &std::path::Path, name: &str) -> f64 {
    let p = dir.join(name);
    std::fs::write(&p, bytes).unwrap();
    let out = std::process::Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-show_entries",
            "format=duration",
            "-of",
            "csv=p=0",
        ])
        .arg(&p)
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stdout).trim().parse().unwrap()
}

#[tokio::test]
async fn seekable_conversion_serves_any_segment_and_restarts_on_seek() {
    if !have_ffmpeg() {
        return;
    }
    let tmp = tempfile_dir("seekable");
    let up = serve_bytes(std::fs::read(make_full_mkv(&tmp)).unwrap()).await;
    let (base, state) = app(None).await;
    let (token, session) = state
        .start_transcode(&format!("{up}/clip.mkv"), &[], &Options::default())
        .await
        .unwrap();
    assert!(
        session.info().seekable,
        "re-encoded sources get a complete playlist"
    );
    let c = client();

    // Playlist already lists the whole 20 s file: 4 segments.
    let playlist = c
        .get(format!("{base}/hls/{token}/index.m3u8"))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(playlist.contains("#EXT-X-PLAYLIST-TYPE:VOD") && playlist.contains("#EXT-X-ENDLIST"));
    assert_eq!(
        playlist.lines().filter(|l| l.ends_with(".ts")).count(),
        4,
        "{playlist}"
    );

    // Jump straight to the last segment (a seek): ffmpeg must restart there.
    let last = c
        .get(format!("{base}/hls/{token}/seg00003.ts"))
        .send()
        .await
        .unwrap();
    assert_eq!(last.status(), 200);
    let last_bytes = last.bytes().await.unwrap();
    assert_eq!(last_bytes[0], 0x47);
    let d3 = segment_duration(&last_bytes, &tmp, "s3.ts");
    assert!(
        d3 > 1.5 && d3 < 2.6,
        "last segment is the 2 s remainder, got {d3}"
    );

    // And back to the middle, which also needs a restart.
    let mid = c
        .get(format!("{base}/hls/{token}/seg00001.ts"))
        .send()
        .await
        .unwrap();
    assert_eq!(mid.status(), 200);
    let d1 = segment_duration(&mid.bytes().await.unwrap(), &tmp, "s1.ts");
    assert!((d1 - 6.0).abs() < 0.3, "segments are 6 s, got {d1}");

    // Past the end is a clean 404, not a hang.
    assert_eq!(
        c.get(format!("{base}/hls/{token}/seg00009.ts"))
            .send()
            .await
            .unwrap()
            .status(),
        404
    );
}

#[tokio::test]
async fn seekable_conversion_can_start_partway_in() {
    if !have_ffmpeg() {
        return;
    }
    let tmp = tempfile_dir("startat");
    let up = serve_bytes(std::fs::read(make_full_mkv(&tmp)).unwrap()).await;
    let (base, state) = app(None).await;
    let opts = Options {
        audio: None,
        start_at: 13.0,
    };
    let (token, _s) = state
        .start_transcode(&format!("{up}/clip.mkv"), &[], &opts)
        .await
        .unwrap();
    // Began at segment 2 (12 s), so it exists immediately.
    let r = client()
        .get(format!("{base}/hls/{token}/seg00002.ts"))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
}

#[tokio::test]
async fn reports_audio_tracks_and_extracts_embedded_subtitles() {
    if !have_ffmpeg() {
        return;
    }
    let tmp = tempfile_dir("tracks");
    let up = serve_bytes(std::fs::read(make_full_mkv(&tmp)).unwrap()).await;
    let (base, state) = app(None).await;
    let (token, session) = state
        .start_transcode(&format!("{up}/clip.mkv"), &[], &Options::default())
        .await
        .unwrap();

    let info = session.info();
    assert_eq!(info.audio.len(), 2);
    assert!(
        info.audio[1].label.starts_with("English"),
        "{:?}",
        info.audio
    );
    assert_eq!(
        info.selected_audio,
        Some(info.audio[1].index),
        "English is the default"
    );
    assert!(info.has_subs);

    // Extraction runs in the background; wait for it.
    let c = client();
    let mut subs = serde_json::Value::Null;
    for _ in 0..60 {
        let j: serde_json::Value = c
            .get(format!("{base}/api/session?session={token}"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        if j["done"] == true {
            subs = j;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(250)).await;
    }
    let list = subs["subs"].as_array().expect("extraction finished");
    assert_eq!(list.len(), 1);
    assert_eq!(list[0]["label"], "English");
    let vtt = c
        .get(format!("{base}{}", list[0]["url"].as_str().unwrap()))
        .send()
        .await
        .unwrap();
    assert_eq!(vtt.status(), 200);
    assert!(
        vtt.headers()[header::CONTENT_TYPE]
            .to_str()
            .unwrap()
            .starts_with("text/vtt")
    );
    let body = vtt.text().await.unwrap();
    assert!(
        body.starts_with("WEBVTT") && body.contains("Hello there"),
        "{body}"
    );

    // Unknown sessions are a clean 404.
    assert_eq!(
        c.get(format!("{base}/api/session?session=nope"))
            .send()
            .await
            .unwrap()
            .status(),
        404
    );
}

#[tokio::test]
async fn choosing_another_audio_track_switches_it() {
    if !have_ffmpeg() {
        return;
    }
    let tmp = tempfile_dir("audiopick");
    let up = serve_bytes(std::fs::read(make_full_mkv(&tmp)).unwrap()).await;
    let (base, state) = app(None).await;
    let first_audio = {
        let (_, s) = state
            .start_transcode(&format!("{up}/clip.mkv"), &[], &Options::default())
            .await
            .unwrap();
        s.info().audio[0].index
    };
    let opts = Options {
        audio: Some(first_audio),
        start_at: 0.0,
    };
    let (token, s) = state
        .start_transcode(&format!("{up}/clip.mkv"), &[], &opts)
        .await
        .unwrap();
    assert_eq!(s.info().selected_audio, Some(first_audio));
    let seg = client()
        .get(format!("{base}/hls/{token}/seg00000.ts"))
        .send()
        .await
        .unwrap()
        .bytes()
        .await
        .unwrap();
    let p = tmp.join("a.ts");
    std::fs::write(&p, &seg).unwrap();
    let out = std::process::Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-select_streams",
            "a",
            "-show_entries",
            "stream=sample_rate",
            "-of",
            "csv=p=0",
        ])
        .arg(&p)
        .output()
        .unwrap();
    let rates = String::from_utf8_lossy(&out.stdout);
    let found: Vec<&str> = rates
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    assert!(
        !found.is_empty() && found.iter().all(|r| *r == "22050"),
        "French track is 22.05 kHz, got {rates:?}"
    );
}

// ---- MovieBox cool-down --------------------------------------------------------

#[tokio::test]
async fn cooldown_starts_on_total_failure_and_clears_on_success() {
    let (base, state) = app(None).await;
    assert_eq!(state.cooldown_left(), None);

    // Unrelated errors don't pause anything.
    state.note_moviebox::<()>(&Err("Item not found".into()));
    assert_eq!(state.cooldown_left(), None);

    // Every host failing does, and the server then answers without calling out.
    state.note_moviebox::<()>(&Err("All hosts exhausted".into()));
    let left = state.cooldown_left().expect("cooling down");
    assert!((60..=91).contains(&left), "{left}");
    let r = client()
        .get(format!("{base}/api/search?q=anything"))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 503);
    let body: serde_json::Value = r.json().await.unwrap();
    assert!(
        body["error"].as_str().unwrap().contains("pausing"),
        "{body}"
    );

    // Other providers aren't affected by MovieBox's cool-down.
    let other = client()
        .get(format!("{base}/api/details?provider=nope&id=1"))
        .send()
        .await
        .unwrap();
    assert_eq!(other.status(), 400);

    state.note_moviebox(&Ok(()));
    assert_eq!(state.cooldown_left(), None);
}

#[tokio::test]
async fn cooldown_grows_with_repeated_failures_then_resets() {
    let (_, state) = app(None).await;
    let fail = || state.note_moviebox::<()>(&Err("All hosts exhausted".into()));
    fail();
    let first = state.cooldown_left().unwrap();
    fail();
    let second = state.cooldown_left().unwrap();
    fail();
    let third = state.cooldown_left().unwrap();
    assert!(
        second > first * 3 / 2 && third > second * 3 / 2,
        "{first} {second} {third}"
    );
    for _ in 0..20 {
        fail();
    }
    assert!(
        state.cooldown_left().unwrap() <= 30 * 60 + 1,
        "capped at 30 minutes"
    );
    state.note_moviebox(&Ok(()));
    assert_eq!(state.cooldown_left(), None);
    fail();
    assert!(
        state.cooldown_left().unwrap() <= 91,
        "back to the shortest pause after a success"
    );
}

#[tokio::test]
async fn responses_are_cached_so_repeats_dont_reach_moviebox() {
    let (_, state) = app(None).await;
    assert!(state.cached_json("search|moviebox|arrival").is_none());
    state.store_json(
        "search|moviebox|arrival".into(),
        serde_json::json!({"items":[1]}),
    );
    assert_eq!(
        state.cached_json("search|moviebox|arrival").unwrap()["items"][0],
        1
    );

    // A cached search answers even while MovieBox is cooling down.
    state.note_moviebox::<()>(&Err("All hosts exhausted".into()));
    let (base, state2) = app(None).await;
    state2.store_json(
        "search|moviebox|arrival".into(),
        serde_json::json!({"items":[{"id":"x"}]}),
    );
    state2.note_moviebox::<()>(&Err("All hosts exhausted".into()));
    let r = client()
        .get(format!("{base}/api/search?q=Arrival"))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    assert_eq!(
        r.json::<serde_json::Value>().await.unwrap()["items"][0]["id"],
        "x"
    );
}

#[tokio::test]
async fn homepage_survives_a_restart_without_asking_moviebox_again() {
    let (_, first) = app(None).await;
    first.prime_home(serde_json::json!({"shelves":[{"title":"Saved","items":[]}]}));

    // A new server (a restart) starts with it, and serves it without any network call.
    let (base, second) = app(None).await;
    second.note_moviebox::<()>(&Err("All hosts exhausted".into()));
    let r = client()
        .get(format!("{base}/api/home"))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    let j: serde_json::Value = r.json().await.unwrap();
    assert_eq!(j["shelves"][0]["title"], "Saved");
}

// ---- homepage fallback to other sources -------------------------------------------

fn shelf(title: &str, id: &str) -> serde_json::Value {
    serde_json::json!({"title": title, "items": [{"provider":"fourkhdhub","id":id,"title":id,"stype":1,"year":"2024","cover":null,"rating":null}]})
}

async fn home_json(base: &str) -> (u16, serde_json::Value) {
    let r = client()
        .get(format!("{base}/api/home"))
        .send()
        .await
        .unwrap();
    (r.status().as_u16(), r.json().await.unwrap())
}

#[tokio::test]
async fn homepage_falls_back_to_other_sources_when_moviebox_is_unavailable() {
    let (base, state) = app(None).await;
    // No usable MovieBox page, MovieBox refusing, other sources available.
    state.prime_home_at(
        serde_json::json!({"shelves": []}),
        std::time::Instant::now() - std::time::Duration::from_secs(3600),
    );
    state.note_moviebox::<()>(&Err("All hosts exhausted".into()));
    state.prime_fallback(vec![
        shelf("4KHDHub · Latest movies", "/m-1/"),
        shelf("4KHDHub · Action", "/a-1/"),
    ]);

    let (status, j) = home_json(&base).await;
    assert_eq!(status, 200);
    assert_eq!(j["fallback"], true);
    assert!(j["notice"].as_str().unwrap().contains("4KHDHub"), "{j}");
    let titles: Vec<&str> = j["shelves"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["title"].as_str().unwrap())
        .collect();
    assert_eq!(titles, ["4KHDHub · Latest movies", "4KHDHub · Action"]);
    assert_eq!(j["shelves"][0]["items"][0]["provider"], "fourkhdhub");
}

#[tokio::test]
async fn fallback_shelves_follow_the_last_moviebox_shelves() {
    let (base, state) = app(None).await;
    let old = serde_json::json!({"shelves":[{"title":"Trending","items":[{"provider":"moviebox","id":"1","title":"Old Hit","stype":1,"year":"2020","cover":null,"rating":null}]}]});
    state.prime_home_at(
        old,
        std::time::Instant::now() - std::time::Duration::from_secs(3600),
    );
    state.note_moviebox::<()>(&Err("All hosts exhausted".into()));
    state.prime_fallback(vec![shelf("4KHDHub · Drama", "/d-1/")]);

    let (status, j) = home_json(&base).await;
    assert_eq!(status, 200);
    assert_eq!(j["stale"], true);
    let titles: Vec<&str> = j["shelves"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["title"].as_str().unwrap())
        .collect();
    assert_eq!(
        titles,
        ["Trending", "4KHDHub · Drama"],
        "MovieBox's own shelves first"
    );
    assert!(
        j["notice"].as_str().unwrap().contains("last shelves"),
        "{j}"
    );
}

#[tokio::test]
async fn a_fresh_moviebox_page_is_served_without_the_fallback() {
    let (base, state) = app(None).await;
    // (Not prime_home: that writes the shared on-disk copy another test reads.)
    state.prime_home_at(
        serde_json::json!({"shelves":[{"title":"Trending","items":[]}]}),
        std::time::Instant::now(),
    );
    state.prime_fallback(vec![shelf("4KHDHub · Action", "/a-1/")]);
    let (_, j) = home_json(&base).await;
    assert!(j.get("fallback").is_none(), "{j}");
    assert_eq!(j["shelves"][0]["title"], "Trending");
}

// ---- link checks and reading through the proxy ------------------------------------------

#[tokio::test]
async fn preflight_tells_a_good_link_from_an_expired_one() {
    let up = upstream().await;
    let (_, state) = app(None).await;
    let code = |r: Result<Vec<(String, String)>, web::Refusal>| r.map(|_| ()).map_err(|x| x.status);
    assert_eq!(
        code(state.preflight(&format!("{up}/video.mp4"), &[]).await),
        Ok(())
    );
    assert_eq!(
        code(state.preflight(&format!("{up}/expired.mp4"), &[]).await),
        Err(410)
    );
    assert_eq!(
        code(state.preflight(&format!("{up}/boom.mp4"), &[]).await),
        Err(500)
    );
    // The headers a host needs are sent.
    let referer = vec![("Referer".to_string(), "https://host.example".to_string())];
    assert_eq!(
        code(
            state
                .preflight(&format!("{up}/guarded.mp4"), &referer)
                .await
        ),
        Ok(())
    );
    assert_eq!(
        code(state.preflight(&format!("{up}/guarded.mp4"), &[]).await),
        Err(403)
    );
    // Network trouble isn't an HTTP refusal; the real request reports it.
    assert_eq!(
        code(state.preflight("http://127.0.0.1:1/x.mp4", &[]).await),
        Ok(())
    );
}

/// Some hosts accept a player-style open range but refuse a one-byte probe.
#[tokio::test]
async fn preflight_accepts_a_host_that_only_allows_open_ended_ranges() {
    let app = Router::new().route(
        "/picky.mp4",
        get(|headers: HeaderMap| async move {
            match headers.get(header::RANGE).and_then(|v| v.to_str().ok()) {
                Some("bytes=0-0") => (
                    StatusCode::PRECONDITION_REQUIRED,
                    "Precondition required: send a normal range",
                )
                    .into_response(),
                _ => (
                    StatusCode::PARTIAL_CONTENT,
                    [(header::CONTENT_RANGE, "bytes 0-3/4")],
                    "abcd",
                )
                    .into_response(),
            }
        }),
    );
    let up = spawn_router(app).await;
    let (_, state) = app_state().await;
    assert_eq!(
        state.preflight(&format!("{up}/picky.mp4"), &[]).await,
        Ok(vec![])
    );
}

/// Hosts differ on User-Agent: one refuses `Mozilla/5.0`, another insists on some UA.
#[tokio::test]
async fn preflight_finds_the_user_agent_style_a_host_accepts() {
    let app = Router::new()
        .route(
            "/no-browser-ua.mp4",
            get(|headers: HeaderMap| async move {
                match headers
                    .get(header::USER_AGENT)
                    .and_then(|v| v.to_str().ok())
                {
                    Some("Mozilla/5.0") => {
                        (StatusCode::PRECONDITION_REQUIRED, "428 Forbidden").into_response()
                    }
                    _ => (
                        StatusCode::PARTIAL_CONTENT,
                        [(header::CONTENT_RANGE, "bytes 0-0/4")],
                        "a",
                    )
                        .into_response(),
                }
            }),
        )
        .route(
            "/needs-ua.mp4",
            get(|headers: HeaderMap| async move {
                if headers.contains_key(header::USER_AGENT) {
                    (
                        StatusCode::PARTIAL_CONTENT,
                        [(header::CONTENT_RANGE, "bytes 0-0/4")],
                        "a",
                    )
                        .into_response()
                } else {
                    (StatusCode::FORBIDDEN, "no ua").into_response()
                }
            }),
        );
    let up = spawn_router(app).await;
    let (_, state) = app_state().await;
    // The app's own downloader sends no UA, so that style is tried first and wins.
    assert_eq!(
        state
            .preflight(&format!("{up}/no-browser-ua.mp4"), &[])
            .await,
        Ok(vec![])
    );
    // A host that needs one gets the relay's, and the caller is told to keep using it.
    assert_eq!(
        state.preflight(&format!("{up}/needs-ua.mp4"), &[]).await,
        Ok(vec![("User-Agent".to_string(), "Mozilla/5.0".to_string())])
    );
    // A UA the source supplies is used as is.
    let own = vec![("User-Agent".to_string(), "Custom/1".to_string())];
    assert_eq!(
        state.preflight(&format!("{up}/needs-ua.mp4"), &own).await,
        Ok(vec![])
    );
}

/// With no UA configured, the stream proxy sends none.
#[tokio::test]
async fn proxy_sends_no_user_agent_unless_the_source_has_one() {
    let app = Router::new().route(
        "/echo.mp4",
        get(|headers: HeaderMap| async move {
            headers
                .get(header::USER_AGENT)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("none")
                .to_string()
        }),
    );
    let up = spawn_router(app).await;
    let (base, state) = app_state().await;
    let c = client();
    let plain = state.register(Target {
        url: format!("{up}/echo.mp4"),
        headers: vec![],
    });
    assert_eq!(
        c.get(format!("{base}/stream/{plain}"))
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap(),
        "none"
    );
    let with = state.register(Target {
        url: format!("{up}/echo.mp4"),
        headers: vec![("User-Agent".into(), "Custom/1".into())],
    });
    assert_eq!(
        c.get(format!("{base}/stream/{with}"))
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap(),
        "Custom/1"
    );
}

/// A host that refuses both styles: the reply is reported so the cause can be seen.
#[tokio::test]
async fn preflight_reports_what_the_host_said() {
    let app = Router::new().route(
        "/no.mp4",
        get(|| async {
            (
                StatusCode::PRECONDITION_REQUIRED,
                "Please\n  send   If-Match",
            )
        }),
    );
    let up = spawn_router(app).await;
    let (_, state) = app_state().await;
    let refusal = state
        .preflight(&format!("{up}/no.mp4"), &[])
        .await
        .unwrap_err();
    assert_eq!(refusal.status, 428);
    assert_eq!(refusal.detail, "Please send If-Match");
}

#[tokio::test]
async fn conversion_reads_through_the_proxy_even_when_the_server_is_locked() {
    if !have_ffmpeg() {
        return;
    }
    let tmp = tempfile_dir("proxyfeed");
    let up = serve_bytes(make_mkv(&tmp, "libx264")).await;
    let (base, state) = app(Some("s3cret")).await;
    assert_ne!(state.local_port(), 0);
    // ffmpeg has no cookie, so this only works if it authenticates to the proxy.
    let (token, _s) = state
        .start_transcode(&format!("{up}/clip.mkv"), &[], &Options::default())
        .await
        .expect("starts");
    let r = client()
        .get(format!("{base}/hls/{token}/index.m3u8"))
        .bearer_auth("s3cret")
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
}

#[tokio::test]
async fn conversion_of_a_refused_link_fails_cleanly() {
    if !have_ffmpeg() {
        return;
    }
    let up = upstream().await;
    let (_, state) = app(None).await;
    let err = state
        .start_transcode(&format!("{up}/expired.mp4"), &[], &Options::default())
        .await
        .map(|_| ())
        .unwrap_err();
    assert!(
        err.contains("ffmpeg stopped") || err.contains("too long"),
        "{err}"
    );
}

// ---- search every source at once ------------------------------------------------------

fn cards(provider: &str, titles: &[&str]) -> serde_json::Value {
    serde_json::json!({"items": titles.iter().map(|t| serde_json::json!(
        {"provider": provider, "id": format!("{provider}-{t}"), "title": t, "stype": 1, "year": "2020", "cover": null, "rating": null})).collect::<Vec<_>>()})
}

#[tokio::test]
async fn search_all_returns_a_group_per_source() {
    let (base, state) = app(None).await;
    state.store_json(
        "search|moviebox|arrival".into(),
        cards("moviebox", &["Arrival"]),
    );
    state.store_json(
        "search|fourkhdhub|arrival".into(),
        cards("fourkhdhub", &["Arrival 4K", "Arrival Extended"]),
    );
    state.store_json(
        "search|bdix_circleftp|arrival".into(),
        cards("bdix_circleftp", &[]),
    );
    state.store_json(
        "search|bdix_dhakaflix|arrival".into(),
        cards("bdix_dhakaflix", &["Arrival BDIX"]),
    );

    let j: serde_json::Value = client()
        .get(format!("{base}/api/search?q=Arrival&provider=all"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let groups = j["groups"].as_array().unwrap();
    let providers: Vec<&str> = groups
        .iter()
        .map(|g| g["provider"].as_str().unwrap())
        .collect();
    assert_eq!(
        providers,
        ["moviebox", "fourkhdhub", "bdix_circleftp", "bdix_dhakaflix"]
    );
    assert_eq!(groups[1]["items"].as_array().unwrap().len(), 2);
    assert_eq!(groups[1]["label"], "4KHDHub");
    assert!(groups.iter().all(|g| g.get("error").is_none()));
}

#[tokio::test]
async fn one_failing_source_does_not_spoil_search_all() {
    let (base, state) = app(None).await;
    // MovieBox is cooling down with nothing cached for this query.
    state.note_moviebox::<()>(&Err("All hosts exhausted".into()));
    state.store_json(
        "search|fourkhdhub|heat".into(),
        cards("fourkhdhub", &["Heat"]),
    );
    state.store_json(
        "search|bdix_circleftp|heat".into(),
        cards("bdix_circleftp", &["Heat 1995"]),
    );
    state.store_json(
        "search|bdix_dhakaflix|heat".into(),
        cards("bdix_dhakaflix", &[]),
    );

    let r = client()
        .get(format!("{base}/api/search?q=heat&provider=all"))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200, "the request as a whole still succeeds");
    let j: serde_json::Value = r.json().await.unwrap();
    let groups = j["groups"].as_array().unwrap();
    assert!(
        groups[0]["error"].as_str().unwrap().contains("pausing"),
        "{}",
        groups[0]
    );
    assert_eq!(groups[0]["items"].as_array().unwrap().len(), 0);
    assert_eq!(groups[1]["items"][0]["title"], "Heat");
    assert_eq!(groups[2]["items"][0]["title"], "Heat 1995");
}

#[tokio::test]
async fn search_all_with_nothing_typed_is_empty() {
    let (base, _) = app(None).await;
    let j: serde_json::Value = client()
        .get(format!("{base}/api/search?q=%20&provider=all"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(j["groups"].as_array().unwrap().len(), 0);
}

// ---- watched marks and Continue Watching ------------------------------------------------

fn watched_body(id: &str, episodes: serde_json::Value, watched: bool) -> serde_json::Value {
    serde_json::json!({"provider":"moviebox","id":id,"title":"Some Show","stype":2,"year":"2022","episodes":episodes,"watched":watched})
}

async fn post_json(base: &str, path: &str, body: &serde_json::Value) -> (u16, serde_json::Value) {
    let r = client()
        .post(format!("{base}{path}"))
        .json(body)
        .send()
        .await
        .unwrap();
    (r.status().as_u16(), r.json().await.unwrap())
}

#[tokio::test]
async fn episodes_can_be_marked_watched_and_unwatched() {
    let (base, _) = app(None).await;
    let (st, j) = post_json(
        &base,
        "/api/watched",
        &watched_body(
            "w-show-1",
            serde_json::json!([[1, 1], [1, 2], [2, 1]]),
            true,
        ),
    )
    .await;
    assert_eq!(st, 200);
    assert_eq!(j["watched"], serde_json::json!([[1, 1], [1, 2], [2, 1]]));

    let (_, j) = post_json(
        &base,
        "/api/watched",
        &watched_body("w-show-1", serde_json::json!([[1, 1]]), false),
    )
    .await;
    assert_eq!(j["watched"], serde_json::json!([[1, 2], [2, 1]]));

    // Marking twice changes nothing.
    let (_, j) = post_json(
        &base,
        "/api/watched",
        &watched_body("w-show-1", serde_json::json!([[1, 2]]), true),
    )
    .await;
    assert_eq!(j["watched"], serde_json::json!([[1, 2], [2, 1]]));
}

#[tokio::test]
async fn a_movie_is_watched_as_episode_zero_one() {
    let (base, _) = app(None).await;
    let body = serde_json::json!({"provider":"moviebox","id":"w-movie-1","title":"A Film","stype":1,"year":"2020","episodes":[[0,1]],"watched":true});
    let (_, j) = post_json(&base, "/api/watched", &body).await;
    assert_eq!(j["watched"], serde_json::json!([[0, 1]]));
}

#[tokio::test]
async fn bad_watched_requests_are_rejected() {
    let (base, _) = app(None).await;
    let (st, _) = post_json(
        &base,
        "/api/watched",
        &watched_body("x", serde_json::json!([]), true),
    )
    .await;
    assert_eq!(st, 400, "nothing to mark");
    let many: Vec<[usize; 2]> = (0..501).map(|i| [1, i]).collect();
    let (st, _) = post_json(
        &base,
        "/api/watched",
        &watched_body("x", serde_json::json!(many), true),
    )
    .await;
    assert_eq!(st, 400, "too many at once");
    let mut body = watched_body("x", serde_json::json!([[1, 1]]), true);
    body["provider"] = "nope".into();
    let (st, _) = post_json(&base, "/api/watched", &body).await;
    assert_eq!(st, 400, "unknown provider");
}

fn progress_body(id: &str, progress: u64) -> serde_json::Value {
    serde_json::json!({"provider":"moviebox","id":id,"title":"Half Way","stype":2,"year":"2022",
        "season":1,"episode":2,"progress":progress,"duration":3000})
}

async fn continue_ids(base: &str) -> Vec<String> {
    let j: serde_json::Value = client()
        .get(format!("{base}/api/history"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    j["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["id"].as_str().unwrap().to_string())
        .collect()
}

#[tokio::test]
async fn an_item_can_be_removed_from_continue_watching() {
    let (base, _) = app(None).await;
    post_json(&base, "/api/progress", &progress_body("cw-remove-1", 600)).await;
    assert!(
        continue_ids(&base)
            .await
            .contains(&"cw-remove-1".to_string())
    );

    let (st, _) = post_json(
        &base,
        "/api/history/remove",
        &serde_json::json!({"provider":"moviebox","id":"cw-remove-1","season":1,"episode":2}),
    )
    .await;
    assert_eq!(st, 200);
    assert!(
        !continue_ids(&base)
            .await
            .contains(&"cw-remove-1".to_string())
    );
}

#[tokio::test]
async fn marking_watched_takes_it_off_continue_watching() {
    let (base, _) = app(None).await;
    post_json(&base, "/api/progress", &progress_body("cw-done-1", 600)).await;
    assert!(continue_ids(&base).await.contains(&"cw-done-1".to_string()));
    post_json(
        &base,
        "/api/watched",
        &watched_body("cw-done-1", serde_json::json!([[1, 2]]), true),
    )
    .await;
    assert!(!continue_ids(&base).await.contains(&"cw-done-1".to_string()));
}

// ---- anime ---------------------------------------------------------------------------

fn anime_card(provider: &str, id: &str) -> serde_json::Value {
    serde_json::json!({"provider": provider, "id": id, "title": id, "stype": 2, "year": "2024", "cover": null, "rating": null})
}

fn shelf_of(title: &str, items: Vec<serde_json::Value>) -> serde_json::Value {
    serde_json::json!({"title": title, "items": items})
}

#[tokio::test]
async fn anime_page_puts_moviebox_anime_shelves_before_4khdhub() {
    let (base, state) = app(None).await;
    state.prime_home_at(
        serde_json::json!({"shelves":[
            shelf_of("Trending Now", vec![anime_card("moviebox", "x")]),
            shelf_of("Popular Anime", vec![anime_card("moviebox", "a1"), anime_card("moviebox", "a2")])]}),
        std::time::Instant::now(),
    );
    state.prime_anime(vec![shelf_of(
        "4KHDHub · Trending anime",
        vec![
            anime_card("fourkhdhub", "/k1/"),
            anime_card("moviebox", "a2"),
        ],
    )]);
    let j: serde_json::Value = client()
        .get(format!("{base}/api/anime"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let titles: Vec<&str> = j["shelves"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["title"].as_str().unwrap())
        .collect();
    assert_eq!(
        titles,
        ["Popular Anime", "4KHDHub · Trending anime"],
        "non-anime rows left out"
    );
    // a2 was already shown, so only the 4KHDHub title remains in the second shelf.
    assert_eq!(j["shelves"][1]["items"].as_array().unwrap().len(), 1);
    assert!(j["notice"].is_null(), "MovieBox contributed, so no notice");
}

#[tokio::test]
async fn anime_page_works_from_4khdhub_alone_when_moviebox_is_down() {
    let (base, state) = app(None).await;
    state.prime_home_at(
        serde_json::json!({"shelves": []}),
        std::time::Instant::now() - std::time::Duration::from_secs(3600),
    );
    state.note_moviebox::<()>(&Err("All hosts exhausted".into()));
    state.prime_anime(vec![shelf_of(
        "4KHDHub · Animation",
        vec![anime_card("fourkhdhub", "/k2/")],
    )]);
    let r = client()
        .get(format!("{base}/api/anime"))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    let j: serde_json::Value = r.json().await.unwrap();
    assert_eq!(j["shelves"][0]["title"], "4KHDHub · Animation");
    assert!(
        j["notice"].as_str().unwrap().contains("4KHDHub only"),
        "{j}"
    );
}
