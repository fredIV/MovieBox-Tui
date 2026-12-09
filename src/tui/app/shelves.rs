use super::App;
use crate::providers::models::ProviderKind;
use crate::tui::{action::Action, overlay::NotificationKind, state::Screen, state::SearchResult};

const TOP_MOVIES_SHELF_TITLE: &str = "Top Movies";

/// Descending by rating, with unmatched titles (no TMDb rating found)
/// sinking to the bottom rather than being dropped, so a lookup miss still
/// shows the title, matching how known-vs-unknown metrics are already
/// ordered for MovieBox's browse presets.
fn compare_ratings_desc(left: Option<f64>, right: Option<f64>) -> std::cmp::Ordering {
    match (left, right) {
        (Some(l), Some(r)) => r.partial_cmp(&l).unwrap_or(std::cmp::Ordering::Equal),
        (Some(_), None) => std::cmp::Ordering::Less,
        (None, Some(_)) => std::cmp::Ordering::Greater,
        (None, None) => std::cmp::Ordering::Equal,
    }
}

fn shelf_subject_to_search_result(
    item: &serde_json::Value,
    provider: ProviderKind,
) -> Option<SearchResult> {
    let id = item.get("subjectId").and_then(|v| v.as_str())?.to_string();
    if id.is_empty() {
        return None;
    }
    let raw_title = item
        .get("title")
        .and_then(|t| t.as_str())
        .unwrap_or("Unknown");
    let title = crate::providers::moviebox::clean_moviebox_title(raw_title);
    let stype = item
        .get("subjectType")
        .and_then(|s| s.as_i64())
        .unwrap_or(1);
    let release_year = item
        .get("releaseDate")
        .and_then(|rd| rd.as_str())
        .unwrap_or("")
        .split('-')
        .next()
        .unwrap_or("")
        .to_string();
    let cover_url = item
        .get("cover")
        .and_then(|c| c.get("url"))
        .and_then(|u| u.as_str())
        .map(|s| s.to_string());
    Some(SearchResult {
        id,
        title,
        stype,
        release_year,
        cover_url,
        season: 0,
        episode: 1,
        provider,
    })
}

/// Finds the homepage row with an exact title match and converts its
/// subjects. Unlike the fuzzy `BrowsePreset` matching, an unmatched category
/// title yields nothing rather than falling back to every row's contents.
fn extract_shelf_items(payload: &serde_json::Value, shelf_title: &str) -> Vec<SearchResult> {
    let Some(items) = payload.get("items").and_then(|i| i.as_array()) else {
        return Vec::new();
    };
    let mut results = Vec::new();
    let mut seen_ids = std::collections::HashSet::new();
    for group in items {
        if group.get("title").and_then(|t| t.as_str()) != Some(shelf_title) {
            continue;
        }
        let Some(subjects) = group.get("subjects").and_then(|s| s.as_array()) else {
            continue;
        };
        for subject in subjects {
            if let Some(result) = shelf_subject_to_search_result(subject, ProviderKind::MovieBox)
                && seen_ids.insert(result.id.clone())
            {
                results.push(result);
            }
        }
    }
    results
}

/// Every named, non-empty homepage row title, in the order the provider
/// returned them, deduped. This is the "browse by curated category" list:
/// whatever collections the provider is actually featuring today, shown as
/// they are rather than mapped onto a fixed genre taxonomy.
fn extract_category_titles(payload: &serde_json::Value) -> Vec<String> {
    let Some(items) = payload.get("items").and_then(|i| i.as_array()) else {
        return Vec::new();
    };
    let mut titles = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for group in items {
        let Some(title) = group.get("title").and_then(|t| t.as_str()) else {
            continue;
        };
        let has_subjects = group
            .get("subjects")
            .and_then(|s| s.as_array())
            .is_some_and(|a| !a.is_empty());
        if has_subjects && seen.insert(title.to_string()) {
            titles.push(title.to_string());
        }
    }
    titles
}

/// The display title/year for a Details subject, read from whatever shape
/// `selected_details` happens to be in (providers populate it differently)
/// — same fallback chain `build_watch_history_item` uses.
pub(super) fn details_title_and_year(details: &serde_json::Value) -> Option<(String, String)> {
    let raw_title = details.get("title").and_then(|t| t.as_str())?;
    let title = crate::providers::moviebox::clean_moviebox_title(raw_title);
    let year = details
        .get("releaseDate")
        .or_else(|| details.get("year"))
        .or_else(|| details.get("releaseYear"))
        .and_then(|y| y.as_str())
        .unwrap_or("")
        .split('-')
        .next()
        .unwrap_or("")
        .to_string();
    Some((title, year))
}

