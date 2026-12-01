# Downloads

The download engine in `download.rs` streams a video URL to disk with resume, ranges,
and optional segmentation. Orchestration lives in `app/download.rs`.

## How it works

- A single connection writes `<dest>.part`; a segmented download writes
  `<dest>.part.0`, `.part.1` and so on. Both keep a `<dest>.part.json` sidecar
  (total size, segment count, whether the server offers ranges).
- **Resume**: whatever is on disk is continued with `Range` requests. Before
  appending, the last 64 KB already saved is fetched again and compared, so a
  resume works across new signed links and mirrors, and never glues two
  different files together. `ETag` and `Last-Modified` are not relied on.
- **Segmentation**: files above a size threshold are downloaded in parallel
  segments (up to a capped count), then stitched. A failed segment does not stop
  the others, and unfinished ones get another round while the download is still
  moving. The engine falls back to one connection only if nothing was saved.
- **Retries**: a transfer gives up after four failures in a row without saving at
  least 1 MB in between, so a connection that keeps dropping but keeps moving is
  not abandoned. Reads time out after 30 seconds of silence.
- **Retry across links**: with data saved, a failed download is retried on the
  same source with a freshly resolved link, up to twice without new progress. The
  app only moves to the next source when nothing was saved. An automatic retry
  never discards saved data; a download you start yourself replaces it if the
  chosen stream turns out to be a different file.
- **Cancel**: `x` stops the download and keeps the saved data. Press `d` on the
  same stream and folder to continue.

## File names and directories

`safe_file_stem` sanitizes titles for all platforms: control/whitespace/illegal
characters are replaced, Windows reserved names (`CON`, `COM1`-`COM9`, …) are avoided,
and length is capped.

- **Series downloads:** Saved under `<base_dir>/Series/<Title>/Season <N>/<Title> - S<N:02>E<E:02>.<ext>` (and subtitle `<Title> - S<N:02>E<E:02>.<lang>.<sub_ext>`).
- **Movie downloads:** Saved under `<base_dir>/Movies/<Title>/<Title>.<ext>` (and subtitle `<Title>.<lang>.<sub_ext>`).
- **Choosing the folder:** `d` opens a "Save to folder" prompt, filled with the path below. `Enter` starts the download, `Esc` cancels, `Ctrl+U` clears the field. The file is saved directly in the folder shown (`~` is expanded, and the path must be absolute). A season download uses that one folder for every episode. A folder other than the default is remembered for that title in `download_folders.json` in the data directory, so a partial download is found again after a restart.
- **Default path:** Files go to the user's OS download directory (`~/Downloads/MovieBox-TUI`). On Android-family environments the code prefers shared `storage/downloads` when present.
- **Custom path:** Users can set a custom download directory using `/download-dir <path>` or revert with `/download-dir reset`. Target directories are validated with a write probe before saving, and the code creates the `MovieBox-TUI` subfolder hierarchy (`Movies/` and `Series/`). If custom storage becomes unavailable at runtime, the engine falls back to the default download location.

## Contextual triggers & Seasons

- **Contextual trigger**: Pressing `d` (or clicking `[Download]`) while focused on the **Seasons** pane opens the save prompt for all episodes of the selected season. Triggering download while on the **Episodes** or **Streams** pane opens it for only that single episode.
- **Duplication prevention**: When starting a download or processing a season batch queue, the engine checks if the target media file is already completed on disk. Existing completed episodes are skipped.
- A season download enqueues every episode (`download_queue`) and processes them one at a time, each resolving its stream and subtitle. Progress is reported through `Action::UpdateDownload` and the status bar; failures pause and preserve partial data.

Selected subtitle sidecars are saved next to the video using ISO 639-1 language codes (e.g. `.en.srt`, `.hi.srt`) and supported subtitle extensions (`.srt`, `.vtt`, `.ass`, `.ssa`, `.sub`).

## Outcomes

`DownloadCompleted` / `DownloadPaused` / `DownloadFailed` drive the UI status and
notifications. `ClearCache` and stale-file cleanup do not touch in-progress downloads.
