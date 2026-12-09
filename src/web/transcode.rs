//! Plays files browsers can't (MKV, AVI, odd codecs) by converting them with
//! `ffmpeg` into HLS, which Safari plays natively.
//!
//! Two modes:
//! * **Copy** (source is H.264): the video is re-wrapped untouched, which is far
//!   faster than real time. The playlist grows as conversion proceeds.
//! * **Seekable** (anything else, e.g. HEVC): the video is re-encoded to H.264,
//!   on the GPU when one is available. The playlist is complete from the start
//!   (fixed 6 s segments), and segments are produced on demand: seeking past what
//!   has been converted restarts ffmpeg at the new position.
//!
//! Audio always becomes AAC, using the English track unless another is chosen.
//! Text subtitles inside the file are extracted to WebVTT in the background.

use serde_json::Value;
use std::{
    path::{Path, PathBuf},
    process::Stdio,
    sync::Mutex,
    time::{Duration, Instant},
};
use tokio::{io::AsyncReadExt, process::Command, sync::OnceCell};

pub const MAX_SESSIONS: usize = 2;
pub const SEGMENT_SECS: f64 = 6.0;
/// How far past the converted frontier a request may be before ffmpeg is
/// restarted at it (a seek) instead of waiting for it to catch up.
const LOOKAHEAD: usize = 3;
const READY_TIMEOUT: Duration = Duration::from_secs(60);
const SEGMENT_TIMEOUT: Duration = Duration::from_secs(90);
const PROBE_TIMEOUT: Duration = Duration::from_secs(30);
const TEXT_SUB_CODECS: [&str; 7] = ["subrip", "srt", "ass", "ssa", "webvtt", "mov_text", "text"];

// ---- tools ------------------------------------------------------------------

fn exe(name: &str) -> String {
    if cfg!(windows) {
        format!("{name}.exe")
    } else {
        name.to_string()
    }
}

/// Places a freshly installed ffmpeg may be even though the running shell's
/// PATH predates the install (winget adds it to PATH only for new terminals).
fn extra_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(local) = std::env::var_os("LOCALAPPDATA").map(PathBuf::from) {
        let winget = local.join("Microsoft").join("WinGet");
        dirs.push(winget.join("Links"));
        if let Ok(entries) = std::fs::read_dir(winget.join("Packages")) {
            for entry in entries.flatten() {
                if !entry
                    .file_name()
                    .to_string_lossy()
                    .to_ascii_lowercase()
                    .contains("ffmpeg")
                {
                    continue;
                }
                dirs.push(entry.path());
                if let Ok(inner) = std::fs::read_dir(entry.path()) {
                    for sub in inner.flatten() {
                        dirs.push(sub.path().join("bin"));
                    }
                }
            }
        }
    }
    for d in [
        "C:\\ffmpeg\\bin",
        "C:\\Program Files\\ffmpeg\\bin",
        "/opt/homebrew/bin",
        "/usr/local/bin",
    ] {
        dirs.push(PathBuf::from(d));
    }
    dirs
}

/// Finds `ffmpeg`/`ffprobe`: `MOVIEBOX_FFMPEG` (a path to ffmpeg), then PATH,
/// then the usual install folders. Falls back to the bare name.
fn find_tool(name: &str) -> String {
    if let Ok(path) = std::env::var("MOVIEBOX_FFMPEG") {
        if name == "ffmpeg" {
            return path;
        }
        let p = Path::new(&path);
        let file = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
        if file.to_ascii_lowercase().starts_with("ffmpeg") {
            return p
                .with_file_name(format!("ffprobe{}", &file["ffmpeg".len()..]))
                .to_string_lossy()
                .into_owned();
        }
        return name.to_string();
    }
    let file = exe(name);
    let on_path = std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).collect::<Vec<_>>())
        .unwrap_or_default();
    on_path
        .into_iter()
        .chain(extra_dirs())
        .map(|d| d.join(&file))
        .find(|p| p.is_file())
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|| name.to_string())
}

pub fn ffmpeg_bin() -> String {
    find_tool("ffmpeg")
}

fn ffprobe_bin() -> String {
    find_tool("ffprobe")
}

pub fn root_dir() -> PathBuf {
    crate::config::cache_dir().join("web_hls")
}

// ---- encoders ---------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Encoder {
    Software,
    Nvenc,
    Qsv,
    Amf,
    VideoToolbox,
}

impl Encoder {
    const HARDWARE: [Encoder; 4] = [
        Encoder::Nvenc,
        Encoder::Qsv,
        Encoder::Amf,
        Encoder::VideoToolbox,
    ];

