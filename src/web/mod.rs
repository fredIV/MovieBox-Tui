//! Browser front end for MovieBox-Tui: the same engine as the terminal app,
//! served over HTTP so a phone or tablet can browse and play from a URL.

pub mod discovery;
pub mod normalize;
pub mod proxy;
pub mod streams;
pub mod transcode;
pub mod vtt;

use crate::{
    favorites::{FavoriteItem, FavoritesManager},
    history::{HistoryManager, WatchHistoryItem},
    providers::models::ProviderKind,
    service::MovieBoxService,
};
use axum::{
    Json, Router,
    extract::{Query, Request, State},
    http::{HeaderValue, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use proxy::Target;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    net::SocketAddr,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

/// Favorites and history are whole files read, changed and rewritten. Two requests doing
/// that at once (two tabs, a device each) would lose one update, so they take turns.
static STORE_LOCK: Mutex<()> = Mutex::new(());

fn store_lock() -> std::sync::MutexGuard<'static, ()> {
    STORE_LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

const MAX_TARGETS: usize = 300;
const COOLDOWN: Duration = Duration::from_secs(90);
const MAX_COOLDOWN: Duration = Duration::from_secs(30 * 60);
const API_CACHE_TTL: Duration = Duration::from_secs(10 * 60);
const MAX_API_CACHE: usize = 200;
const MAX_STREAM_CACHES: usize = 50;
const STREAM_CACHE_TTL: Duration = Duration::from_secs(10 * 60);
const COOKIE: &str = "mb_token";

/// A video host's refusal of a link.
#[derive(Debug, Clone, PartialEq)]
pub struct Refusal {
    pub status: u16,
    /// Start of the host's reply, which often says why.
    pub detail: String,
}

pub struct WebState {
    pub service: MovieBoxService,
    pub token: Option<String>,
    pub proxy_client: reqwest::Client,
    targets: Mutex<HashMap<String, (Instant, Target)>>,
    stream_cache: Mutex<HashMap<String, (Instant, Vec<Value>)>>,
    transcodes: Mutex<HashMap<String, Arc<transcode::Session>>>,
    home_cache: Mutex<Option<(Instant, Value)>>,
    /// After MovieBox refuses everything, stop asking for a while: hammering a
    /// host that is blocking us only prolongs the block.
    moviebox_cooldown: Mutex<(Option<Instant>, u32)>,
    /// Search and details responses, to avoid repeating identical requests.
    api_cache: Mutex<HashMap<String, (Instant, Value)>>,
    /// At most a couple of MovieBox calls at once.
    moviebox_gate: tokio::sync::Semaphore,
    diagnose_cache: Mutex<Option<(Instant, Value)>>,
    /// Homepage shelves from non-MovieBox sources, used when MovieBox is unavailable.
    fallback_cache: Mutex<Option<(Instant, Vec<Value>)>>,
    anime_cache: Mutex<Option<(Instant, Vec<Value>)>>,
    /// Port this server listens on (0 until serving), so ffmpeg can read through it.
    local_port: std::sync::atomic::AtomicU16,
}

impl WebState {
    pub fn new(service: MovieBoxService, token: Option<String>) -> Self {
        Self {
            service,
            token: token.filter(|t| !t.is_empty()),
            proxy_client: reqwest::Client::builder()
                .connect_timeout(Duration::from_secs(15))
                .build()
                .unwrap_or_default(),
            targets: Mutex::new(HashMap::new()),
            stream_cache: Mutex::new(HashMap::new()),
            transcodes: Mutex::new(HashMap::new()),
            home_cache: Mutex::new(load_home_cache()),
            moviebox_cooldown: Mutex::new((None, 0)),
            api_cache: Mutex::new(HashMap::new()),
            moviebox_gate: tokio::sync::Semaphore::new(2),
            diagnose_cache: Mutex::new(None),
            fallback_cache: Mutex::new(None),
            anime_cache: Mutex::new(None),
            local_port: std::sync::atomic::AtomicU16::new(0),
        }
    }

    /// Seconds left before MovieBox may be contacted again, if cooling down.
    pub fn cooldown_left(&self) -> Option<u64> {
        let until = self.moviebox_cooldown.lock().unwrap().0?;
        let now = Instant::now();
        (until > now).then(|| (until - now).as_secs() + 1)
    }

    /// Records a MovieBox result. A total failure starts a cool-down that doubles
    /// with each consecutive failure; a success clears it.
    pub fn note_moviebox<T>(&self, result: &Result<T, String>) {
        let mut guard = self.moviebox_cooldown.lock().unwrap();
        match result {
            Err(e) if e.to_ascii_lowercase().contains("exhausted") => {
                guard.1 += 1;
                let wait = COOLDOWN
                    .saturating_mul(1 << (guard.1 - 1).min(8))
                    .min(MAX_COOLDOWN);
                guard.0 = Some(Instant::now() + wait);
            }
            Ok(_) => *guard = (None, 0),
            _ => {}
        }
    }

    /// Waits for one of the few MovieBox request slots.
    pub async fn moviebox_slot(&self) -> tokio::sync::SemaphorePermit<'_> {
        self.moviebox_gate
            .acquire()
            .await
            .expect("semaphore is never closed")
    }

    pub fn cached_json(&self, key: &str) -> Option<Value> {
        let map = self.api_cache.lock().unwrap();
        map.get(key)
            .filter(|(at, _)| at.elapsed() < API_CACHE_TTL)
            .map(|(_, v)| v.clone())
    }

    pub fn store_json(&self, key: String, value: Value) {
        let mut map = self.api_cache.lock().unwrap();
        map.retain(|_, (at, _)| at.elapsed() < API_CACHE_TTL);
        if map.len() >= MAX_API_CACHE {
            if let Some(oldest) = map
                .iter()
                .min_by_key(|(_, (t, _))| *t)
                .map(|(k, _)| k.clone())
            {
                map.remove(&oldest);
            }
        }
        map.insert(key, (Instant::now(), value));
    }

    pub fn local_port(&self) -> u16 {
        self.local_port.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Checks that the video host will serve this link, trying the request styles the
    /// terminal app itself uses: no User-Agent (its downloader) and `Mozilla/5.0` (its
    /// relay), each as a one-byte range and as the open-ended range players send.
    /// Returns the headers to add to the source for the style that worked (empty, or
    /// a User-Agent); `Err` is an HTTP refusal (for example 410 for an expired signed
    /// link) with the start of the host's reply. Network trouble is left for the real
    /// request to report.
    pub async fn preflight(
        &self,
        url: &str,
        headers: &[(String, String)],
    ) -> Result<Vec<(String, String)>, Refusal> {
        let has_ua = headers
            .iter()
            .any(|(k, _)| k.eq_ignore_ascii_case("user-agent"));
        let uas: Vec<Option<String>> = if has_ua {
            vec![None]
        } else if let Some(forced) = proxy::stream_user_agent() {
            vec![Some(forced)]
        } else {
            vec![None, Some("Mozilla/5.0".to_string())]
        };
        let mut first: Option<Refusal> = None;
        for ua in uas {
            for range in ["bytes=0-0", "bytes=0-"] {
                let mut req = self
                    .proxy_client
                    .get(url)
                    .header(header::RANGE, range)
                    .timeout(Duration::from_secs(15));
                for (k, v) in headers {
                    req = req.header(k.as_str(), v.as_str());
                }
                if let Some(ua) = &ua {
                    req = req.header(header::USER_AGENT, ua.as_str());
                }
                match req.send().await {
                    Ok(r) if r.status().is_success() => {
                        return Ok(ua
                            .map(|u| vec![("User-Agent".to_string(), u)])
                            .unwrap_or_default());
                    }
                    Ok(r) => {
                        let status = r.status().as_u16();
                        let body = r.text().await.unwrap_or_default();
                        let detail: String = body
                            .split_whitespace()
                            .collect::<Vec<_>>()
                            .join(" ")
                            .chars()
                            .take(200)
                            .collect();
                        log::warn!(
                            "web: stream host answered {status} (UA {ua:?}, Range {range}): {detail}"
                        );
                        first.get_or_insert(Refusal { status, detail });
                    }
                    Err(_) => return Ok(Vec::new()),
                }
            }
        }
        Err(first.expect("a refusal was recorded"))
    }

    /// Test hook: pretend the MovieBox homepage was fetched at `at`.
    #[doc(hidden)]
    pub fn prime_home_at(&self, value: Value, at: Instant) {
        *self.home_cache.lock().unwrap() = Some((at, value));
    }

    /// Test hook: pretend the anime shelves were just fetched.
    #[doc(hidden)]
    pub fn prime_anime(&self, shelves: Vec<Value>) {
        *self.anime_cache.lock().unwrap() = Some((Instant::now(), shelves));
    }

    /// Test hook: pretend the fallback shelves were just fetched.
    #[doc(hidden)]
    pub fn prime_fallback(&self, shelves: Vec<Value>) {
        *self.fallback_cache.lock().unwrap() = Some((Instant::now(), shelves));
    }

    /// Stores a homepage in memory and on disk (so a restart doesn't re-request it).
    pub fn prime_home(&self, value: Value) {
        save_home_cache(&value);
        *self.home_cache.lock().unwrap() = Some((Instant::now(), value));
    }

    pub fn register(&self, target: Target) -> String {
        let token = random_token();
        let mut map = self.targets.lock().unwrap();
        if map.len() >= MAX_TARGETS {
            if let Some(oldest) = map
                .iter()
                .min_by_key(|(_, (t, _))| *t)
                .map(|(k, _)| k.clone())
            {
                map.remove(&oldest);
            }
        }
        map.insert(token.clone(), (Instant::now(), target));
        token
    }

    /// Starts an ffmpeg conversion, evicting the oldest when too many run.
    pub async fn start_transcode(
        &self,
        url: &str,
        headers: &[(String, String)],
        opts: &transcode::Options,
    ) -> Result<(String, Arc<transcode::Session>), String> {
        let token = random_token();
        // ffmpeg reads through this server's own stream proxy, so it asks the video host
        // exactly the way the browser path does (and failures are logged in one place).
        let port = self.local_port.load(std::sync::atomic::Ordering::Relaxed);
        let (feed_url, feed_headers) = if port == 0 {
            (url.to_string(), headers.to_vec())
        } else {
            let tok = self.register(Target {
                url: url.to_string(),
                headers: headers.to_vec(),
            });
            let auth = self
                .token
                .iter()
                .map(|t| ("Authorization".to_string(), format!("Bearer {t}")))
                .collect();
            (format!("http://127.0.0.1:{port}/stream/{tok}"), auth)
        };
        let session = Arc::new(transcode::start(&feed_url, &feed_headers, &token, opts).await?);
        let mut map = self.transcodes.lock().unwrap();
        while map.len() >= transcode::MAX_SESSIONS {
            let Some(oldest) = map
                .iter()
                .min_by_key(|(_, s)| s.started)
                .map(|(k, _)| k.clone())
            else {
                break;
            };
            map.remove(&oldest);
        }
        map.insert(token.clone(), session.clone());
        Ok((token, session))
    }

    pub fn stop_transcode(&self, token: &str) {
        self.transcodes.lock().unwrap().remove(token);
    }

    pub fn session(&self, token: &str) -> Option<Arc<transcode::Session>> {
        self.transcodes.lock().unwrap().get(token).cloned()
    }

    pub fn target(&self, token: &str) -> Option<Target> {
        self.targets
            .lock()
            .unwrap()
            .get(token)
            .map(|(_, t)| t.clone())
    }

    fn cached_items(&self, key: &str) -> Option<Vec<Value>> {
        let map = self.stream_cache.lock().unwrap();
        map.get(key)
            .filter(|(at, _)| at.elapsed() < STREAM_CACHE_TTL)
            .map(|(_, items)| items.clone())
    }

    fn cache_items(&self, key: String, items: Vec<Value>) {
        let mut map = self.stream_cache.lock().unwrap();
        map.retain(|_, (at, _)| at.elapsed() < STREAM_CACHE_TTL);
        if map.len() >= MAX_STREAM_CACHES {
            if let Some(oldest) = map
                .iter()
                .min_by_key(|(_, (t, _))| *t)
                .map(|(k, _)| k.clone())
            {
                map.remove(&oldest);
            }
        }
        map.insert(key, (Instant::now(), items));
    }
}

fn home_cache_path() -> std::path::PathBuf {
    crate::config::cache_dir().join("web_home.json")
}

fn save_home_cache(value: &Value) {
    let saved = json!({ "saved_at": now(), "value": value });
    if let Ok(bytes) = serde_json::to_vec(&saved) {
        let _ = crate::cache::atomic_write_file(&home_cache_path(), &bytes);
    }
}

/// The last homepage, aged by how long ago it was saved so a recent one counts as fresh.
fn load_home_cache() -> Option<(Instant, Value)> {
    let text = std::fs::read_to_string(home_cache_path()).ok()?;
    let saved: Value = serde_json::from_str(&text).ok()?;
    let age = now().saturating_sub(saved.get("saved_at")?.as_u64()?);
    let at = Instant::now().checked_sub(Duration::from_secs(age))?;
    Some((at, saved.get("value")?.clone()))
}

fn random_token() -> String {
    use rand::RngExt;
    let mut rng = rand::rng();
    (0..24)
        .map(|_| format!("{:02x}", rng.random::<u8>()))
        .collect()
}

struct ApiError(StatusCode, String);

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.0, Json(json!({ "error": self.1 }))).into_response()
    }
}

