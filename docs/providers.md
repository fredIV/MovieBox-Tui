# Providers

MovieBox-Tui aggregates several movie/stream providers plus user M3U playlists. Each
provider is an independent async client exposing a similar shape, normalized into the
shared typed models in `providers/models.rs` and the moviebox JSON schema used by the UI.

## Provider kinds

| Kind            | Module                     | Notes                                       |
| --------------- | -------------------------- | ------------------------------------------- |
| `MovieBox`      | `providers/moviebox`       | Primary. Requires request signing (crypto). |
| `FourKHdHub`    | `providers/fourkhdhub`     | 4K releases; hubcloud mirror resolver.      |
| `BdixCircleFtp` | `providers/bdix/circleftp` | BDIX FTP directory scrapes.                 |
| `BdixDhakaFlix` | `providers/bdix/dhakaflix` | BDIX indexer.                               |
| `Addons`        | `providers/addons`         | Community HTTP addons (Cinemeta, streams).  |

BDIX sources are only reachable from supported Bangladeshi ISPs and are hidden by
default (`bdix_enabled` in config; `/enable-bdix`).

## Shared flow

Search, details, and episode-streams are dispatched per provider. Pluggable provider seams
in `providers/mod.rs` give every client a shared async trait shape:

- `Provider::id(&self) -> ProviderKind`: Returns the provider's unique identifier.
- `Provider::capabilities(&self) -> ProviderCapabilities`: Reports supported capabilities (`supports_search`, `supports_pagination`, `supports_series`, `supports_subtitles`, `supports_homepage`).
- `Provider::search` / `Provider::details`: Dispatches search and metadata queries. MovieBox provides it natively; other providers adapt typed models (`MediaDetails`) via adapters.
- `ReleaseProvider::episode_streams`: Returns the typed `Release` list for release-based providers; MovieBox keeps its own paginated resource path.
- `ProviderError`: Standardized error boundary (`Network`, `RateLimited`, `NotFound`, `Parsing`, `Unavailable`) with `.user_message(provider)` generating clean UI toast notifications.

Playback resolves to a `PlaybackSource { provider, url, headers, subtitle, source_label }`,
which `app/playback.rs::launch_player` feeds to the external player.

## MovieBox

- Base host pool + per-request HMAC-MD5 signature, client token, and a spoofed Android
  device identity (`crypto.rs`) to satisfy the anti-bot gateway.
- Hosts are retried; a shared runtime token is re-initialized when all hosts fail.
- Title normalization lives in `moviebox/title.rs` (`clean_moviebox_title`).
- **Placeholder clip**: the resource listing (`subject-api/resource`) currently answers
  every title with the same short "update the app" clip. The real signed CDN files are
  still listed in the subject details under `resourceDetectors[]` (one entry per
  resolution in `resolutionList`, or a single `downloadUrl`). For movies,
  `MovieBoxClient::fetch_detector_items` reads those, and `adapt::merge_stream_items`
  puts them ahead of the resource listing and drops anything `is_deprecation_notice_url`
  recognizes, so the placeholder is never offered as a stream. When a title has no real
  files at all the error says MovieBox is serving a placeholder clip rather than the
  generic "no streams". Series detectors carry no files, so episodes can't be played
  while MovieBox keeps this behavior. The real files play with any User-Agent and
  support range requests.
- **India-curated homepage**: `tab-operating` returns an India/Hindi-flavored feed no
  matter which IP range or region the request claims (checked live: the US and India
  pools return identical content). Each subject carries `countryName`, and Hindi dubs
  carry a bracketed tag such as `[Hindi]` in the title (the app strips the tag for
  display, so they would otherwise look like ordinary titles).
  `adapt::drop_indian_content` removes India-made and Indian-language-dubbed subjects
  from every row, banner and custom-data entry, applied in `Service::homepage` and again
  on a payload read back from the cache. TMDb Trending likewise skips films whose
  original language is an Indian one. `MOVIEBOX_IP_REGION` defaults to a US range;
  `in` selects an India range.

## 4KHDHub

- `client.rs::resolve_release` walks the release's mirrors; each candidate goes through
  `preflight` which validates the URL and issues an **open-range** probe
  (`Range: bytes=0-`) so probe-only trap mirrors (which answer a tiny bounded range but
  refuse real streaming) are rejected. The 4KHD referer and a browser user-agent are
  attached so referer-gated CDNs stream in the player too.
- `hubcloud.rs` resolves hubcloud/hubdrive pages into candidate playable links and
  selects a mirror by score.
- **Redirect gateway**: mirror links on the release page don't point at HubCloud/HubDrive
  directly; they go through a "Redirecting ..." gateway page (its domain rotates). The
  visible redirect is a decoy; the real destination is hidden in an inline
  `s('o','<payload>')` call, encoded base64 -> base64 -> rot13 -> base64 into JSON whose
  `o` field is the base64 of the target URL. `hubcloud::unwrap_gateway` detects this by
  page content (not hostname) and `client.rs::unwrap_mirror_url` runs it before the
  HubCloud/HubDrive handling; a URL that isn't a gateway (e.g. a direct file) is left
  alone. If the site changes the encoding, mirrors will fail with
  `invalid media content type: text/html`, which is the sign to check this first.
- **Multilingual audio detection**: `parser.rs::detect_language` parses release titles and
  metadata for 30+ regional and international languages (Hindi, Tamil, Telugu, Kannada,
  Malayalam, Bengali, Marathi, Punjabi, Gujarati, Urdu, Japanese, Korean, Chinese, Spanish,
  French, German, Italian, etc.) and formats all available audio tracks for stream display.
- Errors are surfaced as `FourKHdHubError`; mirror rejections and the final failure
  reason are logged with the mirror label and a sanitized URL.

## BDIX

- `circleftp` and `dhakaflix` scrape FTP-style indexes; both are used behind the
  Bangladesh-only gate.

## Community HTTP Addons

- `providers/addons` communicates with HTTP addon manifests (`/manifest.json`).
- Cinemeta provides catalog searches and metadata details (`/catalog`, `/meta`).
- Stream addons (e.g. HdHub, direct CDN manifests) resolve playable HTTP/HTTPS streams concurrently. See [addons-mode.md](addons-mode.md).

## M3U playlists (TV mode)

`providers/tv` parses an M3U playlist from an `https://` URL or a local file path.
Each channel yields `{ id, name, logo, group, stream_url }`; TV mode groups channels by
`group-title` and dedupes by `stream_url`. See [tv-mode.md](tv-mode.md).

## Error handling

Each provider defines its own `thiserror` enum (`ScraperError`, `FourKHdHubError`,
`CircleFtpError`, `DhakaFlixError`). Errors bubble to `app/requests.rs` handlers, which
surface them in the UI status bar and log the full detail (see [logging.md](logging.md)).
