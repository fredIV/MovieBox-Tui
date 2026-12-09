use crate::providers::moviebox::crypto::build_signed_headers;
use reqwest::Response;
use serde_json::Value;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, RwLock};
const HOST_POOL: &[&str] = &[
    "https://api6.aoneroom.com",
    "https://api5.aoneroom.com",
    "https://api4.aoneroom.com",
    "https://api4sg.aoneroom.com",
    "https://api3.aoneroom.com",
    "https://api6sg.aoneroom.com",
    "https://api.inmoviebox.com",
];

const RETRY_STATUS_CODES: &[u16] = &[403, 406, 407, 429, 500, 502, 503, 504];

#[derive(thiserror::Error, Debug)]
pub enum ScraperError {
    #[error("Reqwest error: {0}")]
    Reqwest(#[from] reqwest::Error),
    #[error("API error status: {0}")]
    ApiStatus(u16),
    #[error("All hosts exhausted")]
    HostsExhausted,
    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("Missing expected token")]
    MissingToken,
}

/// What one MovieBox host answered to a single test request.
#[derive(Debug, Clone, serde::Serialize)]
pub struct HostProbe {
    pub host: String,
    pub status: Option<u16>,
    pub error: Option<String>,
    /// First part of the response body, to tell a block page from an API error.
    pub body: String,
    pub server: Option<String>,
    pub retry_after: Option<String>,
}

#[derive(Clone)]
pub struct MovieBoxClient {
    client: reqwest::Client,
    runtime_token: Arc<RwLock<Option<String>>>,
    active_base_idx: Arc<AtomicUsize>,
    user_agent: String,
    client_info: String,
    spoofed_ip: String,
    /// The session was loaded from disk rather than obtained this run.
    resumed: Arc<std::sync::atomic::AtomicBool>,
}

/// How long a saved session is reused before starting fresh.
const SESSION_MAX_AGE_SECS: u64 = 3 * 24 * 60 * 60;

fn session_path() -> std::path::PathBuf {
    crate::config::cache_dir().join("moviebox_session.json")
}

impl Default for MovieBoxClient {
    fn default() -> Self {
        Self::new()
    }
}

impl MovieBoxClient {
    pub fn new() -> Self {
        Self::build(None)
    }

    /// Like [`new`](Self::new), but reuses the identity and session the terminal
    /// app (or an earlier run) saved, so a second process doesn't register as a
    /// brand-new device. Falls back to a fresh identity when nothing usable is saved.
    pub fn resume_or_new() -> Self {
        Self::build(Self::load_saved_session())
    }

    fn load_saved_session() -> Option<(String, String, String, String)> {
        let text = std::fs::read_to_string(session_path()).ok()?;
        let v: Value = serde_json::from_str(&text).ok()?;
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        if now.saturating_sub(v.get("saved_at")?.as_u64()?) > SESSION_MAX_AGE_SECS {
            return None;
        }
        let field = |k: &str| {
            v.get(k)
                .and_then(|x| x.as_str())
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        };
        Some((
            field("user_agent")?,
            field("client_info")?,
            field("spoofed_ip")?,
            field("token")?,
        ))
    }

    fn save_session(&self) {
        let token = self
            .runtime_token
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let Some(token) = token else { return };
        let saved_at = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        let body = serde_json::json!({
            "user_agent": self.user_agent, "client_info": self.client_info,
            "spoofed_ip": self.spoofed_ip, "token": token, "saved_at": saved_at,
        });
        if let Ok(bytes) = serde_json::to_vec(&body) {
            let _ = crate::cache::atomic_write_file(&session_path(), &bytes);
        }
    }

    /// Stores a session token and saves it for other processes to reuse.
    pub fn set_session_token(&self, token: &str) {
        *self
            .runtime_token
            .write()
            .unwrap_or_else(|e| e.into_inner()) = Some(token.to_string());
        self.save_session();
    }

