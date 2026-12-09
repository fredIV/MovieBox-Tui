use moviebox_tui::providers::models::ProviderKind;
use moviebox_tui::tui::action::Action;
use moviebox_tui::tui::app::App;
use moviebox_tui::tui::state::{Screen, SearchResult};

fn dummy_result(id: &str, title: &str) -> SearchResult {
    SearchResult {
        id: id.to_string(),
        title: title.to_string(),
        stype: 1,
        release_year: "2021".to_string(),
        cover_url: None,
        season: 0,
        episode: 1,
        provider: ProviderKind::MovieBox,
    }
}

#[test]
fn test_top_movies_landing_items_caps_at_five_and_visibility_requires_content() {
    let mut app = App::new();
    assert!(!app.state().top_movies_landing_visible());

    for i in 0..7 {
        app.state_mut()
            .top_movies
            .push(dummy_result(&format!("mb_{i}"), "Title"));
    }

    assert!(app.state().top_movies_landing_visible());
    assert_eq!(app.state().top_movies_landing_items().len(), 5);
}

#[tokio::test]
async fn test_open_top_movie_navigates_to_details_screen() {
    let mut app = App::new();
    app.state_mut()
        .top_movies
        .push(dummy_result("mb_top_1", "Dune"));

    app.state_mut().active_screen = Screen::Home;
    app.handle_action(Action::OpenTopMovie(0)).await;

    assert_eq!(app.state().active_screen, Screen::Details);
    assert_eq!(app.state().active_subject_id.as_deref(), Some("mb_top_1"));
}

fn fixture_homepage_payload() -> serde_json::Value {
    serde_json::json!({
        "items": [
            {
                "title": "Top Movies",
                "subjects": [
                    { "subjectId": "1", "title": "Dune", "subjectType": 1, "releaseDate": "2021-10-01" },
                ]
            },
            {
                "title": "🦸🏻Super Hero",
                "subjects": [
                    { "subjectId": "2", "title": "Blue Beetle", "subjectType": 1, "releaseDate": "2023-08-18" },
                    { "subjectId": "3", "title": "Shazam", "subjectType": 1, "releaseDate": "2019-04-05" },
                ]
            },
            { "title": "Empty Shelf", "subjects": [] },
        ]
    })
}

#[tokio::test]
async fn test_select_homepage_category_populates_results_from_cache() {
    let mut app = App::new();
    app.state_mut().homepage_shelf_cache = Some(fixture_homepage_payload());
    app.state_mut().homepage_categories =
        vec!["Top Movies".to_string(), "🦸🏻Super Hero".to_string()];

    app.handle_action(Action::SelectHomepageCategory("🦸🏻Super Hero".to_string()))
        .await;

    assert_eq!(
        app.state().active_homepage_category.as_deref(),
        Some("🦸🏻Super Hero")
    );
    assert_eq!(app.state().search_results.len(), 2);
    assert_eq!(app.state().search_results[0].title, "Blue Beetle");
    assert_eq!(app.state().search_list_state.selected(), Some(0));
}

#[tokio::test]
async fn test_select_homepage_category_without_cache_is_a_no_op() {
    let mut app = App::new();
    app.state_mut().homepage_shelf_cache = None;

    app.handle_action(Action::SelectHomepageCategory("Top Movies".to_string()))
        .await;

    assert!(app.state().active_homepage_category.is_none());
    assert!(app.state().search_results.is_empty());
}

#[tokio::test]
async fn test_move_down_from_favorites_bottom_hands_off_to_top_movies() {
    let mut app = App::new();
    app.state_mut().favorites.clear();
    app.state_mut().top_movies.clear();

    app.state_mut()
        .favorites
        .items
        .push(moviebox_tui::favorites::FavoriteItem {
            provider: "moviebox".to_string(),
            subject_id: "fav_1".to_string(),
            title: "Only Favorite".to_string(),
            cover_url: None,
            stype: 1,
            release_year: "2020".to_string(),
            added_at: 1000,
        });
    app.state_mut()
        .top_movies
        .push(dummy_result("mb_top_1", "Dune"));

    app.state_mut().active_screen = Screen::Home;
    app.state_mut().favorites_focus = true;
    app.state_mut().favorites_landing_state.select(Some(0));

    app.handle_action(Action::MoveDown).await;

    assert!(!app.state().favorites_focus);
    assert!(app.state().top_movies_focus);
    assert_eq!(app.state().top_movies_landing_state.selected(), Some(0));

    app.state_mut().favorites.clear();
    app.state_mut().top_movies.clear();
}

#[tokio::test]
async fn test_move_up_from_top_movies_top_hands_off_to_favorites() {
    let mut app = App::new();
    app.state_mut().favorites.clear();
    app.state_mut().top_movies.clear();

    app.state_mut()
        .favorites
        .items
        .push(moviebox_tui::favorites::FavoriteItem {
            provider: "moviebox".to_string(),
            subject_id: "fav_1".to_string(),
            title: "Only Favorite".to_string(),
            cover_url: None,
            stype: 1,
            release_year: "2020".to_string(),
            added_at: 1000,
        });
    app.state_mut()
        .top_movies
        .push(dummy_result("mb_top_1", "Dune"));

    app.state_mut().active_screen = Screen::Home;
    app.state_mut().top_movies_focus = true;
    app.state_mut().top_movies_landing_state.select(Some(0));

    app.handle_action(Action::MoveUp).await;

    assert!(!app.state().top_movies_focus);
    assert!(app.state().favorites_focus);
    assert_eq!(app.state().favorites_landing_state.selected(), Some(0));

    app.state_mut().favorites.clear();
    app.state_mut().top_movies.clear();
}
