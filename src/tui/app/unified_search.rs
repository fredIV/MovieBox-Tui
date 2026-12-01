use super::App;
use crate::providers::models::ProviderKind;
use crate::tui::{action::Action, state::SearchResult};

/// Parses one provider's raw search payload (the shared "MovieBox JSON"
/// shape every provider normalizes into — see
/// `fourkhdhub::search_to_moviebox_json`) into displayable results, filtered
/// to whatever actually matches `query` and deduped within this one
/// payload. This is a read-only reimplementation of the parsing half of
/// `Action::SearchSuccess`'s handler in requests.rs — deliberately kept
/// separate rather than shared, since that handler's job is incremental
/// accumulation into `self.state.search_results` across pages for a single
/// provider, whereas this is a one-shot parse of a fresh payload meant to be
/// merged with other providers' results afterward.
pub(super) fn parse_search_subjects(
    payload: &serde_json::Value,
    query: &str,
    provider: ProviderKind,
) -> Vec<SearchResult> {
    let mut results: Vec<SearchResult> = Vec::new();

    let Some(subjects) = payload
        .get("results")
        .and_then(|r| r.as_array())
        .and_then(|arr| arr.first())
        .and_then(|first| first.get("subjects"))
        .and_then(|s| s.as_array())
    else {
        return results;
    };

    let normalized_query = query
        .to_lowercase()
        .replace(|c: char| !c.is_alphanumeric(), "");

    for item in subjects {
        let id = item
            .get("subjectId")
            .and_then(|si| si.as_str())
            .unwrap_or("")
            .to_string();
        let raw_title = item
            .get("title")
            .and_then(|t| t.as_str())
            .unwrap_or("Unknown")
            .to_string();
        let clean_title = crate::providers::moviebox::clean_moviebox_title(&raw_title);

        let normalized_title = raw_title
            .to_lowercase()
            .replace(|c: char| !c.is_alphanumeric(), "");
        if !normalized_title.contains(&normalized_query) && !normalized_query.is_empty() {
            continue;
        }

        let stype = item
            .get("subjectType")
            .and_then(|s| s.as_i64())
            .unwrap_or(0);
        let release_year = item
            .get("releaseDate")
            .and_then(|rd| rd.as_str())
            .unwrap_or("N/A")
            .to_string();
        let cover_url = item
            .get("poster")
            .or_else(|| item.get("cover"))
            .or_else(|| item.get("pic"))
            .and_then(|c| c.as_str().or_else(|| c.get("url").and_then(|u| u.as_str())))
            .map(|s| s.to_string());
        let season = item.get("season").and_then(|s| s.as_u64()).unwrap_or(0) as usize;

        if let Some(existing) = results.iter_mut().find(|r| r.id == id) {
            if season > existing.season {
                existing.season = season;
                existing.title = clean_title;
                existing.stype = stype;
                existing.release_year = release_year;
                existing.cover_url = cover_url;
            }
            continue;
        }

        let raw_lower = raw_title.to_lowercase();
        let is_dub = raw_lower.contains("[hindi]")
            || raw_lower.contains("[tamil]")
            || raw_lower.contains("[telugu]")
            || raw_lower.contains("[english]");

        if is_dub
            && results
                .iter()
                .any(|r| r.title == clean_title && r.stype == stype)
        {
            continue;
        }
        if results
            .iter()
            .any(|r| r.title == clean_title && r.release_year == release_year && r.stype == stype)
        {
            continue;
        }

        if !id.is_empty() {
            results.push(SearchResult {
                id,
                title: clean_title,
                stype,
                release_year,
                cover_url,
                season,
                episode: 1,
                provider,
            });
        }
    }

    results
}

/// Same relevance ordering `Action::SearchSuccess` uses for a single
/// provider's results — exact title match first, then starts-with, then
/// newer/movie-over-series as tiebreakers — applied here across the merged
/// multi-provider set so results don't just end up grouped by provider.
pub(super) fn sort_search_results(results: &mut [SearchResult], query: &str) {
    let query_lower = query.to_lowercase();
    results.sort_by(|a, b| {
        let a_title = a.title.to_lowercase();
        let b_title = b.title.to_lowercase();

        let a_exact = a_title == query_lower;
        let b_exact = b_title == query_lower;

        let a_starts = a_title.starts_with(&query_lower);
        let b_starts = b_title.starts_with(&query_lower);

        b_exact
            .cmp(&a_exact)
            .then_with(|| b_starts.cmp(&a_starts))
            .then_with(|| b.stype.cmp(&a.stype))
            .then_with(|| b.release_year.cmp(&a.release_year))
    });
}

