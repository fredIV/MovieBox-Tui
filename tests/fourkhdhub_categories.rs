use moviebox_tui::tui::action::Action;
use moviebox_tui::tui::app::App;
use moviebox_tui::tui::state::Screen;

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
