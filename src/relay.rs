//! Plays a stream through a small local server that copies the whole file to
//! disk while it is watched. A dropped or refused upstream connection is
//! retried out of the player's sight, so the player never sees the break and
//! mistakes it for the end of the file.

use reqwest::{
    Client, StatusCode,
    header::{CONTENT_RANGE, CONTENT_TYPE, RANGE, USER_AGENT},
};
use std::{
    io::SeekFrom,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::watch,
    task::{JoinHandle, JoinSet},
};

/// A request this close ahead of the local copy waits for it to arrive. One
/// further ahead (a seek) is fetched from the host directly.
const WAIT_WINDOW: u64 = 8 * 1024 * 1024;
/// How far the copy must be past a direct fetch before switching over to it.
const CATCH_UP: u64 = 1024 * 1024;
const CHUNK: usize = 256 * 1024;
/// Failures in a row without a single byte before giving up, a few minutes of
/// retrying with the backoff below.
const MAX_FAILURES: u32 = 30;
const IDLE_TIMEOUT: Duration = Duration::from_secs(30);
const PROBE_TIMEOUT: Duration = Duration::from_secs(15);
/// Space that must remain free after the copy, where it can be checked.
const DISK_RESERVE: u64 = 2 * 1024 * 1024 * 1024;
/// Copies left behind by a crash are removed once this old.
const STALE_AFTER: Duration = Duration::from_secs(12 * 60 * 60);
const MAX_REQUEST_HEAD: usize = 16 * 1024;
const FALLBACK_USER_AGENT: &str = "Mozilla/5.0";

static ACTIVE: AtomicUsize = AtomicUsize::new(0);

/// Set `MOVIEBOX_NO_STREAM_BUFFER=1` to hand players the stream URL directly.
pub fn enabled() -> bool {
    !std::env::var("MOVIEBOX_NO_STREAM_BUFFER")
        .is_ok_and(|value| value == "1" || value.eq_ignore_ascii_case("true"))
}

pub fn buffer_dir() -> PathBuf {
    crate::config::cache_dir().join("stream_buffer")
}

/// Relays currently feeding a player.
pub fn active_count() -> usize {
    ACTIVE.load(Ordering::SeqCst)
}

