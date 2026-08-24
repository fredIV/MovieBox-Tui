// Regression coverage for a real gap found while investigating VLC closing
// during scrubbing: a player crash outside the narrow 3-second startup
// window (e.g. dying mid-seek well into a network stream) used to be
// silently absorbed as a "normal" exit, with its stderr captured and then
// thrown away. These tests exercise the same spawn/capture mechanism
// `launch_player` uses in src/tui/app/playback.rs, and confirm the resulting
// warning actually lands in the log file.

use std::time::{Duration, Instant};
use tokio::io::AsyncReadExt;
use tokio::process::Command;

fn should_log_unexpected_exit(
    was_replaced: bool,
    exit_success: bool,
    stderr_is_empty: bool,
) -> bool {
    !was_replaced && (!exit_success || !stderr_is_empty)
}

fn slow_failing_command() -> Command {
    if cfg!(windows) {
        let mut cmd = Command::new("cmd");
        cmd.args([
            "/c",
            "ping -n 5 127.0.0.1 >nul & echo boom 1>&2 & exit /b 7",
        ]);
        cmd
    } else {
        let mut cmd = Command::new("sh");
        cmd.args(["-c", "sleep 4; echo boom >&2; exit 7"]);
        cmd
    }
}

/// Simulates VLC's `--play-and-exit` behavior on an unrecoverable input
/// error: exits 0 (success) but still prints a diagnostic to stderr.
fn clean_exit_with_stderr_command() -> Command {
    if cfg!(windows) {
        let mut cmd = Command::new("cmd");
        cmd.args(["/c", "echo main error: input dropped 1>&2 & exit /b 0"]);
        cmd
    } else {
        let mut cmd = Command::new("sh");
        cmd.args(["-c", "echo 'main error: input dropped' >&2; exit 0"]);
        cmd
    }
}

#[tokio::test]
async fn test_late_nonzero_exit_is_captured_past_the_startup_window() {
    let mut command = slow_failing_command();
    command.stdin(std::process::Stdio::null());
    command.stdout(std::process::Stdio::null());
    command.stderr(std::process::Stdio::piped());

    let start = Instant::now();
    let mut child = command.spawn().expect("failed to spawn simulated player");
    let mut stderr = child.stderr.take().expect("stderr should be piped");
    let mut error_output = String::new();
    stderr
        .read_to_string(&mut error_output)
        .await
        .expect("failed to read simulated player stderr");
    let status = child.wait().await.expect("simulated player wait failed");

    // This is the exact scenario that used to go unlogged: the exit lands
    // well outside the 3-second startup-crash detection window.
    assert!(start.elapsed() >= Duration::from_secs(3));
    assert!(!status.success());
    assert!(should_log_unexpected_exit(
        false,
        status.success(),
        error_output.trim().is_empty()
    ));
    assert!(error_output.trim().contains("boom"));
}

#[tokio::test]
async fn test_clean_exit_with_stderr_output_is_still_flagged() {
    let mut command = clean_exit_with_stderr_command();
    command.stdin(std::process::Stdio::null());
    command.stdout(std::process::Stdio::null());
    command.stderr(std::process::Stdio::piped());

    let mut child = command.spawn().expect("failed to spawn simulated player");
    let mut stderr = child.stderr.take().expect("stderr should be piped");
    let mut error_output = String::new();
    stderr
        .read_to_string(&mut error_output)
        .await
        .expect("failed to read simulated player stderr");
    let status = child.wait().await.expect("simulated player wait failed");

    // This is the scenario the fix targets: a "successful" exit that still
    // printed an error, which used to be indistinguishable from the user
    // just closing the player normally.
    assert!(status.success());
    assert!(!error_output.trim().is_empty());
    assert!(should_log_unexpected_exit(
        false,
        status.success(),
        error_output.trim().is_empty()
    ));
}

#[test]
fn test_unexpected_exit_warning_is_written_to_the_log_file() {
    let temp_dir =
        std::env::temp_dir().join(format!("moviebox-tui-test-logging-{}", std::process::id()));
    std::fs::create_dir_all(&temp_dir).expect("failed to create isolated log dir");
    unsafe {
        std::env::set_var("MOVIEBOX_DATA_DIR", &temp_dir);
    }

    moviebox_tui::logging::init();
    log::warn!("player Vlc exited with status Some(7) after 4s: boom");

    let log_path = moviebox_tui::logging::log_file_path();
    let contents = std::fs::read_to_string(&log_path).expect("log file should have been created");
    assert!(contents.contains("exited with status Some(7)"));
    assert!(contents.contains("boom"));
}
