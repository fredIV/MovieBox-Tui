//! Streams provider media to the browser. The browser can't send the headers
//! some hosts demand (Referer, User-Agent), and cross-origin media is fragile,
//! so everything plays through this same-origin proxy with Range support.

use super::WebState;
use axum::{
    body::Body,
    extract::{Path, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use std::sync::Arc;

/// A User-Agent forced by the user for requests to video hosts, if any. Without
/// one, none is sent unless the source supplies it, which is what the terminal
/// app's downloader does.
pub fn stream_user_agent() -> Option<String> {
    std::env::var("MOVIEBOX_WEB_STREAM_UA")
        .ok()
        .filter(|v| !v.trim().is_empty())
}

/// What a registered token points at.
#[derive(Clone)]
pub struct Target {
    pub url: String,
    pub headers: Vec<(String, String)>,
}

/// Browsers refuse `application/octet-stream` for `<video>`; fall back on the
/// file extension when the host gives nothing useful.
pub fn content_type_for(url: &str, upstream: Option<&str>) -> String {
    if let Some(ct) = upstream {
        let lower = ct.to_ascii_lowercase();
        if lower.starts_with("video/") || lower.starts_with("audio/") || lower.contains("mpegurl") {
            return ct.to_string();
        }
    }
    let path = url
        .split(['?', '#'])
        .next()
        .unwrap_or(url)
        .to_ascii_lowercase();
    let guessed = match path.rsplit('.').next().unwrap_or("") {
        "mp4" | "m4v" => "video/mp4",
        "webm" => "video/webm",
        "mkv" => "video/x-matroska",
        "mov" => "video/quicktime",
        "m3u8" => "application/vnd.apple.mpegurl",
        _ => "video/mp4",
    };
    guessed.to_string()
}

pub async fn stream(
    State(state): State<Arc<WebState>>,
    Path(token): Path<String>,
    headers: HeaderMap,
) -> Response {
    let Some(target) = state.target(&token) else {
        return (StatusCode::NOT_FOUND, "Unknown or expired stream").into_response();
    };
    let mut req = state.proxy_client.get(&target.url);
    let mut has_ua = false;
    for (name, value) in &target.headers {
        has_ua |= name.eq_ignore_ascii_case("user-agent");
        req = req.header(name.as_str(), value.as_str());
    }
    if let (false, Some(ua)) = (has_ua, stream_user_agent()) {
        req = req.header(header::USER_AGENT, ua);
    }
    if let Some(range) = headers.get(header::RANGE) {
        req = req.header(header::RANGE, range.as_bytes());
    }
    let upstream = match req.send().await {
        Ok(r) => r,
        Err(error) => {
            log::warn!("web proxy: upstream request failed: {error}");
            return (StatusCode::BAD_GATEWAY, "Stream host unreachable").into_response();
        }
    };
    let status = upstream.status();
    if !status.is_success() && status != StatusCode::RANGE_NOT_SATISFIABLE {
        log::warn!("web proxy: stream host answered {status}");
        return (
            StatusCode::BAD_GATEWAY,
            format!("Stream host answered {status}"),
        )
            .into_response();
    }

    let mut out = Response::builder().status(status);
    let upstream_ct = upstream
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok());
    out = out.header(
        header::CONTENT_TYPE,
        content_type_for(&target.url, upstream_ct),
    );
    out = out.header(header::ACCEPT_RANGES, "bytes");
    for name in [header::CONTENT_LENGTH, header::CONTENT_RANGE] {
        if let Some(v) = upstream.headers().get(&name) {
            out = out.header(
                name,
                HeaderValue::from_bytes(v.as_bytes()).unwrap_or(HeaderValue::from_static("")),
            );
        }
    }
    out.body(Body::from_stream(upstream.bytes_stream()))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

pub async fn subtitle(State(state): State<Arc<WebState>>, Path(token): Path<String>) -> Response {
    let Some(target) = state.target(&token) else {
        return (StatusCode::NOT_FOUND, "Unknown or expired subtitle").into_response();
    };
    let mut req = state
        .proxy_client
        .get(&target.url)
        .timeout(std::time::Duration::from_secs(15));
    for (name, value) in &target.headers {
        req = req.header(name.as_str(), value.as_str());
    }
    match req.send().await.and_then(|r| r.error_for_status()) {
        Ok(resp) => match resp.bytes().await {
            Ok(bytes) => (
                [(header::CONTENT_TYPE, "text/vtt; charset=utf-8")],
                super::vtt::to_vtt(&String::from_utf8_lossy(&bytes)),
            )
                .into_response(),
            Err(_) => StatusCode::BAD_GATEWAY.into_response(),
        },
        Err(_) => StatusCode::BAD_GATEWAY.into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_user_agent_is_forced_by_default() {
        // (Not set anywhere in the test run.)
        assert_eq!(stream_user_agent(), None);
    }

    #[test]
    fn keeps_real_media_types() {
        assert_eq!(
            content_type_for("http://x/a.mkv", Some("video/mp4")),
            "video/mp4"
        );
    }

    #[test]
    fn replaces_octet_stream_by_extension() {
        assert_eq!(
            content_type_for("http://x/a.mp4?sig=1", Some("application/octet-stream")),
            "video/mp4"
        );
        assert_eq!(content_type_for("http://x/a.webm", None), "video/webm");
        assert_eq!(content_type_for("http://x/noext", None), "video/mp4");
    }
}
