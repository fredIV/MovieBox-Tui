use reqwest::{
    Client, StatusCode,
    header::{ACCEPT_RANGES, CONTENT_RANGE, CONTENT_TYPE, RANGE},
};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    io::SeekFrom,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};
use thiserror::Error;
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};

/// Failures in a row without real progress before a transfer gives up.
const MAX_ATTEMPTS: usize = 4;
/// Saving at least this much between two failures counts as real progress, so
/// a connection that keeps dropping but keeps moving is not abandoned.
const PROGRESS_RESET_BYTES: u64 = 1024 * 1024;
/// How much of the saved data is fetched again and compared before resuming.
const VERIFY_BYTES: u64 = 64 * 1024;
const IDLE_TIMEOUT: Duration = Duration::from_secs(30);
const FOLDER_MEMORY_FILE: &str = "download_folders.json";
const SEGMENT_THRESHOLD: u64 = 32 * 1024 * 1024;
const MAX_SEGMENTS: usize = 8;
pub const DEFAULT_STREAM_NAME: &str = "MovieBox-Tui_Stream";

pub fn safe_file_stem(value: &str) -> String {
    let mut stem = value
        .chars()
        .take(120)
        .map(|character| {
            if character.is_control()
                || matches!(
                    character,
                    '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|'
                )
            {
                '_'
            } else {
                character
            }
        })
        .collect::<String>();
    stem = stem.trim_matches(['.', ' ', '_']).to_string();
    if stem.is_empty() {
        return DEFAULT_STREAM_NAME.into();
    }
    let upper = stem.to_ascii_uppercase();
    let reserved = matches!(upper.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || upper
            .strip_prefix("COM")
            .or_else(|| upper.strip_prefix("LPT"))
            .is_some_and(|number| {
                number.len() == 1 && number.bytes().all(|byte| matches!(byte, b'1'..=b'9'))
            });
    if reserved {
        stem.push('_');
    }
    stem
}

#[derive(Debug, Clone)]
pub struct DownloadProgress {
    pub downloaded: u64,
    pub total: Option<u64>,
    pub bytes_per_second: f64,
    pub attempt: usize,
    pub workers: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DownloadOutcome {
    Completed { bytes: u64 },
    Paused { bytes: u64 },
}

#[derive(Debug, Error)]
pub enum DownloadError {
    #[error("server returned HTTP {0}")]
    Http(StatusCode),
    #[error("network error: {0}")]
    Network(#[from] reqwest::Error),
    #[error("file error: {0}")]
    File(#[from] std::io::Error),
    #[error("invalid partial response: {0}")]
    InvalidRange(String),
    #[error("download ended at {downloaded} of {expected} bytes")]
    Incomplete { downloaded: u64, expected: u64 },
    #[error("download paused")]
    Paused,
    #[error("connection stalled")]
    Stalled,
    #[error("the server would not resume from the saved position")]
    RangeIgnored,
    #[error("this link serves a different file from the saved part")]
    DifferentFile,
    #[error("the server sent a web page instead of the file")]
    WebPage,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct ResumeMetadata {
    total: Option<u64>,
    segments: Option<usize>,
    /// The server has offered byte ranges for this file before.
    #[serde(default)]
    ranges: bool,
}

/// Downloads `url` to `destination`, continuing from whatever is already saved
/// there. When the saved data turns out to belong to another file it is
/// replaced, unless `keep_saved` is set, in which case that is an error and the
/// saved data is left alone.
pub async fn download<F>(
    client: &Client,
    url: &str,
    destination: &Path,
    cancel: Arc<AtomicBool>,
    keep_saved: bool,
    mut report: F,
) -> Result<DownloadOutcome, DownloadError>
where
    F: FnMut(DownloadProgress),
{
    let partial = sidecar_path(destination, "part");
    let metadata_path = sidecar_path(destination, "part.json");
    let mut metadata = read_metadata(&metadata_path).await;
    let started = Instant::now();
    let mut last_report = Instant::now() - Duration::from_secs(1);
    let mut last_error = None;
    let mut segmented_disabled = false;
    let mut partial_verified = false;
    let mut failures = 0;

    while failures < MAX_ATTEMPTS {
        let attempt = failures + 1;
        if cancel.load(Ordering::Relaxed) {
            return Ok(DownloadOutcome::Paused {
                bytes: saved_progress(destination).0,
            });
        }

        let mut offset = file_len(&partial).await;

        // Only ever append to bytes that came from this same file.
        if offset > 0 && !partial_verified {
            match tail_matches(client, url, &partial, 0, metadata.total).await {
                Ok(true) => partial_verified = true,
                Ok(false) if keep_saved => {
                    last_error = Some(DownloadError::DifferentFile);
                    failures += 1;
                    retry_delay(failures).await;
                    continue;
                }
                Ok(false) => {
                    log::warn!("saved partial belongs to a different file; starting over");
                    truncate(&partial).await?;
                    metadata = ResumeMetadata::default();
                    write_metadata(&metadata_path, &metadata).await?;
                    offset = 0;
                }
                // A server that never offered ranges can only start over,
                // which the request below takes care of.
                Err(DownloadError::RangeIgnored) if !metadata.ranges => {}
                Err(error) => {
                    last_error = Some(error);
                    failures += 1;
                    retry_delay(failures).await;
                    continue;
                }
            }
        }

        let mut request = client.get(url);
        if offset > 0 {
            request = request.header(RANGE, format!("bytes={offset}-"));
        }

        let response = match request.send().await {
            Ok(response) => response,
            Err(error) => {
                last_error = Some(DownloadError::Network(error));
                failures += 1;
                retry_delay(failures).await;
                continue;
            }
        };

        if response.status() == StatusCode::RANGE_NOT_SATISFIABLE && metadata.total == Some(offset)
        {
            finalize(&partial, &metadata_path, destination).await?;
            return Ok(DownloadOutcome::Completed { bytes: offset });
        }
        if !response.status().is_success() || is_web_page(&response) {
            last_error = Some(if response.status().is_success() {
                DownloadError::WebPage
            } else {
                DownloadError::Http(response.status())
            });
            failures += 1;
            retry_delay(failures).await;
            continue;
        }

        let resume_segments = metadata.segments.is_some() && segment_bytes(destination).await > 0;
        let start_segments = !segmented_disabled
            && response.status() == StatusCode::OK
            && accepts_ranges(&response)
            && response
                .content_length()
                .is_some_and(|total| total >= SEGMENT_THRESHOLD);

        if offset == 0 && (resume_segments || start_segments) {
            let advertised = response
                .content_length()
                .filter(|_| response.status() == StatusCode::OK);
            drop(response);
            let Some(total) = advertised.or(metadata.total) else {
                remove_segment_files(destination).await;
                metadata = ResumeMetadata::default();
                continue;
            };

            if resume_segments {
                let same_file = if metadata.total == Some(total) {
                    let segments = metadata.segments.unwrap_or_default();
                    match segments_match(client, url, destination, total, segments).await {
                        Ok(same) => same,
                        Err(error) => {
                            last_error = Some(error);
                            failures += 1;
                            retry_delay(failures).await;
                            continue;
                        }
                    }
                } else {
                    false
                };
                if !same_file && keep_saved {
                    last_error = Some(DownloadError::DifferentFile);
                    failures += 1;
                    retry_delay(failures).await;
                    continue;
                }
                if !same_file {
                    log::warn!("saved segments belong to a different file; starting over");
                    remove_segment_files(destination).await;
                    metadata = ResumeMetadata::default();
                    write_metadata(&metadata_path, &metadata).await?;
                    continue;
                }
            } else {
                remove_segment_files(destination).await;
                metadata = ResumeMetadata {
                    total: Some(total),
                    segments: Some(segment_count(total)),
                    ranges: true,
                };
                write_metadata(&metadata_path, &metadata).await?;
            }

            let result = download_segmented(
                client,
                url,
                destination,
                &metadata_path,
                metadata.clone(),
                cancel.clone(),
                &mut report,
            )
            .await;
            // With nothing saved, the host may simply refuse parallel
            // requests, so fall back to one connection. Once anything is
            // saved, keep it and report the failure instead.
            if result.is_err() && segment_bytes(destination).await == 0 {
                remove_segment_files(destination).await;
                metadata = ResumeMetadata::default();
                write_metadata(&metadata_path, &metadata).await?;
                segmented_disabled = true;
                continue;
            }
            return result;
        }

        let offers_ranges =
            response.status() == StatusCode::PARTIAL_CONTENT || accepts_ranges(&response);
        let response_total = if response.status() == StatusCode::PARTIAL_CONTENT {
            let content_range = response
                .headers()
                .get(CONTENT_RANGE)
                .and_then(|value| value.to_str().ok())
                .ok_or_else(|| DownloadError::InvalidRange("Content-Range missing".into()))?;
            let (start, total) = parse_content_range(content_range)?;
            if start != offset {
                return Err(DownloadError::InvalidRange(format!(
                    "requested byte {offset}, received {start}"
                )));
            }
            total
        } else {
            if offset > 0 {
                if metadata.ranges {
                    // It has resumed before, so don't throw the saved part
                    // away over one full-file answer.
                    last_error = Some(DownloadError::RangeIgnored);
                    failures += 1;
                    retry_delay(failures).await;
                    continue;
                }
                truncate(&partial).await?;
                offset = 0;
            }
            response.content_length()
        };

        if offset > 0
            && let (Some(previous), Some(current)) = (metadata.total, response_total)
            && previous != current
        {
            if keep_saved {
                last_error = Some(DownloadError::DifferentFile);
                failures += 1;
                retry_delay(failures).await;
                continue;
            }
            truncate(&partial).await?;
            metadata = ResumeMetadata::default();
            write_metadata(&metadata_path, &metadata).await?;
            last_error = Some(DownloadError::InvalidRange(
                "remote file size changed; partial reset".into(),
            ));
            failures += 1;
            retry_delay(failures).await;
            continue;
        }

        metadata.total = response_total.or(metadata.total);
        metadata.segments = None;
        metadata.ranges |= offers_ranges;
        write_metadata(&metadata_path, &metadata).await?;
        partial_verified = true;

        let mut file = tokio::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&partial)
            .await?;
        let mut response = response;
        let mut downloaded = offset;
        let transfer_started = Instant::now();

        loop {
            if cancel.load(Ordering::Relaxed) {
                file.flush().await?;
                return Ok(DownloadOutcome::Paused { bytes: downloaded });
            }

            match tokio::time::timeout(IDLE_TIMEOUT, response.chunk()).await {
                Ok(Ok(Some(chunk))) => {
                    file.write_all(&chunk).await?;
                    downloaded += chunk.len() as u64;
                    if last_report.elapsed() >= Duration::from_millis(200) {
                        let elapsed = started.elapsed().as_secs_f64();
                        report(DownloadProgress {
                            downloaded,
                            total: metadata.total,
                            bytes_per_second: if elapsed > 0.0 {
                                downloaded.saturating_sub(offset) as f64 / elapsed
                            } else {
                                0.0
                            },
                            attempt,
                            workers: 1,
                        });
                        last_report = Instant::now();
                    }
                }
                Ok(Ok(None)) => {
                    file.flush().await?;
                    file.sync_data().await?;
                    if let Some(expected) = metadata.total
                        && downloaded != expected
                    {
                        last_error = Some(DownloadError::Incomplete {
                            downloaded,
                            expected,
                        });
                        break;
                    }
                    report(DownloadProgress {
                        downloaded,
                        total: metadata.total.or(Some(downloaded)),
                        bytes_per_second: if transfer_started.elapsed().as_secs_f64() > 0.0 {
                            downloaded.saturating_sub(offset) as f64
                                / transfer_started.elapsed().as_secs_f64()
                        } else {
                            0.0
                        },
                        attempt,
                        workers: 1,
                    });
                    finalize(&partial, &metadata_path, destination).await?;
                    return Ok(DownloadOutcome::Completed { bytes: downloaded });
                }
                Ok(Err(error)) => {
                    file.flush().await?;
                    last_error = Some(DownloadError::Network(error));
                    break;
                }
                Err(_) => {
                    file.flush().await?;
                    last_error = Some(DownloadError::Stalled);
                    break;
                }
            }
        }

        if downloaded.saturating_sub(offset) >= PROGRESS_RESET_BYTES {
            failures = 0;
        }
        failures += 1;
        retry_delay(failures).await;
    }

    Err(last_error.unwrap_or(DownloadError::InvalidRange(
        "download failed without a response".into(),
    )))
}

/// Fetches the last bytes already saved in `path` again and compares them, so a
/// resume only ever appends to the same file, whatever its URL or headers say
/// now. `base` is the position in the remote file where `path` begins.
async fn tail_matches(
    client: &Client,
    url: &str,
    path: &Path,
    base: u64,
    expected_total: Option<u64>,
) -> Result<bool, DownloadError> {
    let length = file_len(path).await;
    if length == 0 {
        return Ok(true);
    }
    let count = length.min(VERIFY_BYTES);
    let mut local = vec![0; count as usize];
    let mut file = tokio::fs::File::open(path).await?;
    file.seek(SeekFrom::Start(length - count)).await?;
    file.read_exact(&mut local).await?;

    let start = base + length - count;
    let end = base + length - 1;
    let response = client
        .get(url)
        .header(RANGE, format!("bytes={start}-{end}"))
        .send()
        .await?;
    match response.status() {
        StatusCode::PARTIAL_CONTENT => {}
        StatusCode::OK => return Err(DownloadError::RangeIgnored),
        StatusCode::RANGE_NOT_SATISFIABLE => return Ok(false),
        status => return Err(DownloadError::Http(status)),
    }
    let content_range = response
        .headers()
        .get(CONTENT_RANGE)
        .and_then(|value| value.to_str().ok())
        .ok_or_else(|| DownloadError::InvalidRange("Content-Range missing".into()))?;
    let (received_start, received_total) = parse_content_range(content_range)?;
    if received_start != start {
        return Err(DownloadError::InvalidRange(format!(
            "requested byte {start}, received {received_start}"
        )));
    }
    if let (Some(expected), Some(received)) = (expected_total, received_total)
        && expected != received
    {
        return Ok(false);
    }
    let remote = tokio::time::timeout(IDLE_TIMEOUT, response.bytes())
        .await
        .map_err(|_| DownloadError::Stalled)??;
    Ok(remote.as_ref() == local.as_slice())
}

/// [`tail_matches`] for every segment that already has data.
async fn segments_match(
    client: &Client,
    url: &str,
    destination: &Path,
    total: u64,
    segments: usize,
) -> Result<bool, DownloadError> {
    if segments == 0 || segments > MAX_SEGMENTS {
        return Ok(false);
    }
    for (index, (start, end)) in segment_ranges(total, segments).into_iter().enumerate() {
        let path = segment_path(destination, index);
        if file_len(&path).await > end - start + 1
            || !tail_matches(client, url, &path, start, Some(total)).await?
        {
            return Ok(false);
        }
    }
    Ok(true)
}

async fn download_segmented<F>(
    client: &Client,
    url: &str,
    destination: &Path,
    metadata_path: &Path,
    metadata: ResumeMetadata,
    cancel: Arc<AtomicBool>,
    report: &mut F,
) -> Result<DownloadOutcome, DownloadError>
where
    F: FnMut(DownloadProgress),
{
    let total = metadata
        .total
        .ok_or_else(|| DownloadError::InvalidRange("segment total missing".into()))?;
    let segments = metadata.segments.unwrap_or_else(|| segment_count(total));
    let ranges = segment_ranges(total, segments);
    let mut initial = 0;

    for (index, (start, end)) in ranges.iter().copied().enumerate() {
        let path = segment_path(destination, index);
        let expected = end - start + 1;
        let length = file_len(&path).await;
        if length > expected {
            truncate(&path).await?;
        } else {
            initial += length;
        }
    }

    let downloaded = Arc::new(AtomicU64::new(initial));
    let started = Instant::now();
    let mut last_report = Instant::now() - Duration::from_secs(1);
    let mut saved_before_round = initial;

    // Each round runs only the unfinished segments. Another round follows as
    // long as the last one moved the download forward.
    loop {
        let (progress_sender, mut progress_receiver) =
            tokio::sync::mpsc::channel::<(u64, usize)>(64);
        let mut tasks = tokio::task::JoinSet::new();

        for (index, (start, end)) in ranges.iter().copied().enumerate() {
            let path = segment_path(destination, index);
            if file_len(&path).await > end - start {
                continue;
            }
            let client = client.clone();
            let url = url.to_string();
            let cancel = cancel.clone();
            let progress_sender = progress_sender.clone();
            tasks.spawn(async move {
                download_segment(
                    &client,
                    &url,
                    &path,
                    start,
                    end,
                    total,
                    cancel,
                    progress_sender,
                )
                .await
            });
        }
        drop(progress_sender);

        let mut failure = None;
        loop {
            tokio::select! {
                Some((bytes, attempt)) = progress_receiver.recv() => {
                    let current = downloaded.fetch_add(bytes, Ordering::Relaxed) + bytes;
                    if last_report.elapsed() >= Duration::from_millis(200) {
                        let elapsed = started.elapsed().as_secs_f64();
                        report(DownloadProgress {
                            downloaded: current,
                            total: Some(total),
                            bytes_per_second: if elapsed > 0.0 {
                                current.saturating_sub(initial) as f64 / elapsed
                            } else {
                                0.0
                            },
                            attempt,
                            workers: segments,
                        });
                        last_report = Instant::now();
                    }
                }
                result = tasks.join_next() => {
                    match result {
                        Some(Ok(Ok(()))) => {}
                        Some(Ok(Err(DownloadError::Paused))) => {
                            tasks.abort_all();
                            return Ok(DownloadOutcome::Paused {
                                bytes: downloaded.load(Ordering::Relaxed),
                            });
                        }
                        // Let the other segments keep going.
                        Some(Ok(Err(error))) => {
                            failure.get_or_insert(error);
                        }
                        Some(Err(error)) => {
                            failure.get_or_insert(DownloadError::InvalidRange(format!(
                                "download worker stopped: {error}"
                            )));
                        }
                        None => break,
                    }
                }
            }
        }

        if cancel.load(Ordering::Relaxed) {
            return Ok(DownloadOutcome::Paused {
                bytes: downloaded.load(Ordering::Relaxed),
            });
        }
        let Some(error) = failure else {
            break;
        };
        let saved = segment_bytes(destination).await;
        if saved < saved_before_round + PROGRESS_RESET_BYTES {
            return Err(error);
        }
        saved_before_round = saved;
        downloaded.store(saved, Ordering::Relaxed);
    }

    let assembly = sidecar_path(destination, "assembling");
    let mut output = tokio::fs::File::create(&assembly).await?;
    for index in 0..segments {
        let path = segment_path(destination, index);
        let mut part = tokio::fs::File::open(&path).await?;
        tokio::io::copy(&mut part, &mut output).await?;
    }
    output.flush().await?;
    output.sync_data().await?;
    if file_len(&assembly).await != total {
        return Err(DownloadError::Incomplete {
            downloaded: file_len(&assembly).await,
            expected: total,
        });
    }
    tokio::fs::rename(&assembly, destination).await?;
    for index in 0..segments {
        let _ = tokio::fs::remove_file(segment_path(destination, index)).await;
    }
    let _ = tokio::fs::remove_file(metadata_path).await;
    report(DownloadProgress {
        downloaded: total,
        total: Some(total),
        bytes_per_second: if started.elapsed().as_secs_f64() > 0.0 {
            total.saturating_sub(initial) as f64 / started.elapsed().as_secs_f64()
        } else {
            0.0
        },
        attempt: 1,
        workers: segments,
    });
    Ok(DownloadOutcome::Completed { bytes: total })
}

#[allow(clippy::too_many_arguments)]
async fn download_segment(
    client: &Client,
    url: &str,
    path: &Path,
    start: u64,
    end: u64,
    total: u64,
    cancel: Arc<AtomicBool>,
    progress: tokio::sync::mpsc::Sender<(u64, usize)>,
) -> Result<(), DownloadError> {
    let expected = end - start + 1;
    let mut last_error = None;
    let mut failures = 0;

    while failures < MAX_ATTEMPTS {
        let attempt = failures + 1;
        if cancel.load(Ordering::Relaxed) {
            return Err(DownloadError::Paused);
        }
        let existing = file_len(path).await.min(expected);
        if existing == expected {
            return Ok(());
        }
        let requested_start = start + existing;
        let request = client
            .get(url)
            .header(RANGE, format!("bytes={requested_start}-{end}"));
        let response = match request.send().await {
            Ok(response) => response,
            Err(error) => {
                last_error = Some(DownloadError::Network(error));
                failures += 1;
                retry_delay(failures).await;
                continue;
            }
        };
        if response.status() != StatusCode::PARTIAL_CONTENT {
            last_error = Some(if response.status() == StatusCode::OK {
                DownloadError::RangeIgnored
            } else {
                DownloadError::Http(response.status())
            });
            failures += 1;
            retry_delay(failures).await;
            continue;
        }
        let content_range = response
            .headers()
            .get(CONTENT_RANGE)
            .and_then(|value| value.to_str().ok())
            .ok_or_else(|| DownloadError::InvalidRange("Content-Range missing".into()))?;
        let (received_start, received_total) = parse_content_range(content_range)?;
        if received_start != requested_start || received_total != Some(total) {
            return Err(DownloadError::InvalidRange(format!(
                "worker requested {requested_start}-{end}/{total}, received {content_range}"
            )));
        }

        let mut file = tokio::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .await?;
        let mut response = response;
        let mut written = existing;
        loop {
            if cancel.load(Ordering::Relaxed) {
                file.flush().await?;
                return Err(DownloadError::Paused);
            }
            match tokio::time::timeout(IDLE_TIMEOUT, response.chunk()).await {
                Ok(Ok(Some(chunk))) => {
                    let remaining = expected - written;
                    let bytes = chunk.len().min(remaining as usize);
                    file.write_all(&chunk[..bytes]).await?;
                    written += bytes as u64;
                    let _ = progress.send((bytes as u64, attempt)).await;
                    if written == expected {
                        file.flush().await?;
                        file.sync_data().await?;
                        return Ok(());
                    }
                }
                Ok(Ok(None)) => {
                    file.flush().await?;
                    last_error = Some(DownloadError::Incomplete {
                        downloaded: written,
                        expected,
                    });
                    break;
                }
                Ok(Err(error)) => {
                    file.flush().await?;
                    last_error = Some(DownloadError::Network(error));
                    break;
                }
                Err(_) => {
                    file.flush().await?;
                    last_error = Some(DownloadError::Stalled);
                    break;
                }
            }
        }
        if written.saturating_sub(existing) >= PROGRESS_RESET_BYTES {
            failures = 0;
        }
        failures += 1;
        retry_delay(failures).await;
    }

    Err(last_error.unwrap_or(DownloadError::Incomplete {
        downloaded: file_len(path).await,
        expected,
    }))
}

fn segment_count(total: u64) -> usize {
    if total < 256 * 1024 * 1024 {
        2
    } else if total < 2 * 1024 * 1024 * 1024 {
        4
    } else {
        MAX_SEGMENTS
    }
}

fn segment_ranges(total: u64, segments: usize) -> Vec<(u64, u64)> {
    let size = total / segments as u64;
    (0..segments)
        .map(|index| {
            let start = index as u64 * size;
            let end = if index + 1 == segments {
                total - 1
            } else {
                start + size - 1
            };
            (start, end)
        })
        .collect()
}

fn segment_path(destination: &Path, index: usize) -> PathBuf {
    sidecar_path(destination, &format!("part.{index}"))
}

/// Bytes already saved for `destination`, over one or several connections,
/// and the full size when it is known.
pub fn saved_progress(destination: &Path) -> (u64, Option<u64>) {
    let length = |path: PathBuf| std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
    let saved = length(sidecar_path(destination, "part"))
        + (0..MAX_SEGMENTS)
            .map(|index| length(segment_path(destination, index)))
            .sum::<u64>();
    let total = std::fs::read(sidecar_path(destination, "part.json"))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<ResumeMetadata>(&bytes).ok())
        .and_then(|metadata| metadata.total);
    (saved, total)
}

/// Turns what was typed into the "save to" prompt into a folder path.
pub fn parse_folder_input(input: &str) -> Result<PathBuf, &'static str> {
    let cleaned = input.trim().trim_matches(['"', '\'']).trim();
    if cleaned.is_empty() {
        return Err("Enter a folder path");
    }
    let from_home = cleaned
        .strip_prefix("~/")
        .or_else(|| cleaned.strip_prefix("~\\"));
    let path = match (cleaned, from_home, dirs::home_dir()) {
        ("~", _, Some(home)) => home,
        (_, Some(rest), Some(home)) => home.join(rest),
        _ => PathBuf::from(cleaned),
    };
    if !path.is_absolute() {
        return Err("Enter a full path, not a relative one");
    }
    Ok(path)
}

/// Creates the folder if needed and checks that files can be written there.
pub fn ensure_writable_folder(folder: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(folder)?;
    let probe = folder.join(format!(".mb_probe_{}", std::process::id()));
    std::fs::write(&probe, b"ok")?;
    let _ = std::fs::remove_file(probe);
    Ok(())
}

fn folder_memory() -> BTreeMap<String, PathBuf> {
    crate::config::data_dir()
        .and_then(|dir| std::fs::read(dir.join(FOLDER_MEMORY_FILE)).ok())
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

/// The folder last chosen for `key`, so a title is offered the place where its
/// partial file already is, even after a restart.
pub fn remembered_folder(key: &str) -> Option<PathBuf> {
    folder_memory().remove(key)
}

pub fn remember_folder(key: &str, folder: Option<&Path>) {
    let Some(dir) = crate::config::data_dir() else {
        return;
    };
    let mut folders = folder_memory();
    match folder {
        Some(folder) => {
            folders.insert(key.to_string(), folder.to_path_buf());
        }
        None => {
            if folders.remove(key).is_none() {
                return;
            }
        }
    }
    let saved = serde_json::to_vec(&folders)
        .map_err(std::io::Error::other)
        .and_then(|bytes| crate::cache::atomic_write_file(&dir.join(FOLDER_MEMORY_FILE), &bytes));
    if let Err(error) = saved {
        log::warn!("could not remember the download folder: {error}");
    }
}

fn is_web_page(response: &reqwest::Response) -> bool {
    response
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.to_ascii_lowercase().starts_with("text/html"))
}

fn accepts_ranges(response: &reqwest::Response) -> bool {
    response
        .headers()
        .get(ACCEPT_RANGES)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.eq_ignore_ascii_case("bytes"))
}

async fn segment_bytes(destination: &Path) -> u64 {
    let mut bytes = 0;
    for index in 0..MAX_SEGMENTS {
        bytes += file_len(&segment_path(destination, index)).await;
    }
    bytes
}

async fn remove_segment_files(destination: &Path) {
    for index in 0..MAX_SEGMENTS {
        let _ = tokio::fs::remove_file(segment_path(destination, index)).await;
    }
    let _ = tokio::fs::remove_file(sidecar_path(destination, "assembling")).await;
}

pub(crate) fn parse_content_range(value: &str) -> Result<(u64, Option<u64>), DownloadError> {
    let value = value
        .strip_prefix("bytes ")
        .ok_or_else(|| DownloadError::InvalidRange(value.into()))?;
    let (range, total) = value
        .split_once('/')
        .ok_or_else(|| DownloadError::InvalidRange(value.into()))?;
    let (start, _) = range
        .split_once('-')
        .ok_or_else(|| DownloadError::InvalidRange(value.into()))?;
    let start = start
        .parse()
        .map_err(|_| DownloadError::InvalidRange(value.into()))?;
    let total = if total == "*" {
        None
    } else {
        Some(
            total
                .parse()
                .map_err(|_| DownloadError::InvalidRange(value.into()))?,
        )
    };
    Ok((start, total))
}

fn sidecar_path(destination: &Path, suffix: &str) -> PathBuf {
    let mut name = destination.as_os_str().to_os_string();
    name.push(".");
    name.push(suffix);
    PathBuf::from(name)
}

async fn file_len(path: &Path) -> u64 {
    tokio::fs::metadata(path)
        .await
        .map(|metadata| metadata.len())
        .unwrap_or_default()
}

async fn truncate(path: &Path) -> Result<(), std::io::Error> {
    tokio::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .open(path)
        .await
        .map(|_| ())
}

async fn finalize(
    partial: &Path,
    metadata: &Path,
    destination: &Path,
) -> Result<(), std::io::Error> {
    tokio::fs::rename(partial, destination).await?;
    let _ = tokio::fs::remove_file(metadata).await;
    Ok(())
}

async fn read_metadata(path: &Path) -> ResumeMetadata {
    let Ok(bytes) = tokio::fs::read(path).await else {
        return ResumeMetadata::default();
    };
    serde_json::from_slice(&bytes).unwrap_or_default()
}

async fn write_metadata(path: &Path, metadata: &ResumeMetadata) -> Result<(), std::io::Error> {
    let bytes = serde_json::to_vec(metadata).map_err(std::io::Error::other)?;
    tokio::fs::write(path, bytes).await
}

async fn retry_delay(attempt: usize) {
    if attempt < MAX_ATTEMPTS {
        tokio::time::sleep(Duration::from_secs(1 << (attempt - 1))).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_content_range_valid() {
        let (start, total) = parse_content_range("bytes 0-1023/2048").unwrap();
        assert_eq!(start, 0);
        assert_eq!(total, Some(2048));

        let (start, total) = parse_content_range("bytes 500-999/*").unwrap();
        assert_eq!(start, 500);
        assert_eq!(total, None);
    }

    #[test]
    fn test_parse_content_range_invalid() {
        assert!(parse_content_range("invalid range").is_err());
        assert!(parse_content_range("bytes invalid").is_err());
    }

    #[test]
    fn test_segment_ranges_partitioning() {
        let total = 1000;
        let ranges = segment_ranges(total, 4);
        assert_eq!(ranges.len(), 4);
        assert_eq!(ranges[0], (0, 249));
        assert_eq!(ranges[1], (250, 499));
        assert_eq!(ranges[2], (500, 749));
        assert_eq!(ranges[3], (750, 999));
    }

    #[test]
    fn test_parse_folder_input_accepts_full_paths_and_strips_quotes() {
        let full = std::env::temp_dir().join("My Videos");
        let quoted = format!("  \"{}\"  ", full.display());
        assert_eq!(parse_folder_input(&quoted), Ok(full));
        assert_eq!(parse_folder_input("   "), Err("Enter a folder path"));
        assert!(parse_folder_input("Movies/Here").is_err());
    }

    #[test]
    fn test_parse_folder_input_expands_home() {
        let Some(home) = dirs::home_dir() else {
            return;
        };
        assert_eq!(parse_folder_input("~"), Ok(home.clone()));
        assert_eq!(parse_folder_input("~/Videos"), Ok(home.join("Videos")));
    }

    #[test]
    fn test_saved_progress_counts_single_and_segment_files() {
        let dir = tempfile::tempdir().unwrap();
        let destination = dir.path().join("Movie.mp4");
        assert_eq!(saved_progress(&destination), (0, None));
        std::fs::write(sidecar_path(&destination, "part.0"), [0u8; 10]).unwrap();
        std::fs::write(sidecar_path(&destination, "part.1"), [0u8; 5]).unwrap();
        std::fs::write(
            sidecar_path(&destination, "part.json"),
            br#"{"etag":"old","total":100,"segments":2}"#,
        )
        .unwrap();
        assert_eq!(saved_progress(&destination), (15, Some(100)));
    }

    #[test]
    fn test_safe_file_stem_windows_reserved() {
        assert_eq!(safe_file_stem("CON"), "CON_");
        assert_eq!(safe_file_stem("AUX"), "AUX_");
        assert_eq!(
            safe_file_stem("Normal Title: Special"),
            "Normal Title_ Special"
        );
    }
}