type ApiResult = Result<Json<Value>, ApiError>;

fn bad(msg: impl Into<String>) -> ApiError {
    ApiError(StatusCode::BAD_REQUEST, msg.into())
}

fn friendly(msg: String) -> String {
    let lower = msg.to_ascii_lowercase();
    if lower.contains("exhausted")
        || lower.contains("error sending request")
        || lower.contains("timed out")
    {
        format!(
            "MovieBox refused the connection. A 403 usually means \"Service not available in current region\": MovieBox doesn't serve the country this connection appears to come from, so check where your internet or VPN exits. Otherwise check the connection. Open /api/diagnose on this server to see exactly what MovieBox answers. Other sources (4KHDHub, BDIX) don't use MovieBox. Log: {}",
            crate::logging::display_path()
        )
    } else {
        msg
    }
}

fn upstream(msg: impl Into<String>) -> ApiError {
    ApiError(StatusCode::BAD_GATEWAY, friendly(msg.into()))
}

fn provider_of(name: &str) -> Result<ProviderKind, ApiError> {
    ProviderKind::parse(name).ok_or_else(|| bad(format!("unknown provider '{name}'")))
}

// ---- auth -----------------------------------------------------------------

fn eq_const_time(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

fn cookie_value(headers: &axum::http::HeaderMap, name: &str) -> Option<String> {
    headers
        .get(header::COOKIE)?
        .to_str()
        .ok()?
        .split(';')
        .filter_map(|p| p.trim().split_once('='))
        .find(|(k, _)| *k == name)
        .map(|(_, v)| v.to_string())
}

async fn auth(State(state): State<Arc<WebState>>, req: Request, next: Next) -> Response {
    let Some(expected) = state.token.as_deref() else {
        return next.run(req).await;
    };
    let from_query = req.uri().query().and_then(|q| {
        q.split('&')
            .filter_map(|p| p.split_once('='))
            .find(|(k, _)| *k == "token")
            .map(|(_, v)| v.to_string())
    });
    let from_cookie = cookie_value(req.headers(), COOKIE);
    let from_bearer = req
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .map(str::to_string);

    let supplied_query = from_query
        .as_deref()
        .is_some_and(|t| eq_const_time(t, expected));
    let ok = supplied_query
        || from_cookie
            .as_deref()
            .is_some_and(|t| eq_const_time(t, expected))
        || from_bearer
            .as_deref()
            .is_some_and(|t| eq_const_time(t, expected));
    if !ok {
        return (
            StatusCode::UNAUTHORIZED,
            "Locked. Open the address printed by the server, which ends in ?token=...",
        )
            .into_response();
    }
    let mut resp = next.run(req).await;
    if supplied_query {
        let cookie =
            format!("{COOKIE}={expected}; Path=/; HttpOnly; SameSite=Lax; Max-Age=31536000");
        if let Ok(v) = HeaderValue::from_str(&cookie) {
            resp.headers_mut().append(header::SET_COOKIE, v);
        }
    }
    resp
}

// ---- static assets --------------------------------------------------------

fn asset(content_type: &'static str, body: &'static str) -> Response {
    (
        [
            (header::CONTENT_TYPE, content_type),
            (header::CACHE_CONTROL, "no-cache"),
        ],
        body,
    )
        .into_response()
}

async fn index() -> Response {
    asset(
        "text/html; charset=utf-8",
        include_str!("assets/index.html"),
    )
}
async fn app_js() -> Response {
    asset(
        "text/javascript; charset=utf-8",
        include_str!("assets/app.js"),
    )
}
async fn style_css() -> Response {
    asset("text/css; charset=utf-8", include_str!("assets/style.css"))
}
async fn manifest() -> Response {
    asset(
        "application/manifest+json",
        include_str!("assets/manifest.webmanifest"),
    )
}
async fn icon() -> Response {
    asset("image/svg+xml", include_str!("assets/icon.svg"))
}
async fn health() -> Json<Value> {
    Json(json!({ "ok": true, "version": env!("CARGO_PKG_VERSION") }))
}

// ---- api ------------------------------------------------------------------

fn cooling_down(state: &WebState, provider: ProviderKind) -> Result<(), ApiError> {
    if provider == ProviderKind::MovieBox {
        if let Some(secs) = state.cooldown_left() {
            return Err(ApiError(
                StatusCode::SERVICE_UNAVAILABLE,
                format!(
                    "MovieBox refused our last requests, so the server is pausing for {secs}s to avoid making a block worse. Try again then."
                ),
            ));
        }
    }
    Ok(())
}

const HOME_FRESH: Duration = Duration::from_secs(5 * 60);
const FALLBACK_FRESH: Duration = Duration::from_secs(15 * 60);

/// Category pages on 4KHDHub used to fill the homepage when MovieBox is down.
const FALLBACK_PLAN: &[(&str, &str)] = &[
    ("Latest movies", "movies"),
    ("Action", "action"),
    ("Comedy", "comedy"),
    ("Drama", "drama"),
    ("Science Fiction", "science-fiction"),
    ("Thriller", "thriller"),
];

/// Fetches each `(title, slug)` category (two at a time), keeping plan order and
/// skipping any that fail or come back empty.
async fn gather_shelves<F, Fut>(plan: &[(&str, &str)], fetch: F) -> Vec<Value>
where
    F: Fn(String) -> Fut,
    Fut: std::future::Future<Output = Result<Value, String>>,
{
    use futures::StreamExt;
    let mut pending = Vec::with_capacity(plan.len());
    for (i, (title, slug)) in plan.iter().enumerate() {
        let request = fetch(slug.to_string());
        let title = title.to_string();
        pending.push(async move {
            (
                i,
                request
                    .await
                    .ok()
                    .and_then(|p| normalize::category_shelf(&title, &p)),
            )
        });
    }
    let mut done: Vec<(usize, Option<Value>)> = futures::stream::iter(pending)
        .buffer_unordered(2)
        .collect()
        .await;
    done.sort_by_key(|(i, _)| *i);
    done.into_iter().filter_map(|(_, shelf)| shelf).collect()
}

async fn fallback_shelves(state: &WebState) -> Vec<Value> {
    if let Some((at, shelves)) = state.fallback_cache.lock().unwrap().as_ref() {
        if at.elapsed() < FALLBACK_FRESH {
            return shelves.clone();
        }
    }
    let shelves = gather_shelves(FALLBACK_PLAN, |slug| async move {
        state.service.fourkhdhub_category(&slug, 1).await
    })
    .await;
    if !shelves.is_empty() {
        *state.fallback_cache.lock().unwrap() = Some((Instant::now(), shelves.clone()));
    }
    shelves
}

/// MovieBox's homepage shelves: the cached copy while fresh, otherwise fetched (which
/// starts the cool-down on total failure).
async fn moviebox_home(state: &WebState) -> Result<Value, ApiError> {
    if let Some((at, value)) = state.home_cache.lock().unwrap().as_ref() {
        if at.elapsed() < HOME_FRESH {
            return Ok(value.clone());
        }
    }
    cooling_down(state, ProviderKind::MovieBox)?;
    let result = {
        let _slot = state.moviebox_slot().await;
        state.service.homepage("2", 1).await
    };
    state.note_moviebox(&result);
    let payload = result.map_err(upstream)?;
    let value = json!({ "shelves": normalize::home_shelves(&payload) });
    state.prime_home(value.clone());
    Ok(value)
}

async fn api_home(State(state): State<Arc<WebState>>) -> ApiResult {
    let cached = state.home_cache.lock().unwrap().clone();
    let failure = match moviebox_home(&state).await {
        Ok(value) => return Ok(Json(value)),
        Err(e) => e,
    };

    // MovieBox is unavailable. Fill the page from other sources, after any older
    // MovieBox shelves we still have.
    let mut shelves: Vec<Value> = cached
        .as_ref()
        .and_then(|(_, v)| v.get("shelves").and_then(|s| s.as_array()).cloned())
        .unwrap_or_default();
    let had_old = !shelves.is_empty();
    let extra = fallback_shelves(&state).await;
    let have_extra = !extra.is_empty();
    shelves.extend(extra);
    if shelves.is_empty() {
        return Err(failure);
    }
    let notice = match (had_old, have_extra) {
        (true, true) => {
            "MovieBox isn't available right now. These are its last shelves, plus 4KHDHub."
        }
        (true, false) => "MovieBox isn't available right now. These are its last shelves.",
        _ => "MovieBox isn't available right now, so this shows 4KHDHub instead.",
    };
    Ok(Json(
        json!({ "shelves": shelves, "fallback": true, "stale": had_old, "notice": notice, "reason": failure.1 }),
    ))
}

const ANIME_PLAN: &[(&str, &str)] = &[("Trending anime", "anime"), ("Animation", "animation")];

/// Anime shelves from 4KHDHub, cached like the other fallback shelves.
async fn anime_shelves_4khd(state: &WebState) -> Vec<Value> {
    if let Some((at, shelves)) = state.anime_cache.lock().unwrap().as_ref() {
        if at.elapsed() < FALLBACK_FRESH {
            return shelves.clone();
        }
    }
    let shelves = gather_shelves(ANIME_PLAN, |slug| async move {
        state.service.fourkhdhub_category(&slug, 1).await
    })
    .await;
    if !shelves.is_empty() {
        *state.anime_cache.lock().unwrap() = Some((Instant::now(), shelves.clone()));
    }
    shelves
}

/// A dedicated anime page: MovieBox's own anime/animation shelves (when it is
/// reachable) followed by 4KHDHub's anime pages. Titles already shown are not repeated.
async fn api_anime(State(state): State<Arc<WebState>>) -> ApiResult {
    let home = moviebox_home(&state).await;
    let mut shelves = normalize::anime_shelves(
        home.as_ref()
            .map(|v| v["shelves"].as_array().cloned().unwrap_or_default())
            .unwrap_or_default(),
    );
    let moviebox_found = !shelves.is_empty();
    shelves.extend(anime_shelves_4khd(&state).await);
    let shelves = normalize::dedupe_shelves(shelves);
    if shelves.is_empty() {
        return Err(match home {
            Err(e) => e,
            Ok(_) => ApiError(
                StatusCode::NOT_FOUND,
                "No anime shelves are available right now. Try searching for a title.".into(),
            ),
        });
    }
    let notice = (!moviebox_found).then_some(match home {
        Err(_) => "MovieBox isn't available right now, so this shows 4KHDHub only.",
        Ok(_) => "MovieBox has no anime shelves at the moment, so this shows 4KHDHub.",
    });
    Ok(Json(json!({ "shelves": shelves, "notice": notice })))
}

#[derive(Deserialize)]
struct SearchQuery {
    q: String,
    provider: Option<String>,
}

/// One source's search, cached; MovieBox is also subject to its cool-down.
async fn search_one(
    state: &WebState,
    provider: ProviderKind,
    query: &str,
) -> Result<Value, ApiError> {
    let key = format!("search|{}|{}", provider.cache_key(), query.to_lowercase());
    if let Some(hit) = state.cached_json(&key) {
        return Ok(hit);
    }
    cooling_down(state, provider)?;
    let result = {
        let _slot = (provider == ProviderKind::MovieBox).then_some(state.moviebox_slot().await);
        state.service.search(provider, query, 1).await
    };
    if provider == ProviderKind::MovieBox {
        state.note_moviebox(&result);
    }
    let payload = result.map_err(upstream)?;
    let out = json!({ "items": normalize::search_cards(&payload, provider) });
    state.store_json(key, out.clone());
    Ok(out)
}

const SEARCH_TIMEOUT: Duration = Duration::from_secs(20);

/// Searches every source at once. A source that fails or is slow shows its own error
/// and doesn't hold up or spoil the others.
async fn search_all(state: &WebState, query: &str) -> Value {
    let searches = ProviderKind::ENABLED.iter().map(|&provider| async move {
        let outcome = match tokio::time::timeout(SEARCH_TIMEOUT, search_one(state, provider, query)).await {
            Ok(r) => r,
            Err(_) => Err(ApiError(StatusCode::GATEWAY_TIMEOUT, format!("{} took too long to answer.", provider.label()))),
        };
        match outcome {
            Ok(v) => json!({ "provider": provider.cache_key(), "label": provider.label(), "items": v["items"] }),
            Err(e) => json!({ "provider": provider.cache_key(), "label": provider.label(), "items": [], "error": e.1 }),
        }
    });
    json!({ "groups": futures::future::join_all(searches).await })
}

async fn api_search(State(state): State<Arc<WebState>>, Query(q): Query<SearchQuery>) -> ApiResult {
    let query = q.q.trim();
    let which = q.provider.as_deref().unwrap_or("moviebox");
    if query.is_empty() {
        return Ok(Json(if which == "all" {
            json!({ "groups": [] })
        } else {
            json!({ "items": [] })
        }));
    }
    if which == "all" {
        return Ok(Json(search_all(&state, query).await));
    }
    Ok(Json(search_one(&state, provider_of(which)?, query).await?))
}

#[derive(Deserialize)]
struct IdQuery {
    provider: String,
    id: String,
}

fn identity_for<'a>(
    provider: &'a str,
    id: &'a str,
    title: &'a str,
    stype: i64,
    year: &'a str,
) -> crate::models::SubjectIdentity<'a> {
    crate::models::SubjectIdentity {
        provider,
        subject_id: id,
        title,
        stype,
        release_year: year,
    }
}

