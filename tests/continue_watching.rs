use moviebox_tui::history::WatchHistoryItem;
use moviebox_tui::providers::models::ProviderKind;
use moviebox_tui::tui::action::Action;
use moviebox_tui::tui::app::App;
use moviebox_tui::tui::state::Screen;

#[allow(clippy::too_many_arguments)]
fn in_progress_item(subject_id: &str, title: &str, stype: i64, timestamp: u64) -> WatchHistoryItem {
    WatchHistoryItem {
        provider: "moviebox".to_string(),
        subject_id: subject_id.to_string(),
        title: title.to_string(),
        cover_url: None,
        stype,
        release_year: "2020".to_string(),
        season: 1,
        episode: 3,
        timestamp,
        duration_seconds: Some(3600),
        progress_seconds: 1800,
        completed: false,
    }
}

#[test]
fn test_continue_watching_items_excludes_completed_and_not_started() {
    let mut app = App::new();
    app.state_mut().history.clear();

    let mut in_progress = in_progress_item("mb_1", "In Progress", 1, 1000);
    let mut completed = in_progress_item("mb_2", "Completed", 1, 2000);
    completed.completed = true;
    let mut not_started = in_progress_item("mb_3", "Barely Started", 1, 3000);
    not_started.progress_seconds = 5;
    in_progress.progress_seconds = 1800;

    app.state_mut().history.recent.push(in_progress);
    app.state_mut().history.recent.push(completed);
    app.state_mut().history.recent.push(not_started);

    let items = app.state().continue_watching_items();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].subject_id, "mb_1");

    app.state_mut().history.clear();
}

#[test]
fn test_continue_watching_items_orders_newest_first_and_caps_at_five() {
    let mut app = App::new();
    app.state_mut().history.clear();

    for i in 0..7 {
        app.state_mut().history.recent.push(in_progress_item(
            &format!("mb_{i}"),
            "Title",
            1,
            1000 + i as u64,
        ));
    }

    let items = app.state().continue_watching_items();
    assert_eq!(items.len(), 5);
    assert_eq!(items[0].subject_id, "mb_6");
    assert_eq!(items[4].subject_id, "mb_2");

    app.state_mut().history.clear();
}

#[tokio::test]
async fn test_open_continue_watching_navigates_to_details_screen() {
    let mut app = App::new();
    app.state_mut().history.clear();
    app.state_mut()
        .history
        .recent
        .push(in_progress_item("mb_open", "Arrival", 1, 5000));

    app.state_mut().active_screen = Screen::Home;
    app.handle_action(Action::OpenContinueWatching(0)).await;

    assert_eq!(app.state().active_screen, Screen::Details);
    assert_eq!(app.state().active_subject_id.as_deref(), Some("mb_open"));

    app.state_mut().history.clear();
}

#[tokio::test]
async fn test_open_continue_watching_switches_active_provider_to_items_own_provider() {
    let mut app = App::new();
    app.state_mut().history.clear();
    let mut item = in_progress_item("mb_open_provider", "Arrival", 1, 5000);
    item.provider = "moviebox".to_string();
    app.state_mut().history.recent.push(item);

    // Simulate having a different provider active (e.g. the user left the
    // app on 4KHDHub) when opening a MovieBox item from Continue Watching.
    app.state_mut().active_provider = ProviderKind::FourKHdHub;
    app.state_mut().active_screen = Screen::Home;
    app.handle_action(Action::OpenContinueWatching(0)).await;

    assert_eq!(app.state().active_provider, ProviderKind::MovieBox);
    assert_eq!(
        app.state().active_subject_id.as_deref(),
        Some("mb_open_provider")
    );

    app.state_mut().history.clear();
}

#[tokio::test]
async fn test_remove_continue_watching_deletes_selected_item() {
    let mut app = App::new();
    app.state_mut().history.clear();
    app.state_mut()
        .history
        .recent
        .push(in_progress_item("mb_keep", "Keep Me", 1, 1000));
    app.state_mut()
        .history
        .recent
        .push(in_progress_item("mb_remove", "Remove Me", 1, 2000));

    app.state_mut().continue_watching_focus = true;
    // Newest first, so index 0 is "mb_remove".
    app.state_mut()
        .continue_watching_landing_state
        .select(Some(0));

    app.handle_action(Action::RemoveContinueWatching).await;

    let remaining = app.state().continue_watching_items();
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].subject_id, "mb_keep");

    app.state_mut().history.clear();
}

#[tokio::test]
async fn test_remove_continue_watching_clears_focus_when_list_empties() {
    let mut app = App::new();
    app.state_mut().history.clear();
    app.state_mut()
        .history
        .recent
        .push(in_progress_item("mb_only", "Only One", 1, 1000));

    app.state_mut().continue_watching_focus = true;
    app.state_mut()
        .continue_watching_landing_state
        .select(Some(0));

    app.handle_action(Action::RemoveContinueWatching).await;

    assert!(app.state().continue_watching_items().is_empty());
    assert!(!app.state().continue_watching_focus);
    assert_eq!(app.state().continue_watching_landing_state.selected(), None);

    app.state_mut().history.clear();
}

#[tokio::test]
async fn test_remove_continue_watching_with_no_selection_is_a_no_op() {
    let mut app = App::new();
    app.state_mut().history.clear();
    app.state_mut()
        .history
        .recent
        .push(in_progress_item("mb_untouched", "Untouched", 1, 1000));

    app.state_mut().continue_watching_focus = true;
    app.state_mut().continue_watching_landing_state.select(None);

    app.handle_action(Action::RemoveContinueWatching).await;

    assert_eq!(app.state().continue_watching_items().len(), 1);

    app.state_mut().history.clear();
}
