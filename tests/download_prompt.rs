//! The "save to" prompt and what happens after a download fails.
//!
//! A single test, because it points the app's data directories at a temporary
//! folder through process-wide environment variables.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use moviebox_tui::tui::action::Action;
use moviebox_tui::tui::app::App;
use moviebox_tui::tui::state::Screen;
use serde_json::json;

fn key(code: KeyCode) -> Action {
    Action::Key(KeyEvent::new(code, KeyModifiers::empty()))
}

async fn retype(app: &mut App, text: &str) {
    app.handle_action(Action::Key(KeyEvent::new(
        KeyCode::Char('u'),
        KeyModifiers::CONTROL,
    )))
    .await;
    for character in text.chars() {
        app.handle_action(key(KeyCode::Char(character))).await;
    }
}

fn typed(app: &App) -> String {
    app.state().download_prompt.as_ref().unwrap().input.clone()
}

#[tokio::test]
async fn save_prompt_then_resume_the_same_source_after_a_failure() {
    let root = tempfile::tempdir().unwrap();
    for name in ["CONFIG", "DATA", "CACHE"] {
        // SAFETY: this is the only test in this binary, so nothing else is
        // reading the environment yet.
        unsafe {
            std::env::set_var(format!("MOVIEBOX_{name}_DIR"), root.path().join(name));
        }
    }

    let mut app = App::new();
    app.state_mut().active_screen = Screen::Details;
    app.state_mut().active_subject_id = Some("1".into());
    app.state_mut().selected_details = Some(json!({"title": "Arrival", "subjectType": 1}));
    app.state_mut().download_dir = Some(root.path().join("library"));

    // The prompt opens with the default folder filled in.
    app.handle_action(Action::PromptDownloadEpisode).await;
    assert!(typed(&app).ends_with("Arrival"));

    // Letters that are shortcuts elsewhere are just text here.
    app.handle_action(key(KeyCode::Char('q'))).await;
    assert!(typed(&app).ends_with("Arrivalq"));

    // A relative path is refused and the prompt stays open.
    retype(&mut app, "relative/path").await;
    app.handle_action(key(KeyCode::Enter)).await;
    assert!(
        app.state()
            .download_prompt
            .as_ref()
            .unwrap()
            .error
            .is_some()
    );
    assert!(app.state().download_folder.is_none());

    let target = root.path().join("my picks");
    retype(&mut app, &target.display().to_string()).await;
    app.handle_action(key(KeyCode::Enter)).await;
    assert!(app.state().download_prompt.is_none());
    assert_eq!(app.state().download_folder, Some(target.clone()));
    assert!(target.is_dir());

    // The same title is offered the same folder next time; Esc cancels.
    app.handle_action(Action::PromptDownloadEpisode).await;
    assert_eq!(typed(&app), target.display().to_string());
    app.handle_action(key(KeyCode::Esc)).await;
    assert!(app.state().download_prompt.is_none());

    // With 40% saved, a failure retries the same source rather than moving on.
    let destination = target.join("Arrival.mp4");
    std::fs::write(target.join("Arrival.mp4.part"), [0u8; 400]).unwrap();
    std::fs::write(target.join("Arrival.mp4.part.json"), br#"{"total":1000}"#).unwrap();
    let attempt = (
        "1".to_string(),
        app.state().selected_season,
        app.state().selected_episode,
        0,
        None,
    );
    app.state_mut().download_destination = Some(destination);
    app.state_mut().selected_resources = Some(json!({"list": [{}, {}]}));
    app.state_mut().resource_list_state.select(Some(0));
    app.state_mut().last_download_attempt = Some(attempt.clone());

    app.handle_action(Action::DownloadFailed("boom".into()))
        .await;
    assert_eq!(app.state().resource_list_state.selected(), Some(0));
    assert_eq!(app.state().download_resume, (400, 0));
    assert!(app.state().last_download_attempt.is_some());

    // When nothing new gets saved it gives up, still without switching.
    for _ in 0..3 {
        app.handle_action(Action::DownloadFailed("boom".into()))
            .await;
    }
    assert_eq!(app.state().resource_list_state.selected(), Some(0));
    assert!(app.state().last_download_attempt.is_none());
    let last = app.state().notifications.back().unwrap();
    assert!(last.message.contains("40% saved"), "{}", last.message);

    // With nothing saved, the next source is still tried.
    std::fs::remove_file(target.join("Arrival.mp4.part")).unwrap();
    app.state_mut().last_download_attempt = Some(attempt);
    app.handle_action(Action::DownloadFailed("boom".into()))
        .await;
    assert_eq!(app.state().resource_list_state.selected(), Some(1));
}
