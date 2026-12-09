use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

/// Result of fetching a favorited series' current episode total, produced by
/// the background new-episode check and reported back to the UI thread.
#[derive(Debug, Clone)]
pub struct EpisodeCheckResult {
    pub provider: String,
    pub subject_id: String,
    pub title: String,
    pub total_episodes: u64,
}

/// Tracks the last-known total episode count per favorited series so we can
/// detect when a new episode has aired. This is derived/regenerable data,
/// not user data: losing it just means the next check re-baselines instead
/// of alerting, so it lives separately from favorites.json/history.json.
#[derive(Default, Clone, Serialize, Deserialize)]
pub struct EpisodeWatchState {
    #[serde(default)]
    known_totals: HashMap<String, u64>,
}

impl EpisodeWatchState {
    pub fn new() -> Self {
        match Self::watch_file_path() {
            Some(path) => Self::load_from_path(&path),
            None => Self::default(),
        }
    }

    fn watch_file_path() -> Option<PathBuf> {
        crate::config::episode_watch_path()
    }

    pub fn load_from_path(path: &Path) -> Self {
        if path.exists() {
            if let Ok(content) = fs::read_to_string(path) {
                if let Ok(state) = serde_json::from_str::<Self>(&content) {
                    return state;
                }
            }
            let _ = fs::remove_file(path);
        }
        Self::default()
    }

    pub fn save(&self) {
        if let Some(path) = Self::watch_file_path() {
            self.save_to_path(&path);
        }
    }

    pub fn save_to_path(&self, path: &Path) {
        if let Ok(content) = serde_json::to_string(self) {
            if let Err(error) = crate::cache::atomic_write_file(path, content.as_bytes()) {
                log::warn!("failed to save episode watch state: {error}");
            }
        }
    }

    fn key(provider: &str, subject_id: &str) -> String {
        format!("{provider}::{subject_id}")
    }

    /// Records the current episode total for a series and returns the
    /// increase since the last check, or `None` if this is the first time
    /// the series has been seen (nothing to compare against yet) or the
    /// total hasn't grown.
    pub fn check_and_update(
        &mut self,
        provider: &str,
        subject_id: &str,
        total_episodes: u64,
    ) -> Option<u64> {
        let key = Self::key(provider, subject_id);
        let previous = self.known_totals.insert(key, total_episodes);
        match previous {
            Some(prev) if total_episodes > prev => Some(total_episodes - prev),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_first_sighting_does_not_alert() {
        let mut state = EpisodeWatchState::default();
        assert_eq!(state.check_and_update("moviebox", "mb_1", 5), None);
    }

    #[test]
    fn test_increase_reports_delta() {
        let mut state = EpisodeWatchState::default();
        state.check_and_update("moviebox", "mb_1", 5);
        assert_eq!(state.check_and_update("moviebox", "mb_1", 7), Some(2));
    }

    #[test]
    fn test_unchanged_total_does_not_alert() {
        let mut state = EpisodeWatchState::default();
        state.check_and_update("moviebox", "mb_1", 5);
        assert_eq!(state.check_and_update("moviebox", "mb_1", 5), None);
    }

    #[test]
    fn test_decrease_does_not_alert() {
        let mut state = EpisodeWatchState::default();
        state.check_and_update("moviebox", "mb_1", 10);
        assert_eq!(state.check_and_update("moviebox", "mb_1", 8), None);
    }

    #[test]
    fn test_persistence_roundtrip() {
        let temp_dir = std::env::temp_dir().join(format!(
            "mb_test_episode_watch_{}_roundtrip",
            std::process::id()
        ));
        std::fs::create_dir_all(&temp_dir).unwrap();
        let path = temp_dir.join("episode_watch.json");

        let mut state = EpisodeWatchState::default();
        state.check_and_update("moviebox", "mb_1", 5);
        state.save_to_path(&path);

        let mut loaded = EpisodeWatchState::load_from_path(&path);
        assert_eq!(loaded.check_and_update("moviebox", "mb_1", 6), Some(1));

        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn test_corrupt_file_recovery() {
        let temp_dir = std::env::temp_dir().join(format!(
            "mb_test_episode_watch_{}_corrupt",
            std::process::id()
        ));
        std::fs::create_dir_all(&temp_dir).unwrap();
        let path = temp_dir.join("episode_watch.json");
        std::fs::write(&path, "not valid json").unwrap();

        let loaded = EpisodeWatchState::load_from_path(&path);
        assert!(loaded.known_totals.is_empty());
        assert!(!path.exists());

        let _ = std::fs::remove_dir_all(&temp_dir);
    }
}
