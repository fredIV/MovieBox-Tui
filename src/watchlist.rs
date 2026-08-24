use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

/// A "want to watch" queue, distinct from Favorites (a starred list of
/// titles you like) and Continue Watching (derived from playback progress,
/// not something you add to directly).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WatchlistItem {
    pub provider: String,
    pub subject_id: String,
    pub title: String,
    pub cover_url: Option<String>,
    pub stype: i64,
    pub release_year: String,
    pub added_at: u64,
}

impl WatchlistItem {
    pub fn identity(&self) -> crate::models::SubjectIdentity<'_> {
        crate::models::SubjectIdentity {
            provider: &self.provider,
            subject_id: &self.subject_id,
            title: &self.title,
            stype: self.stype,
            release_year: &self.release_year,
        }
    }
}

#[derive(Default, Clone, Serialize, Deserialize)]
pub struct WatchlistManager {
    #[serde(default)]
    pub items: Vec<WatchlistItem>,
}

impl WatchlistManager {
    pub fn new() -> Self {
        match Self::watchlist_file_path() {
            Some(path) => Self::load_from_path(&path),
            None => Self::default(),
        }
    }

    fn watchlist_file_path() -> Option<PathBuf> {
        crate::config::watchlist_path()
    }

    pub fn load_from_path(path: &Path) -> Self {
        if path.exists() {
            if let Ok(content) = fs::read_to_string(path) {
                if let Ok(manager) = serde_json::from_str::<Self>(&content) {
                    return manager;
                }
            }
            let _ = fs::remove_file(path);
        }
        Self::default()
    }

    pub fn save(&self) {
        if let Some(path) = Self::watchlist_file_path() {
            self.save_to_path(&path);
        }
    }

    pub fn save_to_path(&self, path: &Path) {
        if let Ok(content) = serde_json::to_string(self) {
            if let Err(error) = crate::cache::atomic_write_file(path, content.as_bytes()) {
                log::warn!("failed to save watchlist: {error}");
            }
        }
    }

    pub fn is_on_watchlist(&self, identity: &crate::models::SubjectIdentity<'_>) -> bool {
        self.items
            .iter()
            .any(|item| item.identity().matches(identity))
    }

    /// Toggles the given item and returns `true` if it's now on the
    /// watchlist, `false` if it was just removed.
    pub fn toggle(&mut self, item: WatchlistItem) -> bool {
        let now_added = if let Some(pos) = self
            .items
            .iter()
            .position(|existing| existing.identity().matches(&item.identity()))
        {
            self.items.remove(pos);
            false
        } else {
            self.items.push(item);
            true
        };
        self.save();
        now_added
    }

    pub fn remove(&mut self, identity: &crate::models::SubjectIdentity<'_>) {
        self.items.retain(|item| !item.identity().matches(identity));
        self.save();
    }

    pub fn clear(&mut self) {
        self.items.clear();
        self.save();
    }

    /// Merges in watchlist entries from an imported backup, skipping any
    /// already present by identity. Returns the number newly added.
    pub fn import_merge(&mut self, other: &WatchlistManager) -> usize {
        let mut added = 0;
        for item in &other.items {
            if !self.is_on_watchlist(&item.identity()) {
                self.items.push(item.clone());
                added += 1;
            }
        }
        if added > 0 {
            self.save();
        }
        added
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dummy_item(
        provider: &str,
        subject_id: &str,
        title: &str,
        stype: i64,
        release_year: &str,
    ) -> WatchlistItem {
        WatchlistItem {
            provider: provider.to_string(),
            subject_id: subject_id.to_string(),
            title: title.to_string(),
            cover_url: None,
            stype,
            release_year: release_year.to_string(),
            added_at: 1700000000,
        }
    }

    #[test]
    fn test_toggle_idempotency() {
        let mut manager = WatchlistManager::default();
        let item = dummy_item("moviebox", "mb_1", "Dune", 1, "2021");

        assert!(manager.toggle(item.clone()));
        assert_eq!(manager.items.len(), 1);

        assert!(!manager.toggle(item.clone()));
        assert!(manager.items.is_empty());

        assert!(manager.toggle(item));
        assert_eq!(manager.items.len(), 1);
    }

    #[test]
    fn test_is_on_watchlist_identity_dedup() {
        let mut manager = WatchlistManager::default();
        manager
            .items
            .push(dummy_item("moviebox", "mb_1", "Breaking Bad", 2, "2008"));

        let target = crate::models::SubjectIdentity {
            provider: "moviebox",
            subject_id: "mb_1",
            title: "Breaking Bad",
            stype: 2,
            release_year: "2008",
        };
        assert!(manager.is_on_watchlist(&target));
    }

    #[test]
    fn test_unadd_removal() {
        let mut manager = WatchlistManager::default();
        manager
            .items
            .push(dummy_item("moviebox", "mb_1", "Dune", 1, "2021"));
        manager
            .items
            .push(dummy_item("moviebox", "mb_2", "Arrival", 1, "2016"));

        manager.remove(&crate::models::SubjectIdentity {
            provider: "moviebox",
            subject_id: "mb_1",
            title: "Dune",
            stype: 1,
            release_year: "2021",
        });

        assert_eq!(manager.items.len(), 1);
        assert_eq!(manager.items[0].subject_id, "mb_2");
    }

    #[test]
    fn test_persistence_roundtrip() {
        let temp_dir = std::env::temp_dir().join(format!(
            "mb_test_watchlist_{}_roundtrip",
            std::process::id()
        ));
        std::fs::create_dir_all(&temp_dir).unwrap();
        let path = temp_dir.join("watchlist.json");

        let mut manager = WatchlistManager::default();
        manager
            .items
            .push(dummy_item("moviebox", "mb_1", "Dune", 1, "2021"));
        manager.save_to_path(&path);

        let loaded = WatchlistManager::load_from_path(&path);
        assert_eq!(loaded.items.len(), 1);
        assert_eq!(loaded.items[0].subject_id, "mb_1");

        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn test_corrupt_file_recovery() {
        let temp_dir =
            std::env::temp_dir().join(format!("mb_test_watchlist_{}_corrupt", std::process::id()));
        std::fs::create_dir_all(&temp_dir).unwrap();
        let path = temp_dir.join("watchlist.json");
        std::fs::write(&path, "not valid json").unwrap();

        let loaded = WatchlistManager::load_from_path(&path);
        assert!(loaded.items.is_empty());
        assert!(!path.exists());

        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn test_import_merge_skips_existing_and_adds_new() {
        let mut manager = WatchlistManager::default();
        manager
            .items
            .push(dummy_item("moviebox", "mb_1", "Dune", 1, "2021"));

        let mut incoming = WatchlistManager::default();
        incoming
            .items
            .push(dummy_item("moviebox", "mb_1", "Dune", 1, "2021"));
        incoming
            .items
            .push(dummy_item("moviebox", "mb_2", "Arrival", 1, "2016"));

        let added = manager.import_merge(&incoming);
        assert_eq!(added, 1);
        assert_eq!(manager.items.len(), 2);
    }
}