    pub fn from_name(name: &str) -> Option<Self> {
        match name.trim().to_ascii_lowercase().as_str() {
            "software" | "cpu" | "libx264" | "x264" => Some(Self::Software),
            "nvenc" | "nvidia" | "h264_nvenc" => Some(Self::Nvenc),
            "qsv" | "intel" | "h264_qsv" => Some(Self::Qsv),
            "amf" | "amd" | "h264_amf" => Some(Self::Amf),
            "videotoolbox" | "apple" | "h264_videotoolbox" => Some(Self::VideoToolbox),
            _ => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Software => "CPU (x264)",
            Self::Nvenc => "NVIDIA NVENC",
            Self::Qsv => "Intel Quick Sync",
            Self::Amf => "AMD AMF",
            Self::VideoToolbox => "Apple VideoToolbox",
        }
    }

    fn codec(self) -> &'static str {
        match self {
            Self::Software => "libx264",
            Self::Nvenc => "h264_nvenc",
            Self::Qsv => "h264_qsv",
            Self::Amf => "h264_amf",
            Self::VideoToolbox => "h264_videotoolbox",
        }
    }

    fn is_hardware(self) -> bool {
        self != Self::Software
    }

    /// Encoder options only (no scaling or keyframe options).
    pub fn args(self) -> Vec<String> {
        let v: &[&str] = match self {
            Self::Software => &[
                "-c:v", "libx264", "-preset", "veryfast", "-crf", "23", "-pix_fmt", "yuv420p",
            ],
            Self::Nvenc => &[
                "-c:v",
                "h264_nvenc",
                "-preset",
                "p4",
                "-rc",
                "vbr",
                "-cq",
                "23",
                "-b:v",
                "0",
                "-pix_fmt",
                "yuv420p",
            ],
            Self::Qsv => &[
                "-c:v",
                "h264_qsv",
                "-preset",
                "veryfast",
                "-global_quality",
                "23",
                "-pix_fmt",
                "nv12",
            ],
            Self::Amf => &[
                "-c:v", "h264_amf", "-quality", "speed", "-rc", "cqp", "-qp_i", "23", "-qp_p",
                "23", "-pix_fmt", "yuv420p",
            ],
            Self::VideoToolbox => &[
                "-c:v",
                "h264_videotoolbox",
                "-b:v",
                "8M",
                "-pix_fmt",
                "yuv420p",
            ],
        };
        v.iter().map(|s| s.to_string()).collect()
    }
}

/// Whether this machine can really encode with `encoder` (listed is not
/// enough: the driver or GPU may be missing), tested with a tiny encode.
async fn works(encoder: Encoder) -> bool {
    let mut cmd = Command::new(ffmpeg_bin());
    cmd.args([
        "-v",
        "error",
        "-nostdin",
        "-f",
        "lavfi",
        "-i",
        "color=c=black:s=256x144:d=0.3",
        "-frames:v",
        "3",
        "-c:v",
    ])
    .arg(encoder.codec())
    .args([
        "-pix_fmt",
        if encoder == Encoder::Qsv {
            "nv12"
        } else {
            "yuv420p"
        },
        "-f",
        "null",
        "-",
    ])
    .stdin(Stdio::null())
    .stdout(Stdio::null())
    .stderr(Stdio::null())
    .kill_on_drop(true);
    matches!(tokio::time::timeout(Duration::from_secs(10), cmd.status()).await, Ok(Ok(s)) if s.success())
}

static DETECTED: OnceCell<Encoder> = OnceCell::const_new();

/// The encoder to use: `MOVIEBOX_ENCODER` if set, otherwise the first working
/// GPU encoder, otherwise the CPU. Detected once.
pub async fn encoder() -> Encoder {
    *DETECTED
        .get_or_init(|| async {
            if let Some(forced) = std::env::var("MOVIEBOX_ENCODER")
                .ok()
                .and_then(|v| Encoder::from_name(&v))
            {
                return forced;
            }
            for candidate in Encoder::HARDWARE {
                if works(candidate).await {
                    log::info!("web: using {} for video conversion", candidate.label());
                    return candidate;
                }
            }
            Encoder::Software
        })
        .await
}

// ---- probing ----------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
pub struct Track {
    pub index: usize,
    pub lang: String,
    pub label: String,
}

#[derive(Debug, Default, PartialEq)]
pub struct Probe {
    pub video_codec: Option<String>,
    pub duration: Option<f64>,
    pub audio: Vec<Track>,
    pub subs: Vec<Track>,
}

fn language_name(code: &str) -> String {
    let name = match code {
        "eng" | "en" => "English",
        "fre" | "fra" | "fr" => "French",
        "spa" | "es" => "Spanish",
        "ger" | "deu" | "de" => "German",
        "ita" | "it" => "Italian",
        "por" | "pt" => "Portuguese",
        "rus" | "ru" => "Russian",
        "jpn" | "ja" => "Japanese",
        "kor" | "ko" => "Korean",
        "chi" | "zho" | "zh" => "Chinese",
        "hin" | "hi" => "Hindi",
        "tam" | "ta" => "Tamil",
        "tel" | "te" => "Telugu",
        "ara" | "ar" => "Arabic",
        "tur" | "tr" => "Turkish",
        "dut" | "nld" | "nl" => "Dutch",
        "pol" | "pl" => "Polish",
        "swe" | "sv" => "Swedish",
        "" | "und" => "Unknown",
        other => return other.to_ascii_uppercase(),
    };
    name.to_string()
}

