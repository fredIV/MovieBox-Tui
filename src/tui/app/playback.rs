use super::App;
use crate::providers::models::ProviderKind;
use crate::tui::text::parse_duration_seconds;
use crate::tui::{action::Action, overlay::NotificationKind, state::Screen};

pub(crate) use crate::service::extract_cover_url;

/// A crash outside the narrow startup-failure window (e.g. VLC dying on a
/// far seek near the end of a network stream) still lands in the "normal
/// exit" path rather than the crash branch. The polled/tracked position at
/// the moment of death can read as "complete" even though playback was
/// interrupted, not finished, so autoplay only fires on a clean exit.
fn should_autoplay(completed: bool, was_replaced: bool, exited_cleanly: bool) -> bool {
    completed && !was_replaced && exited_cleanly
}

/// True when a player exit deserves a warning log even though it's outside
/// the narrow startup-crash window (see `PlayerCrashed` handling below):
/// either a non-zero exit, or a *clean* exit that still printed something to
/// stderr. The latter matters because `--play-and-exit` can make VLC quit
/// with status 0 even after an unrecoverable input error (e.g. a dropped
/// HTTP connection mid-scrub), which used to look identical to the user
/// just closing the window normally and left no trace anywhere. Excludes a
/// deliberate replace-kill either way, since that's expected to exit
/// non-cleanly (or print shutdown noise) as a matter of course.
fn should_log_unexpected_exit(
    was_replaced: bool,
    exit_success: bool,
    stderr_is_empty: bool,
) -> bool {
    !was_replaced && (!exit_success || !stderr_is_empty)
}

/// The title to hand the player as its window/media title. Without this,
/// mpv/VLC/IINA fall back to deriving one from the stream URL, which for
/// these scraped/CDN sources is usually a signed token or resource id
/// rather than anything resembling the actual title.
fn display_title_for_player(title: &str, stype: i64, season: usize, episode: usize) -> String {
    if stype == 2 {
        format!("{title} - S{season:02}E{episode:02}")
    } else {
        title.to_string()
    }
}

impl App {
    fn preferred_playback_player(
        &self,
        source: &crate::providers::models::PlaybackSource,
    ) -> Option<crate::tui::state::PlayerKind> {
        self.state
            .available_players
            .iter()
            .copied()
            .find(|kind| crate::tui::player::supports_headers(*kind, &source.headers))
    }

    fn build_watch_history_item(&self) -> Option<crate::history::WatchHistoryItem> {
        let subject_id = self.state.active_subject_id.as_ref()?;
        let provider = self.provider_for_subject(subject_id).cache_key();
        let season = self.state.selected_season;
        let episode = self.state.selected_episode;
        let mut title = "Unknown".to_string();
        let mut cover_url = None;
        let mut stype = 1;
        let mut release_year = "Unknown".to_string();
        let mut duration_seconds = None;

        if let Some(details) = &self.state.selected_details {
            if let Some(t) = details.get("title").and_then(|t| t.as_str()) {
                title = crate::providers::moviebox::clean_moviebox_title(t);
            }
            cover_url = extract_cover_url(details);
            stype = crate::tui::state::stype(details);
            if let Some(y) = details
                .get("year")
                .or_else(|| details.get("releaseYear"))
                .and_then(|y| y.as_str())
            {
                release_year = y.to_string();
            } else if let Some(y) = details.get("year").and_then(|y| y.as_i64()) {
                release_year = y.to_string();
            }
            if let Some(d) = details.get("duration").and_then(|v| v.as_str()) {
                duration_seconds = parse_duration_seconds(d);
            }
        }

        if cover_url.is_none() {
            cover_url = self
                .state
                .search_results
                .iter()
                .find(|r| r.id == *subject_id)
                .and_then(|r| r.cover_url.clone());
        }

        if cover_url.is_none() {
            if let Some(preview) = &self.state.search_preview {
                cover_url = extract_cover_url(preview);
                if duration_seconds.is_none() {
                    if let Some(d) = preview.get("duration").and_then(|v| v.as_str()) {
                        duration_seconds = parse_duration_seconds(d);
                    }
                }
            }
        }

        if title == "Unknown" {
            if let Some(res) = self
                .state
                .search_results
                .iter()
                .find(|r| r.id == *subject_id)
            {
                title = res.title.clone();
                stype = res.stype;
                if release_year == "Unknown" {
                    release_year = res.release_year.clone();
                }
            }
        }

        let timestamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();

        Some(crate::history::WatchHistoryItem {
            provider: provider.to_string(),
            subject_id: subject_id.clone(),
            title,
            cover_url,
            stype,
            release_year,
            season,
            episode,
            timestamp,
            duration_seconds,
            progress_seconds: 0,
            completed: false,
        })
    }