async fn api_details(State(state): State<Arc<WebState>>, Query(q): Query<IdQuery>) -> ApiResult {
    let provider = provider_of(&q.provider)?;
    let key = format!("details|{}|{}", provider.cache_key(), q.id);
    let payload = match state.cached_json(&key) {
        Some(hit) => hit,
        None => {
            cooling_down(&state, provider)?;
            let result = {
                let _slot =
                    (provider == ProviderKind::MovieBox).then_some(state.moviebox_slot().await);
                state.service.details(provider, &q.id).await
            };
            if provider == ProviderKind::MovieBox {
                state.note_moviebox(&result);
            }
            let payload = result.map_err(upstream)?;
            state.store_json(key, payload.clone());
            payload
        }
    };
    let mut view = normalize::details_view(provider, &q.id, &payload);
    let favs = FavoritesManager::new();
    let favorite = favs.is_favorite(&identity_for(
        provider.cache_key(),
        &q.id,
        view["title"].as_str().unwrap_or(""),
        view["stype"].as_i64().unwrap_or(1),
        view["year"].as_str().unwrap_or(""),
    ));
    view["favorite"] = json!(favorite);
    view["watched"] = json!(HistoryManager::new().watched_episodes(provider.cache_key(), &q.id));
    Ok(Json(view))
}