impl App {
    pub(super) async fn handle_shelves(&mut self, action: Action) -> Option<()> {
        match action {
            Action::FetchHomepageShelves => {
                self.fetch_homepage_shelves();
            }
            Action::HomepageShelvesReady(payload) => {
                self.apply_homepage_shelves(payload);
            }
            Action::OpenTopMovie(index) => {
                self.open_top_movie(index);
            }
            Action::SelectHomepageCategory(title) => {
                self.select_homepage_category(title);
            }
            Action::SelectFourKHdHubCategory(slug) => {
                self.select_fourkhdhub_category(slug);
            }
            Action::FourKHdHubCategoryReady(request_id, payload) => {
                self.apply_fourkhdhub_category(request_id, payload);
            }
            Action::FourKHdHubCategoryFailed(request_id, error) => {
                self.fail_fourkhdhub_category(request_id, error);
            }
            Action::SelectFourKHdHubTopRated => {
                self.select_fourkhdhub_top_rated();
            }
            Action::FourKHdHubTopRatedReady(request_id, results) => {
                self.apply_fourkhdhub_top_rated(request_id, results);
            }
            Action::FourKHdHubTopRatedFailed(request_id, error) => {
                self.fail_fourkhdhub_category(request_id, error);
            }
            Action::SelectFourKHdHubTrending => {
                self.select_fourkhdhub_trending();
            }
            Action::FourKHdHubTrendingReady(request_id, results) => {
                // Same shape as Top Rated's result (a ranked, already-native
                // `Vec<SearchResult>` ready to display) so the same apply
                // logic covers both.
                self.apply_fourkhdhub_top_rated(request_id, results);
            }
            Action::FourKHdHubTrendingFailed(request_id, error) => {
                self.fail_fourkhdhub_category(request_id, error);
            }
            Action::ShowSimilarTitles => {
                self.show_similar_titles();
            }
            Action::SimilarTitlesReady(request_id, results) => {
                self.apply_similar_titles(request_id, results);
            }
            Action::SimilarTitlesFailed(request_id, error) => {
                self.fail_similar_titles(request_id, error);
            }
            _ => return None,
        }
        None
    }

    fn fetch_homepage_shelves(&self) {
        if self.state.active_provider != ProviderKind::MovieBox {
            return;
        }
        let service = self.service.clone();
        let sender = self.action_sender.clone();
        tokio::spawn(async move {
            if let Ok(payload) = service.homepage("2", 1).await {
                sender.send(Action::HomepageShelvesReady(payload)).ok();
            }
        });
    }

    fn apply_homepage_shelves(&mut self, payload: serde_json::Value) {
        self.state.top_movies = extract_shelf_items(&payload, TOP_MOVIES_SHELF_TITLE);
        self.state.homepage_categories = extract_category_titles(&payload);
        self.state.homepage_shelf_cache = Some(payload);
    }

    fn open_top_movie(&mut self, index: usize) {
        let Some(item) = self.state.top_movies.get(index).cloned() else {
            return;
        };
        let title = item.title.clone();

        self.state.active_screen = Screen::Details;
        self.state.active_subject_id = Some(item.id.clone());
        self.state.selected_details = Some(serde_json::json!({
            "id": item.id,
            "subjectId": item.id,
            "title": item.title,
            "subjectType": item.stype,
            "releaseDate": item.release_year,
            "cover": { "url": item.cover_url },
        }));
        self.state.selected_resources = None;
        self.state.is_loading = true;
        self.state.is_fetching_streams = false;
        self.state.stream_error = None;
        self.state.resource_list_state.select(None);
        self.state.language_list_state.select(Some(0));
        self.state.season_list_state.select(Some(0));
        self.state.episode_list_state.select(Some(0));
        self.state.language_chosen = false;
        self.state.available_seasons.clear();
        if let Some(cached) = self
            .state
            .image_cache
            .get(&item.id)
            .or_else(|| self.state.search_posters.get(&item.id))
        {
            self.state.poster_image = Some((**cached).clone());
        } else {
            self.state.poster_image = None;
        }
        self.state
            .set_status(format!("Loading details for {title}..."), 150);

        self.action_sender
            .send(Action::FetchDetails(item.id, false))
            .ok();
    }

