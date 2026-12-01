//! Resume behavior, exercised against a small local HTTP server that can drop
//! connections partway or start refusing requests.

mod common;

use common::server::{Plan, Server, file_content, serve};
use moviebox_tui::download::{DownloadError, DownloadOutcome, download};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

const MIB: usize = 1024 * 1024;
/// Just over the size where the engine switches to parallel segments.
const SEGMENTED_LEN: usize = 33 * MIB;

fn sidecar(destination: &Path, suffix: &str) -> PathBuf {
    let mut name = destination.as_os_str().to_os_string();
    name.push(format!(".{suffix}"));
    PathBuf::from(name)
}

async fn run(server: &Server, destination: &Path) -> Result<DownloadOutcome, DownloadError> {
    download(
        &reqwest::Client::new(),
        &server.url,
        destination,
        Arc::new(AtomicBool::new(false)),
        false,
        |_| {},
    )
    .await
}

/// Writes the first 40% of each of the two segments plus matching metadata.
fn seed_segments(destination: &Path, content: &[u8]) -> (usize, usize) {
    let segment = content.len() / 2;
    let saved = segment * 2 / 5;
    std::fs::write(sidecar(destination, "part.0"), &content[..saved]).unwrap();
    std::fs::write(
        sidecar(destination, "part.1"),
        &content[segment..segment + saved],
    )
    .unwrap();
    std::fs::write(
        sidecar(destination, "part.json"),
        format!(
            r#"{{"total":{},"segments":2,"ranges":true}}"#,
            content.len()
        ),
    )
    .unwrap();
    (segment, saved)
}

#[tokio::test]
async fn resumes_from_the_saved_position() {
    let content = file_content(2 * MIB);
    let server = serve(content.clone(), Plan::default());
    let dir = tempfile::tempdir().unwrap();
    let destination = dir.path().join("Movie.mp4");
    let saved = content.len() * 2 / 5;
    std::fs::write(sidecar(&destination, "part"), &content[..saved]).unwrap();

    run(&server, &destination).await.unwrap();

    assert!(std::fs::read(&destination).unwrap() == *content);
    // One small check of the saved tail, then the rest from where it stopped.
    assert_eq!(server.range_starts(), vec![saved - 64 * 1024, saved]);
}

#[tokio::test]
async fn starts_over_when_the_saved_data_is_from_another_file() {
    let content = file_content(2 * MIB);
    let server = serve(content.clone(), Plan::default());
    let dir = tempfile::tempdir().unwrap();
    let destination = dir.path().join("Movie.mp4");
    std::fs::write(sidecar(&destination, "part"), vec![0xAB; 800 * 1024]).unwrap();

    run(&server, &destination).await.unwrap();

    assert!(std::fs::read(&destination).unwrap() == *content);
}

#[tokio::test]
async fn keeps_going_while_a_dropping_connection_still_makes_progress() {
    let content = file_content(8 * MIB);
    let server = serve(
        content.clone(),
        Plan {
            cut_after: Some(3 * MIB / 2),
            ..Plan::default()
        },
    );
    let dir = tempfile::tempdir().unwrap();
    let destination = dir.path().join("Movie.mp4");

    run(&server, &destination).await.unwrap();

    assert!(std::fs::read(&destination).unwrap() == *content);
    assert!(server.request_count() > 4, "needed more than four drops");
}

#[tokio::test]
async fn resumes_each_segment_where_it_stopped() {
    let content = file_content(SEGMENTED_LEN);
    let server = serve(content.clone(), Plan::default());
    let dir = tempfile::tempdir().unwrap();
    let destination = dir.path().join("Movie.mp4");
    let (segment, saved) = seed_segments(&destination, &content);

    run(&server, &destination).await.unwrap();

    assert!(std::fs::read(&destination).unwrap() == *content);
    let starts = server.range_starts();
    assert!(starts.contains(&saved));
    assert!(starts.contains(&(segment + saved)));
    assert!(!starts.contains(&0), "first segment was fetched again");
    assert!(
        !starts.contains(&segment),
        "second segment was fetched again"
    );
}

#[tokio::test]
async fn segmented_download_survives_repeated_drops() {
    let content = file_content(SEGMENTED_LEN);
    let server = serve(
        content.clone(),
        Plan {
            cut_after: Some(3 * MIB),
            ..Plan::default()
        },
    );
    let dir = tempfile::tempdir().unwrap();
    let destination = dir.path().join("Movie.mp4");

    run(&server, &destination).await.unwrap();

    assert!(std::fs::read(&destination).unwrap() == *content);
}

#[tokio::test]
async fn keeps_saved_segments_when_the_server_starts_refusing() {
    let content = file_content(SEGMENTED_LEN);
    let server = serve(
        content.clone(),
        Plan {
            refuse_with: Some(503),
            ..Plan::default()
        },
    );
    let dir = tempfile::tempdir().unwrap();
    let destination = dir.path().join("Movie.mp4");
    let (_, saved) = seed_segments(&destination, &content);

    assert!(run(&server, &destination).await.is_err());

    for suffix in ["part.0", "part.1"] {
        let length = std::fs::metadata(sidecar(&destination, suffix))
            .unwrap()
            .len();
        assert_eq!(length, saved as u64, "{suffix} was not kept");
    }
}

#[tokio::test]
async fn an_automatic_retry_never_discards_saved_data() {
    let content = file_content(2 * MIB);
    let server = serve(content.clone(), Plan::default());
    let dir = tempfile::tempdir().unwrap();
    let destination = dir.path().join("Movie.mp4");
    let other_file = vec![0xAB; 800 * 1024];
    std::fs::write(sidecar(&destination, "part"), &other_file).unwrap();

    let result = download(
        &reqwest::Client::new(),
        &server.url,
        &destination,
        Arc::new(AtomicBool::new(false)),
        true,
        |_| {},
    )
    .await;

    assert!(matches!(result, Err(DownloadError::DifferentFile)));
    assert!(std::fs::read(sidecar(&destination, "part")).unwrap() == other_file);
}