#[derive(Deserialize)]
struct StreamQuery {
    provider: String,
    id: String,
    #[serde(default)]
    season: usize,
    #[serde(default)]
    episode: usize,
    #[serde(default)]
    refresh: bool,
}

fn stream_key(provider: ProviderKind, id: &str, season: usize, episode: usize) -> String {
    format!("{}|{id}|{season}|{episode}", provider.cache_key())
}

async fn items_cached(
    state: &WebState,
    provider: ProviderKind,
    id: &str,
    season: usize,
    episode: usize,
    refresh: bool,
) -> Result<Vec<Value>, ApiError> {
    let key = stream_key(provider, id, season, episode);
    if !refresh {
        if let Some(items) = state.cached_items(&key) {
            return Ok(items);
        }
    }
    cooling_down(state, provider)?;
    let result = {
        let _slot = (provider == ProviderKind::MovieBox).then_some(state.moviebox_slot().await);
        streams::items(state, provider, id, season, episode).await
    };
    if provider == ProviderKind::MovieBox {
        state.note_moviebox(&result);
    }
    let items = result.map_err(upstream)?;
    state.cache_items(key, items.clone());
    Ok(items)
}

async fn api_streams(
    State(state): State<Arc<WebState>>,
    Query(q): Query<StreamQuery>,
) -> ApiResult {
    let provider = provider_of(&q.provider)?;
    let items = items_cached(&state, provider, &q.id, q.season, q.episode, q.refresh).await?;
    Ok(Json(
        json!({ "options": normalize::stream_options(&items) }),
    ))
}

