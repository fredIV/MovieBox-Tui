use serde::{Deserialize, Serialize};
use std::time::{Duration, Instant};
use tokio::sync::Mutex;

const BASE_URL: &str = "https://api.themoviedb.org/3";
/// Comfortably under TMDb's informal ~40 req/sec soft ceiling; this is a
/// single-user app doing occasional lookups, not bulk scraping.
const MIN_REQUEST_INTERVAL: Duration = Duration::from_millis(250);
const MAX_RETRIES: u32 = 3;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct TmdbMatch {
    pub tmdb_id: u64,
    pub title: String,
    pub year: String,
    pub genres: Vec<String>,
    pub rating: f64,
    pub popularity: f64,
}

/// A simple "at most one request per interval" limiter. Deliberately not a
/// burst-tolerant token bucket: for the volume this app generates (a human
/// browsing, not a batch job), a flat pace is simpler and still nowhere
/// near TMDb's limit.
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

pub struct TmdbClient {
    api_key: String,
    http: reqwest::Client,
    limiter: RateLimiter,
}

impl TmdbClient {
    /// `None` if `MOVIEBOX_TMDB_API_KEY` isn't set, mirroring how other
    /// optional providers (e.g. 4KHDHub) degrade when unavailable.
    pub fn new() -> Option<Self> {
        let api_key = std::env::var("MOVIEBOX_TMDB_API_KEY").ok()?;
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

    async fn get(&self, path: &str, query: &[(&str, &str)]) -> Result<serde_json::Value, String> {
        let mut attempt = 0;
        loop {
            self.limiter.wait_turn().await;

            let mut request = self
                .http
                .get(format!("{BASE_URL}{path}"))
                .query(&[("api_key", self.api_key.as_str())]);
            for (key, value) in query {
                request = request.query(&[(*key, *value)]);
            }

            let response = request.send().await.map_err(|e| e.to_string())?;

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

    async fn genre_map(&self, media_type: &str) -> std::collections::HashMap<u64, String> {
        if let Some(cached) = crate::cache::get_tmdb_genre_cache(media_type) {
            return parse_genre_map(&cached);
        }
        let path = format!("/genre/{media_type}/list");
        match self.get(&path, &[]).await {
            Ok(payload) => {
                crate::cache::set_tmdb_genre_cache(media_type, &payload);
                parse_genre_map(&payload)
            }
            Err(error) => {
                log::warn!("tmdb genre list fetch failed for {media_type}: {error}");
                std::collections::HashMap::new()
            }
        }
    }

    /// Finds the best TMDb match for a scraped title, using a per-(media
    /// type, title, year) cache so the same title is only ever looked up
    /// once, including a cached "no match" so a miss isn't retried forever.
    pub async fn find_match(&self, media_type: &str, title: &str, year: &str) -> Option<TmdbMatch> {
        let normalized_title = normalize_title(title);
        if let Some(cached) =
            crate::cache::get_tmdb_match_cache(media_type, &normalized_title, year)
        {
            return serde_json::from_value(cached).ok();
        }

        let search_path = if media_type == "tv" {
            "/search/tv"
        } else {
            "/search/movie"
        };
        let year_param = if media_type == "tv" {
            "first_air_date_year"
        } else {
            "year"
        };
        let mut query: Vec<(&str, &str)> = vec![("query", &normalized_title)];
        if !year.is_empty() {
            query.push((year_param, year));
        }

        let result = match self.get(search_path, &query).await {
            Ok(payload) => {
                let genre_map = self.genre_map(media_type).await;
                best_match(&payload, &genre_map)
            }
            Err(error) => {
                log::warn!("tmdb search failed for {normalized_title:?}: {error}");
                None
            }
        };

        let cached_value = result.as_ref().and_then(|m| serde_json::to_value(m).ok());
        crate::cache::set_tmdb_match_cache(
            media_type,
            &normalized_title,
            year,
            cached_value.as_ref(),
        );
        result
    }

    /// TMDb IDs currently trending this week, most popular first. Meant for
    /// filtering/ranking a provider's own catalog against — TMDb's catalog
    /// isn't itself a source of playable items here — not for sourcing
    /// results directly.
    pub async fn trending_ids(&self, media_type: &str) -> Vec<u64> {
        if let Some(cached) = crate::cache::get_tmdb_trending_cache(media_type) {
            return parse_id_list(&cached);
        }
        let path = format!("/trending/{media_type}/week");
        match self.get(&path, &[]).await {
            Ok(payload) => {
                crate::cache::set_tmdb_trending_cache(media_type, &payload);
                parse_id_list(&payload)
            }
            Err(error) => {
                log::warn!("tmdb trending fetch failed for {media_type}: {error}");
                Vec::new()
            }
        }
    }

    /// Titles TMDb considers similar to `tmdb_id`, for a "More Like This"
    /// panel. Genres are left empty (unlike `find_match`) since resolving
    /// them would cost an extra request this panel doesn't need.
    pub async fn similar(&self, media_type: &str, tmdb_id: u64) -> Vec<TmdbMatch> {
        if let Some(cached) = crate::cache::get_tmdb_similar_cache(media_type, tmdb_id) {
            return parse_match_list(&cached);
        }
        let path = format!("/{media_type}/{tmdb_id}/similar");
        match self.get(&path, &[]).await {
            Ok(payload) => {
                crate::cache::set_tmdb_similar_cache(media_type, tmdb_id, &payload);
                parse_match_list(&payload)
            }
            Err(error) => {
                log::warn!("tmdb similar fetch failed for {media_type}/{tmdb_id}: {error}");
                Vec::new()
            }
        }
    }
}

/// TMDb's ISO 639-1 codes for the Indian languages we keep out of Trending.
const INDIAN_LANGUAGE_CODES: &[&str] = &[
    "hi", "pa", "ta", "te", "ml", "kn", "bn", "mr", "gu", "ur", "bh",
];

fn parse_id_list(payload: &serde_json::Value) -> Vec<u64> {
    payload
        .get("results")
        .and_then(|r| r.as_array())
        .map(|results| {
            results
                .iter()
                .filter(|r| {
                    !r.get("original_language")
                        .and_then(|l| l.as_str())
                        .is_some_and(|lang| INDIAN_LANGUAGE_CODES.contains(&lang))
                })
                .filter_map(|r| r.get("id")?.as_u64())
                .collect()
        })
        .unwrap_or_default()
}

fn parse_match_list(payload: &serde_json::Value) -> Vec<TmdbMatch> {
    payload
        .get("results")
        .and_then(|r| r.as_array())
        .map(|results| {
            results
                .iter()
                .filter_map(|item| parse_match_item(item, None))
                .collect()
        })
        .unwrap_or_default()
}

fn parse_genre_map(payload: &serde_json::Value) -> std::collections::HashMap<u64, String> {
    payload
        .get("genres")
        .and_then(|g| g.as_array())
        .map(|genres| {
            genres
                .iter()
                .filter_map(|g| {
                    let id = g.get("id")?.as_u64()?;
                    let name = g.get("name")?.as_str()?.to_string();
                    Some((id, name))
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Strips the bracketed dub/quality tags this codebase already strips for
/// MovieBox titles (e.g. "Movie [Hindi]"), since TMDb's search has no idea
/// what to do with them.
fn normalize_title(title: &str) -> String {
    crate::providers::moviebox::clean_moviebox_title(title)
}

fn best_match(
    payload: &serde_json::Value,
    genre_map: &std::collections::HashMap<u64, String>,
) -> Option<TmdbMatch> {
    let first = payload.get("results")?.as_array()?.first()?;
    parse_match_item(first, Some(genre_map))
}

/// Parses one TMDb search/trending/similar result item. `genre_map` resolves
/// `genre_ids` to names when available (`find_match`'s use case); passing
/// `None` skips that resolution (`similar`'s use case, which doesn't need
/// genres and would otherwise cost an extra request to look them up).
fn parse_match_item(
    item: &serde_json::Value,
    genre_map: Option<&std::collections::HashMap<u64, String>>,
) -> Option<TmdbMatch> {
    let tmdb_id = item.get("id")?.as_u64()?;
    let title = item
        .get("title")
        .or_else(|| item.get("name"))
        .and_then(|t| t.as_str())?
        .to_string();
    let year = item
        .get("release_date")
        .or_else(|| item.get("first_air_date"))
        .and_then(|d| d.as_str())
        .unwrap_or("")
        .split('-')
        .next()
        .unwrap_or("")
        .to_string();
    let genres = item
        .get("genre_ids")
        .and_then(|g| g.as_array())
        .map(|ids| {
            ids.iter()
                .filter_map(|id| id.as_u64())
                .filter_map(|id| genre_map.and_then(|m| m.get(&id)).cloned())
                .collect()
        })
        .unwrap_or_default();
    let rating = item
        .get("vote_average")
        .and_then(|v| v.as_f64())
        .unwrap_or(0.0);
    let popularity = item
        .get("popularity")
        .and_then(|v| v.as_f64())
        .unwrap_or(0.0);

    Some(TmdbMatch {
        tmdb_id,
        title,
        year,
        genres,
        rating,
        popularity,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_search_payload() -> serde_json::Value {
        serde_json::json!({
            "results": [
                {
                    "id": 438631,
                    "title": "Dune",
                    "release_date": "2021-10-13",
                    "genre_ids": [878, 12],
                    "vote_average": 7.8,
                    "popularity": 123.4,
                }
            ]
        })
    }

    fn sample_genre_map() -> std::collections::HashMap<u64, String> {
        [
            (878u64, "Science Fiction".to_string()),
            (12u64, "Adventure".to_string()),
        ]
        .into_iter()
        .collect()
    }

    #[test]
    fn test_best_match_parses_first_result_with_resolved_genres() {
        let payload = sample_search_payload();
        let genre_map = sample_genre_map();
        let result = best_match(&payload, &genre_map).unwrap();

        assert_eq!(result.tmdb_id, 438631);
        assert_eq!(result.title, "Dune");
        assert_eq!(result.year, "2021");
        assert_eq!(result.rating, 7.8);
        assert_eq!(result.popularity, 123.4);
        assert_eq!(
            result.genres,
            vec!["Science Fiction".to_string(), "Adventure".to_string()]
        );
    }

    #[test]
    fn test_best_match_none_for_empty_results() {
        let payload = serde_json::json!({ "results": [] });
        assert!(best_match(&payload, &sample_genre_map()).is_none());
    }

    #[test]
    fn test_best_match_handles_tv_shaped_payload() {
        let payload = serde_json::json!({
            "results": [
                {
                    "id": 1399,
                    "name": "Game of Thrones",
                    "first_air_date": "2011-04-17",
                    "genre_ids": [],
                    "vote_average": 8.4,
                    "popularity": 500.0,
                }
            ]
        });
        let result = best_match(&payload, &std::collections::HashMap::new()).unwrap();
        assert_eq!(result.title, "Game of Thrones");
        assert_eq!(result.year, "2011");
        assert!(result.genres.is_empty());
    }

    #[test]
    fn test_parse_genre_map_builds_id_to_name_lookup() {
        let payload = serde_json::json!({
            "genres": [
                { "id": 28, "name": "Action" },
                { "id": 35, "name": "Comedy" },
            ]
        });
        let map = parse_genre_map(&payload);
        assert_eq!(map.get(&28), Some(&"Action".to_string()));
        assert_eq!(map.get(&35), Some(&"Comedy".to_string()));
        assert_eq!(map.len(), 2);
    }

    #[tokio::test]
    async fn test_rate_limiter_enforces_minimum_interval() {
        let limiter = RateLimiter::new();
        limiter.wait_turn().await;
        let start = Instant::now();
        limiter.wait_turn().await;
        assert!(start.elapsed() >= MIN_REQUEST_INTERVAL);
    }

    #[test]
    fn test_parse_id_list_extracts_ids_in_order() {
        let payload = serde_json::json!({
            "results": [{ "id": 10 }, { "id": 20 }, { "id": 30 }]
        });
        assert_eq!(parse_id_list(&payload), vec![10, 20, 30]);
    }

    #[test]
    fn test_parse_id_list_skips_indian_language_originals() {
        let payload = serde_json::json!({
            "results": [
                { "id": 1, "original_language": "en" },
                { "id": 2, "original_language": "hi" },
                { "id": 3, "original_language": "ko" },
                { "id": 4, "original_language": "te" },
                { "id": 5 }
            ]
        });
        assert_eq!(parse_id_list(&payload), vec![1, 3, 5]);
    }

    #[test]
    fn test_parse_id_list_empty_when_no_results() {
        let payload = serde_json::json!({});
        assert!(parse_id_list(&payload).is_empty());
    }

    #[test]
    fn test_parse_match_list_skips_genre_resolution() {
        let payload = sample_search_payload();
        let matches = parse_match_list(&payload);
        assert_eq!(matches.len(), 1);
        assert_eq!(matches[0].title, "Dune");
        assert!(matches[0].genres.is_empty());
    }

    #[test]
    fn test_client_is_none_without_api_key() {
        // SAFETY: no other test reads or writes MOVIEBOX_TMDB_API_KEY.
        unsafe {
            std::env::remove_var("MOVIEBOX_TMDB_API_KEY");
        }
        assert!(TmdbClient::new().is_none());
    }
}