pub async fn wait_until_idle() {
    while active_count() > 0 {
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}

#[derive(Clone, Copy)]
struct Buffered {
    bytes: u64,
    /// Nothing more will be added to the local copy.
    finished: bool,
}

struct Source {
    client: Client,
    url: String,
    headers: Vec<(String, String)>,
    total: u64,
    content_type: String,
    /// The only path served, containing a random token.
    path: String,
    cache: Option<PathBuf>,
    buffered: watch::Receiver<Buffered>,
}

impl Source {
    /// Asks the host for `start..=end` of the same file.
    async fn open(&self, start: u64, end: u64) -> Option<reqwest::Response> {
        let response = request(&self.client, &self.url, &self.headers)
            .header(RANGE, format!("bytes={start}-{end}"))
            .send();
        let response = tokio::time::timeout(IDLE_TIMEOUT, response)
            .await
            .ok()?
            .ok()?;
        let same = response.status() == StatusCode::PARTIAL_CONTENT
            && content_range(&response) == Some((start, Some(self.total)));
        if !same {
            log::warn!(
                "stream host answered {} when resuming at byte {start}",
                response.status()
            );
        }
        same.then_some(response)
    }
}

/// A running relay. Dropping it stops serving and deletes the local copy.
pub struct Relay {
    url: String,
    total: u64,
    cache: Option<PathBuf>,
    buffered: watch::Receiver<Buffered>,
    tasks: Vec<JoinHandle<()>>,
}

impl Relay {
    /// Returns `None` when the stream can't be relayed (it is not one file of
    /// known size that supports byte ranges, such as a live or HLS stream), in
    /// which case the player should be given the URL itself.
    pub async fn start(url: &str, headers: &[(String, String)], buffer_dir: &Path) -> Option<Self> {
        let client = Client::builder()
            .connect_timeout(Duration::from_secs(15))
            .build()
            .ok()?;
        let (total, content_type) = probe(&client, url, headers).await?;

        let token = random_token();
        let cache = create_cache(buffer_dir, &format!("stream-{token}.buf"), total);
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.ok()?;
        let port = listener.local_addr().ok()?.port();
        let path = format!("/{token}/stream.{}", extension_of(url));

        let (progress, buffered) = watch::channel(Buffered {
            bytes: 0,
            finished: cache.is_none(),
        });
        let source = Arc::new(Source {
            client,
            url: url.to_string(),
            headers: headers.to_vec(),
            total,
            content_type,
            path: path.clone(),
            cache: cache.clone(),
            buffered: buffered.clone(),
        });

        let mut tasks = vec![tokio::spawn(serve(listener, source.clone()))];
        if let Some(cache) = &cache {
            tasks.push(tokio::spawn(fill(source, cache.clone(), progress)));
        }
        ACTIVE.fetch_add(1, Ordering::SeqCst);

        Some(Self {
            url: format!("http://127.0.0.1:{port}{path}"),
            total,
            cache,
            buffered,
            tasks,
        })
    }

    /// The address to give the player.
    pub fn url(&self) -> &str {
        &self.url
    }

    pub fn total_bytes(&self) -> u64 {
        self.total
    }

    pub fn buffered_bytes(&self) -> u64 {
        self.buffered.borrow().bytes
    }

    /// False when there was no room for a local copy; dropped connections are
    /// still retried.
    pub fn keeps_a_copy(&self) -> bool {
        self.cache.is_some()
    }
}

impl Drop for Relay {
    fn drop(&mut self) {
        for task in &self.tasks {
            task.abort();
        }
        if let Some(cache) = &self.cache {
            let _ = std::fs::remove_file(cache);
        }
        ACTIVE.fetch_sub(1, Ordering::SeqCst);
    }
}

fn request(client: &Client, url: &str, headers: &[(String, String)]) -> reqwest::RequestBuilder {
    let mut request = client.get(url);
    if !headers
        .iter()
        .any(|(name, _)| name.eq_ignore_ascii_case("user-agent"))
    {
        request = request.header(USER_AGENT, FALLBACK_USER_AGENT);
    }
    for (name, value) in headers {
        request = request.header(name, value);
    }
    request
}

fn content_range(response: &reqwest::Response) -> Option<(u64, Option<u64>)> {
    let value = response.headers().get(CONTENT_RANGE)?.to_str().ok()?;
    crate::download::parse_content_range(value).ok()
}

/// The size and content type, if this stream can be relayed.
async fn probe(client: &Client, url: &str, headers: &[(String, String)]) -> Option<(u64, String)> {
    let path = url.split(['?', '#']).next()?.to_ascii_lowercase();
    if path.ends_with(".m3u8") || path.ends_with(".mpd") {
        return None;
    }
    let response = request(client, url, headers)
        .header(RANGE, "bytes=0-0")
        .send();
    let response = tokio::time::timeout(PROBE_TIMEOUT, response)
        .await
        .ok()?
        .ok()?;
    if response.status() != StatusCode::PARTIAL_CONTENT {
        return None;
    }
    let content_type = response
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("application/octet-stream")
        .to_string();
    let lower = content_type.to_ascii_lowercase();
    if ["text/html", "mpegurl", "dash+xml"]
        .iter()
        .any(|kind| lower.contains(kind))
    {
        return None;
    }
    let total = content_range(&response)?.1?;
    (total > 0).then_some((total, content_type))
}

fn random_token() -> String {
    use rand::RngExt;
    let mut rng = rand::rng();
    (0..32)
        .map(|_| format!("{:x}", rng.random_range(0..16)))
        .collect()
}

fn extension_of(url: &str) -> &'static str {
    let path = url.split(['?', '#']).next().unwrap_or_default();
    let extension = path.rsplit('.').next().unwrap_or_default();
    ["mkv", "webm", "ts"]
        .into_iter()
        .find(|known| extension.eq_ignore_ascii_case(known))
        .unwrap_or("mp4")
}

/// Reserves the file for the local copy, or `None` if there isn't room.
fn create_cache(dir: &Path, name: &str, total: u64) -> Option<PathBuf> {
    std::fs::create_dir_all(dir).ok()?;
    remove_stale_copies(dir);
    let path = dir.join(name);
    // Sizing the file past its final length first leaves some space free on
    // file systems that allocate up front, as NTFS does.
    let reserved = std::fs::File::create(&path).and_then(|file| {
        file.set_len(total.saturating_add(DISK_RESERVE))?;
        file.set_len(total)
    });
    match reserved {
        Ok(()) => Some(path),
        Err(error) => {
            log::warn!("no room to keep a copy of the stream: {error}");
            let _ = std::fs::remove_file(path);
            None
        }
    }
}