fn channel_layout(n: u64) -> String {
    match n {
        1 => "mono".into(),
        2 => "stereo".into(),
        6 => "5.1".into(),
        8 => "7.1".into(),
        n => format!("{n}ch"),
    }
}

/// Parses `ffprobe -of json -show_streams -show_format` style output.
pub fn parse_probe(text: &str) -> Probe {
    let mut probe = Probe::default();
    let Ok(json) = serde_json::from_str::<Value>(text) else {
        return probe;
    };
    probe.duration = json
        .pointer("/format/duration")
        .and_then(|d| {
            d.as_str()
                .and_then(|s| s.parse::<f64>().ok())
                .or_else(|| d.as_f64())
        })
        .filter(|d| *d > 0.0);
    for s in json
        .get("streams")
        .and_then(|s| s.as_array())
        .into_iter()
        .flatten()
    {
        let Some(index) = s.get("index").and_then(|i| i.as_u64()).map(|i| i as usize) else {
            continue;
        };
        let codec = s
            .get("codec_name")
            .and_then(|c| c.as_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        let lang = s
            .pointer("/tags/language")
            .and_then(|l| l.as_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        let title = s
            .pointer("/tags/title")
            .and_then(|l| l.as_str())
            .unwrap_or("")
            .trim();
        match s.get("codec_type").and_then(|c| c.as_str()).unwrap_or("") {
            "video" if probe.video_codec.is_none() => probe.video_codec = Some(codec),
            "audio" => {
                let mut label = language_name(&lang);
                let channels = s
                    .get("channels")
                    .and_then(|c| c.as_u64())
                    .map(channel_layout);
                let detail = [Some(codec.to_ascii_uppercase()), channels]
                    .into_iter()
                    .flatten()
                    .collect::<Vec<_>>()
                    .join(" ");
                if !detail.is_empty() {
                    label = format!("{label} · {detail}");
                }
                if !title.is_empty()
                    && !label
                        .to_ascii_lowercase()
                        .contains(&title.to_ascii_lowercase())
                {
                    label = format!("{label} · {title}");
                }
                probe.audio.push(Track { index, lang, label });
            }
            "subtitle" if TEXT_SUB_CODECS.contains(&codec.as_str()) => {
                let mut label = language_name(&lang);
                if !title.is_empty() && !label.eq_ignore_ascii_case(title) {
                    label = format!("{label} · {title}");
                }
                probe.subs.push(Track { index, lang, label });
            }
            _ => {}
        }
    }
    probe
}

pub fn is_english(lang: &str) -> bool {
    matches!(lang, "eng" | "en" | "english") || lang.starts_with("en-")
}

/// The English audio track if there is one, otherwise the first track.
pub fn pick_audio(audio: &[Track]) -> Option<usize> {
    audio
        .iter()
        .find(|t| is_english(&t.lang))
        .or_else(|| audio.first())
        .map(|t| t.index)
}

fn header_block(headers: &[(String, String)]) -> String {
    let mut out = String::new();
    let mut has_ua = false;
    for (k, v) in headers {
        has_ua |= k.eq_ignore_ascii_case("user-agent");
        out.push_str(&format!("{k}: {v}\r\n"));
    }
    if !has_ua {
        out.push_str("User-Agent: Mozilla/5.0\r\n");
    }
    out
}

async fn probe(url: &str, headers: &[(String, String)]) -> Probe {
    let mut cmd = Command::new(ffprobe_bin());
    cmd.args([
        "-v",
        "error",
        "-show_entries",
        "stream=index,codec_name,codec_type,channels:stream_tags=language,title:format=duration",
        "-of",
        "json",
        "-headers",
    ])
    .arg(header_block(headers))
    .arg(url)
    .stdin(Stdio::null())
    .stderr(Stdio::null())
    .stdout(Stdio::piped())
    .kill_on_drop(true);
    match tokio::time::timeout(PROBE_TIMEOUT, cmd.output()).await {
        Ok(Ok(out)) => parse_probe(&String::from_utf8_lossy(&out.stdout)),
        _ => Probe::default(),
    }
}

// ---- ffmpeg arguments ---------------------------------------------------------

/// How the video is handled.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Video {
    Copy,
    Encode(Encoder),
}

/// One ffmpeg run producing HLS into `out_dir`.
pub struct RunSpec<'a> {
    pub url: &'a str,
    pub headers: &'a [(String, String)],
    pub out_dir: &'a Path,
    pub video: Video,
    pub audio_index: Option<usize>,
    /// First segment to produce when the playlist is fixed (seekable mode).
    /// `None` means a growing playlist from the start (copy mode).
    pub start_segment: Option<usize>,
}