impl App {
    pub(super) async fn handle_unified_search(&mut self, action: Action) -> Option<()> {
        match action {
            Action::UnifiedSearchReady(request_id, results) => {
                self.apply_unified_search_results(request_id, results);
            }
            _ => return None,
        }
        None
    }

    /// Fans `query` out to every enabled non-addon provider concurrently and
    /// merges whatever comes back. A provider that errors or times out just
    /// contributes nothing to the merged list rather than failing the whole
    /// search — the point is "show me everything available," not "fail if
    /// any one source is down."
    pub(super) fn run_unified_search_request(&mut self, query: String) {
        self.state.active_unified_search_request =
            self.state.active_unified_search_request.wrapping_add(1);
        let request_id = self.state.active_unified_search_request;

        let bdix_enabled = self.state.bdix_enabled;
        let providers: Vec<ProviderKind> = ProviderKind::ENABLED
            .into_iter()
            .filter(|p| !p.is_bdix() || bdix_enabled)
            .collect();

        let service = self.service.clone();
        let sender = self.action_sender.clone();
        let search_query = query.clone();
        tokio::spawn(async move {
            let mut handles = Vec::with_capacity(providers.len());
            for provider in providers {
                let service = service.clone();
                let query = search_query.clone();
                handles.push(tokio::spawn(async move {
                    let payload = service.search(provider, &query, 1).await.ok()?;
                    Some(parse_search_subjects(&payload, &query, provider))
                }));
            }

            let mut merged = Vec::new();
            for handle in handles {
                if let Ok(Some(results)) = handle.await {
                    merged.extend(results);
                }
            }
            sort_search_results(&mut merged, &search_query);

            sender
                .send(Action::UnifiedSearchReady(request_id, merged))
                .ok();
        });
    }

    fn apply_unified_search_results(&mut self, request_id: u64, results: Vec<SearchResult>) {
        if request_id != self.state.active_unified_search_request {
            return;
        }
        if self.state.search_query.trim().is_empty() {
            return;
        }
        self.state.is_loading = false;
        let count = results.len();
        self.state.search_results = results;
        self.state
            .search_list_state
            .select(if count == 0 { None } else { Some(0) });
        if count > 0 {
            self.prefetch_visible_posters();
        }
        self.state.set_status(
            if count == 0 {
                "No matches on any enabled provider.".to_string()
            } else {
                format!("Found {count} results across all enabled providers.")
            },
            150,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn subject(id: &str, title: &str, stype: i64, year: &str) -> serde_json::Value {
        serde_json::json!({
            "subjectId": id,
            "title": title,
            "subjectType": stype,
            "releaseDate": year,
        })
    }

    fn payload_with(subjects: Vec<serde_json::Value>) -> serde_json::Value {
        serde_json::json!({ "results": [{ "subjects": subjects }] })
    }

    #[test]
    fn test_parse_search_subjects_filters_by_query() {
        let payload = payload_with(vec![
            subject("1", "Dune", 1, "2021"),
            subject("2", "Arrival", 1, "2016"),
        ]);
        let results = parse_search_subjects(&payload, "dune", ProviderKind::MovieBox);
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].title, "Dune");
        assert_eq!(results[0].provider, ProviderKind::MovieBox);
    }

    #[test]
    fn test_parse_search_subjects_dedupes_dub_variants() {
        let payload = payload_with(vec![
            subject("1", "Dune", 1, "2021"),
            subject("2", "Dune [Hindi]", 1, "2021"),
        ]);
        let results = parse_search_subjects(&payload, "dune", ProviderKind::MovieBox);
        assert_eq!(results.len(), 1);
    }

    #[test]
    fn test_parse_search_subjects_empty_query_matches_everything() {
        let payload = payload_with(vec![subject("1", "Dune", 1, "2021")]);
        let results = parse_search_subjects(&payload, "", ProviderKind::FourKHdHub);
        assert_eq!(results.len(), 1);
    }

    #[test]
    fn test_parse_search_subjects_missing_shape_yields_empty() {
        let payload = serde_json::json!({});
        let results = parse_search_subjects(&payload, "dune", ProviderKind::MovieBox);
        assert!(results.is_empty());
    }

    #[test]
    fn test_sort_search_results_exact_match_first() {
        let mut results = vec![
            SearchResult {
                id: "1".into(),
                title: "Dune Part Two".into(),
                stype: 1,
                release_year: "2024".into(),
                cover_url: None,
                season: 0,
                episode: 1,
                provider: ProviderKind::MovieBox,
            },
            SearchResult {
                id: "2".into(),
                title: "Dune".into(),
                stype: 1,
                release_year: "2021".into(),
                cover_url: None,
                season: 0,
                episode: 1,
                provider: ProviderKind::FourKHdHub,
            },
        ];
        sort_search_results(&mut results, "dune");
        assert_eq!(results[0].title, "Dune");
    }
}