    /// Mirrors `trigger_episode_fetch`'s index-to-number lookup to find the
    /// episode after whatever is currently selected: next episode in the
    /// same season, or episode 1 of the next season.
    fn compute_next_episode(&self) -> Option<(usize, usize)> {
        let se_idx = self.state.season_list_state.selected()?;
        let ep_idx = self.state.episode_list_state.selected()?;
        let ep_numbers = self.state.available_episode_numbers.get(se_idx)?;

        if ep_idx + 1 < ep_numbers.len() {
            let season_num = self
                .state
                .available_seasons
                .get(se_idx)?
                .get("se")?
                .as_i64()? as usize;
            return Some((season_num, ep_numbers[ep_idx + 1]));
        }

        let next_se_idx = se_idx + 1;
        let next_season_num = self
            .state
            .available_seasons
            .get(next_se_idx)?
            .get("se")?
            .as_i64()? as usize;
        let first_ep = *self
            .state
            .available_episode_numbers
            .get(next_se_idx)?
            .first()?;
        Some((next_season_num, first_ep))
    }

    pub(super) fn launch_player(
        &mut self,
        kind: crate::tui::state::PlayerKind,
        link: String,
        subtitle: Option<String>,
        headers: Vec<(String, String)>,
    ) {
        // Only fills the gap when the provider's own flow didn't already
        // attach a subtitle (4KHDHub/BDIX/Addons never do today; a MovieBox
        // title with no captions falls back to this too) — an explicit
        // pick from that flow still wins.
        let subtitle = subtitle.or_else(|| self.state.manual_subtitle_override.clone());

        if !crate::tui::text::is_http_url(&link) {
            self.state.is_playing = false;
            self.state.is_resolving_playback = false;
            self.state.notify(
                NotificationKind::Error,
                "Unsupported stream",
                "Only HTTP and HTTPS stream protocols are supported for playback.",
            );
            return;
        }

        if kind == crate::tui::state::PlayerKind::CopyUrl {
            self.state.is_playing = false;
            self.state.is_resolving_playback = false;
            let confirmed = crate::player::copy_to_clipboard(&link);
            let message = if confirmed {
                format!("Copied to your clipboard. Paste into a video app to play:\n{link}")
            } else {
                format!(
                    "Sent to your terminal's clipboard (if it supports it). Paste into a \
                     video app to play:\n{link}"
                )
            };
            self.state
                .notify(NotificationKind::Success, "Stream URL Copied", message);
            return;
        }

        // Replace whatever's currently playing instead of blocking on it: signal
        // the previous session's watcher to kill its player and hand off cleanly
        // (progress is still saved; see the `was_replaced` handling below).
        if let Some(stop_tx) = self.state.playback_stop.take() {
            let _ = stop_tx.send(());
        }
        self.state.playback_generation = self.state.playback_generation.wrapping_add(1);
        let generation = self.state.playback_generation;
        let (stop_tx, stop_rx) = tokio::sync::oneshot::channel();
        self.state.playback_stop = Some(stop_tx);

        // Snapshot unconditionally (unlike `autoplay_target` below, which is
        // gated on autoplay being on) so `PlayerCrashed` can offer the next
        // resource in the Streams list on an early failure regardless of
        // autoplay settings.
        self.state.last_playback_attempt = Some((
            self.state.active_subject_id.clone().unwrap_or_default(),
            self.state.selected_season,
            self.state.selected_episode,
            self.state.resource_list_state.selected().unwrap_or(0),
            generation,
        ));

        let history_item = self.build_watch_history_item();
        let resume_seconds = if let Some(item) = &history_item {
            self.state
                .history
                .get_item(
                    &item.provider,
                    &item.subject_id,
                    item.season,
                    item.episode,
                    Some(&item.title),
                )
                .filter(|existing| existing.is_in_progress())
                .map(|existing| existing.progress_seconds)
        } else {
            None
        };

        self.state.is_playing = true;
        self.state.is_resolving_playback = false;

        // Snapshot enough to advance to the next episode on natural
        // completion, independent of whatever the UI is showing by the time
        // this episode actually finishes.
        let is_series = !self.state.available_seasons.is_empty();
        let autoplay_target = if is_series && self.state.autoplay_next_episode {
            self.compute_next_episode().map(|(season, episode)| {
                (
                    self.state.active_subject_id.clone().unwrap_or_default(),
                    season,
                    episode,
                    self.state.resource_list_state.selected().unwrap_or(0),
                )
            })
        } else {
            None
        };

        let tracker_opts = history_item.as_ref().map(|item| {
            (
                item.provider.clone(),
                item.subject_id.clone(),
                item.season,
                item.episode,
            )
        });

        let display_title = history_item.as_ref().map(|item| {
            display_title_for_player(&item.title, item.stype, item.season, item.episode)
        });

        let vlc_status_credentials = (kind == crate::tui::state::PlayerKind::Vlc)
            .then(crate::tui::player::generate_vlc_status_credentials)
            .flatten();

        let sender = self.action_sender.clone();
        let service = self.service.clone();
        let cell_size = self
            .state
            .image_picker
            .as_ref()
            .map(|picker| picker.font_size());
        let window = crossterm::terminal::size().ok().map(|(cols, rows)| {
            let (cell_width, cell_height) = cell_size
                .filter(|size| size.width > 0 && size.height > 0)
                .map(|size| (size.width as u32, size.height as u32))
                .unwrap_or((8, 16));
            (
                (cols as u32 * cell_width).clamp(320, 1920),
                (rows as u32 * cell_height).clamp(180, 1080),
            )
        });
        // Desktop players are fed through a local relay that keeps a copy of
        // the file, so a dropped connection doesn't end playback. TV channels
        // are live and have no end to copy.
        let use_relay = crate::relay::enabled()
            && !self.state.is_tv_mode
            && matches!(
                kind,
                crate::tui::state::PlayerKind::Vlc
                    | crate::tui::state::PlayerKind::Mpv
                    | crate::tui::state::PlayerKind::Iina
            );
        tokio::spawn(async move {
            let mut local_subtitle = subtitle.clone();
            let mut temporary_subtitle = None;
            if matches!(
                kind,
                crate::tui::state::PlayerKind::Vlc | crate::tui::state::PlayerKind::Iina
            ) && let Some(url) = subtitle
            {
                let download_res = service.download_subtitle_file(&url, &headers).await;
                match download_res {
                    Ok(path) => {
                        local_subtitle = Some(path.to_string_lossy().into_owned());
                        temporary_subtitle = Some(path);
                    }
                    Err(_) => {
                        log::warn!(
                            "subtitle download failed for {:?} player, playing without subtitles (url was {})",
                            kind,
                            crate::logging::sanitize_url(&url)
                        );
                        let _ = sender.send(Action::SetStatus(
                            "Subtitles unavailable; playing without subtitles.".to_string(),
                        ));
                    }
                }
            }

            let tracker_ref = tracker_opts
                .as_ref()
                .map(|(p, s, se, ep)| (p.as_str(), s.as_str(), *se, *ep));
            let vlc_status_ref = vlc_status_credentials
                .as_ref()
                .map(|(port, password)| (*port, password.as_str()));

            // Held until the player exits; dropping it deletes the copy.
            let relay = if use_relay {
                let buffer_dir = crate::relay::buffer_dir();
                crate::relay::Relay::start(&link, &headers, &buffer_dir).await
            } else {
                None
            };
            if let Some(relay) = &relay {
                let gigabytes = relay.total_bytes() as f64 / 1024.0 / 1024.0 / 1024.0;
                let status = if relay.keeps_a_copy() {
                    format!("Loading the whole file ({gigabytes:.1} GB) while you watch.")
                } else {
                    "Not enough disk space to load the whole file; reconnecting only.".to_string()
                };
                sender.send(Action::SetStatus(status)).ok();
            }
            let play_link = relay.as_ref().map_or(link.as_str(), |relay| relay.url());

            let mut command: tokio::process::Command = crate::tui::player::command(
                kind,
                play_link,
                local_subtitle.as_deref(),
                &headers,
                window,
                resume_seconds,
                tracker_ref,
                vlc_status_ref,
                display_title.as_deref(),
            )
            .into();
            command.stdin(std::process::Stdio::null());
            command.stdout(std::process::Stdio::null());
            command.stderr(std::process::Stdio::piped());

            #[cfg(unix)]
            {
                use std::os::unix::process::CommandExt;
                command.process_group(0);
            }
            #[cfg(windows)]
            {
                command.creation_flags(0x08000000);
            }

            match command.spawn() {
                Ok(mut child) => {
                    let start_time = std::time::Instant::now();
                    let stderr_stream = child.stderr.take();

                    let stderr_task = tokio::spawn(async move {
                        let mut error_output = String::new();
                        if let Some(mut stderr) = stderr_stream {
                            use tokio::io::AsyncReadExt;
                            let _ = stderr.read_to_string(&mut error_output).await;
                        }
                        error_output
                    });

                    // Poll VLC's real playback position every few seconds
                    // instead of guessing it from wall-clock elapsed time,
                    // so pausing or seeking doesn't throw progress off. This
                    // task is cheap (one small loopback request per tick)
                    // and is aborted the moment playback ends below.
                    let vlc_progress =
                        std::sync::Arc::new(std::sync::Mutex::new(None::<(u64, u64, bool)>));
                    let vlc_poll_task = vlc_status_credentials.as_ref().map(|(port, password)| {
                        let progress = vlc_progress.clone();
                        let client = service.http_client().clone();
                        let port = *port;
                        let password = password.clone();
                        tokio::spawn(async move {
                            let mut interval =
                                tokio::time::interval(std::time::Duration::from_secs(5));
                            interval
                                .set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
                            loop {
                                interval.tick().await;
                                if let Some(reading) =
                                    crate::tui::player::poll_vlc_status(&client, port, &password)
                                        .await
                                {
                                    *progress.lock().unwrap() = Some(reading);
                                }
                            }
                        })
                    });

                    // Wait for the child to exit on its own, unless a newer
                    // playback request explicitly asks us to hand off. A
                    // dropped-without-sending stop channel (e.g. the app
                    // quitting) must NOT be treated as a stop request, since
                    // playback is expected to keep running after the TUI
                    // exits.
                    let mut stop_rx = Some(stop_rx);
                    let mut was_replaced = false;
                    let wait_result = loop {
                        match stop_rx.take() {
                            Some(mut rx) => {
                                tokio::select! {
                                    status = child.wait() => break status,
                                    signal = &mut rx => {
                                        match signal {
                                            Ok(()) => {
                                                was_replaced = true;
                                                let _ = child.kill().await;
                                                break child.wait().await;
                                            }
                                            Err(_) => continue,
                                        }
                                    }
                                }
                            }
                            None => break child.wait().await,
                        }
                    };

                    if let Some(task) = vlc_poll_task {
                        task.abort();
                    }
                    let error_output = stderr_task.await.unwrap_or_default();

                    if let Ok(status) = wait_result {
                        let clean_error = error_output.trim().to_string();
                        if !was_replaced
                            && !status.success()
                            && start_time.elapsed().as_secs() < 3
                            && !clean_error.is_empty()
                        {
                            sender
                                .send(Action::PlayerCrashed(
                                    generation,
                                    status.code(),
                                    clean_error,
                                ))
                                .ok();
                        } else {
                            if should_log_unexpected_exit(
                                was_replaced,
                                status.success(),
                                clean_error.is_empty(),
                            ) {
                                log::warn!(
                                    "player {:?} exited with status {:?} after {}s: {}",
                                    kind,
                                    status.code(),
                                    start_time.elapsed().as_secs(),
                                    if clean_error.is_empty() {
                                        "no stderr output"
                                    } else {
                                        &clean_error
                                    }
                                );
                            }
                            sender.send(Action::ReconcileHistory).ok();

                            if let Some(item) = history_item {
                                // Prefer the player's real reported position
                                // over a wall-clock guess: it's immune to
                                // pausing and seeking, which throw the
                                // elapsed-time estimate off. Falls back to
                                // the estimate if no real reading is
                                // available (e.g. VLC's status interface
                                // never came up).
                                let real_progress: Option<(u64, u64, bool)> = match kind {
                                    crate::tui::state::PlayerKind::Mpv
                                    | crate::tui::state::PlayerKind::Iina => tracker_opts
                                        .as_ref()
                                        .and_then(|(provider, subject_id, season, episode)| {
                                            let path =
                                                crate::tui::player::tracker::state_file_path(
                                                    provider.as_str(),
                                                    subject_id.as_str(),
                                                    *season,
                                                    *episode,
                                                )?;
                                            let content = std::fs::read_to_string(&path).ok()?;
                                            let state: crate::history::PendingPlaybackState =
                                                serde_json::from_str(&content).ok()?;
                                            let _ = std::fs::remove_file(&path);
                                            Some((
                                                state.progress_seconds,
                                                state.duration_seconds.unwrap_or(0),
                                                state.completed,
                                            ))
                                        }),
                                    crate::tui::state::PlayerKind::Vlc => {
                                        *vlc_progress.lock().unwrap()
                                    }
                                    crate::tui::state::PlayerKind::AndroidIntent
                                    | crate::tui::state::PlayerKind::CopyUrl => None,
                                }
                                .filter(|(_, duration, _)| *duration > 0);

                                let elapsed = start_time.elapsed().as_secs();
                                let fallback_progress = (elapsed >= 30).then(|| {
                                    let duration = item.duration_seconds;
                                    let start_pos = resume_seconds.unwrap_or(0);
                                    let total_pos = start_pos.saturating_add(elapsed);
                                    let progress = duration.map_or(total_pos, |d| total_pos.min(d));
                                    let completed = duration.is_some_and(|d| {
                                        d > 0 && progress >= (d as f64 * 0.90) as u64
                                    });
                                    (progress, duration.unwrap_or(0), completed)
                                });

                                if let Some((progress, duration, completed)) =
                                    real_progress.or(fallback_progress)
                                {
                                    let duration = (duration > 0).then_some(duration);
                                    sender
                                        .send(Action::UpdateProgress {
                                            item,
                                            progress,
                                            duration,
                                            completed,
                                        })
                                        .ok();

                                    if should_autoplay(completed, was_replaced, status.success())
                                        && let Some((subject_id, season, episode, resource_index)) =
                                            autoplay_target
                                    {
                                        sender
                                            .send(Action::PlayNextEpisode {
                                                subject_id,
                                                season,
                                                episode,
                                                resource_index,
                                            })
                                            .ok();
                                    }
                                }
                            }
                        }
                    }

                    if let Some(path) = temporary_subtitle {
                        let _ = tokio::fs::remove_file(path).await;
                    }
                    sender.send(Action::PlayerExited(generation)).ok();
                }
                Err(error) => {
                    log::error!(
                        "failed to spawn player {:?} for {}: {error}",
                        kind,
                        crate::logging::sanitize_url(&link)
                    );
                    if let Some(path) = temporary_subtitle {
                        let _ = tokio::fs::remove_file(path).await;
                    }
                    sender
                        .send(Action::PlayerCrashed(
                            generation,
                            None,
                            format!("Failed to spawn player executable: {error}"),
                        ))
                        .ok();
                    sender.send(Action::PlayerExited(generation)).ok();
                }
            }
        });
    }
}