#[derive(Deserialize)]
struct PlayBody {
    provider: String,
    id: String,
    #[serde(default)]
    season: usize,
    #[serde(default)]
    episode: usize,
    index: usize,
    #[serde(default)]
    transcode: bool,
    #[serde(default)]
    audio: Option<usize>,
    #[serde(default)]
    start_at: f64,
}

async fn api_play(State(state): State<Arc<WebState>>, Json(body): Json<PlayBody>) -> ApiResult {
    let provider = provider_of(&body.provider)?;
    // Signed links expire, and the cached stream list may be minutes old. If the host
    // refuses the link, fetch the list again once and retry before giving up.
    let mut refresh = false;
    let (item, source) = loop {
        let items = items_cached(
            &state,
            provider,
            &body.id,
            body.season,
            body.episode,
            refresh,
        )
        .await?;
        let item = items
            .get(body.index)
            .cloned()
            .ok_or_else(|| bad("no such stream option"))?;
        let source = streams::resolve(&state, provider, &item)
            .await
            .map_err(upstream)?;
        match state.preflight(&source.url, &source.headers).await {
            Ok(extra) => {
                let mut source = source;
                source.headers.extend(extra); // the request style the host accepted
                break (item, source);
            }
            Err(refusal) if !refresh => {
                log::info!(
                    "web: host answered {} for a stream link, refreshing the source list",
                    refusal.status
                );
                refresh = true;
            }
            Err(refusal) => {
                let said = if refusal.detail.is_empty() {
                    String::new()
                } else {
                    format!(" It said: \"{}\".", refusal.detail)
                };
                return Err(ApiError(
                    StatusCode::BAD_GATEWAY,
                    format!(
                        "The video host refused this link (HTTP {}).{said} It may have expired or be blocked from this network. Go back and pick the source again, or choose another quality.",
                        refusal.status
                    ),
                ));
            }
        }
    };
    let filename = item.get("fileName").and_then(|f| f.as_str());
    let convert = body.transcode || transcode::needs_transcode(&source.url, filename);
    let mut conversion = Value::Null;
    let (url, session) = if convert {
        let opts = transcode::Options {
            audio: body.audio,
            start_at: body.start_at,
        };
        let (token, sess) = state
            .start_transcode(&source.url, &source.headers, &opts)
            .await
            .map_err(upstream)?;
        let info = sess.info();
        conversion = json!({
            "seekable": info.seekable,
            "duration": info.duration,
            "encoder": info.encoder,
            "has_subs": info.has_subs,
            "selected_audio": info.selected_audio,
            "audio": info.audio.iter().map(|t| json!({ "index": t.index, "label": t.label, "lang": t.lang })).collect::<Vec<_>>(),
        });
        (format!("/hls/{token}/index.m3u8"), Some(token))
    } else {
        let tok = state.register(Target {
            url: source.url.clone(),
            headers: source.headers.clone(),
        });
        (format!("/stream/{tok}"), None)
    };

    let mut subtitles = Vec::new();
    if provider == ProviderKind::MovieBox {
        if let Some(rid) = item.get("resourceId").and_then(|r| r.as_str()) {
            let fetched = tokio::time::timeout(
                Duration::from_secs(8),
                state.service.client.get_ext_captions(&body.id, rid),
            )
            .await;
            if let Ok(Ok(payload)) = fetched {
                for (label, link) in crate::service::caption_options(&payload) {
                    if link.is_empty() {
                        continue;
                    }
                    let tok = state.register(Target {
                        url: link,
                        headers: Vec::new(),
                    });
                    subtitles.push(json!({ "label": label, "url": format!("/sub/{tok}") }));
                }
            }
        }
    }
    Ok(Json(
        json!({ "url": url, "label": source.source_label, "subtitles": subtitles,
        "converted": convert, "session": session, "conversion": conversion }),
    ))
}