    fn select_homepage_category(&mut self, title: String) {
        let Some(payload) = self.state.homepage_shelf_cache.clone() else {
            return;
        };
        let items = extract_shelf_items(&payload, &title);

        self.state.show_browse_popup = false;
        self.state.browse_list_state.select(None);
        self.state.active_screen = Screen::Home;
        self.state.active_browse_preset = None;
        self.state.active_addon_catalog = None;
        self.state.active_homepage_category = Some(title);
        self.state.is_homepage_mode = true;
        self.state.is_loading = false;
        self.state.search_query.clear();
        self.state.search_error = None;
        self.state.browse_metrics.clear();
        self.state.search_results = items;
        self.state
            .search_list_state
            .select(if self.state.search_results.is_empty() {
                None
            } else {
                Some(0)
            });
        if !self.state.search_results.is_empty() {
            self.prefetch_visible_posters();
        }
    }

    /// Unlike MovieBox's categories (read instantly from a cache fetched at
    /// startup), 4KHDHub's genre archive pages are scraped live per
    /// selection, so this needs a real request/response round trip with
    /// staleness protection against a newer selection landing first.
    fn select_fourkhdhub_category(&mut self, slug: String) {
        let label = crate::providers::fourkhdhub::GENRE_CATEGORIES
            .iter()
            .find(|(_, s)| *s == slug)
            .map(|(label, _)| label.to_string())
            .unwrap_or_else(|| slug.clone());

        self.state.active_fourkhdhub_request = self.state.active_fourkhdhub_request.wrapping_add(1);
        let request_id = self.state.active_fourkhdhub_request;

        self.state.show_browse_popup = false;
        self.state.browse_list_state.select(None);
        self.state.active_screen = Screen::Home;
        self.state.active_browse_preset = None;
        self.state.active_addon_catalog = None;
        self.state.active_homepage_category = Some(label);
        self.state.is_homepage_mode = true;
        self.state.is_loading = true;
        self.state.search_query.clear();
        self.state.search_error = None;
        self.state.browse_metrics.clear();
        self.state.search_results.clear();
        self.state.search_list_state.select(None);

        let service = self.service.clone();
        let sender = self.action_sender.clone();
        tokio::spawn(async move {
            match service.fourkhdhub_category(&slug, 1).await {
                Ok(payload) => {
                    sender
                        .send(Action::FourKHdHubCategoryReady(request_id, payload))
                        .ok();
                }
                Err(error) => {
                    sender
                        .send(Action::FourKHdHubCategoryFailed(request_id, error))
                        .ok();
                }
            }
        });
    }

    fn apply_fourkhdhub_category(&mut self, request_id: u64, payload: serde_json::Value) {
        if request_id != self.state.active_fourkhdhub_request {
            return;
        }
        self.state.is_loading = false;

        let subjects = payload
            .get("results")
            .and_then(|r| r.as_array())
            .and_then(|results| results.first())
            .and_then(|group| group.get("subjects"))
            .and_then(|s| s.as_array())
            .cloned()
            .unwrap_or_default();

        self.state.search_results = subjects
            .iter()
            .filter_map(|item| shelf_subject_to_search_result(item, ProviderKind::FourKHdHub))
            .collect();
        self.state
            .search_list_state
            .select(if self.state.search_results.is_empty() {
                None
            } else {
                Some(0)
            });
        if !self.state.search_results.is_empty() {
            self.prefetch_visible_posters();
        }
    }

    fn fail_fourkhdhub_category(&mut self, request_id: u64, error: String) {
        if request_id != self.state.active_fourkhdhub_request {
            return;
        }
        self.state.is_loading = false;
        self.state.search_error = Some(error);
    }