impl App {
    pub(super) async fn handle_playback(&mut self, action: Action) -> Option<()> {
        match action {
            Action::PlayStream(open_with) => {
                if self.state.is_resolving_playback
                    || self.state.last_playback_launch.elapsed().as_millis() < 500
                {
                    return None;
                }
                self.state.last_playback_launch = std::time::Instant::now();
                self.state.is_resolving_playback = true;
                if self.current_subject_provider() == ProviderKind::FourKHdHub
                    || self.current_subject_provider() == ProviderKind::Addons
                    || self.current_subject_provider().is_bdix()
                {
                    if let Some(release) = self.get_selected_release() {
                        let Some(first_mirror) = release.mirrors.first().cloned() else {
                            self.state.is_resolving_playback = false;
                            self.state.notify(
                                NotificationKind::Error,
                                "Playback unavailable",
                                "No playable mirrors were found for this release.",
                            );
                            return None;
                        };
                        self.state.notify(
                            NotificationKind::Info,
                            "Preparing playback",
                            "Resolving the selected mirror.",
                        );
                        let direct_source = crate::providers::models::PlaybackSource {
                            provider: release.provider,
                            url: first_mirror.resolver_url.clone(),
                            headers: first_mirror.headers.clone(),
                            subtitle: None,
                            source_label: first_mirror.label.clone(),
                        };
                        let default_player = self.preferred_playback_player(&direct_source);
                        let available_players = self.state.available_players.clone();
                        let client = if release.provider == ProviderKind::Addons
                            || release.provider == ProviderKind::BdixCircleFtp
                            || release.provider == ProviderKind::BdixDhakaFlix
                        {
                            let sender_clone = self.action_sender.clone();
                            if open_with || default_player.is_none() {
                                sender_clone
                                    .send(Action::ShowPlaybackPicker(direct_source))
                                    .ok();
                            } else if let Some(player) = default_player {
                                sender_clone
                                    .send(Action::LaunchPlayback(player, direct_source))
                                    .ok();
                            }
                            return None;
                        } else {
                            match self.service.fourk_client.clone() {
                                Some(client) => client,
                                None => {
                                    self.state.is_resolving_playback = false;
                                    self.action_sender
                                        .send(Action::SetStatus(
                                            "Error: 4KHDHub provider is unavailable".to_string(),
                                        ))
                                        .ok();
                                    return None;
                                }
                            }
                        };
                        let sender = self.action_sender.clone();
                        tokio::spawn(async move {
                            match client.resolve_release(&release).await {
                                Ok(source) => {
                                    let default_player =
                                        available_players.iter().copied().find(|kind| {
                                            crate::tui::player::supports_headers(
                                                *kind,
                                                &source.headers,
                                            )
                                        });
                                    if open_with || default_player.is_none() {
                                        sender.send(Action::ShowPlaybackPicker(source)).ok();
                                    } else if let Some(player) = default_player {
                                        sender.send(Action::LaunchPlayback(player, source)).ok();
                                    }
                                }
                                Err(error) => {
                                    log::error!("4KHDHub resolve failed: {error}");
                                    sender
                                        .send(Action::SetStatus(format!(
                                            "Error: 4KHDHub source failed: {error}"
                                        )))
                                        .ok();
                                }
                            }
                        });
                    } else {
                        self.state.is_resolving_playback = false;
                    }
                    return None;
                }
                if self.state.active_screen == Screen::Details
                    && let Some(link) = self.get_selected_link()
                {
                    let subject_id = self
                        .state
                        .selected_details
                        .as_ref()
                        .and_then(|d| d.get("id"))
                        .and_then(crate::tui::state::subject_id)
                        .unwrap_or_default();
                    let resource_id = self.get_selected_resource_id();

                    if let Some(rid) = resource_id {
                        self.state.notify(
                            NotificationKind::Info,
                            "Preparing playback",
                            "Fetching subtitles.",
                        );
                        let client = self.service.client.clone();
                        let sender = self.action_sender.clone();
                        let link_clone = link.clone();
                        tokio::spawn(async move {
                            let cached = tokio::task::spawn_blocking({
                                let subject_id = subject_id.clone();
                                let rid = rid.clone();
                                move || crate::cache::get_captions_cache(&subject_id, &rid)
                            })
                            .await
                            .ok()
                            .flatten();
                            if let Some(res) = cached {
                                sender
                                    .send(Action::ShowSubtitlePopup(
                                        link_clone.clone(),
                                        res,
                                        open_with,
                                    ))
                                    .ok();
                                return;
                            }
                            let result = tokio::time::timeout(
                                std::time::Duration::from_secs(15),
                                client.get_ext_captions(&subject_id, &rid),
                            )
                            .await;
                            match result {
                                Ok(Ok(res)) => {
                                    let subject_id = subject_id.clone();
                                    let rid = rid.clone();
                                    let res_for_cache = res.clone();
                                    tokio::task::spawn_blocking(move || {
                                        crate::cache::set_captions_cache(
                                            &subject_id,
                                            &rid,
                                            &res_for_cache,
                                        );
                                    });
                                    sender
                                        .send(Action::ShowSubtitlePopup(link_clone, res, open_with))
                                        .ok();
                                }
                                _ => {
                                    if open_with {
                                        sender
                                            .send(Action::ShowPlayerPicker(link_clone, None))
                                            .ok();
                                    } else {
                                        sender.send(Action::LaunchMpv(link_clone, None)).ok();
                                    }
                                }
                            }
                        });
                    } else {
                        if open_with {
                            self.action_sender
                                .send(Action::ShowPlayerPicker(link, None))
                                .ok();
                        } else {
                            self.action_sender.send(Action::LaunchMpv(link, None)).ok();
                        }
                    }
                } else {
                    self.state.is_resolving_playback = false;
                }
            }
            Action::ShowSubtitlePopup(link, ext_captions, open_with) => {
                self.state.is_resolving_playback = false;
                let options = crate::tui::state::caption_options(&ext_captions);

                if options.len() > 1 {
                    self.state.show_help = false;
                    self.state.player_picker_popup = false;
                    self.state.is_download_subtitle_popup = false;
                    self.state.subtitle_popup = true;
                    let default_idx = crate::service::default_subtitle_index(&options);
                    self.state.subtitle_list = options;
                    self.state.subtitle_list_state.select(Some(default_idx));
                    self.state.pending_play_link = Some(link);
                    self.state.pending_open_with = open_with;
                } else {
                    if open_with {
                        self.action_sender
                            .send(Action::ShowPlayerPicker(link, None))
                            .ok();
                    } else {
                        self.action_sender.send(Action::LaunchMpv(link, None)).ok();
                    }
                }
            }
            Action::ShowDownloadSubtitlePopup(ext_captions) => {
                self.state.is_resolving_playback = false;
                let options = crate::tui::state::caption_options(&ext_captions);

                if options.len() > 1 {
                    self.state.show_help = false;
                    self.state.player_picker_popup = false;
                    self.state.subtitle_popup = false;
                    self.state.is_download_subtitle_popup = true;
                    let default_idx = crate::service::default_subtitle_index(&options);
                    self.state.subtitle_list = options;
                    self.state.subtitle_list_state.select(Some(default_idx));
                } else {
                    self.action_sender.send(Action::DownloadStream(None)).ok();
                }
            }
            Action::LaunchMpv(link, subtitle_url) => {
                if self.state.last_playback_launch.elapsed().as_millis() < 500 {
                    return None;
                }
                self.state.last_playback_launch = std::time::Instant::now();
                self.state.is_resolving_playback = false;
                let player = self.state.available_players.first().cloned();
                match player {
                    None => {
                        self.state.notify(
                            NotificationKind::Error,
                            "Player unavailable",
                            "Install mpv, IINA, or VLC.",
                        );
                    }
                    Some(kind) => {
                        let player_name = match kind {
                            crate::tui::state::PlayerKind::Mpv => "MPV",
                            crate::tui::state::PlayerKind::Iina => "IINA",
                            crate::tui::state::PlayerKind::Vlc => "VLC",
                            crate::tui::state::PlayerKind::AndroidIntent => "Android Player",
                            crate::tui::state::PlayerKind::CopyUrl => "Copy Stream URL",
                        };
                        self.state.notify(
                            NotificationKind::Info,
                            "Opening player",
                            format!("Launching {player_name}."),
                        );

                        self.action_sender
                            .send(Action::LaunchPlayer(kind, link, subtitle_url))
                            .ok();
                    }
                }
            }

            Action::ShowPlaybackPicker(source) => {
                self.state.is_resolving_playback = false;
                if self.state.available_players.is_empty() {
                    self.state.set_status(
                        "No media player found. Install mpv, IINA, VLC, or use Android Player.",
                        150,
                    );
                    return None;
                }
                self.state.show_help = false;
                self.state.tv_config_popup = false;
                self.state.player_picker_popup = true;
                self.state.player_picker_playback = Some(source);
                self.state.player_picker_link = None;
                self.state.player_picker_subtitle = None;
                self.state.player_picker_state.select(Some(0));
                self.state.subtitle_popup = false;
            }
            Action::ShowPlayerPicker(link, subtitle) => {
                self.state.is_resolving_playback = false;
                if self.state.available_players.is_empty() {
                    self.state.notify(
                        NotificationKind::Error,
                        "Player unavailable",
                        "Install mpv, IINA, VLC, or use Android Player.",
                    );
                    return None;
                }
                self.state.show_help = false;
                self.state.tv_config_popup = false;
                self.state.player_picker_popup = true;
                self.state.player_picker_playback = None;
                self.state.player_picker_link = Some(link);
                self.state.player_picker_subtitle = subtitle;
                self.state.player_picker_state.select(Some(0));
                self.state.subtitle_popup = false;
            }
            Action::LaunchPlayer(kind, link, sub) => {
                self.state.is_resolving_playback = false;
                self.state.player_picker_popup = false;
                self.state.last_playback_launch = std::time::Instant::now();
                self.launch_player(kind, link, sub, Vec::new());
            }
            Action::LaunchPlayback(kind, source) => {
                self.state.is_resolving_playback = false;
                self.state.player_picker_popup = false;
                self.state.last_playback_launch = std::time::Instant::now();
                if !crate::tui::player::supports_headers(kind, &source.headers) {
                    self.state.set_status(
                        format!(
                            "This source needs headers {} cannot provide; use mpv or IINA.",
                            kind.label()
                        ),
                        180,
                    );
                    return None;
                }
                self.launch_player(kind, source.url, source.subtitle, source.headers);
            }
            Action::PlayNextEpisode {
                subject_id,
                season,
                episode,
                resource_index,
            } => {
                // Only chase the user if they're still looking at this
                // series; if they navigated elsewhere while it played, don't
                // yank them back.
                if self.state.active_screen != Screen::Details
                    || self.state.active_subject_id.as_deref() != Some(subject_id.as_str())
                {
                    return None;
                }
                let season_idx =
                    self.state.available_seasons.iter().position(|s| {
                        s.get("se").and_then(|v| v.as_i64()) == Some(season as i64)
                    })?;
                let episode_idx = self
                    .state
                    .available_episode_numbers
                    .get(season_idx)
                    .and_then(|eps| eps.iter().position(|&e| e == episode))?;
                self.state.season_list_state.select(Some(season_idx));
                self.state.episode_list_state.select(Some(episode_idx));
                self.state.pending_autoplay_resource_index = Some(resource_index);
                self.state.set_status(
                    format!("Autoplaying next episode: S{season:02}E{episode:02}..."),
                    150,
                );
                self.trigger_episode_fetch();
            }
            Action::UpdateProgress {
                item,
                progress,
                duration,
                completed,
            } => {
                self.state
                    .history
                    .update_progress(item, progress, duration, completed);
            }
            Action::ReconcileHistory => {
                self.state.history.reconcile_pending_playback_states();
            }
            Action::PlayerExited(generation) => {
                // A superseded session (the user switched to a different
                // title) exits after the new one already started; don't let
                // its stale exit clear the flags for the session that's
                // actually playing now.
                if generation == self.state.playback_generation {
                    self.state.is_playing = false;
                    self.state.is_resolving_playback = false;
                }
            }
            Action::PlayerCrashed(generation, code, error_msg) => {
                if generation != self.state.playback_generation {
                    // A replaced session's forced-kill exit can look like a
                    // crash; the user already moved on, so stay quiet.
                    return None;
                }
                self.state.is_playing = false;
                self.state.is_resolving_playback = false;

                if let Some((subject_id, season, episode, resource_index, attempt_gen)) =
                    self.state.last_playback_attempt.clone()
                {
                    let matches_current_context = attempt_gen == generation
                        && self.state.active_screen == Screen::Details
                        && self.state.active_subject_id.as_deref() == Some(subject_id.as_str())
                        && self.state.selected_season == season
                        && self.state.selected_episode == episode;
                    let total_resources = self
                        .state
                        .selected_resources
                        .as_ref()
                        .and_then(|r| r.get("list"))
                        .and_then(|l| l.as_array())
                        .map(Vec::len)
                        .unwrap_or(0);

                    if let Some(next_index) = super::navigation::should_retry_next_resource(
                        self.state.auto_retry_failed_source,
                        resource_index,
                        total_resources,
                        matches_current_context,
                    ) {
                        self.state.last_playback_attempt = None;
                        self.state.resource_list_state.select(Some(next_index));
                        self.state.set_status(
                            format!(
                                "Source {}/{} failed to start — trying source {}/{}...",
                                resource_index + 1,
                                total_resources,
                                next_index + 1,
                                total_resources
                            ),
                            200,
                        );
                        self.state.notify(
                            NotificationKind::Warning,
                            "Source failed",
                            format!(
                                "Trying the next source ({}/{}).",
                                next_index + 1,
                                total_resources
                            ),
                        );
                        self.action_sender.send(Action::PlayStream(false)).ok();
                        return None;
                    }
                }

                let code_str = code
                    .map(|c| c.to_string())
                    .unwrap_or_else(|| "unknown".into());
                log::error!("player crashed (code {code_str}): {error_msg}");

                let display_err = if error_msg.is_empty() {
                    "No error output provided by player.".to_string()
                } else {
                    error_msg.lines().last().unwrap_or(&error_msg).to_string()
                };

                self.state.set_status(
                    format!("Player crashed (code {code_str}): {display_err}"),
                    300,
                );

                self.state.notify(
                    NotificationKind::Error,
                    "Player Error",
                    format!("Crash code: {code_str}\n{display_err}"),
                );
            }
            _ => return None,
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_should_autoplay_on_clean_completed_exit() {
        assert!(should_autoplay(true, false, true));
    }

    #[test]
    fn test_should_autoplay_false_when_not_completed() {
        assert!(!should_autoplay(false, false, true));
    }

    #[test]
    fn test_should_autoplay_false_when_replaced() {
        assert!(!should_autoplay(true, true, true));
    }

    #[test]
    fn test_should_autoplay_false_on_unclean_exit_even_if_marked_completed() {
        // The scenario this guards against: VLC dies mid-scrub near the end
        // of a video. The last polled position can read as "complete" even
        // though the player crashed rather than finishing normally.
        assert!(!should_autoplay(true, false, false));
    }

    #[test]
    fn test_should_log_unexpected_exit_on_late_crash() {
        // A crash outside the 3-second startup window (e.g. mid-scrub)
        // used to fall through this branch with no logging at all.
        assert!(should_log_unexpected_exit(false, false, true));
    }

    #[test]
    fn test_should_log_unexpected_exit_false_on_truly_clean_exit() {
        // Clean exit, no stderr output: the user just closed the player
        // normally, nothing to flag.
        assert!(!should_log_unexpected_exit(false, true, true));
    }

    #[test]
    fn test_should_log_unexpected_exit_on_clean_exit_with_stderr() {
        // --play-and-exit can make VLC quit with status 0 even after an
        // unrecoverable input error (e.g. a dropped connection mid-scrub).
        // That printed something to stderr despite the "successful" exit
        // code, which is exactly the case this used to miss entirely.
        assert!(should_log_unexpected_exit(false, true, false));
    }

    #[test]
    fn test_should_log_unexpected_exit_false_when_replaced() {
        // A deliberate kill-to-hand-off can exit non-zero or print
        // shutdown noise to stderr; neither is worth logging.
        assert!(!should_log_unexpected_exit(true, false, true));
        assert!(!should_log_unexpected_exit(true, true, false));
    }

    #[test]
    fn test_display_title_for_player_movie_uses_plain_title() {
        assert_eq!(display_title_for_player("Arrival", 1, 0, 0), "Arrival");
    }

    #[test]
    fn test_display_title_for_player_series_appends_season_episode() {
        assert_eq!(
            display_title_for_player("Severance", 2, 1, 3),
            "Severance - S01E03"
        );
    }
}