#[derive(Deserialize)]
struct StopBody {
    session: String,
}

const DIAGNOSE_EVERY: Duration = Duration::from_secs(30);

/// One test request per MovieBox host and what each answered. Rate-limited, and
/// the last result is returned if asked again within 30 s, so using this page
/// can't itself cause trouble.
async fn api_diagnose(State(state): State<Arc<WebState>>) -> ApiResult {
    if let Some((at, value)) = state.diagnose_cache.lock().unwrap().as_ref() {
        if at.elapsed() < DIAGNOSE_EVERY {
            return Ok(Json(value.clone()));
        }
    }
    let (user_agent, has_token) = state.service.client.identity_summary();
    let hosts = state.service.client.probe_hosts().await;
    let value = json!({
        "note": "403 on every host with a short body usually means the request or IP is being refused. A JSON body with a code is an API-level answer.",
        "cooldown_seconds": state.cooldown_left(),
        "client": { "user_agent": user_agent, "has_session_token": has_token },
        "hosts": hosts,
        "version": env!("CARGO_PKG_VERSION"),
    });
    *state.diagnose_cache.lock().unwrap() = Some((Instant::now(), value.clone()));
    Ok(Json(value))
}

async fn api_stop(State(state): State<Arc<WebState>>, Json(body): Json<StopBody>) -> Json<Value> {
    state.stop_transcode(&body.session);
    Json(json!({ "ok": true }))
}

