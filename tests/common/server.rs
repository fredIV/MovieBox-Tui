//! A small local HTTP server that can drop connections partway, refuse
//! requests, or ignore byte ranges.
#![allow(dead_code)]

use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};

#[derive(Clone, Copy, Default)]
pub struct Plan {
    /// Close every response after this many body bytes.
    pub cut_after: Option<usize>,
    /// Answer every request with this status instead of the file.
    pub refuse_with: Option<u16>,
    /// Always send the whole file, as a server without byte ranges would.
    pub ignore_ranges: bool,
}

pub type Seen = Arc<Mutex<Vec<Option<(usize, Option<usize>)>>>>;

pub struct Server {
    pub url: String,
    seen: Seen,
}

impl Server {
    /// The first byte of every ranged request, in arrival order.
    pub fn range_starts(&self) -> Vec<usize> {
        let seen = self.seen.lock().unwrap();
        seen.iter().flatten().map(|(start, _)| *start).collect()
    }

    pub fn request_count(&self) -> usize {
        self.seen.lock().unwrap().len()
    }
}

pub fn serve(content: Arc<Vec<u8>>, plan: Plan) -> Server {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/file.mp4", listener.local_addr().unwrap());
    let seen: Seen = Arc::default();
    let log = seen.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let content = content.clone();
            let log = log.clone();
            std::thread::spawn(move || respond(stream, &content, plan, &log));
        }
    });
    Server { url, seen }
}

fn respond(mut stream: TcpStream, content: &[u8], plan: Plan, log: &Seen) {
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let mut range = None;
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
            break;
        }
        if let Some(value) = line.to_ascii_lowercase().strip_prefix("range: bytes=")
            && let Some((start, end)) = value.trim().split_once('-')
        {
            range = Some((start.parse().unwrap(), end.parse().ok()));
        }
    }
    log.lock().unwrap().push(range);

    if let Some(status) = plan.refuse_with {
        let _ = write!(
            stream,
            "HTTP/1.1 {status} No\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        );
        return;
    }

    let total = content.len();
    let (status, body) = match range.filter(|_| !plan.ignore_ranges) {
        Some((start, end)) => {
            let end = end.unwrap_or(total - 1).min(total - 1);
            (
                format!("206 Partial Content\r\nContent-Range: bytes {start}-{end}/{total}"),
                &content[start..=end],
            )
        }
        None => ("200 OK".to_string(), content),
    };
    let send = plan.cut_after.map_or(body.len(), |max| body.len().min(max));
    let _ = write!(
        stream,
        "HTTP/1.1 {status}\r\nAccept-Ranges: bytes\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    // A body shorter than promised is what a lost connection looks like.
    let _ = stream.write_all(&body[..send]);
    let _ = stream.flush();
}

pub fn file_content(len: usize) -> Arc<Vec<u8>> {
    Arc::new((0..len).map(|i| (i % 251) as u8).collect())
}
