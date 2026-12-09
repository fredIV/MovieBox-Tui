use moviebox_tui::tui::action::Action;
use moviebox_tui::tui::app::App;
use moviebox_tui::tui::state::Screen;

fn season(se: i64) -> serde_json::Value {
    serde_json::json!({ "se": se })
}

#[tokio::test]
async fn test_play_next_episode_ignored_when_user_navigated_away() {
    let mut app = App::new();
    app.state_mut().active_screen = Screen::Home;
    app.state_mut().active_subject_id = Some("show_1".to_string());
    app.state_mut().available_seasons = vec![season(1)];
    app.state_mut().available_episode_numbers = vec![vec![1, 2, 3]];

    app.handle_action(Action::PlayNextEpisode {
        subject_id: "show_1".to_string(),
        season: 1,
        episode: 2,
        resource_index: 0,
    })
    .await;

    // Screen isn't Details, so the guard must refuse to touch navigation state.
    assert_eq!(app.state().season_list_state.selected(), None);
    assert_eq!(app.state().episode_list_state.selected(), None);
    assert_eq!(app.state().pending_autoplay_resource_index, None);
}

#[tokio::test]
async fn test_play_next_episode_ignored_for_a_different_subject() {
    let mut app = App::new();
    app.state_mut().active_screen = Screen::Details;
    app.state_mut().active_subject_id = Some("show_1".to_string());
    app.state_mut().available_seasons = vec![season(1)];
    app.state_mut().available_episode_numbers = vec![vec![1, 2, 3]];

    app.handle_action(Action::PlayNextEpisode {
        subject_id: "show_2".to_string(),
        season: 1,
        episode: 2,
        resource_index: 0,
    })
    .await;

    assert_eq!(app.state().season_list_state.selected(), None);
    assert_eq!(app.state().pending_autoplay_resource_index, None);
}

#[tokio::test]
async fn test_play_next_episode_selects_correct_indices_within_same_season() {
    let mut app = App::new();
    app.state_mut().active_screen = Screen::Details;
    app.state_mut().active_subject_id = Some("show_1".to_string());
    app.state_mut().available_seasons = vec![season(1), season(2)];
    app.state_mut().available_episode_numbers = vec![vec![1, 2, 3], vec![1, 2]];

    app.handle_action(Action::PlayNextEpisode {
        subject_id: "show_1".to_string(),
        season: 1,
        episode: 3,
        resource_index: 2,
    })
    .await;

    assert_eq!(app.state().season_list_state.selected(), Some(0));
    assert_eq!(app.state().episode_list_state.selected(), Some(2));
    assert_eq!(app.state().pending_autoplay_resource_index, Some(2));
}

#[tokio::test]
async fn test_play_next_episode_selects_correct_indices_across_season_boundary() {
    let mut app = App::new();
    app.state_mut().active_screen = Screen::Details;
    app.state_mut().active_subject_id = Some("show_1".to_string());
    app.state_mut().available_seasons = vec![season(1), season(2)];
    app.state_mut().available_episode_numbers = vec![vec![1, 2, 3], vec![1, 2]];

    app.handle_action(Action::PlayNextEpisode {
        subject_id: "show_1".to_string(),
        season: 2,
        episode: 1,
        resource_index: 0,
    })
    .await;

    assert_eq!(app.state().season_list_state.selected(), Some(1));
    assert_eq!(app.state().episode_list_state.selected(), Some(0));
}

#[tokio::test]
async fn test_play_next_episode_ignored_when_season_not_found() {
    let mut app = App::new();
    app.state_mut().active_screen = Screen::Details;
    app.state_mut().active_subject_id = Some("show_1".to_string());
    app.state_mut().available_seasons = vec![season(1)];
    app.state_mut().available_episode_numbers = vec![vec![1, 2, 3]];

    // Season 2 doesn't exist in available_seasons; must no-op, not panic.
    app.handle_action(Action::PlayNextEpisode {
        subject_id: "show_1".to_string(),
        season: 2,
        episode: 1,
        resource_index: 0,
    })
    .await;

    assert_eq!(app.state().season_list_state.selected(), None);
    assert_eq!(app.state().pending_autoplay_resource_index, None);
}