    fn build(saved: Option<(String, String, String, String)>) -> Self {
        let client = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(12))
            .connect_timeout(std::time::Duration::from_secs(3))
            .tcp_keepalive(std::time::Duration::from_secs(30))
            .pool_idle_timeout(std::time::Duration::from_secs(90))
            .pool_max_idle_per_host(4)
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());

        let resumed = saved.is_some();
        let (user_agent, client_info, spoofed_ip, token) = match saved {
            Some((ua, info, ip, token)) => (ua, info, ip, Some(token)),
            None => {
                let (ua, info) = crate::providers::moviebox::crypto::generate_client_info_and_ua();
                (
                    ua,
                    info,
                    crate::providers::moviebox::crypto::random_spoofed_ip(),
                    None,
                )
            }
        };

        Self {
            client,
            resumed: Arc::new(std::sync::atomic::AtomicBool::new(resumed)),
            runtime_token: Arc::new(RwLock::new(token)),
            active_base_idx: Arc::new(AtomicUsize::new(0)),
            user_agent,
            client_info,
            spoofed_ip,
        }
    }

    pub fn http_client(&self) -> &reqwest::Client {
        &self.client
    }

    /// The identity this client presents, for diagnostics.
    pub fn identity_summary(&self) -> (String, bool) {
        let has_token = self
            .runtime_token
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .is_some();
        (self.user_agent.clone(), has_token)
    }

    /// Sends one ordinary request to every host and reports what each said.
    /// For diagnosing failures; the result isn't used for anything else.
    pub async fn probe_hosts(&self) -> Vec<HostProbe> {
        let path = "/wefeed-mobile-bff/tab-operating?page=1&tabId=0&version=";
        let mut out = Vec::new();
        for base in HOST_POOL {
            let url = format!("{base}{path}");
            let token = self
                .runtime_token
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            let headers = build_signed_headers(
                "GET",
                &url,
                None,
                token.as_deref(),
                &self.user_agent,
                &self.client_info,
                &self.spoofed_ip,
            );
            let mut probe = HostProbe {
                host: base.to_string(),
                status: None,
                error: None,
                body: String::new(),
                server: None,
                retry_after: None,
            };
            match self.client.get(&url).headers(headers).send().await {
                Ok(resp) => {
                    self.absorb_x_user(resp.headers()).await;
                    probe.status = Some(resp.status().as_u16());
                    let header = |n: &str| {
                        resp.headers()
                            .get(n)
                            .and_then(|v| v.to_str().ok())
                            .map(str::to_string)
                    };
                    probe.server = header("server");
                    probe.retry_after = header("retry-after");
                    let text = resp.text().await.unwrap_or_default();
                    probe.body = text.chars().take(300).collect();
                }
                Err(error) => probe.error = Some(error.to_string()),
            }
            out.push(probe);
        }
        out
    }

    pub async fn init(&self) -> Result<(), ScraperError> {
        let path = "/wefeed-mobile-bff/tab-operating?page=1&tabId=0&version=";
        let _ = self.request_hosts("GET", path, None).await?;

        let has_token = self
            .runtime_token
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .is_some();
        if !has_token {
            return Err(ScraperError::MissingToken);
        }
        Ok(())
    }

    async fn absorb_x_user(&self, headers: &reqwest::header::HeaderMap) {
        let Some(x_user_val) = headers.get("x-user") else {
            return;
        };
        let Ok(x_user_str) = x_user_val.to_str() else {
            return;
        };
        let Ok(json): Result<Value, _> = serde_json::from_str(x_user_str) else {
            return;
        };
        let Some(token) = json.get("token").and_then(|t| t.as_str()) else {
            return;
        };
        if !token.is_empty() {
            self.set_session_token(token);
        }
    }

    pub async fn get(&self, path_and_query: &str) -> Result<Value, ScraperError> {
        self.request("GET", path_and_query, None).await
    }

    pub async fn post(&self, path_and_query: &str, body: &Value) -> Result<Value, ScraperError> {
        let body_str = serde_json::to_string(body)?;
        self.request("POST", path_and_query, Some(&body_str)).await
    }

    async fn request(
        &self,
        method: &str,
        path_and_query: &str,
        body: Option<&str>,
    ) -> Result<Value, ScraperError> {
        match self.request_hosts(method, path_and_query, body).await {
            Err(ScraperError::HostsExhausted) => {
                let has_token = self
                    .runtime_token
                    .read()
                    .unwrap_or_else(|e| e.into_inner())
                    .is_some();
                if has_token {
                    // A session loaded from disk may have expired: drop it once and
                    // start fresh. A session from this run failing is a real failure.
                    if !self.resumed.swap(false, Ordering::Relaxed) {
                        return Err(ScraperError::HostsExhausted);
                    }
                    *self
                        .runtime_token
                        .write()
                        .unwrap_or_else(|e| e.into_inner()) = None;
                    let _ = std::fs::remove_file(session_path());
                }
                let _ = self.init().await;
                self.request_hosts(method, path_and_query, body).await
            }
            result => result,
        }
    }

    async fn request_hosts(
        &self,
        method: &str,
        path_and_query: &str,
        body: Option<&str>,
    ) -> Result<Value, ScraperError> {
        let start_idx = self.active_base_idx.load(Ordering::Relaxed);
        let mut backoff_ms: u64 = 50;

        for i in 0..HOST_POOL.len() {
            if i > 0 {
                tokio::time::sleep(std::time::Duration::from_millis(backoff_ms)).await;
                backoff_ms = 50;
            }
            let idx = (start_idx + i) % HOST_POOL.len();
            let base = HOST_POOL[idx];
            let url = format!("{}{}", base, path_and_query);

            let token = self
                .runtime_token
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            let headers = build_signed_headers(
                method,
                &url,
                body,
                token.as_deref(),
                &self.user_agent,
                &self.client_info,
                &self.spoofed_ip,
            );

            let mut builder = match method {
                "POST" => self.client.post(&url),
                _ => self.client.get(&url),
            };

            builder = builder.headers(headers);
            if let Some(b) = body {
                builder = builder.body(b.to_string());
            }

            match builder.send().await {
                Ok(resp) => {
                    self.absorb_x_user(resp.headers()).await;
                    let status = resp.status().as_u16();

                    if RETRY_STATUS_CODES.contains(&status) {
                        log::warn!(
                            "moviebox host {idx} returned retryable status {status}: {}",
                            crate::logging::sanitize_url(&url)
                        );
                        if status == 429 {
                            backoff_ms = resp
                                .headers()
                                .get(reqwest::header::RETRY_AFTER)
                                .and_then(|v| v.to_str().ok())
                                .and_then(|v| v.parse::<u64>().ok())
                                .map(|secs| secs.saturating_mul(1000).min(3000))
                                .unwrap_or(400);
                        }
                        continue;
                    }

                    self.active_base_idx.store(idx, Ordering::Relaxed);

                    match self.parse_response(resp).await {
                        Ok(val) => return Ok(val),
                        Err(error) => {
                            log::warn!(
                                "moviebox host {idx} parse failed: {error} [{}]",
                                crate::logging::sanitize_url(&url)
                            );
                            continue;
                        }
                    }
                }
                Err(error) => {
                    log::warn!(
                        "moviebox host {idx} request failed: {error} [{}]",
                        crate::logging::sanitize_url(&url)
                    );
                    continue;
                }
            }
        }

        log::error!("moviebox: all hosts exhausted for [redacted]");
        Err(ScraperError::HostsExhausted)
    }

    async fn parse_response(&self, resp: Response) -> Result<Value, ScraperError> {
        let status = resp.status();
        if !status.is_success() {
            return Err(ScraperError::ApiStatus(status.as_u16()));
        }

        let raw_text = match resp.text().await {
            Ok(t) => t,
            Err(e) => return Err(ScraperError::Reqwest(e)),
        };

        let body_val: Value =
            match tokio::task::spawn_blocking(move || serde_json::from_str(&raw_text)).await {
                Ok(Ok(v)) => v,
                Ok(Err(e)) => return Err(ScraperError::Json(e)),
                Err(_) => {
                    return Err(ScraperError::HostsExhausted);
                }
            };

        if let Some(data) = body_val.get("data") {
            Ok(data.clone())
        } else {
            Ok(body_val)
        }
    }
}