fn remove_stale_copies(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let stale = entry
            .metadata()
            .and_then(|metadata| metadata.modified())
            .ok()
            .and_then(|modified| modified.elapsed().ok())
            .is_some_and(|age| age > STALE_AFTER);
        if stale {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

fn backoff(failures: u32) -> Duration {
    match failures {
        0 | 1 => Duration::from_millis(250),
        _ => Duration::from_secs((1 << (failures - 2).min(4)).min(10)),
    }
}

/// Copies the whole file to disk from start to end, reconnecting as needed.
async fn fill(source: Arc<Source>, path: PathBuf, progress: watch::Sender<Buffered>) {
    let mut position = 0;
    let result: std::io::Result<()> = async {
        let mut file = tokio::fs::OpenOptions::new()
            .write(true)
            .open(&path)
            .await?;
        let mut failures = 0;
        while position < source.total && failures <= MAX_FAILURES {
            if let Some(mut response) = source.open(position, source.total - 1).await {
                while position < source.total {
                    let Ok(Ok(Some(chunk))) =
                        tokio::time::timeout(IDLE_TIMEOUT, response.chunk()).await
                    else {
                        break;
                    };
                    let take = (chunk.len() as u64).min(source.total - position) as usize;
                    file.write_all(&chunk[..take]).await?;
                    // Readers use their own handle, so the bytes must be on
                    // their way before they are announced.
                    file.flush().await?;
                    position += take as u64;
                    failures = 0;
                    progress.send_replace(Buffered {
                        bytes: position,
                        finished: false,
                    });
                }
            }
            if position < source.total {
                failures += 1;
                tokio::time::sleep(backoff(failures)).await;
            }
        }
        Ok(())
    }
    .await;

    if let Err(error) = result {
        log::warn!("could not write the local copy of the stream: {error}");
    }
    if position == source.total {
        log::info!("stream fully buffered ({position} bytes)");
    } else {
        log::warn!("local copy stopped at {position} of {} bytes", source.total);
    }
    progress.send_replace(Buffered {
        bytes: position,
        finished: true,
    });
}

async fn serve(listener: TcpListener, source: Arc<Source>) {
    // Dropped (and with it every connection) when this task is aborted.
    let mut connections = JoinSet::new();
    loop {
        tokio::select! {
            accepted = listener.accept() => {
                if let Ok((socket, _)) = accepted {
                    connections.spawn(answer(socket, source.clone()));
                }
            }
            Some(_) = connections.join_next() => {}
        }
    }
}

async fn read_head(socket: &mut TcpStream) -> Option<String> {
    let mut head = Vec::new();
    let mut buffer = [0; 1024];
    while !head.windows(4).any(|window| window == b"\r\n\r\n") {
        let read = tokio::time::timeout(IDLE_TIMEOUT, socket.read(&mut buffer))
            .await
            .ok()?
            .ok()?;
        if read == 0 || head.len() + read > MAX_REQUEST_HEAD {
            return None;
        }
        head.extend_from_slice(&buffer[..read]);
    }
    String::from_utf8(head).ok()
}

/// `bytes=a-b`, `bytes=a-` and `bytes=-n`, limited to the file.
fn parse_range(value: &str, total: u64) -> Option<(u64, u64)> {
    let (start, end) = value.trim().strip_prefix("bytes=")?.split_once('-')?;
    let last = total.checked_sub(1)?;
    let (start, end) = if start.is_empty() {
        let suffix: u64 = end.parse().ok()?;
        (total.saturating_sub(suffix), last)
    } else {
        let end = if end.is_empty() {
            last
        } else {
            end.parse::<u64>().ok()?.min(last)
        };
        (start.parse().ok()?, end)
    };
    (start <= end).then_some((start, end))
}

async fn answer(mut socket: TcpStream, source: Arc<Source>) {
    let Some(head) = read_head(&mut socket).await else {
        return;
    };
    let mut lines = head.lines();
    let mut request_line = lines.next().unwrap_or_default().split_whitespace();
    let method = request_line.next().unwrap_or_default();
    let path = request_line.next().unwrap_or_default();
    let total = source.total;

    if !matches!(method, "GET" | "HEAD") || path != source.path {
        let _ = socket
            .write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
            .await;
        return;
    }
    let range = lines
        .filter_map(|line| line.split_once(':'))
        .find(|(name, _)| name.eq_ignore_ascii_case("range"))
        .map(|(_, value)| value);
    let (status, start, end, content_range) = match range {
        None => ("200 OK", 0, total - 1, String::new()),
        Some(value) => match parse_range(value, total) {
            Some((start, end)) => (
                "206 Partial Content",
                start,
                end,
                format!("Content-Range: bytes {start}-{end}/{total}\r\n"),
            ),
            None => {
                let reply = format!(
                    "HTTP/1.1 416 Range Not Satisfiable\r\nContent-Range: bytes */{total}\r\n\
                     Content-Length: 0\r\nConnection: close\r\n\r\n"
                );
                let _ = socket.write_all(reply.as_bytes()).await;
                return;
            }
        },
    };
    let reply = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {}\r\nContent-Length: {}\r\n{content_range}\
         Accept-Ranges: bytes\r\nConnection: close\r\n\r\n",
        source.content_type,
        end - start + 1
    );
    if socket.write_all(reply.as_bytes()).await.is_err() || method == "HEAD" {
        return;
    }
    // A write error only means the player closed the connection or seeked.
    let _ = send_body(&mut socket, &source, start, end).await;
    let _ = socket.shutdown().await;
}

async fn send_body(
    socket: &mut TcpStream,
    source: &Source,
    start: u64,
    end: u64,
) -> std::io::Result<()> {
    let mut buffered = source.buffered.clone();
    let mut file = None;
    let mut buffer = vec![0; CHUNK];
    let mut position = start;

    while position <= end {
        let state = *buffered.borrow_and_update();
        if let Some(cache) = &source.cache
            && position < state.bytes
        {
            if file.is_none() {
                file = Some(tokio::fs::File::open(cache).await?);
            }
            let Some(file) = file.as_mut() else {
                break;
            };
            let length = (state.bytes - position)
                .min(end - position + 1)
                .min(CHUNK as u64) as usize;
            file.seek(SeekFrom::Start(position)).await?;
            file.read_exact(&mut buffer[..length]).await?;
            socket.write_all(&buffer[..length]).await?;
            position += length as u64;
        } else if !state.finished
            && position - state.bytes <= WAIT_WINDOW
            && tokio::time::timeout(Duration::from_secs(10), buffered.changed())
                .await
                .is_ok_and(|changed| changed.is_ok())
        {
            continue;
        } else {
            position = pass_through(socket, source, position, end).await?;
        }
    }
    Ok(())
}

/// Sends `position..=end` straight from the host, reconnecting as needed, until
/// done or until the local copy has caught up. Returns the next byte to send.
async fn pass_through(
    socket: &mut TcpStream,
    source: &Source,
    mut position: u64,
    end: u64,
) -> std::io::Result<u64> {
    let caught_up = |position: u64| {
        source.cache.is_some() && source.buffered.borrow().bytes > position + CATCH_UP
    };
    let mut failures = 0;
    while position <= end && !caught_up(position) {
        if let Some(mut response) = source.open(position, end).await {
            while position <= end && !caught_up(position) {
                let Ok(Ok(Some(chunk))) =
                    tokio::time::timeout(IDLE_TIMEOUT, response.chunk()).await
                else {
                    break;
                };
                let take = (chunk.len() as u64).min(end - position + 1) as usize;
                socket.write_all(&chunk[..take]).await?;
                position += take as u64;
                failures = 0;
            }
        }
        if position <= end && !caught_up(position) {
            failures += 1;
            if failures > MAX_FAILURES {
                return Err(std::io::Error::other("the stream host stopped responding"));
            }
            tokio::time::sleep(backoff(failures)).await;
        }
    }
    Ok(position)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_range_forms() {
        assert_eq!(parse_range("bytes=0-", 100), Some((0, 99)));
        assert_eq!(parse_range(" bytes=10-19", 100), Some((10, 19)));
        assert_eq!(parse_range("bytes=90-500", 100), Some((90, 99)));
        assert_eq!(parse_range("bytes=-10", 100), Some((90, 99)));
        assert_eq!(parse_range("bytes=-500", 100), Some((0, 99)));
        assert_eq!(parse_range("bytes=100-", 100), None);
        assert_eq!(parse_range("bytes=5-4", 100), None);
        assert_eq!(parse_range("items=0-1", 100), None);
        assert_eq!(parse_range("bytes=0-", 0), None);
    }

    #[test]
    fn test_extension_ignores_the_query_and_defaults_to_mp4() {
        assert_eq!(
            extension_of("https://a.example/x/Movie.MKV?sign=1.2"),
            "mkv"
        );
        assert_eq!(extension_of("https://a.example/x/token?download"), "mp4");
    }

    #[test]
    fn test_backoff_starts_fast_and_is_capped() {
        assert_eq!(backoff(1), Duration::from_millis(250));
        assert_eq!(backoff(2), Duration::from_secs(1));
        assert_eq!(backoff(4), Duration::from_secs(4));
        assert_eq!(backoff(30), Duration::from_secs(10));
    }
}
