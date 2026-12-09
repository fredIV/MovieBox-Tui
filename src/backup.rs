use serde::{Deserialize, Serialize};
use std::path::Path;

/// A portable snapshot of favorites and watch history, exported/imported via
/// the `/export` and `/import` commands so this data survives outside the
/// app's own config/data directories.
#[derive(Clone, Serialize, Deserialize)]
pub struct Backup {
    pub version: u32,
    pub exported_at: u64,
    pub favorites: crate::favorites::FavoritesManager,
    pub history: crate::history::HistoryManager,
    #[serde(default)]
    pub watchlist: crate::watchlist::WatchlistManager,
}

impl Backup {
    pub fn capture(
        favorites: &crate::favorites::FavoritesManager,
        history: &crate::history::HistoryManager,
        watchlist: &crate::watchlist::WatchlistManager,
    ) -> Self {
        Self {
            version: 1,
            exported_at: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs(),
            favorites: favorites.clone(),
            history: history.clone(),
            watchlist: watchlist.clone(),
        }
    }

    pub fn write_to(&self, path: &Path) -> Result<(), String> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("Cannot create '{}': {e}", parent.display()))?;
        }
        let json = serde_json::to_string_pretty(self)
            .map_err(|e| format!("Failed to serialize backup: {e}"))?;
        crate::cache::atomic_write_file(path, json.as_bytes())
            .map_err(|e| format!("Failed to write '{}': {e}", path.display()))
    }

    pub fn read_from(path: &Path) -> Result<Self, String> {
        let content = std::fs::read_to_string(path)
            .map_err(|e| format!("Cannot read '{}': {e}", path.display()))?;
        serde_json::from_str(&content).map_err(|e| format!("Invalid backup file: {e}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::favorites::{FavoriteItem, FavoritesManager};
    use crate::history::{HistoryManager, WatchHistoryItem};

    fn dummy_favorite(subject_id: &str, title: &str) -> FavoriteItem {
        FavoriteItem {
            provider: "moviebox".to_string(),
            subject_id: subject_id.to_string(),
            title: title.to_string(),
            cover_url: None,
            stype: 1,
            release_year: "2021".to_string(),
            added_at: 1700000000,
        }
    }

    fn dummy_history_item(subject_id: &str, title: &str) -> WatchHistoryItem {
        WatchHistoryItem {
            provider: "moviebox".to_string(),
            subject_id: subject_id.to_string(),
            title: title.to_string(),
            cover_url: None,
            stype: 1,
            release_year: "2021".to_string(),
            season: 0,
            episode: 0,
            timestamp: 1700000000,
            duration_seconds: Some(3600),
            progress_seconds: 1800,
            completed: false,
        }
    }

    #[test]
    fn test_export_import_roundtrip() {
        let temp_dir =
            std::env::temp_dir().join(format!("mb_test_backup_{}_roundtrip", std::process::id()));
        std::fs::create_dir_all(&temp_dir).unwrap();
        let path = temp_dir.join("backup.json");

        let mut favorites = FavoritesManager::default();
        favorites.items.push(dummy_favorite("mb_1", "Dune"));
        let mut history = HistoryManager::default();
        history.recent.push(dummy_history_item("mb_2", "Arrival"));
        let watchlist = crate::watchlist::WatchlistManager::default();

        let backup = Backup::capture(&favorites, &history, &watchlist);
        backup.write_to(&path).unwrap();

        let loaded = Backup::read_from(&path).unwrap();
        assert_eq!(loaded.favorites.items.len(), 1);
        assert_eq!(loaded.history.recent.len(), 1);
        assert_eq!(loaded.favorites.items[0].subject_id, "mb_1");

        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn test_read_old_backup_without_watchlist_field_defaults_empty() {
        // A backup exported before Watchlist existed has no "watchlist" key
        // at all; it must load with an empty watchlist, not fail to parse.
        let old_backup_json = r#"{
            "version": 1,
            "exported_at": 1700000000,
            "favorites": { "items": [] },
            "history": { "recent": [] }
        }"#;
        let loaded: Backup = serde_json::from_str(old_backup_json).unwrap();
        assert!(loaded.watchlist.items.is_empty());
    }

    #[test]
    fn test_read_missing_file_errors() {
        let path = std::env::temp_dir().join("mb_test_backup_does_not_exist.json");
        assert!(Backup::read_from(&path).is_err());
    }

    #[test]
    fn test_read_corrupt_file_errors() {
        let temp_dir =
            std::env::temp_dir().join(format!("mb_test_backup_{}_corrupt", std::process::id()));
        std::fs::create_dir_all(&temp_dir).unwrap();
        let path = temp_dir.join("backup.json");
        std::fs::write(&path, "not valid json").unwrap();

        assert!(Backup::read_from(&path).is_err());

        let _ = std::fs::remove_dir_all(&temp_dir);
    }
}
