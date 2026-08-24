use super::App;
use crate::opensubtitles::SubtitleResult;
use crate::tui::{action::Action, overlay::NotificationKind, state::Screen};

/// Stremio/addon-sourced subjects commonly use the IMDB id as their native
/// id (e.g. "tt1160419"); when that's the case, searching OpenSubtitles by
/// id is far more precise than a title text query. Other providers don't
/// expose an IMDB id in this app today, so this just returns `None` for
/// them and the caller falls back to a text search.
fn extract_imdb_id(subject_id: &str) -> Option<&str> {
    let trimmed = subject_id.trim();
    let digits = trimmed.strip_prefix("tt")?;
    (!digits.is_empty() && digits.chars().all(|c| c.is_ascii_digit())).then_some(trimmed)
}

impl App {
    pub(super) async fn handle_subtitle_search(&mut self, action: Action) -> Option<()> {
        match action {
            Action::ShowOpenSubtitlesSearch => {
                self.show_opensubtitles_search();
            }
            Action::OpenSubtitlesSearchReady(request_id, results) => {
                self.apply_opensubtitles_results(request_id, results);
            }
            Action::OpenSubtitlesSearchFailed(request_id, error) => {
                self.fail_opensubtitles_search(request_id, error);
            }
            Action::OpenSubtitlesLinkReady(url) => {
                self.state.manual_subtitle_override = Some(url);
                self.state.notify(
                    NotificationKind::Success,
                    "Subtitle Selected",
                    "Will be used on the next playback launch for this title.",
                );
            }
            Action::OpenSubtitlesLinkFailed(error) => {
                self.state
                    .notify(NotificationKind::Error, "Subtitle Unavailable", error);
            }
            _ => return None,
        }
        None
    }

    fn show_opensubtitles_search(&mut self) {
        if self.state.active_screen != Screen::Details {
            return;
        }
        self.state.active_opensubtitles_request =
            self.state.active_opensubtitles_request.wrapping_add(1);
        let request_id = self.state.active_opensubtitles_request;

        self.state.opensubtitles_popup = true;
        self.state.opensubtitles_results.clear();
        self.state.opensubtitles_list_state.select(None);
        self.state.is_loading_opensubtitles = true;

        let Some(client) = self.service.opensubtitles_client.clone() else {
            self.state.is_loading_opensubtitles = false;
            self.state.opensubtitles_popup = false;
            self.state.notify(
                NotificationKind::Error,
                "OpenSubtitles unavailable",
                "Needs an API key. Set MOVIEBOX_OPENSUBTITLES_API_KEY and restart.",
            );
            return;
        };

        let Some((title, _year)) = self
            .state
            .selected_details
            .as_ref()
            .and_then(super::shelves::details_title_and_year)
        else {
            self.state.is_loading_opensubtitles = false;
            self.state.opensubtitles_popup = false;
            return;
        };

        let is_series = !self.state.available_seasons.is_empty();
        let (season, episode) = if is_series {
            (
                Some(self.state.selected_season),
                Some(self.state.selected_episode),
            )
        } else {
            (None, None)
        };
        let imdb_id = self
            .state
            .active_subject_id
            .as_deref()
            .and_then(extract_imdb_id)
            .map(|s| s.to_string());

        let sender = self.action_sender.clone();
        tokio::spawn(async move {
            let result = client
                .search(imdb_id.as_deref(), &title, season, episode, None)
                .await;
            match result {
                Ok(results) => {
                    sender
                        .send(Action::OpenSubtitlesSearchReady(request_id, results))
                        .ok();
                }
                Err(error) => {
                    sender
                        .send(Action::OpenSubtitlesSearchFailed(request_id, error))
                        .ok();
                }
            }
        });
    }

    fn apply_opensubtitles_results(&mut self, request_id: u64, results: Vec<SubtitleResult>) {
        if request_id != self.state.active_opensubtitles_request {
            return;
        }
        self.state.is_loading_opensubtitles = false;
        if results.is_empty() {
            self.state.opensubtitles_popup = false;
            self.state.notify(
                NotificationKind::Info,
                "OpenSubtitles",
                "No subtitles found for this title.",
            );
            return;
        }
        self.state.opensubtitles_results = results;
        self.state.opensubtitles_list_state.select(Some(0));
    }

    fn fail_opensubtitles_search(&mut self, request_id: u64, error: String) {
        if request_id != self.state.active_opensubtitles_request {
            return;
        }
        self.state.is_loading_opensubtitles = false;
        self.state.opensubtitles_popup = false;
        self.state
            .notify(NotificationKind::Error, "OpenSubtitles", error);
    }

    /// Resolves the chosen result's `file_id` into a temporary playable URL
    /// and stores it as the override for the next launch. Deferred to
    /// selection time (rather than resolving every result up front) since
    /// each resolution counts against the account's daily download quota.
    pub(super) fn resolve_opensubtitles_selection(&mut self, index: usize) {
        let Some(result) = self.state.opensubtitles_results.get(index).cloned() else {
            return;
        };
        let Some(client) = self.service.opensubtitles_client.clone() else {
            return;
        };
        self.state.notify(
            NotificationKind::Info,
            "OpenSubtitles",
            "Resolving download link...",
        );
        let sender = self.action_sender.clone();
        tokio::spawn(async move {
            match client.resolve_download_link(result.file_id).await {
                Ok(url) => {
                    sender.send(Action::OpenSubtitlesLinkReady(url)).ok();
                }
                Err(error) => {
                    sender.send(Action::OpenSubtitlesLinkFailed(error)).ok();
                }
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_extract_imdb_id_recognizes_tt_prefixed_numeric_id() {
        assert_eq!(extract_imdb_id("tt1160419"), Some("tt1160419"));
    }

    #[test]
    fn test_extract_imdb_id_rejects_non_imdb_ids() {
        assert_eq!(extract_imdb_id("mb_12345"), None);
        assert_eq!(extract_imdb_id("tt"), None);
        assert_eq!(extract_imdb_id("ttABCDEF"), None);
    }
}