pub fn build_args(spec: &RunSpec<'_>) -> Vec<String> {
    let s = |v: &str| v.to_string();
    let mut a: Vec<String> = vec![s("-hide_banner"), s("-loglevel"), s("error"), s("-nostdin")];
    if matches!(spec.video, Video::Encode(e) if e.is_hardware()) {
        a.extend([s("-hwaccel"), s("auto")]);
    }
    let start_secs = spec
        .start_segment
        .map(|n| n as f64 * SEGMENT_SECS)
        .filter(|t| *t > 0.0);
    if let Some(t) = start_secs {
        a.extend([s("-ss"), format!("{t:.3}")]);
    }
    a.extend([
        s("-headers"),
        header_block(spec.headers),
        s("-i"),
        spec.url.to_string(),
        s("-map"),
        s("0:v:0"),
    ]);
    a.extend([
        s("-map"),
        spec.audio_index
            .map_or_else(|| s("0:a:0?"), |i| format!("0:{i}")),
    ]);
    match spec.video {
        Video::Copy => a.extend([s("-c:v"), s("copy")]),
        Video::Encode(enc) => {
            a.extend(enc.args());
            a.extend([s("-vf"), s("scale=-2:'min(1080,ih)'")]);
            if spec.start_segment.is_some() {
                // A keyframe at every segment boundary keeps segments exact.
                a.extend([
                    s("-force_key_frames"),
                    format!("expr:gte(t,n_forced*{SEGMENT_SECS})"),
                ]);
            }
        }
    }
    a.extend(["-c:a", "aac", "-b:a", "160k", "-ac", "2"].map(s));
    if let Some(t) = start_secs {
        a.extend([s("-output_ts_offset"), format!("{t:.3}")]);
    }
    a.extend(["-f", "hls", "-hls_time", "6", "-hls_list_size", "0"].map(s));
    match spec.start_segment {
        Some(n) => {
            // Playlist is generated by us; ffmpeg's own copy is scratch. temp_file makes
            // a segment appear only once it is complete.
            a.extend([
                s("-hls_flags"),
                s("temp_file"),
                s("-start_number"),
                n.to_string(),
            ]);
        }
        None => a.extend([s("-hls_playlist_type"), s("event")]),
    }
    a.push(s("-hls_segment_filename"));
    a.push(
        spec.out_dir
            .join("seg%05d.ts")
            .to_string_lossy()
            .into_owned(),
    );
    a.push(
        spec.out_dir
            .join(if spec.start_segment.is_some() {
                "run.m3u8"
            } else {
                "index.m3u8"
            })
            .to_string_lossy()
            .into_owned(),
    );
    a
}

fn subtitle_args(
    url: &str,
    headers: &[(String, String)],
    dir: &Path,
    subs: &[Track],
) -> Vec<String> {
    let mut a: Vec<String> = ["-hide_banner", "-loglevel", "error", "-nostdin", "-headers"]
        .map(String::from)
        .to_vec();
    a.push(header_block(headers));
    a.extend(["-i".to_string(), url.to_string()]);
    for t in subs {
        a.extend([
            "-map".to_string(),
            format!("0:{}", t.index),
            "-c:s".into(),
            "webvtt".into(),
            "-f".into(),
            "webvtt".into(),
        ]);
        a.push(
            dir.join(format!("sub{}.vtt", t.index))
                .to_string_lossy()
                .into_owned(),
        );
    }
    a
}

/// A complete VOD playlist of fixed-length segments.
pub fn vod_playlist(duration: f64) -> String {
    let total = segment_count(duration);
    let mut out = String::from(
        "#EXTM3U\n#EXT-X-VERSION:3\n#EXT-X-TARGETDURATION:6\n#EXT-X-MEDIA-SEQUENCE:0\n#EXT-X-PLAYLIST-TYPE:VOD\n",
    );
    for n in 0..total {
        let len = (duration - n as f64 * SEGMENT_SECS).min(SEGMENT_SECS);
        out.push_str(&format!("#EXTINF:{len:.3},\nseg{n:05}.ts\n"));
    }
    out.push_str("#EXT-X-ENDLIST\n");
    out
}

pub fn segment_count(duration: f64) -> usize {
    (duration / SEGMENT_SECS).ceil().max(1.0) as usize
}

/// `seg00012.ts` -> 12.
pub fn segment_number(name: &str) -> Option<usize> {
    name.strip_prefix("seg")?.strip_suffix(".ts")?.parse().ok()
}

// ---- file helpers ---------------------------------------------------------------

fn ext_of(s: &str) -> String {
    let path = s.split(['?', '#']).next().unwrap_or(s);
    path.rsplit_once('.')
        .map(|(_, e)| e.to_ascii_lowercase())
        .filter(|e| e.len() <= 5 && e.chars().all(|c| c.is_ascii_alphanumeric()))
        .unwrap_or_default()
}

