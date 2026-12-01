use super::App;
use crate::tui::{overlay::NotificationKind, state::InputMode};
use std::path::PathBuf;

fn expand_tilde(raw: &str) -> PathBuf {
    if let Some(stripped) = raw.strip_prefix("~/").or_else(|| raw.strip_prefix("~\\")) {
        if let Some(home) = dirs::home_dir() {
            return home.join(stripped);
        }
    } else if raw == "~" {
        return dirs::home_dir().unwrap_or_else(|| PathBuf::from(raw));
    }
    PathBuf::from(raw)
}

fn default_backup_filename() -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    format!("moviebox-backup-{now}.json")
}

fn default_history_csv_filename() -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    format!("moviebox-history-{now}.csv")
}

impl App {
    pub(super) fn handle_export(&mut self, raw_arg: &str) {
        self.state.search_query.clear();
        self.state.input_mode = InputMode::Normal;

        let clean_arg = raw_arg.trim_matches(|c| c == '\'' || c == '"').trim();
        let target = if clean_arg.is_empty() {
            self.resolve_download_base_dir()
                .join(default_backup_filename())
        } else {
            let expanded = expand_tilde(clean_arg);
            if expanded.is_dir() || clean_arg.ends_with(['/', '\\']) {
                expanded.join(default_backup_filename())
            } else {
                expanded
            }
        };

        let backup = crate::backup::Backup::capture(
            &self.state.favorites,
            &self.state.history,
            &self.state.watchlist,
        );
        match backup.write_to(&target) {
            Ok(()) => {
                self.state.notify(
                    NotificationKind::Success,
                    "Backup Exported",
                    format!(
                        "Saved {} favorites, {} watchlist entries, and {} history entries to:\n{}",
                        self.state.favorites.items.len(),
                        self.state.watchlist.items.len(),
                        self.state.history.recent.len(),
                        crate::logging::sanitize_path(&target)
                    ),
                );
            }
            Err(err) => {
                self.state
                    .notify(NotificationKind::Error, "Export Failed", err);
            }
        }
    }

    pub(super) fn handle_export_history(&mut self, raw_arg: &str) {
        self.state.search_query.clear();
        self.state.input_mode = InputMode::Normal;

        let clean_arg = raw_arg.trim_matches(|c| c == '\'' || c == '"').trim();
        let target = if clean_arg.is_empty() {
            self.resolve_download_base_dir()
                .join(default_history_csv_filename())
        } else {
            let expanded = expand_tilde(clean_arg);
            if expanded.is_dir() || clean_arg.ends_with(['/', '\\']) {
                expanded.join(default_history_csv_filename())
            } else {
                expanded
            }
        };

        let csv = crate::history::history_to_csv(&self.state.history.recent);
        let write_result = target
            .parent()
            .map(std::fs::create_dir_all)
            .unwrap_or(Ok(()))
            .and_then(|()| std::fs::write(&target, csv));

        match write_result {
            Ok(()) => {
                self.state.notify(
                    NotificationKind::Success,
                    "History Exported",
                    format!(
                        "Saved {} entries to:\n{}",
                        self.state.history.recent.len(),
                        crate::logging::sanitize_path(&target)
                    ),
                );
            }
            Err(err) => {
                self.state.notify(
                    NotificationKind::Error,
                    "Export Failed",
                    format!("Cannot write '{}': {err}", target.display()),
                );
            }
        }
    }

    pub(super) fn handle_import(&mut self, raw_arg: &str) {
        self.state.search_query.clear();
        self.state.input_mode = InputMode::Normal;

        let clean_arg = raw_arg.trim_matches(|c| c == '\'' || c == '"').trim();
        if clean_arg.is_empty() {
            self.state.notify(
                NotificationKind::Info,
                "Import Backup",
                "Usage: /import <path/to/backup.json>",
            );
            return;
        }

        let path = expand_tilde(clean_arg);
        if path.is_dir() {
            self.state.notify(
                NotificationKind::Error,
                "Import Failed",
                "Please specify the backup file itself, not a folder.",
            );
            return;
        }

        match crate::backup::Backup::read_from(&path) {
            Ok(backup) => {
                let added_favorites = self.state.favorites.import_merge(&backup.favorites);
                let added_watchlist = self.state.watchlist.import_merge(&backup.watchlist);
                let added_history = self.state.history.import_merge(&backup.history);
                self.state.notify(
                    NotificationKind::Success,
                    "Backup Imported",
                    format!(
                        "Added {added_favorites} new favorite(s), {added_watchlist} new watchlist entry/entries, and {added_history} new history entry/entries."
                    ),
                );
            }
            Err(err) => {
                self.state
                    .notify(NotificationKind::Error, "Import Failed", err);
            }
        }
    }
}
