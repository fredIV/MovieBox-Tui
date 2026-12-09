# Web app (iPad / phone / any browser)

`moviebox-web` serves MovieBox-Tui in a browser. It reuses the same engine as the
terminal app (providers, favorites, watch history) and plays video in the page
with a same-origin proxy that adds the headers hosts require and supports seeking.

## Run

```
cargo run --release --features web --bin moviebox-web
```

It prints the addresses to open, for example `http://192.168.1.20:8080`. Open the
"On your network" one on the iPad (same Wi-Fi). On Windows, allow the firewall
prompt once ("Private networks"). Use Safari's Share > Add to Home Screen for an
app-style icon.

If the PC also runs a VPN, several addresses are listed: use the home-network one (usually
`192.168.x.x`), not the VPN's `10.x`. The VPN must allow local network access for the iPad to reach
the PC. Ctrl+C stops the server cleanly (exit code 0) and removes any conversion files.

Options: `--port 8080`, `--host 0.0.0.0` (use `127.0.0.1` for this computer only),
`--token SECRET` (or `MOVIEBOX_WEB_TOKEN`). With a token, open `/?token=SECRET`
once; a cookie remembers it. Use a token if the network isn't only yours. Don't
expose the port to the internet.

Favorites and history are the same files the TUI uses, so both apps stay in sync.

## What's in it

- **Home** with Continue watching (each item has a remove button), **Search** across all sources at once
  (a section per source; a source that fails shows its own error), an **Anime** page (MovieBox's anime
  rows plus 4KHDHub's anime pages) and **Favorites**.
- **Watched marks:** episodes you finish get a tick. Press and hold an episode (or right-click) to toggle
  it, or use "Mark season watched". Movies have a "Mark watched" button. These are the same history
  records the terminal app uses.
- **Easy address:** the server prints a QR code for the iPad camera and announces `http://moviebox.local:PORT`
  (change the name with `--name`, turn off with `--no-mdns`). The `.local` name needs the PC's firewall to allow
  it on private networks and a network that passes multicast; if it doesn't work, use the printed IP address.

## Playback and conversion

- Browsers play MP4 (H.264/AAC) and WebM directly. Anything else (MKV, AVI, HEVC...)
  is converted on the fly with `ffmpeg` into HLS, which Safari plays natively. Install
  ffmpeg on the computer running the server (Windows: `winget install ffmpeg`).
- **H.264 sources** are re-wrapped without re-encoding (fast). The playlist grows as it
  converts, so you can only seek to what has been converted so far.
- **Everything else (HEVC...)** is re-encoded to H.264, on the GPU when possible (NVIDIA
  NVENC, Intel Quick Sync, AMD AMF, Apple VideoToolbox; detected at first use, with a
  CPU fallback). These files have a full timeline: seeking and resume work, and ffmpeg
  restarts at the new spot when you jump ahead. Force a choice with `MOVIEBOX_ENCODER`
  (`nvenc`, `qsv`, `amf`, `videotoolbox`, `cpu`).
- **Subtitles:** the CC button lists every track (from the provider and from inside the
  file), with Off and a +/-0.5 s timing adjustment. English is selected by default; your
  choice is remembered. Text subtitles inside the file load a little after playback starts.
- **Audio:** converted files default to the English track. The Audio button switches
  tracks (it restarts from the current spot).
- Converted playback needs Safari (iPad, iPhone, Mac); Chrome/Firefox have no native HLS.
- Addon sources and live TV are not in the web app yet. Downloads are terminal-only.

**Shared session.** The terminal app saves its MovieBox session to `moviebox_session.json` in the cache
folder, and the web server reuses it (same device identity and session) instead of registering as a new
device on every start. Start the terminal app once after updating so it saves one. A saved session older
than 3 days, or one MovieBox rejects, is dropped and a fresh one is made.

**Homepage fallback.** When MovieBox can't be reached, the homepage is filled from 4KHDHub
(latest movies and a few genres), after MovieBox's last known shelves if there are any, with a notice and a
"Try MovieBox again" button. A failed MovieBox search offers "Search 4KHDHub instead".

**Expired links.** Stream links are signed and expire. Before playing, the server checks the link; if the
host refuses it, the source list is fetched again and the link retried once. A second refusal shows
"The video host refused this link (HTTP nnn)". Conversions read the video through the server's own proxy.

If a video host refuses a link (for example HTTP 428), the message includes what the host said. The
server tries the request styles the terminal app itself uses: no User-Agent (its downloader) and
`Mozilla/5.0` (its relay), each as a one-byte range and as the open-ended range players send, and keeps
the one that works. Some hosts only serve media players. If yours does, set `MOVIEBOX_WEB_STREAM_UA` to the
User-Agent of the player you use with the terminal app (VLC's looks like `VLC/3.0.x LibVLC/3.0.x`; see
Help > About for your version) and restart.

If MovieBox shows "isn't responding", the server couldn't reach any MovieBox host from
that computer (internet, VPN, DNS or firewall). The last good homepage is shown meanwhile.
Open `/api/diagnose` on the server (for example `http://192.168.1.230:8080/api/diagnose`) to see
what each MovieBox host answers to one test request. The log file path is printed at startup. To avoid making a block worse, the server pauses
MovieBox requests after a total failure (90 s, doubling up to 30 min), caches search and
details for 10 minutes, saves the homepage to disk, and allows at most 2 MovieBox requests
at a time.

## Layout

```
src/web/mod.rs        router, auth, JSON API
src/web/proxy.rs      /stream/{token} (Range passthrough) and /sub/{token} (SRT->VTT)
src/web/streams.rs    headless stream discovery and resolution
src/web/transcode.rs  ffmpeg -> HLS conversion for formats browsers can't play
src/web/normalize.rs  provider JSON -> flat frontend JSON
src/web/assets/       the page (HTML/CSS/JS, embedded in the binary)
tests/web_api.rs      HTTP tests against a mock media host
```

Test: `cargo test --features web`.