/// Containers no browser can play.
pub fn needs_transcode(url: &str, filename: Option<&str>) -> bool {
    const BAD: [&str; 9] = [
        "mkv", "avi", "wmv", "flv", "ts", "m2ts", "mpg", "mpeg", "mts",
    ];
    BAD.contains(&ext_of(url).as_str())
        || filename.is_some_and(|f| BAD.contains(&ext_of(f).as_str()))
}

/// A file name that can't escape the session folder.
pub fn safe_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() < 64
        && !name.starts_with('.')
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '_' || c == '-')
}

fn ffmpeg_missing(e: &std::io::Error) -> String {
    if e.kind() == std::io::ErrorKind::NotFound {
        "This file needs ffmpeg to play in a browser, and ffmpeg isn't installed on the server. \
Install it (Windows: winget install ffmpeg), then close this window, open a new one and restart moviebox-web. \
If it is installed, set MOVIEBOX_FFMPEG to the full path of ffmpeg.exe."
            .to_string()
    } else {
        format!("couldn't start ffmpeg: {e}")
    }
}

// ---- sessions -------------------------------------------------------------------

struct Run {
    start: usize,
    child: tokio::process::Child,
}

struct Seekable {
    duration: f64,
    total: usize,
    run: tokio::sync::Mutex<Option<Run>>,
}

enum Mode {
    /// Growing playlist written by ffmpeg.
    Growing {
        _child: tokio::process::Child,
    },
    Seekable(Seekable),
}

/// What the page needs to know about a conversion.
#[derive(Debug, Clone)]
pub struct Info {
    pub seekable: bool,
    pub duration: Option<f64>,
    pub audio: Vec<Track>,
    pub selected_audio: Option<usize>,
    pub has_subs: bool,
    pub encoder: Option<&'static str>,
}

/// A running conversion. Dropping it stops ffmpeg and deletes its files.
pub struct Session {
    pub dir: PathBuf,
    pub started: Instant,
    url: String,
    headers: Vec<(String, String)>,
    video: Video,
    audio_index: Option<usize>,
    mode: Mode,
    probe: Probe,
    subs_job: Mutex<Option<tokio::process::Child>>,
}

