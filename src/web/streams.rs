//! Headless stream discovery and resolution, mirroring what the TUI does
//! before it hands a URL to a player.

use super::WebState;
use crate::providers::models::{PlaybackSource, ProviderKind, Release};
use serde_json::Value;
use std::time::Duration;

const STEP_TIMEOUT: Duration = Duration::from_secs(15);

fn se_ep(item: &Value) -> (usize, usize) {
    (
        item.get("se").and_then(|v| v.as_i64()).unwrap_or(0) as usize,
        item.get("ep").and_then(|v| v.as_i64()).unwrap_or(0) as usize,
    )
}

/// Index of the resource page most likely to hold `season`/`episode`, from the
/// per-season episode counts in a details payload.
pub fn estimated_page(details: &Value, season: usize, episode: usize) -> usize {
    let mut absolute = 0usize;
    if let Some(seasons) = details
        .get("seasons")
        .and_then(|s| s.get("seasons"))
        .and_then(|s| s.as_array())
    {
        for s in seasons {
            let se = s.get("se").and_then(|v| v.as_i64()).unwrap_or(0) as usize;
            if se < season {
                absolute += s.get("maxEp").and_then(|m| m.as_i64()).unwrap_or(1) as usize;
            }
        }
    }
    absolute += episode.saturating_sub(1);
    absolute / 20 + 1
}

pub async fn moviebox_items(
    state: &WebState,
    id: &str,
    season: usize,
    episode: usize,
) -> Result<Vec<Value>, String> {
    let client = &state.service.client;
    let is_movie = season == 0 && episode == 0;
    let mut all: Vec<Value> = Vec::new();
    let mut failed = false;
    let mut detector = Vec::new();

    if is_movie {
        // The resource listing only returns a placeholder clip; the real
        // files come from the subject details.
        if let Ok(Ok(items)) =
            tokio::time::timeout(STEP_TIMEOUT, client.fetch_detector_items(id, 0, 0)).await
        {
            detector = items;
        }
    }

    let mut page = if is_movie {
        1
    } else {
        let details = state
            .service
            .details(ProviderKind::MovieBox, id)
            .await
            .unwrap_or_default();
        estimated_page(&details, season, episode)
    };
    let first_page = page;
    loop {
        match tokio::time::timeout(STEP_TIMEOUT, client.fetch_resource_page(id, 0, page)).await {
            Ok(Ok((items, pager))) => {
                let has_more = pager
                    .get("hasMore")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                let found = !is_movie && items.iter().any(|i| se_ep(i) == (season, episode));
                all.extend(items);
                if !has_more || found || page - first_page >= 10 {
                    break;
                }
                page += 1;
            }
            _ => {
                failed = true;
                break;
            }
        }
    }

    let (merged, placeholders) =
        crate::providers::moviebox::adapt::merge_stream_items(detector, all);
    let items: Vec<Value> = if is_movie {
        merged
    } else {
        merged
            .into_iter()
            .filter(|i| se_ep(i) == (season, episode))
            .collect()
    };
    if items.is_empty() {
        return Err(if placeholders > 0 {
            crate::providers::moviebox::PLACEHOLDER_ONLY_MESSAGE.to_string()
        } else if failed {
            "Network connection to MovieBox failed".to_string()
        } else {
            "No stream sources available".to_string()
        });
    }
    Ok(items)
}

pub async fn items(
    state: &WebState,
    provider: ProviderKind,
    id: &str,
    season: usize,
    episode: usize,
) -> Result<Vec<Value>, String> {
    use crate::providers::ReleaseProvider;
    let releases: Result<Vec<Release>, String> = match provider {
        ProviderKind::MovieBox => return moviebox_items(state, id, season, episode).await,
        ProviderKind::FourKHdHub => match state.service.fourk_client.as_ref() {
            Some(c) => c.episode_streams(id, season, episode).await,
            None => Err("4KHDHub provider is unavailable".into()),
        },
        ProviderKind::BdixCircleFtp => {
            state
                .service
                .circleftp_client
                .episode_streams(id, season, episode)
                .await
        }
        ProviderKind::BdixDhakaFlix => {
            state
                .service
                .dhakaflix_client
                .episode_streams(id, season, episode)
                .await
        }
        ProviderKind::Addons => Err("Addon sources are not supported in the web app yet".into()),
    };
    let releases = releases?;
    if releases.is_empty() {
        return Err("No exact release found".into());
    }
    match crate::providers::fourkhdhub::releases_to_moviebox_json(&releases) {
        Value::Array(list) => Ok(list),
        _ => Err("Unexpected release format".into()),
    }
}

/// Turns one stream item into a URL (plus any headers it needs).
pub async fn resolve(
    state: &WebState,
    provider: ProviderKind,
    item: &Value,
) -> Result<PlaybackSource, String> {
    match provider {
        ProviderKind::MovieBox => {
            let link = item
                .get("resourceLink")
                .and_then(|l| l.as_str())
                .filter(|l| !l.is_empty())
                .ok_or("This source has no playable link")?;
            Ok(PlaybackSource::bare(provider, link, None))
        }
        ProviderKind::FourKHdHub => {
            let release: Release = item
                .get("_fourk_release")
                .and_then(|v| serde_json::from_value(v.clone()).ok())
                .ok_or("Missing release data")?;
            let client = state
                .service
                .fourk_client
                .as_ref()
                .ok_or("4KHDHub provider is unavailable")?;
            client
                .resolve_release(&release)
                .await
                .map_err(|e| e.to_string())
        }
        ProviderKind::BdixCircleFtp | ProviderKind::BdixDhakaFlix => {
            let release: Release = item
                .get("_addon_release")
                .or_else(|| item.get("_fourk_release"))
                .and_then(|v| serde_json::from_value(v.clone()).ok())
                .ok_or("Missing release data")?;
            let mirror = release
                .mirrors
                .first()
                .ok_or("No playable mirrors were found")?;
            Ok(PlaybackSource {
                provider,
                url: mirror.resolver_url.clone(),
                headers: mirror.headers.clone(),
                subtitle: None,
                source_label: mirror.label.clone(),
            })
        }
        ProviderKind::Addons => Err("Addon sources are not supported in the web app yet".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn page_estimate_counts_prior_seasons() {
        let d = json!({"seasons":{"seasons":[{"se":1,"maxEp":10},{"se":2,"maxEp":15}]}});
        assert_eq!(estimated_page(&d, 1, 1), 1);
        assert_eq!(estimated_page(&d, 2, 1), 1); // 10 prior
        assert_eq!(estimated_page(&d, 2, 12), 2); // 21 prior
        assert_eq!(estimated_page(&json!({}), 1, 41), 3);
    }
}
