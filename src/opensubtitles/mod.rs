use serde::{Deserialize, Serialize};
use std::time::{Duration, Instant};
use tokio::sync::Mutex;

const BASE_URL: &str = "https://api.opensubtitles.com/api/v1";
/// OpenSubtitles' documented limit is 5 requests/second; stay comfortably
/// under it the same way the TMDb client does.
const MIN_REQUEST_INTERVAL: Duration = Duration::from_millis(300);
const MAX_RETRIES: u32 = 3;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SubtitleResult {
    pub file_id: u64,
    pub language: String,
    pub release: String,
}

struct RateLimiter {
    last_request: Mutex<Instant>,
}

impl RateLimiter {
    fn new() -> Self {
        Self {
            last_request: Mutex::new(Instant::now() - MIN_REQUEST_INTERVAL),
        }
    }

    async fn wait_turn(&self) {
        let mut last = self.last_request.lock().await;
        let elapsed = last.elapsed();
        if elapsed < MIN_REQUEST_INTERVAL {
            tokio::time::sleep(MIN_REQUEST_INTERVAL - elapsed).await;
        }
        *last = Instant::now();
    }
}

pub struct OpenSubtitlesClient {
    api_key: String,
    http: reqwest::Client,
    limiter: RateLimiter,
}

impl OpenSubtitlesClient {
    /// `None` if `MOVIEBOX_OPENSUBTITLES_API_KEY` isn't set, mirroring how
    /// the TMDb client degrades when unavailable.
    pub fn new() -> Option<Self> {
        let api_key = std::env::var("MOVIEBOX_OPENSUBTITLES_API_KEY").ok()?;
        if api_key.trim().is_empty() {
            return None;
        }
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(10))
            .build()
            .ok()?;
        Some(Self {
            api_key,
            http,
            limiter: RateLimiter::new(),
        })
    }

    fn user_agent() -> String {
        format!("MovieBox-Tui v{}", env!("CARGO_PKG_VERSION"))
    }

    async fn get(&self, path: &str, query: &[(&str, &str)]) -> Result<serde_json::Value, String> {
        let mut attempt = 0;
        loop {
            self.limiter.wait_turn().await;

            let response = self
                .http
                .get(format!("{BASE_URL}{path}"))
                .header("Api-Key", &self.api_key)
                .header("User-Agent", Self::user_agent())
                .query(query)
                .send()
                .await
                .map_err(|e| e.to_string())?;

            if response.status().as_u16() == 429 && attempt < MAX_RETRIES {
                let retry_after = response
                    .headers()
                    .get("Retry-After")
                    .and_then(|v| v.to_str().ok())
                    .and_then(|v| v.parse::<u64>().ok())
                    .unwrap_or(1 + attempt as u64);
                tokio::time::sleep(Duration::from_secs(retry_after)).await;
                attempt += 1;
                continue;
            }

            return response
                .error_for_status()
                .map_err(|e| e.to_string())?
                .json::<serde_json::Value>()
                .await
                .map_err(|e| e.to_string());
        }
    }

    /// Searches by IMDB id when available (far more precise), falling back
    /// to a text query otherwise. `language` is a comma-separated OpenSubtitles
    /// language code list (e.g. "en" or "en,fr"); `None` searches all languages.
    pub async fn search(
        &self,
        imdb_id: Option<&str>,
        title: &str,
        season: Option<usize>,
        episode: Option<usize>,
        language: Option<&str>,
    ) -> Result<Vec<SubtitleResult>, String> {
        let mut query: Vec<(&str, &str)> = Vec::new();
        let season_str;
        let episode_str;

        if let Some(id) = imdb_id
            .map(|s| s.trim_start_matches("tt"))
            .filter(|s| !s.is_empty())
        {
            if season.is_some() || episode.is_some() {
                query.push(("parent_imdb_id", id));
            } else {
                query.push(("imdb_id", id));
            }
        } else {
            query.push(("query", title));
        }
        if let Some(s) = season {
            season_str = s.to_string();
            query.push(("season_number", &season_str));
        }
        if let Some(e) = episode {
            episode_str = e.to_string();
            query.push(("episode_number", &episode_str));
        }
        if let Some(lang) = language {
            query.push(("languages", lang));
        }

        let payload = self.get("/subtitles", &query).await?;
        let mut results = parse_search_results(&payload);
        sort_english_first(&mut results);
        Ok(results)
    }

    /// Resolves a `file_id` from a search result into a temporary (3-hour)
    /// direct download URL. Deliberately not cached — OpenSubtitles'
    /// documentation explicitly says not to, and every call here counts
    /// against the account/IP's daily download quota, so this should only
    /// ever be called for the one result the user actually picked.
    ///
    /// Anonymous (API-key-only) accounts get a small daily quota per
    /// OpenSubtitles' docs; a 401/403 here most likely means that quota is
    /// exhausted or the consumer needs a logged-in user to download more —
    /// this app does not implement OpenSubtitles account login, so that
    /// case is surfaced as a plain error rather than silently retried.
    pub async fn resolve_download_link(&self, file_id: u64) -> Result<String, String> {
        self.limiter.wait_turn().await;

        let response = self
            .http
            .post(format!("{BASE_URL}/download"))
            .header("Api-Key", &self.api_key)
            .header("User-Agent", Self::user_agent())
            .json(&serde_json::json!({ "file_id": file_id }))
            .send()
            .await
            .map_err(|e| e.to_string())?;

        let status = response.status();
        if status.as_u16() == 401 || status.as_u16() == 403 {
            return Err(
                "OpenSubtitles requires an account login to download (this app only supports \
                 the free anonymous quota, which may be exhausted for today)"
                    .to_string(),
            );
        }

        let payload = response
            .error_for_status()
            .map_err(|e| e.to_string())?
            .json::<serde_json::Value>()
            .await
            .map_err(|e| e.to_string())?;

        payload
            .get("link")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string())
            .ok_or_else(|| "OpenSubtitles response had no download link".to_string())
    }
}