    /// 4KHDHub has no real "top rated" of its own (its "imdb" category
    /// turned out to be the entire catalog under another name, same page
    /// count as everything else). This pulls a page of movies, enriches
    /// each with a real TMDb rating, and sorts by that instead.
    fn select_fourkhdhub_top_rated(&mut self) {
        self.state.active_fourkhdhub_request = self.state.active_fourkhdhub_request.wrapping_add(1);
        let request_id = self.state.active_fourkhdhub_request;

        self.state.show_browse_popup = false;
        self.state.browse_list_state.select(None);
        self.state.active_screen = Screen::Home;
        self.state.active_browse_preset = None;
        self.state.active_addon_catalog = None;
        self.state.active_homepage_category = Some("Top Rated".to_string());
        self.state.is_homepage_mode = true;
        self.state.is_loading = true;
        self.state.search_query.clear();
        self.state.search_error = None;
        self.state.browse_metrics.clear();
        self.state.search_results.clear();
        self.state.search_list_state.select(None);

        let Some(tmdb) = self.service.tmdb_client.clone() else {
            self.action_sender
                .send(Action::FourKHdHubTopRatedFailed(
                    request_id,
                    "Top Rated needs a TMDB API key. Set MOVIEBOX_TMDB_API_KEY and restart."
                        .to_string(),
                ))
                .ok();
            return;
        };

        let service = self.service.clone();
        let sender = self.action_sender.clone();
        tokio::spawn(async move {
            let mut candidates = Vec::new();
            for page in 1..=2 {
                match service.fourkhdhub_category("movies", page).await {
                    Ok(payload) => {
                        let subjects = payload
                            .get("results")
                            .and_then(|r| r.as_array())
                            .and_then(|a| a.first())
                            .and_then(|g| g.get("subjects"))
                            .and_then(|s| s.as_array())
                            .cloned()
                            .unwrap_or_default();
                        candidates.extend(subjects.iter().filter_map(|item| {
                            shelf_subject_to_search_result(item, ProviderKind::FourKHdHub)
                        }));
                    }
                    Err(error) => {
                        if candidates.is_empty() {
                            sender
                                .send(Action::FourKHdHubTopRatedFailed(request_id, error))
                                .ok();
                            return;
                        }
                        break;
                    }
                }
            }

            let mut rated: Vec<(SearchResult, Option<f64>)> = Vec::with_capacity(candidates.len());
            for item in candidates {
                let rating = tmdb
                    .find_match("movie", &item.title, &item.release_year)
                    .await
                    .map(|m| m.rating);
                rated.push((item, rating));
            }
            rated.sort_by(|(_, left), (_, right)| compare_ratings_desc(*left, *right));

            let results = rated.into_iter().map(|(item, _)| item).collect();
            sender
                .send(Action::FourKHdHubTopRatedReady(request_id, results))
                .ok();
        });
    }

    /// Unlike Top Rated (a static all-time score), this reflects what's
    /// actually popular on TMDb *this week*: pulls a page of the catalog,
    /// keeps only titles that match something on TMDb's current trending
    /// list, and orders by trending rank rather than by rating.
    fn select_fourkhdhub_trending(&mut self) {
        self.state.active_fourkhdhub_request = self.state.active_fourkhdhub_request.wrapping_add(1);
        let request_id = self.state.active_fourkhdhub_request;

        self.state.show_browse_popup = false;
        self.state.browse_list_state.select(None);
        self.state.active_screen = Screen::Home;
        self.state.active_browse_preset = None;
        self.state.active_addon_catalog = None;
        self.state.active_homepage_category = Some("Trending".to_string());
        self.state.is_homepage_mode = true;
        self.state.is_loading = true;
        self.state.search_query.clear();
        self.state.search_error = None;
        self.state.browse_metrics.clear();
        self.state.search_results.clear();
        self.state.search_list_state.select(None);

        let Some(tmdb) = self.service.tmdb_client.clone() else {
            self.action_sender
                .send(Action::FourKHdHubTrendingFailed(
                    request_id,
                    "Trending needs a TMDB API key. Set MOVIEBOX_TMDB_API_KEY and restart."
                        .to_string(),
                ))
                .ok();
            return;
        };

        let service = self.service.clone();
        let sender = self.action_sender.clone();
        tokio::spawn(async move {
            let trending_ids = tmdb.trending_ids("movie").await;
            if trending_ids.is_empty() {
                sender
                    .send(Action::FourKHdHubTrendingFailed(
                        request_id,
                        "Could not reach TMDB's trending list.".to_string(),
                    ))
                    .ok();
                return;
            }
            let trending_rank: std::collections::HashMap<u64, usize> = trending_ids
                .iter()
                .enumerate()
                .map(|(rank, id)| (*id, rank))
                .collect();

            let mut candidates = Vec::new();
            for page in 1..=2 {
                match service.fourkhdhub_category("movies", page).await {
                    Ok(payload) => {
                        let subjects = payload
                            .get("results")
                            .and_then(|r| r.as_array())
                            .and_then(|a| a.first())
                            .and_then(|g| g.get("subjects"))
                            .and_then(|s| s.as_array())
                            .cloned()
                            .unwrap_or_default();
                        candidates.extend(subjects.iter().filter_map(|item| {
                            shelf_subject_to_search_result(item, ProviderKind::FourKHdHub)
                        }));
                    }
                    Err(error) => {
                        if candidates.is_empty() {
                            sender
                                .send(Action::FourKHdHubTrendingFailed(request_id, error))
                                .ok();
                            return;
                        }
                        break;
                    }
                }
            }

            let mut ranked: Vec<(SearchResult, usize)> = Vec::new();
            for item in candidates {
                let Some(matched) = tmdb
                    .find_match("movie", &item.title, &item.release_year)
                    .await
                else {
                    continue;
                };
                if let Some(&rank) = trending_rank.get(&matched.tmdb_id) {
                    ranked.push((item, rank));
                }
            }
            ranked.sort_by_key(|(_, rank)| *rank);

            let results = ranked.into_iter().map(|(item, _)| item).collect();
            sender
                .send(Action::FourKHdHubTrendingReady(request_id, results))
                .ok();
        });
    }

