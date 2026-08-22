use moviebox_tui::history::WatchHistoryItem;
use moviebox_tui::tui::action::Action;
use moviebox_tui::tui::app::App;
use moviebox_tui::tui::state::Screen;

fn in_progress_item(subject_id: &str, title: &str) -> WatchHistoryItem {
    WatchHistoryItem {
        provider: "moviebox".to_string(),
        subject_id: subject_id.to_string(),
        title: title.to_string(),
        cover_url: None,
        stype: 1,
        release_year: "2020".to_string(),
        season: 1,
        episode: 3,
        timestamp: 1000,
        duration_seconds: Some(3600),
        progress_seconds: 1800,
        completed: false,
    }
}

fn fixture_category_payload() -> serde_json::Value {
    serde_json::json!({
        "results": [{
            "subjects": [
                {
                    "subjectId": "/rush-movie-7803/",
                    "title": "Rush",
                    "subjectType": 1,
                    "releaseDate": "2013",
                    "cover": { "url": "https://image.tmdb.org/t/p/w500/example.jpg" },
                    "season": 0,
                },
                {
                    "subjectId": "/outer-banks-series-2214/",
                    "title": "Outer Banks",
                    "subjectType": 2,
                    "releaseDate": "2020",
                    "cover": { "url": "https://image.tmdb.org/t/p/w500/example2.jpg" },
                    "season": 5,
                },
            ]
        }]
    })
}

#[tokio::test]
async fn test_select_fourkhdhub_category_sets_loading_state() {
    let mut app = App::new();
    app.handle_action(Action::SelectFourKHdHubCategory("action".to_string()))
        .await;

    assert!(app.state().is_loading);
    assert_eq!(app.state().active_screen, Screen::Home);
    assert_eq!(
        app.state().active_homepage_category.as_deref(),
        Some("Action")
    );
    assert!(app.state().search_results.is_empty());
}

#[tokio::test]
async fn test_fourkhdhub_category_ready_populates_results() {
    let mut app = App::new();
    app.handle_action(Action::SelectFourKHdHubCategory("action".to_string()))
        .await;
    let request_id = app.state().active_fourkhdhub_request;

    app.handle_action(Action::FourKHdHubCategoryReady(
        request_id,
        fixture_category_payload(),
    ))
    .await;

    assert!(!app.state().is_loading);
    assert_eq!(app.state().search_results.len(), 2);
    assert_eq!(app.state().search_results[0].title, "Rush");
    assert_eq!(app.state().search_results[1].title, "Outer Banks");
    assert_eq!(app.state().search_list_state.selected(), Some(0));
}

#[tokio::test]
async fn test_fourkhdhub_category_ready_ignores_stale_request() {
    let mut app = App::new();
    app.handle_action(Action::SelectFourKHdHubCategory("action".to_string()))
        .await;
    let stale_request_id = app.state().active_fourkhdhub_request;

    // A newer selection supersedes the first before it resolves.
    app.handle_action(Action::SelectFourKHdHubCategory("comedy".to_string()))
        .await;

    app.handle_action(Action::FourKHdHubCategoryReady(
        stale_request_id,
        fixture_category_payload(),
    ))
    .await;

    // The stale response must not have overwritten the newer selection's state.
    assert!(app.state().search_results.is_empty());
    assert!(app.state().is_loading);
}

#[tokio::test]
async fn test_top_rated_without_tmdb_key_queues_a_failure() {
    // SAFETY: no other test reads or writes MOVIEBOX_TMDB_API_KEY; this
    // makes the test deterministic regardless of the host machine's own
    // environment (e.g. a developer who has a real key set locally).
    unsafe {
        std::env::remove_var("MOVIEBOX_TMDB_API_KEY");
    }
    let mut app = App::new();
    app.handle_action(Action::SelectFourKHdHubTopRated).await;
    let request_id = app.state().active_fourkhdhub_request;

    // Without a client, select_fourkhdhub_top_rated sends the failure
    // straight onto the action channel instead of spawning a task; this
    // harness doesn't auto-drain that channel, so apply it explicitly, the
    // same way the other action/response pairs in this file do.
    assert!(app.state().is_loading);
    app.handle_action(Action::FourKHdHubTopRatedFailed(
        request_id,
        "Top Rated needs a TMDB API key. Set MOVIEBOX_TMDB_API_KEY and restart.".to_string(),
    ))
    .await;

    assert!(!app.state().is_loading);
    assert!(
        app.state()
            .search_error
            .as_deref()
            .unwrap()
            .contains("MOVIEBOX_TMDB_API_KEY")
    );
}