fn parse_search_results(payload: &serde_json::Value) -> Vec<SubtitleResult> {
    let Some(data) = payload.get("data").and_then(|d| d.as_array()) else {
        return Vec::new();
    };

    data.iter()
        .filter_map(|entry| {
            let attributes = entry.get("attributes")?;
            let file_id = attributes
                .get("files")?
                .as_array()?
                .first()?
                .get("file_id")?
                .as_u64()?;
            let language = attributes
                .get("language")
                .and_then(|v| v.as_str())
                .unwrap_or("unknown")
                .to_string();
            let release = attributes
                .get("release")
                .and_then(|v| v.as_str())
                .unwrap_or("Unknown release")
                .to_string();
            Some(SubtitleResult {
                file_id,
                language,
                release,
            })
        })
        .collect()
}

/// Stable-sorts English results to the front so it's the default highlighted
/// pick in the subtitle popup, without hiding any other language's results.
fn sort_english_first(results: &mut [SubtitleResult]) {
    results.sort_by_key(|result| {
        let lang = result.language.to_ascii_lowercase();
        !(lang == "en" || lang.starts_with("en-"))
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_search_results_extracts_first_file_id() {
        let payload = serde_json::json!({
            "data": [
                {
                    "attributes": {
                        "language": "en",
                        "release": "Movie.2021.1080p.BluRay",
                        "files": [{ "file_id": 12345, "file_name": "movie.srt" }]
                    }
                }
            ]
        });
        let results = parse_search_results(&payload);
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].file_id, 12345);
        assert_eq!(results[0].language, "en");
        assert_eq!(results[0].release, "Movie.2021.1080p.BluRay");
    }

    #[test]
    fn test_parse_search_results_skips_entries_without_files() {
        let payload = serde_json::json!({
            "data": [
                { "attributes": { "language": "en", "release": "No files here", "files": [] } }
            ]
        });
        assert!(parse_search_results(&payload).is_empty());
    }

    #[test]
    fn test_parse_search_results_empty_when_no_data() {
        assert!(parse_search_results(&serde_json::json!({})).is_empty());
    }

    #[test]
    fn test_client_is_none_without_api_key() {
        // SAFETY: no other test reads or writes MOVIEBOX_OPENSUBTITLES_API_KEY.
        unsafe {
            std::env::remove_var("MOVIEBOX_OPENSUBTITLES_API_KEY");
        }
        assert!(OpenSubtitlesClient::new().is_none());
    }

    #[tokio::test]
    async fn test_rate_limiter_enforces_minimum_interval() {
        let limiter = RateLimiter::new();
        limiter.wait_turn().await;
        let start = Instant::now();
        limiter.wait_turn().await;
        assert!(start.elapsed() >= MIN_REQUEST_INTERVAL);
    }

    fn result(language: &str, release: &str) -> SubtitleResult {
        SubtitleResult {
            file_id: 1,
            language: language.to_string(),
            release: release.to_string(),
        }
    }

    #[test]
    fn test_sort_english_first_moves_english_to_front() {
        let mut results = vec![result("es", "spanish"), result("en", "english")];
        sort_english_first(&mut results);
        assert_eq!(results[0].release, "english");
        assert_eq!(results[1].release, "spanish");
    }

    #[test]
    fn test_sort_english_first_matches_regional_variants() {
        let mut results = vec![result("pt-BR", "brazilian"), result("en-US", "american")];
        sort_english_first(&mut results);
        assert_eq!(results[0].release, "american");
    }

    #[test]
    fn test_sort_english_first_preserves_order_without_english() {
        let mut results = vec![result("es", "spanish"), result("fr", "french")];
        sort_english_first(&mut results);
        assert_eq!(results[0].release, "spanish");
        assert_eq!(results[1].release, "french");
    }
}