    fn apply_fourkhdhub_top_rated(&mut self, request_id: u64, results: Vec<SearchResult>) {
        if request_id != self.state.active_fourkhdhub_request {
            return;
        }
        self.state.is_loading = false;
        self.state.search_results = results;
        self.state
            .search_list_state
            .select(if self.state.search_results.is_empty() {
                None
            } else {
                Some(0)
            });
        if !self.state.search_results.is_empty() {
            self.prefetch_visible_posters();
        }
    }

    /// Fetches "More Like This" for whatever's on screen: resolves a TMDb
    /// match for the current title, then asks TMDb what's similar. Picking
    /// a result just runs a normal search for its title on the active
    /// provider (reusing the existing search pipeline) rather than trying
    /// to resolve it to a specific playable item ourselves — TMDb's catalog
    /// and this app's providers are separate namespaces with no shared ID.
    fn show_similar_titles(&mut self) {
        if self.state.active_screen != Screen::Details {
            return;
        }
        self.state.active_similar_titles_request =
            self.state.active_similar_titles_request.wrapping_add(1);
        let request_id = self.state.active_similar_titles_request;

        self.state.similar_titles_popup = true;
        self.state.similar_titles.clear();
        self.state.similar_titles_list_state.select(None);
        self.state.is_loading_similar_titles = true;

        let Some(tmdb) = self.service.tmdb_client.clone() else {
            self.state.is_loading_similar_titles = false;
            self.state.similar_titles_popup = false;
            self.state.notify(
                NotificationKind::Error,
                "More Like This unavailable",
                "Needs a TMDB API key. Set MOVIEBOX_TMDB_API_KEY and restart.",
            );
            return;
        };
        let Some((title, year)) = self
            .state
            .selected_details
            .as_ref()
            .and_then(details_title_and_year)
        else {
            self.state.is_loading_similar_titles = false;
            self.state.similar_titles_popup = false;
            return;
        };
        let media_type = if self.state.available_seasons.is_empty() {
            "movie"
        } else {
            "tv"
        };

        let sender = self.action_sender.clone();
        tokio::spawn(async move {
            let Some(matched) = tmdb.find_match(media_type, &title, &year).await else {
                sender
                    .send(Action::SimilarTitlesFailed(
                        request_id,
                        "No TMDB match found for this title.".to_string(),
                    ))
                    .ok();
                return;
            };
            let similar = tmdb.similar(media_type, matched.tmdb_id).await;
            sender
                .send(Action::SimilarTitlesReady(request_id, similar))
                .ok();
        });
    }

    fn apply_similar_titles(&mut self, request_id: u64, results: Vec<crate::tmdb::TmdbMatch>) {
        if request_id != self.state.active_similar_titles_request {
            return;
        }
        self.state.is_loading_similar_titles = false;
        if results.is_empty() {
            self.state.similar_titles_popup = false;
            self.state.notify(
                NotificationKind::Info,
                "More Like This",
                "TMDB didn't return any similar titles.",
            );
            return;
        }
        self.state.similar_titles = results;
        self.state.similar_titles_list_state.select(Some(0));
    }