impl Drop for Session {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

#[derive(Default, Clone)]
pub struct Options {
    /// Audio stream index; defaults to the English track.
    pub audio: Option<usize>,
    /// Where playback will begin, in seconds (seekable mode starts there).
    pub start_at: f64,
}

async fn wait_ready(
    child: &mut tokio::process::Child,
    path: &Path,
    needle: Option<&str>,
) -> Result<(), String> {
    let deadline = Instant::now() + READY_TIMEOUT;
    loop {
        let ready = match needle {
            Some(n) => std::fs::read_to_string(path).is_ok_and(|t| t.contains(n)),
            None => path.exists(),
        };
        if ready {
            return Ok(());
        }
        if let Ok(Some(status)) = child.try_wait() {
            let mut err = String::new();
            if let Some(mut s) = child.stderr.take() {
                let _ = s.read_to_string(&mut err).await;
            }
            let last = err.lines().last().unwrap_or("").trim().to_string();
            return Err(format!("ffmpeg stopped ({status}): {last}"));
        }
        if Instant::now() > deadline {
            return Err("Converting took too long to start".into());
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

fn spawn_ffmpeg(args: Vec<String>, log: Option<&Path>) -> Result<tokio::process::Child, String> {
    let stderr = match log.and_then(|p| std::fs::File::create(p).ok()) {
        Some(file) => Stdio::from(file),
        None => Stdio::piped(),
    };
    Command::new(ffmpeg_bin())
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(stderr)
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| ffmpeg_missing(&e))
}

/// Starts converting and waits until playback can begin.
pub async fn start(
    url: &str,
    headers: &[(String, String)],
    token: &str,
    opts: &Options,
) -> Result<Session, String> {
    let dir = root_dir().join(token);
    std::fs::create_dir_all(&dir).map_err(|e| format!("can't create temp folder: {e}"))?;
    let result = start_in(url, headers, &dir, opts).await;
    if result.is_err() {
        let _ = std::fs::remove_dir_all(&dir);
    }
    result
}

async fn start_in(
    url: &str,
    headers: &[(String, String)],
    dir: &Path,
    opts: &Options,
) -> Result<Session, String> {
    let info = probe(url, headers).await;
    let audio_index = opts.audio.or_else(|| pick_audio(&info.audio));
    let is_h264 = info.video_codec.as_deref() == Some("h264");
    let first_choice = if is_h264 {
        Video::Copy
    } else {
        Video::Encode(encoder().await)
    };
    let mut attempts = vec![first_choice];
    if matches!(first_choice, Video::Encode(e) if e.is_hardware()) {
        attempts.push(Video::Encode(Encoder::Software)); // GPU failed: fall back to the CPU
    }

    let mut last_error = String::new();
    for video in attempts {
        match launch(url, headers, dir, &info, video, audio_index, opts).await {
            Ok(mode) => {
                let session = Session {
                    dir: dir.to_path_buf(),
                    started: Instant::now(),
                    url: url.to_string(),
                    headers: headers.to_vec(),
                    video,
                    audio_index,
                    mode,
                    subs_job: Mutex::new(None),
                    probe: info,
                };
                session.start_subtitle_job();
                return Ok(session);
            }
            Err(e) => {
                log::warn!("web: conversion with {video:?} failed: {e}");
                last_error = e;
                if last_error.contains("isn't installed") {
                    break;
                }
            }
        }
    }
    Err(last_error)
}

async fn launch(
    url: &str,
    headers: &[(String, String)],
    dir: &Path,
    info: &Probe,
    video: Video,
    audio_index: Option<usize>,
    opts: &Options,
) -> Result<Mode, String> {
    match (video, info.duration) {
        (Video::Encode(_), Some(duration)) => {
            let total = segment_count(duration);
            let start = ((opts.start_at.max(0.0) / SEGMENT_SECS) as usize).min(total - 1);
            let spec = RunSpec {
                url,
                headers,
                out_dir: dir,
                video,
                audio_index,
                start_segment: Some(start),
            };
            let mut child = spawn_ffmpeg(
                build_args(&spec),
                Some(&dir.join(format!("ffmpeg-{start}.log"))),
            )?;
            let first = dir.join(format!("seg{start:05}.ts"));
            if let Err(e) = wait_ready(&mut child, &first, None).await {
                let log = std::fs::read_to_string(dir.join(format!("ffmpeg-{start}.log")))
                    .unwrap_or_default();
                let last = log.lines().last().unwrap_or("").trim().to_string();
                return Err(if last.is_empty() {
                    e
                } else {
                    format!("{e}: {last}")
                });
            }
            Ok(Mode::Seekable(Seekable {
                duration,
                total,
                run: tokio::sync::Mutex::new(Some(Run { start, child })),
            }))
        }
        _ => {
            let spec = RunSpec {
                url,
                headers,
                out_dir: dir,
                video,
                audio_index,
                start_segment: None,
            };
            let mut child = spawn_ffmpeg(build_args(&spec), None)?;
            wait_ready(&mut child, &dir.join("index.m3u8"), Some(".ts")).await?;
            Ok(Mode::Growing { _child: child })
        }
    }
}

impl Session {
    fn start_subtitle_job(&self) {
        if self.probe.subs.is_empty() {
            return;
        }
        let args = subtitle_args(&self.url, &self.headers, &self.dir, &self.probe.subs);
        if let Ok(child) = spawn_ffmpeg(args, Some(&self.dir.join("subs.log"))) {
            *self.subs_job.lock().unwrap() = Some(child);
        }
    }

    pub fn info(&self) -> Info {
        Info {
            seekable: matches!(self.mode, Mode::Seekable(_)),
            duration: self.probe.duration,
            audio: self.probe.audio.clone(),
            selected_audio: self.audio_index,
            has_subs: !self.probe.subs.is_empty(),
            encoder: match self.video {
                Video::Copy => None,
                Video::Encode(e) => Some(e.label()),
            },
        }
    }

    /// Subtitles pulled out of the file, and whether extraction has finished.
    /// Tracks are listed only once complete so the browser never loads a
    /// half-written file.
    pub fn subtitles(&self) -> (bool, Vec<(Track, String)>) {
        let done = match self.subs_job.lock().unwrap().as_mut() {
            Some(child) => child.try_wait().ok().flatten().is_some(),
            None => true,
        };
        if !done {
            return (false, Vec::new());
        }
        let tracks = self
            .probe
            .subs
            .iter()
            .filter(|t| {
                std::fs::metadata(self.dir.join(format!("sub{}.vtt", t.index)))
                    .is_ok_and(|m| m.len() > 10)
            })
            .map(|t| (t.clone(), format!("sub{}.vtt", t.index)))
            .collect();
        (true, tracks)
    }

    /// Contents and content type of a file this session serves, waiting for
    /// (or arranging) conversion if it isn't there yet.
    pub async fn serve(&self, name: &str) -> Option<(&'static str, Vec<u8>)> {
        if !safe_name(name) {
            return None;
        }
        if name == "index.m3u8" {
            let body = match &self.mode {
                Mode::Seekable(s) => vod_playlist(s.duration).into_bytes(),
                Mode::Growing { .. } => tokio::fs::read(self.dir.join(name)).await.ok()?,
            };
            return Some(("application/vnd.apple.mpegurl", body));
        }
        if let Some(n) = segment_number(name) {
            let bytes = match &self.mode {
                Mode::Seekable(s) => self.seekable_segment(s, n).await?,
                Mode::Growing { .. } => tokio::fs::read(self.dir.join(name)).await.ok()?,
            };
            return Some(("video/mp2t", bytes));
        }
        if name.ends_with(".vtt") {
            return Some((
                "text/vtt; charset=utf-8",
                tokio::fs::read(self.dir.join(name)).await.ok()?,
            ));
        }
        None
    }

    fn seg_path(&self, n: usize) -> PathBuf {
        self.dir.join(format!("seg{n:05}.ts"))
    }

    /// First segment at or after `start` that doesn't exist yet.
    fn frontier(&self, start: usize) -> usize {
        let mut i = start;
        while self.seg_path(i).exists() {
            i += 1;
        }
        i
    }

    async fn seekable_segment(&self, s: &Seekable, n: usize) -> Option<Vec<u8>> {
        if n >= s.total {
            return None;
        }
        let path = self.seg_path(n);
        let deadline = Instant::now() + SEGMENT_TIMEOUT;
        let mut restarts = 0;
        loop {
            if let Ok(bytes) = tokio::fs::read(&path).await {
                return Some(bytes);
            }
            {
                let mut run = s.run.lock().await;
                let restart = match run.as_mut() {
                    None => true,
                    Some(r) => {
                        let exited = r.child.try_wait().ok().flatten().is_some();
                        let frontier = self.frontier(r.start);
                        n < r.start || n > frontier + LOOKAHEAD || (exited && n >= frontier)
                    }
                };
                if restart {
                    if restarts >= 3 {
                        return None;
                    }
                    restarts += 1;
                    if let Some(mut old) = run.take() {
                        let _ = old.child.start_kill();
                        let _ = old.child.wait().await;
                    }
                    let start = self.frontier(n.min(s.total - 1)).min(s.total - 1);
                    let spec = RunSpec {
                        url: &self.url,
                        headers: &self.headers,
                        out_dir: &self.dir,
                        video: self.video,
                        audio_index: self.audio_index,
                        start_segment: Some(start),
                    };
                    let log = self.dir.join(format!("ffmpeg-{start}-{restarts}.log"));
                    *run = Some(Run {
                        start,
                        child: spawn_ffmpeg(build_args(&spec), Some(&log)).ok()?,
                    });
                }
            }
            if Instant::now() > deadline {
                return None;
            }
            tokio::time::sleep(Duration::from_millis(150)).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec<'a>(video: Video, start: Option<usize>, dir: &'a Path) -> RunSpec<'a> {
        RunSpec {
            url: "http://h/a.mkv",
            headers: &[],
            out_dir: dir,
            video,
            audio_index: Some(2),
            start_segment: start,
        }
    }

    #[test]
    fn detects_containers_browsers_cannot_play() {
        assert!(needs_transcode("http://x/movie.mkv?sig=1", None));
        assert!(needs_transcode("http://x/opaque", Some("Show.S01E01.AVI")));
        assert!(!needs_transcode("http://x/a.mp4", Some("a.mp4")));
        assert!(!needs_transcode("http://x/a.webm", None));
        assert!(!needs_transcode("http://x/noext", None));
    }

    #[test]
    fn file_names_cannot_traverse() {
        assert!(safe_name("index.m3u8"));
        assert!(safe_name("seg00001.ts"));
        for bad in ["", "../x", "a/b", "..", ".hidden", "a\\b", "a b"] {
            assert!(!safe_name(bad), "{bad:?}");
        }
    }

    #[test]
    fn parses_probe_json() {
        let text = r#"{"streams":[
            {"index":0,"codec_name":"hevc","codec_type":"video"},
            {"index":1,"codec_name":"ac3","codec_type":"audio","channels":6,"tags":{"language":"fre","title":"Français"}},
            {"index":2,"codec_name":"aac","codec_type":"audio","channels":2,"tags":{"language":"eng"}},
            {"index":3,"codec_name":"subrip","codec_type":"subtitle","tags":{"language":"eng","title":"English"}},
            {"index":4,"codec_name":"hdmv_pgs_subtitle","codec_type":"subtitle","tags":{"language":"eng"}}],
            "format":{"duration":"7265.42"}}"#;
        let p = parse_probe(text);
        assert_eq!(p.video_codec.as_deref(), Some("hevc"));
        assert_eq!(p.duration, Some(7265.42));
        assert_eq!(p.audio.len(), 2);
        assert_eq!(p.audio[0].label, "French · AC3 5.1 · Français");
        assert_eq!(p.audio[1].label, "English · AAC stereo");
        // Image subtitles can't become WebVTT, so only the text one is kept.
        assert_eq!(p.subs.len(), 1);
        assert_eq!(p.subs[0].label, "English");
    }

    #[test]
    fn bad_probe_output_is_empty() {
        assert_eq!(parse_probe("not json"), Probe::default());
        assert_eq!(parse_probe(r#"{"format":{"duration":"0"}}"#).duration, None);
    }

    #[test]
    fn prefers_english_audio_then_first() {
        let t = |i, l: &str| Track {
            index: i,
            lang: l.into(),
            label: String::new(),
        };
        assert_eq!(pick_audio(&[t(1, "fre"), t(2, "eng")]), Some(2));
        assert_eq!(pick_audio(&[t(1, "fre"), t(3, "")]), Some(1));
        assert_eq!(pick_audio(&[]), None);
        assert_eq!(pick_audio(&[t(4, "en-US")]), Some(4));
    }

    #[test]
    fn copy_args_have_growing_playlist() {
        let a = build_args(&spec(Video::Copy, None, Path::new("/t")));
        assert!(a.windows(2).any(|w| w == ["-c:v", "copy"]));
        assert!(a.windows(2).any(|w| w == ["-map", "0:2"]));
        assert!(a.windows(2).any(|w| w == ["-hls_playlist_type", "event"]));
        assert!(!a.iter().any(|x| x == "-ss" || x == "-force_key_frames"));
        assert!(a.last().unwrap().ends_with("index.m3u8"));
    }

    #[test]
    fn seekable_args_start_at_the_segment() {
        let a = build_args(&spec(
            Video::Encode(Encoder::Software),
            Some(5),
            Path::new("/t"),
        ));
        assert!(a.windows(2).any(|w| w == ["-ss", "30.000"]));
        assert!(a.windows(2).any(|w| w == ["-output_ts_offset", "30.000"]));
        assert!(a.windows(2).any(|w| w == ["-start_number", "5"]));
        assert!(a.iter().any(|x| x.starts_with("expr:gte(t,n_forced*")));
        assert!(a.iter().any(|x| x == "libx264"));
        assert!(!a.iter().any(|x| x == "-hwaccel"));
        assert!(a.last().unwrap().ends_with("run.m3u8"));
        // -ss must come before -i so it seeks the input.
        let ss = a.iter().position(|x| x == "-ss").unwrap();
        let i = a.iter().position(|x| x == "-i").unwrap();
        assert!(ss < i);
        // The first segment needs no seek.
        let a0 = build_args(&spec(
            Video::Encode(Encoder::Software),
            Some(0),
            Path::new("/t"),
        ));
        assert!(!a0.iter().any(|x| x == "-ss" || x == "-output_ts_offset"));
    }

    #[test]
    fn gpu_encoders_use_their_codec_and_hardware_decode() {
        for (enc, codec) in [
            (Encoder::Nvenc, "h264_nvenc"),
            (Encoder::Qsv, "h264_qsv"),
            (Encoder::Amf, "h264_amf"),
            (Encoder::VideoToolbox, "h264_videotoolbox"),
        ] {
            let a = build_args(&spec(Video::Encode(enc), Some(0), Path::new("/t")));
            assert!(a.iter().any(|x| x == codec), "{codec}");
            assert!(a.windows(2).any(|w| w == ["-hwaccel", "auto"]));
        }
    }

    #[test]
    fn encoder_names_parse() {
        assert_eq!(Encoder::from_name("NVENC"), Some(Encoder::Nvenc));
        assert_eq!(Encoder::from_name(" cpu "), Some(Encoder::Software));
        assert_eq!(Encoder::from_name("h264_qsv"), Some(Encoder::Qsv));
        assert_eq!(Encoder::from_name("wat"), None);
    }

    #[test]
    fn vod_playlist_covers_the_whole_file() {
        let p = vod_playlist(14.5);
        assert_eq!(segment_count(14.5), 3);
        assert!(p.contains("#EXT-X-PLAYLIST-TYPE:VOD"));
        assert!(p.contains("#EXTINF:6.000,\nseg00000.ts"));
        assert!(p.contains("#EXTINF:2.500,\nseg00002.ts"));
        assert!(!p.contains("seg00003.ts"));
        assert!(p.trim_end().ends_with("#EXT-X-ENDLIST"));
        assert_eq!(segment_count(12.0), 2);
        assert_eq!(segment_count(0.1), 1);
    }

    #[test]
    fn segment_names_parse() {
        assert_eq!(segment_number("seg00012.ts"), Some(12));
        assert_eq!(segment_number("index.m3u8"), None);
        assert_eq!(segment_number("segabc.ts"), None);
    }

    #[test]
    fn subtitle_extraction_maps_each_text_track() {
        let subs = vec![
            Track {
                index: 3,
                lang: "eng".into(),
                label: "English".into(),
            },
            Track {
                index: 5,
                lang: "spa".into(),
                label: "Spanish".into(),
            },
        ];
        let a = subtitle_args("http://h/a.mkv", &[], Path::new("/t"), &subs);
        assert!(a.windows(2).any(|w| w == ["-map", "0:3"]));
        assert!(a.iter().any(|x| x.ends_with("sub5.vtt")));
    }
}
