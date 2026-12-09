#![cfg(feature = "web")]

use moviebox_tui::{
    service::MovieBoxService,
    web::{WebState, transcode::Options},
};

/// Its own test binary: it points ffmpeg at nothing, which would break the
/// conversion tests if they shared a process.
#[tokio::test]
async fn missing_ffmpeg_gives_install_instructions() {
    let dir = std::env::temp_dir().join(format!("moviebox-web-noff-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    // SAFETY: only test in this process.
    unsafe {
        std::env::set_var("MOVIEBOX_FFMPEG", "/definitely/not/ffmpeg");
        std::env::set_var("MOVIEBOX_CACHE_DIR", &dir);
    }
    let state = WebState::new(MovieBoxService::new(), None);
    let err = state
        .start_transcode("http://127.0.0.1:1/x.mkv", &[], &Options::default())
        .await
        .map(|_| ())
        .unwrap_err();
    assert!(err.contains("isn't installed"), "{err}");
    assert!(err.contains("winget install ffmpeg"));
}