    fn fail_similar_titles(&mut self, request_id: u64, error: String) {
        if request_id != self.state.active_similar_titles_request {
            return;
        }
        self.state.is_loading_similar_titles = false;
        self.state.similar_titles_popup = false;
        self.state
            .notify(NotificationKind::Error, "More Like This", error);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_compare_ratings_desc_higher_rating_first() {
        assert_eq!(
            compare_ratings_desc(Some(8.5), Some(6.0)),
            std::cmp::Ordering::Less
        );
    }

    #[test]
    fn test_compare_ratings_desc_unmatched_sinks_to_bottom() {
        assert_eq!(
            compare_ratings_desc(Some(1.0), None),
            std::cmp::Ordering::Less
        );
        assert_eq!(
            compare_ratings_desc(None, Some(1.0)),
            std::cmp::Ordering::Greater
        );
    }

    #[test]
    fn test_compare_ratings_desc_both_unmatched_are_equal() {
        assert_eq!(compare_ratings_desc(None, None), std::cmp::Ordering::Equal);
    }

    fn sample_payload() -> serde_json::Value {
        serde_json::json!({
            "items": [
                {
                    "title": "Top Movies",
                    "subjects": [
                        { "subjectId": "1", "title": "Dune", "subjectType": 1, "releaseDate": "2021-10-01" },
                        { "subjectId": "2", "title": "Arrival", "subjectType": 1, "releaseDate": "2016-11-11" },
                    ]
                },
                {
                    "title": "🦸🏻Super Hero",
                    "subjects": [
                        { "subjectId": "3", "title": "Blue Beetle", "subjectType": 1, "releaseDate": "2023-08-18" },
                    ]
                },
                { "title": "Indian Stars", "subjects": [] },
                { "title": "Banner" },
            ]
        })
    }

    #[test]
    fn test_extract_shelf_items_exact_title_match_only() {
        let payload = sample_payload();
        let items = extract_shelf_items(&payload, "Top Movies");
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].title, "Dune");
        assert_eq!(items[1].title, "Arrival");
    }

    #[test]
    fn test_extract_shelf_items_no_match_yields_nothing() {
        let payload = sample_payload();
        let items = extract_shelf_items(&payload, "Nonexistent Shelf");
        assert!(items.is_empty());
    }

    #[test]
    fn test_extract_shelf_items_dedupes_by_id() {
        let payload = serde_json::json!({
            "items": [{
                "title": "Top Movies",
                "subjects": [
                    { "subjectId": "1", "title": "Dune", "subjectType": 1, "releaseDate": "2021" },
                    { "subjectId": "1", "title": "Dune (dup)", "subjectType": 1, "releaseDate": "2021" },
                ]
            }]
        });
        let items = extract_shelf_items(&payload, "Top Movies");
        assert_eq!(items.len(), 1);
    }

    #[test]
    fn test_extract_category_titles_skips_empty_rows_and_dedupes() {
        let payload = sample_payload();
        let titles = extract_category_titles(&payload);
        assert_eq!(titles, vec!["Top Movies", "🦸🏻Super Hero"]);
    }

    #[test]
    fn test_shelf_subject_to_search_result_maps_fields() {
        let item = serde_json::json!({
            "subjectId": "42",
            "title": "The Bear",
            "subjectType": 2,
            "releaseDate": "2022-06-23",
            "cover": { "url": "https://example.com/cover.jpg" },
        });
        let result = shelf_subject_to_search_result(&item, ProviderKind::MovieBox).unwrap();
        assert_eq!(result.id, "42");
        assert_eq!(result.title, "The Bear");
        assert_eq!(result.stype, 2);
        assert_eq!(result.release_year, "2022");
        assert_eq!(
            result.cover_url.as_deref(),
            Some("https://example.com/cover.jpg")
        );
    }

    #[test]
    fn test_shelf_subject_to_search_result_rejects_missing_id() {
        let item = serde_json::json!({ "title": "No ID" });
        assert!(shelf_subject_to_search_result(&item, ProviderKind::MovieBox).is_none());
    }

    #[test]
    fn test_details_title_and_year_prefers_release_date() {
        let details = serde_json::json!({
            "title": "Dune [Hindi]",
            "releaseDate": "2021-10-13",
        });
        let (title, year) = details_title_and_year(&details).unwrap();
        assert_eq!(title, "Dune");
        assert_eq!(year, "2021");
    }

    #[test]
    fn test_details_title_and_year_falls_back_to_year_fields() {
        let details = serde_json::json!({ "title": "Arrival", "releaseYear": "2016" });
        let (_, year) = details_title_and_year(&details).unwrap();
        assert_eq!(year, "2016");
    }

    #[test]
    fn test_details_title_and_year_none_without_title() {
        let details = serde_json::json!({ "releaseDate": "2021-10-13" });
        assert!(details_title_and_year(&details).is_none());
    }
}
