//! The relay that feeds players: it must hand over the whole file, seeks
//! included, even when the upstream host keeps dropping the connection.

mod common;

use common::server::{Plan, file_content, serve};
use moviebox_tui::relay::Relay;
use reqwest::StatusCode;
use reqwest::header::{CONTENT_RANGE, RANGE};
use std::path::Path;

const MIB: usize = 1024 * 1024;

fn dropping(after: usize) -> Plan {
    Plan {
        cut_after: Some(after),
        ..Plan::default()
    }
}

fn copies_in(dir: &Path) -> usize {
    std::fs::read_dir(dir).map_or(0, |entries| entries.count())
}

#[tokio::test]
async fn delivers_the_whole_file_despite_dropped_connections() {
    let content = file_content(6 * MIB);
    let server = serve(content.clone(), dropping(MIB));
    let dir = tempfile::tempdir().unwrap();

    let relay = Relay::start(&server.url, &[], dir.path()).await.unwrap();
    assert!(relay.keeps_a_copy());
    assert_eq!(relay.total_bytes(), content.len() as u64);
    assert!(relay.url().starts_with("http://127.0.0.1:"));

    // One request from the player, many dropped ones behind it.
    let body = reqwest::get(relay.url())
        .await
        .unwrap()
        .bytes()
        .await
        .unwrap();
    assert!(body[..] == content[..]);
    assert!(server.request_count() > 4);
    assert_eq!(relay.buffered_bytes(), content.len() as u64);

    assert_eq!(copies_in(dir.path()), 1);
    drop(relay);
    assert_eq!(copies_in(dir.path()), 0, "the copy should be deleted");
}

#[tokio::test]
async fn answers_seeks_ahead_of_the_copy() {
    let content = file_content(24 * MIB);
    let server = serve(content.clone(), dropping(2 * MIB));
    let dir = tempfile::tempdir().unwrap();
    let relay = Relay::start(&server.url, &[], dir.path()).await.unwrap();

    // Players jump to the end of a file for its index before playing.
    let start = 23 * MIB;
    let response = reqwest::Client::new()
        .get(relay.url())
        .header(RANGE, format!("bytes={start}-"))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(
        response.headers()[CONTENT_RANGE],
        format!("bytes {start}-{}/{}", content.len() - 1, content.len())
    );
    assert!(response.bytes().await.unwrap()[..] == content[start..]);
}

#[tokio::test]
async fn serves_only_its_own_path() {
    let server = serve(file_content(MIB), Plan::default());
    let dir = tempfile::tempdir().unwrap();
    let relay = Relay::start(&server.url, &[], dir.path()).await.unwrap();

    let (origin, _) = relay
        .url()
        .split_at(relay.url().rfind("/stream").unwrap() - 33);
    let response = reqwest::get(format!("{origin}/guess/stream.mp4"))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn leaves_streams_it_cannot_copy_to_the_player() {
    let dir = tempfile::tempdir().unwrap();
    let no_ranges = serve(
        file_content(MIB),
        Plan {
            ignore_ranges: true,
            ..Plan::default()
        },
    );
    assert!(
        Relay::start(&no_ranges.url, &[], dir.path())
            .await
            .is_none()
    );
    let playlist = "https://example.invalid/live/index.m3u8?token=1";
    assert!(Relay::start(playlist, &[], dir.path()).await.is_none());
    assert_eq!(copies_in(dir.path()), 0);
}
