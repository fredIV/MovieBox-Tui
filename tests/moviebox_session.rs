use moviebox_tui::providers::moviebox::client::MovieBoxClient;

/// One test in its own binary: it points the cache directory at a temp folder,
/// which is process-global state.
#[test]
fn a_second_process_reuses_the_saved_session_and_identity() {
    let dir = std::env::temp_dir().join(format!("moviebox-session-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    // SAFETY: the only test in this process.
    unsafe { std::env::set_var("MOVIEBOX_CACHE_DIR", &dir) };

    // Nothing saved yet: a normal fresh identity, no session.
    let fresh = MovieBoxClient::resume_or_new();
    assert!(!fresh.identity_summary().1);

    // The terminal app's client obtains a session, which is saved.
    let tui = MovieBoxClient::new();
    tui.set_session_token("session-abc");
    assert!(dir.join("moviebox_session.json").exists());

    // The web server's client picks up the same identity and session.
    let web = MovieBoxClient::resume_or_new();
    let (ua, has_token) = web.identity_summary();
    assert!(has_token, "session reused");
    assert_eq!(ua, tui.identity_summary().0, "same device identity");

    // A plain new() (the terminal app's constructor) never reads the file.
    assert!(!MovieBoxClient::new().identity_summary().1);

    // An old session isn't reused.
    let old = serde_json::json!({"user_agent":"ua","client_info":"ci","spoofed_ip":"1.2.3.4","token":"t","saved_at":1});
    std::fs::write(dir.join("moviebox_session.json"), old.to_string()).unwrap();
    assert!(
        !MovieBoxClient::resume_or_new().identity_summary().1,
        "expired session ignored"
    );

    // A damaged file is ignored rather than breaking startup.
    std::fs::write(dir.join("moviebox_session.json"), "{not json").unwrap();
    assert!(!MovieBoxClient::resume_or_new().identity_summary().1);
}