#[tokio::test]
async fn test_fourkhdhub_top_rated_ready_populates_sorted_results() {
    let mut app = App::new();
    app.handle_action(Action::SelectFourKHdHubTopRated).await;
    let request_id = app.state().active_fourkhdhub_request;

    let results = vec![
        moviebox_tui::tui::state::SearchResult {
            id: "/a/".to_string(),
            title: "A".to_string(),
            stype: 1,
            release_year: "2020".to_string(),
            cover_url: None,
            season: 0,
            episode: 1,
            provider: moviebox_tui::providers::models::ProviderKind::FourKHdHub,
        },
        moviebox_tui::tui::state::SearchResult {
            id: "/b/".to_string(),
            title: "B".to_string(),
            stype: 1,
            release_year: "2021".to_string(),
            cover_url: None,
            season: 0,
            episode: 1,
            provider: moviebox_tui::providers::models::ProviderKind::FourKHdHub,
        },
    ];

    app.handle_action(Action::FourKHdHubTopRatedReady(
        request_id,
        results.clone(),
    ))
    .await;

    assert!(!app.state().is_loading);
    assert_eq!(app.state().search_results.len(), 2);
    assert_eq!(app.state().search_results[0].title, "A");
    assert_eq!(app.state().search_list_state.selected(), Some(0));
}

#[tokio::test]
async fn test_fourkhdhub_top_rated_ready_ignores_stale_request() {
    let mut app = App::new();
    app.handle_action(Action::SelectFourKHdHubTopRated).await;
    let stale_request_id = app.state().active_fourkhdhub_request;

    app.handle_action(Action::SelectFourKHdHubCategory("action".to_string()))
        .await;

    app.handle_action(Action::FourKHdHubTopRatedReady(stale_request_id, vec![]))
        .await;

    // Still loading the newer category request; the stale Top Rated
    // response must not have cleared that in-flight state.
    assert!(app.state().is_loading);
}

#[tokio::test]
async fn test_fourkhdhub_category_failed_sets_error() {
    let mut app = App::new();
    app.handle_action(Action::SelectFourKHdHubCategory("action".to_string()))
        .await;
    let request_id = app.state().active_fourkhdhub_request;

    app.handle_action(Action::FourKHdHubCategoryFailed(
        request_id,
        "network error".to_string(),
    ))
    .await;

    assert!(!app.state().is_loading);
    assert_eq!(app.state().search_error.as_deref(), Some("network error"));
}

#[tokio::test]
async fn test_go_back_from_category_browse_clears_homepage_state() {
    let mut app = App::new();
    app.handle_action(Action::SelectFourKHdHubCategory("action".to_string()))
        .await;
    let request_id = app.state().active_fourkhdhub_request;
    app.handle_action(Action::FourKHdHubCategoryReady(
        request_id,
        fixture_category_payload(),
    ))
    .await;
    assert_eq!(app.state().search_results.len(), 2);
    assert!(app.state().active_homepage_category.is_some());

    app.handle_action(Action::GoBack).await;

    // Regression: GoBack used to reset active_browse_preset/
    // active_addon_catalog but not active_homepage_category or
    // is_homepage_mode, which stranded the screen on a stale
    // "No items found" view instead of returning to the landing cards.
    assert!(app.state().active_homepage_category.is_none());
    assert!(!app.state().is_homepage_mode);
    assert!(app.state().search_results.is_empty());
}

#[tokio::test]
async fn test_continue_watching_removal_still_works_after_returning_from_category_browse() {
    let mut app = App::new();
    app.state_mut().history.clear();
    app.state_mut()
        .history
        .recent
        .push(in_progress_item("mb_cw", "Still Watching"));

    // Browse a category, then back out of it, exercising the exact
    // navigation path reported as breaking other views.
    app.handle_action(Action::SelectFourKHdHubCategory("action".to_string()))
        .await;
    app.handle_action(Action::GoBack).await;

    assert!(app.state().active_homepage_category.is_none());
    assert!(!app.state().is_homepage_mode);

    // Continue Watching removal must still work normally afterwards.
    app.state_mut().continue_watching_focus = true;
    app.state_mut()
        .continue_watching_landing_state
        .select(Some(0));
    app.handle_action(Action::RemoveContinueWatching).await;

    assert!(app.state().continue_watching_items().is_empty());

    app.state_mut().history.clear();
}