async fn hls_file(
    State(state): State<Arc<WebState>>,
    axum::extract::Path((token, file)): axum::extract::Path<(String, String)>,
) -> Response {
    let Some(session) = state.session(&token) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    match session.serve(&file).await {
        Some((content_type, bytes)) => {
            let cache = if file.ends_with(".m3u8") {
                "no-cache"
            } else {
                "max-age=3600"
            };
            (
                [
                    (header::CONTENT_TYPE, content_type),
                    (header::CACHE_CONTROL, cache),
                ],
                bytes,
            )
                .into_response()
        }
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

#[derive(Deserialize)]
struct SessionQuery {
    session: String,
}

/// Subtitles extracted from the file being converted. `done` is false while
/// extraction is still running.
async fn api_session(
    State(state): State<Arc<WebState>>,
    Query(q): Query<SessionQuery>,
) -> ApiResult {
    let session = state
        .session(&q.session)
        .ok_or_else(|| ApiError(StatusCode::NOT_FOUND, "unknown session".into()))?;
    let (done, tracks) = session.subtitles();
    Ok(Json(json!({
        "done": done,
        "subs": tracks.iter().map(|(t, file)| json!({
            "label": t.label, "lang": t.lang, "url": format!("/hls/{}/{file}", q.session),
        })).collect::<Vec<_>>(),
    })))
}

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

async fn api_favorites() -> Json<Value> {
    let favs = FavoritesManager::new();
    let mut items: Vec<&FavoriteItem> = favs.items.iter().collect();
    items.sort_by_key(|f| std::cmp::Reverse(f.added_at));
    Json(json!({ "items": items.iter().map(|f| json!({
        "provider": f.provider, "id": f.subject_id, "title": f.title,
        "cover": f.cover_url, "stype": f.stype, "year": f.release_year,
    })).collect::<Vec<_>>() }))
}

#[derive(Deserialize)]
struct CardBody {
    provider: String,
    id: String,
    title: String,
    #[serde(default)]
    cover: Option<String>,
    #[serde(default = "one")]
    stype: i64,
    #[serde(default)]
    year: String,
}

fn one() -> i64 {
    1
}

async fn api_favorite_toggle(Json(body): Json<CardBody>) -> ApiResult {
    let provider = provider_of(&body.provider)?;
    let _lock = store_lock();
    let mut favs = FavoritesManager::new();
    let favorite = favs.toggle(FavoriteItem {
        provider: provider.cache_key().to_string(),
        subject_id: body.id,
        title: body.title,
        cover_url: body.cover,
        stype: body.stype,
        release_year: body.year,
        added_at: now(),
    });
    Ok(Json(json!({ "favorite": favorite })))
}

async fn api_history() -> Json<Value> {
    let history = HistoryManager::new();
    let mut items: Vec<&WatchHistoryItem> = history
        .recent
        .iter()
        .filter(|i| i.is_in_progress())
        .collect();
    items.sort_by_key(|h| std::cmp::Reverse(h.timestamp));
    Json(json!({ "items": items.iter().take(30).map(|h| json!({
        "provider": h.provider, "id": h.subject_id, "title": h.title, "cover": h.cover_url,
        "stype": h.stype, "year": h.release_year, "season": h.season, "episode": h.episode,
        "progress": h.progress_seconds, "duration": h.duration_seconds,
    })).collect::<Vec<_>>() }))
}

#[derive(Deserialize)]
struct WatchedBody {
    #[serde(flatten)]
    card: CardBody,
    /// `[season, episode]` pairs; a movie is `[0, 1]`.
    episodes: Vec<(usize, usize)>,
    watched: bool,
}

/// Marks episodes (or a movie) watched or not.
async fn api_watched(Json(body): Json<WatchedBody>) -> ApiResult {
    let provider = provider_of(&body.card.provider)?;
    if body.episodes.is_empty() || body.episodes.len() > 500 {
        return Err(bad("episodes must hold between 1 and 500 entries"));
    }
    let _lock = store_lock();
    let mut history = HistoryManager::new();
    for (season, episode) in &body.episodes {
        if body.watched {
            history.mark_watched(WatchHistoryItem {
                provider: provider.cache_key().to_string(),
                subject_id: body.card.id.clone(),
                title: body.card.title.clone(),
                cover_url: body.card.cover.clone(),
                stype: body.card.stype,
                release_year: body.card.year.clone(),
                season: *season,
                episode: *episode,
                timestamp: now(),
                duration_seconds: None,
                progress_seconds: 0,
                completed: true,
            });
        } else {
            history.remove(provider.cache_key(), &body.card.id, *season, *episode);
        }
    }
    history.save();
    Ok(Json(
        json!({ "watched": history.watched_episodes(provider.cache_key(), &body.card.id) }),
    ))
}

#[derive(Deserialize)]
struct RemoveHistoryBody {
    provider: String,
    id: String,
    #[serde(default)]
    season: usize,
    #[serde(default = "one_usize")]
    episode: usize,
}

fn one_usize() -> usize {
    1
}

/// Takes an item off Continue Watching.
async fn api_history_remove(Json(body): Json<RemoveHistoryBody>) -> ApiResult {
    let provider = provider_of(&body.provider)?;
    let _lock = store_lock();
    HistoryManager::new().remove(provider.cache_key(), &body.id, body.season, body.episode);
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize)]
struct ProgressBody {
    #[serde(flatten)]
    card: CardBody,
    #[serde(default)]
    season: usize,
    #[serde(default)]
    episode: usize,
    progress: u64,
    #[serde(default)]
    duration: Option<u64>,
}

async fn api_progress(Json(body): Json<ProgressBody>) -> ApiResult {
    let provider = provider_of(&body.card.provider)?;
    let completed = body
        .duration
        .filter(|d| *d > 0)
        .is_some_and(|d| body.progress as f64 >= d as f64 * 0.90);
    let item = WatchHistoryItem {
        provider: provider.cache_key().to_string(),
        subject_id: body.card.id,
        title: body.card.title,
        cover_url: body.card.cover,
        stype: body.card.stype,
        release_year: body.card.year,
        season: body.season,
        episode: body.episode,
        timestamp: now(),
        duration_seconds: body.duration,
        progress_seconds: body.progress,
        completed,
    };
    let _lock = store_lock();
    HistoryManager::new().update_progress(item, body.progress, body.duration, completed);
    Ok(Json(json!({ "ok": true })))
}

// ---- wiring ---------------------------------------------------------------

pub fn router(state: Arc<WebState>) -> Router {
    Router::new()
        .route("/", get(index))
        .route("/app.js", get(app_js))
        .route("/style.css", get(style_css))
        .route("/manifest.webmanifest", get(manifest))
        .route("/icon.svg", get(icon))
        .route("/api/health", get(health))
        .route("/api/home", get(api_home))
        .route("/api/anime", get(api_anime))
        .route("/api/search", get(api_search))
        .route("/api/details", get(api_details))
        .route("/api/streams", get(api_streams))
        .route("/api/play", post(api_play))
        .route("/api/diagnose", get(api_diagnose))
        .route("/api/stop", post(api_stop))
        .route("/api/session", get(api_session))
        .route("/hls/{token}/{file}", get(hls_file))
        .route("/api/favorites", get(api_favorites))
        .route("/api/favorites/toggle", post(api_favorite_toggle))
        .route("/api/history", get(api_history))
        .route("/api/history/remove", post(api_history_remove))
        .route("/api/watched", post(api_watched))
        .route("/api/progress", post(api_progress))
        .route("/stream/{token}", get(proxy::stream))
        .route("/sub/{token}", get(proxy::subtitle))
        .layer(middleware::from_fn_with_state(state.clone(), auth))
        .with_state(state)
}

/// Private IPv4 addresses worth offering to other devices, best first: home-network
/// ranges (192.168.x.x) before the 10.x and 172.16-31.x ranges that VPN adapters tend
/// to use. Loopback and link-local addresses are dropped.
pub fn rank_addresses(
    mut addrs: Vec<(String, std::net::Ipv4Addr)>,
) -> Vec<(String, std::net::Ipv4Addr)> {
    let cgnat =
        |ip: &std::net::Ipv4Addr| matches!(ip.octets(), [100, b, ..] if (64..=127).contains(&b)); // e.g. Tailscale
    addrs.retain(|(_, ip)| {
        !ip.is_loopback()
            && !ip.is_link_local()
            && !ip.is_unspecified()
            && (ip.is_private() || cgnat(ip))
    });
    let rank = |ip: &std::net::Ipv4Addr| match ip.octets() {
        [192, 168, ..] => 0,
        [172, b, ..] if (16..=31).contains(&b) => 2,
        [100, ..] => 3,
        _ => 1,
    };
    addrs.sort_by_key(|(_, ip)| rank(ip));
    addrs
}

/// This computer's usable network addresses with their adapter names.
pub fn lan_addresses() -> Vec<(String, std::net::Ipv4Addr)> {
    let found = if_addrs::get_if_addrs()
        .unwrap_or_default()
        .into_iter()
        .filter_map(|i| match i.addr {
            if_addrs::IfAddr::V4(v4) => Some((i.name, v4.ip)),
            _ => None,
        })
        .collect();
    rank_addresses(found)
}

impl WebState {
    /// Stops every conversion and removes its files.
    pub fn shutdown(&self) {
        self.transcodes.lock().unwrap().clear();
    }
}

pub async fn serve(addr: SocketAddr, state: Arc<WebState>) -> std::io::Result<()> {
    let listener = tokio::net::TcpListener::bind(addr).await?;
    serve_listener(listener, state).await
}

pub async fn serve_listener(
    listener: tokio::net::TcpListener,
    state: Arc<WebState>,
) -> std::io::Result<()> {
    if let Ok(local) = listener.local_addr() {
        state
            .local_port
            .store(local.port(), std::sync::atomic::Ordering::Relaxed);
    }
    axum::serve(listener, router(state)).await
}

/// Like [`serve`], but returns normally when Ctrl+C is pressed (so the process exits
/// with status 0) after stopping any conversions. Open video connections don't hold
/// the shutdown up.
pub async fn serve_until_ctrl_c(addr: SocketAddr, state: Arc<WebState>) -> std::io::Result<()> {
    let listener = tokio::net::TcpListener::bind(addr).await?;
    let result = tokio::select! {
        r = serve_listener(listener, state.clone()) => r,
        _ = tokio::signal::ctrl_c() => Ok(()),
    };
    state.shutdown();
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page(ids: &[&str]) -> Value {
        json!({"results":[{"subjects": ids.iter().map(|i| json!({"subjectId": i, "title": i})).collect::<Vec<_>>()}]})
    }

    #[tokio::test]
    async fn shelves_keep_plan_order_and_skip_failures_and_empty_pages() {
        let plan = [("One", "a"), ("Two", "b"), ("Three", "c"), ("Four", "d")];
        let shelves = gather_shelves(&plan, |slug| async move {
            // Finish out of order to prove ordering comes from the plan.
            let delay = if slug == "a" { 60 } else { 5 };
            tokio::time::sleep(Duration::from_millis(delay)).await;
            match slug.as_str() {
                "b" => Err("site down".to_string()),
                "c" => Ok(page(&[])),
                s => Ok(page(&[s])),
            }
        })
        .await;
        let titles: Vec<&str> = shelves
            .iter()
            .map(|s| s["title"].as_str().unwrap())
            .collect();
        assert_eq!(titles, ["4KHDHub · One", "4KHDHub · Four"]);
    }

    #[test]
    fn home_network_addresses_come_before_vpn_ones() {
        let ip = |a, b, c, d| std::net::Ipv4Addr::new(a, b, c, d);
        let ranked = rank_addresses(vec![
            ("Proton".into(), ip(10, 2, 0, 2)),
            ("Loopback".into(), ip(127, 0, 0, 1)),
            ("Link".into(), ip(169, 254, 1, 1)),
            ("Public".into(), ip(8, 8, 8, 8)),
            ("Docker".into(), ip(172, 17, 0, 1)),
            ("Tailscale".into(), ip(100, 101, 2, 3)),
            ("Ethernet".into(), ip(192, 168, 1, 230)),
        ]);
        let names: Vec<&str> = ranked.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(names, ["Ethernet", "Proton", "Docker", "Tailscale"]);
    }

    #[tokio::test]
    async fn no_sources_gives_no_shelves() {
        let shelves = gather_shelves(&[("One", "a")], |_| async {
            Err::<Value, _>("down".to_string())
        })
        .await;
        assert!(shelves.is_empty());
    }
}
