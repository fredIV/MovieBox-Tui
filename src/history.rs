use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::fs;
use std::path::PathBuf;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WatchHistoryItem {
    pub provider: String,
    pub subject_id: String,
    pub title: String,
    pub cover_url: Option<String>,
    pub stype: i64,
    pub release_year: String,
    pub season: usize,
    pub episode: usize,
    pub timestamp: u64,
    #[serde(default)]
    pub duration_seconds: Option<u64>,
    #[serde(default)]
    pub progress_seconds: u64,
    #[serde(default)]
    pub completed: bool,
}

impl WatchHistoryItem {
    pub fn identity(&self) -> crate::models::SubjectIdentity<'_> {
        crate::models::SubjectIdentity {
            provider: &self.provider,
            subject_id: &self.subject_id,
            title: &self.title,
            stype: self.stype,
            release_year: &self.release_year,
        }
    }

    pub fn is_in_progress(&self) -> bool {
        if self.completed {
            return false;
        }
        if self.progress_seconds < 30 {
            return false;
        }
        if let Some(dur) = self.duration_seconds {
            if dur > 0 && self.progress_seconds >= (dur as f64 * 0.90) as u64 {
                return false;
            }
        }
        true
    }

    pub fn progress_percentage(&self) -> Option<f32> {
        self.duration_seconds
            .filter(|&d| d > 0)
            .map(|d| ((self.progress_seconds as f32 / d as f32) * 100.0).clamp(0.0, 100.0))
    }

    pub fn progress_bar_parts(&self, width: usize) -> (String, String) {
        let pct = self.progress_percentage().unwrap_or(0.0) / 100.0;
        let filled = if pct > 0.0 {
            ((width as f32 * pct).round() as usize).max(1).min(width)
        } else {
            0
        };
        let empty = width.saturating_sub(filled);
        ("━".repeat(filled), "─".repeat(empty))
    }

    pub fn progress_bar(&self, width: usize) -> String {
        let (filled, empty) = self.progress_bar_parts(width);
        format!("{filled}{empty}")
    }

    pub fn formatted_progress(&self) -> String {
        let pos = crate::tui::text::format_duration(self.progress_seconds);
        if let Some(dur) = self.duration_seconds {
            if dur > 0 {
                return format!("{} / {}", pos, crate::tui::text::format_duration(dur));
            }
        }
        pos
    }

    pub fn formatted_remaining(&self) -> Option<String> {
        let dur = self.duration_seconds?;
        if dur <= self.progress_seconds {
            return None;
        }
        let remaining = dur.saturating_sub(self.progress_seconds);
        if remaining < 60 {
            Some("< 1m left".to_string())
        } else if remaining < 3600 {
            Some(format!("{}m left", remaining / 60))
        } else {
            let h = remaining / 3600;
            let m = (remaining % 3600) / 60;
            if m == 0 {
                Some(format!("{h}h left"))
            } else {
                Some(format!("{h}h {m}m left"))
            }
        }
    }

    pub fn formatted_relative_time(&self) -> String {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        if self.timestamp == 0 || now < self.timestamp {
            return "recently".to_string();
        }
        let delta = now - self.timestamp;
        if delta < 60 {
            "just now".to_string()
        } else if delta < 3600 {
            format!("{}m ago", delta / 60)
        } else if delta < 86400 {
            format!("{}h ago", delta / 3600)
        } else if delta < 172800 {
            "Yesterday".to_string()
        } else if delta < 604800 {
            format!("{}d ago", delta / 86400)
        } else {
            format!("{}w ago", delta / 604800)
        }
    }
}

/// Read-only summary for the Stats screen, computed purely from whatever's
/// currently in `HistoryManager.recent` — which is capped at 100 entries, so
/// this reflects recent activity, not a complete lifetime record.
#[derive(Debug, Clone, PartialEq)]
pub struct WatchStats {
    pub total_watch_seconds: u64,
    pub completed_count: usize,
    pub in_progress_count: usize,
    /// (provider label, count), sorted most-watched first.
    pub provider_counts: Vec<(String, usize)>,
    /// (title, duration_seconds) of the longest completed watch.
    pub longest_watch: Option<(String, u64)>,
}

pub fn compute_watch_stats(items: &[WatchHistoryItem]) -> WatchStats {
    let total_watch_seconds = items.iter().map(|i| i.progress_seconds).sum();
    let completed_count = items.iter().filter(|i| i.completed).count();
    let in_progress_count = items.iter().filter(|i| i.is_in_progress()).count();

    let mut provider_totals: std::collections::HashMap<String, usize> =
        std::collections::HashMap::new();
    for item in items {
        let label = crate::providers::models::ProviderKind::parse(&item.provider)
            .map(|p| p.label().to_string())
            .unwrap_or_else(|| item.provider.clone());
        *provider_totals.entry(label).or_insert(0) += 1;
    }
    let mut provider_counts: Vec<(String, usize)> = provider_totals.into_iter().collect();
    provider_counts.sort_by(|(a_label, a_count), (b_label, b_count)| {
        b_count.cmp(a_count).then_with(|| a_label.cmp(b_label))
    });

    let longest_watch = items
        .iter()
        .filter(|i| i.completed)
        .filter_map(|i| i.duration_seconds.map(|d| (i.title.clone(), d)))
        .max_by_key(|(_, d)| *d);

    WatchStats {
        total_watch_seconds,
        completed_count,
        in_progress_count,
        provider_counts,
        longest_watch,
    }
}

fn csv_escape(value: &str) -> String {
    if value.contains(',') || value.contains('"') || value.contains('\n') {
        format!("\"{}\"", value.replace('"', "\"\""))
    } else {
        value.to_string()
    }
}

/// Renders watch history as CSV for a human-readable archive, distinct from
/// `Backup`'s JSON snapshot (a technical restore format, not meant to be
/// opened or read elsewhere).
pub fn history_to_csv(items: &[WatchHistoryItem]) -> String {
    let mut csv = String::from(
        "Title,Year,Type,Season,Episode,Provider,Completed,Progress Seconds,Duration Seconds,Watched At (Unix)\n",
    );
    for item in items {
        let type_label = if item.stype == 2 { "Series" } else { "Movie" };
        csv.push_str(&format!(
            "{},{},{},{},{},{},{},{},{},{}\n",
            csv_escape(&item.title),
            csv_escape(&item.release_year),
            type_label,
            item.season,
            item.episode,
            csv_escape(&item.provider),
            item.completed,
            item.progress_seconds,
            item.duration_seconds.unwrap_or(0),
            item.timestamp,
        ));
    }
    csv
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PendingPlaybackState {
    pub provider: String,
    pub subject_id: String,
    pub season: usize,
    pub episode: usize,
    pub progress_seconds: u64,
    pub duration_seconds: Option<u64>,
    pub completed: bool,
    pub timestamp: u64,
}

#[derive(Default, Clone, Serialize, Deserialize)]
pub struct HistoryManager {
    #[serde(default)]
    watched: HashSet<String>,
    #[serde(default)]
    pub recent: Vec<WatchHistoryItem>,
}

impl HistoryManager {
    pub fn new() -> Self {
        let mut history = if let Some(path) = Self::history_file_path() {
            if path.exists() {
                if let Ok(content) = fs::read_to_string(&path) {
                    if let Ok(mut hist) = serde_json::from_str::<Self>(&content) {
                        hist.hydrate_watched_index();
                        hist
                    } else {
                        let _ = fs::remove_file(&path);
                        Self::default()
                    }
                } else {
                    Self::default()
                }
            } else {
                Self::default()
            }
        } else {
            Self::default()
        };

        history.reconcile_pending_playback_states();
        history
    }

    fn history_file_path() -> Option<PathBuf> {
        crate::config::history_path()
    }

    pub fn playback_state_dir() -> Option<PathBuf> {
        crate::config::playback_state_dir()
    }

    pub fn save(&self) {
        if let Some(path) = Self::history_file_path() {
            if let Ok(content) = serde_json::to_string(self) {
                if let Err(error) = crate::cache::atomic_write_file(&path, content.as_bytes()) {
                    log::warn!("failed to save watch history: {error}");
                }
            }
        }
    }

    fn key(provider: &str, subject_id: &str, season: usize, episode: usize) -> String {
        let canon_provider = crate::providers::models::ProviderKind::parse(provider)
            .map(|p| p.cache_key())
            .unwrap_or(provider);
        format!("{canon_provider}::{subject_id}::{season}::{episode}")
    }

    pub fn is_same_show(a: &WatchHistoryItem, b: &WatchHistoryItem) -> bool {
        a.identity().matches(&b.identity())
    }

    fn hydrate_watched_index(&mut self) {
        if self.watched.is_empty() {
            self.watched = self
                .recent
                .iter()
                .filter(|item| item.completed)
                .map(|item| Self::key(&item.provider, &item.subject_id, item.season, item.episode))
                .collect();
        } else {
            for item in &mut self.recent {
                let key = Self::key(&item.provider, &item.subject_id, item.season, item.episode);
                if self.watched.contains(&key) {
                    item.completed = true;
                } else if item.completed {
                    self.watched.insert(key);
                }
            }
        }
        self.consolidate_recent();
    }

    fn consolidate_recent(&mut self) {
        let original_len = self.recent.len();
        let mut consolidated: Vec<WatchHistoryItem> = Vec::new();

        let mut sorted = self.recent.clone();
        sorted.sort_by_key(|item| item.timestamp);

        for item in sorted {
            if let Some(existing) = consolidated
                .iter_mut()
                .find(|e| Self::is_same_show(e, &item))
            {
                if item.timestamp >= existing.timestamp {
                    let cover = item
                        .cover_url
                        .clone()
                        .or_else(|| existing.cover_url.clone());
                    *existing = item;
                    existing.cover_url = cover;
                } else if existing.cover_url.is_none() && item.cover_url.is_some() {
                    existing.cover_url = item.cover_url.clone();
                }
            } else {
                consolidated.push(item);
            }
        }

        self.recent = consolidated;
        if self.recent.len() != original_len {
            self.save();
        }
    }

    pub fn get_item(
        &self,
        provider: &str,
        subject_id: &str,
        season: usize,
        episode: usize,
        title: Option<&str>,
    ) -> Option<&WatchHistoryItem> {
        self.recent.iter().find(|i| {
            let same_provider = crate::providers::models::ProviderKind::parse(&i.provider)
                .zip(crate::providers::models::ProviderKind::parse(provider))
                .map_or_else(
                    || i.provider.trim().eq_ignore_ascii_case(provider.trim()),
                    |(p1, p2)| p1 == p2,
                );

            if same_provider && i.subject_id == subject_id {
                if i.stype == 1 {
                    return true;
                }
                if i.season == season && i.episode == episode {
                    return true;
                }
            }

            if let Some(t) = title {
                let clean_i = crate::providers::moviebox::clean_moviebox_title(&i.title);
                let clean_t = crate::providers::moviebox::clean_moviebox_title(t);
                if !clean_i.is_empty() && clean_i.eq_ignore_ascii_case(&clean_t) {
                    if i.stype == 1 {
                        return true;
                    }
                    if i.season == season && i.episode == episode {
                        return true;
                    }
                }
            }

            false
        })
    }

    pub fn mark_watched(&mut self, mut item: WatchHistoryItem) {
        item.completed = true;
        let key = Self::key(&item.provider, &item.subject_id, item.season, item.episode);
        self.watched.insert(key);

        if item.cover_url.is_none() {
            if let Some(existing) = self
                .recent
                .iter()
                .find(|i| Self::is_same_show(i, &item))
                .and_then(|i| i.cover_url.clone())
            {
                item.cover_url = Some(existing);
            }
        }

        self.recent.retain(|i| !Self::is_same_show(i, &item));
        self.recent.push(item);

        if self.recent.len() > 100 {
            let excess = self.recent.len() - 100;
            self.recent.drain(0..excess);
        }
    }

    pub fn update_progress(
        &mut self,
        mut item: WatchHistoryItem,
        progress: u64,
        duration: Option<u64>,
        completed: bool,
    ) {
        item.progress_seconds = progress;
        item.duration_seconds = duration;
        item.completed = completed;
        item.timestamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();

        let key = Self::key(&item.provider, &item.subject_id, item.season, item.episode);
        if completed {
            self.watched.insert(key);
        } else {
            self.watched.remove(&key);
        }

        if let Some(existing) = self.recent.iter().find(|i| Self::is_same_show(i, &item)) {
            if item.cover_url.is_none() {
                item.cover_url = existing.cover_url.clone();
            }
            if existing.season == item.season
                && existing.episode == item.episode
                && existing.progress_seconds >= progress
                && (existing.timestamp >= item.timestamp
                    || item.timestamp.saturating_sub(existing.timestamp) < 60)
            {
                return;
            }
        }

        self.recent.retain(|i| !Self::is_same_show(i, &item));
        self.recent.push(item);

        if self.recent.len() > 100 {
            let excess = self.recent.len() - 100;
            self.recent.drain(0..excess);
        }
        self.save();
    }

    pub fn remove(&mut self, provider: &str, subject_id: &str, season: usize, episode: usize) {
        let key = Self::key(provider, subject_id, season, episode);
        self.watched.remove(&key);
        self.recent.retain(|i| {
            let same_provider = crate::providers::models::ProviderKind::parse(&i.provider)
                .zip(crate::providers::models::ProviderKind::parse(provider))
                .map_or_else(
                    || i.provider.trim().eq_ignore_ascii_case(provider.trim()),
                    |(p1, p2)| p1 == p2,
                );
            !(same_provider
                && i.subject_id == subject_id
                && i.season == season
                && i.episode == episode)
        });
        self.save();
    }

    pub fn clear(&mut self) {
        self.watched.clear();
        self.recent.clear();
        self.save();
    }

    /// Merges in history from an imported backup: existing entries win
    /// unless the incoming entry has a newer timestamp, and previously-seen
    /// series/episodes are unioned in rather than replaced. Returns the
    /// number of series/episodes newly added (not counting merged updates).
    pub fn import_merge(&mut self, other: &HistoryManager) -> usize {
        let mut added = 0;
        for item in &other.recent {
            if let Some(existing) = self.recent.iter_mut().find(|e| Self::is_same_show(e, item)) {
                if item.timestamp > existing.timestamp {
                    *existing = item.clone();
                }
            } else {
                self.recent.push(item.clone());
                added += 1;
            }
        }
        self.watched.extend(other.watched.iter().cloned());

        if self.recent.len() > 100 {
            self.recent.sort_by_key(|i| i.timestamp);
            let excess = self.recent.len() - 100;
            self.recent.drain(0..excess);
        }
        self.save();
        added
    }

    pub fn update_cover_url(&mut self, subject_id: &str, cover_url: &str) {
        let mut modified = false;
        for item in &mut self.recent {
            if item.subject_id == subject_id && item.cover_url.is_none() {
                item.cover_url = Some(cover_url.to_string());
                modified = true;
            }
        }
        if modified {
            self.save();
        }
    }

    pub fn is_watched(
        &self,
        provider: &str,
        subject_id: &str,
        season: usize,
        episode: usize,
    ) -> bool {
        let key = Self::key(provider, subject_id, season, episode);
        if self.watched.contains(&key) {
            return true;
        }
        if let Some(item) = self.get_item(provider, subject_id, season, episode, None) {
            return item.completed;
        }
        false
    }

    /// Every `(season, episode)` of a title marked watched, in order. A movie is `(0, 1)`.
    pub fn watched_episodes(&self, provider: &str, subject_id: &str) -> Vec<(usize, usize)> {
        let canon = crate::providers::models::ProviderKind::parse(provider)
            .map(|p| p.cache_key())
            .unwrap_or(provider);
        let prefix = format!("{canon}::{subject_id}::");
        let mut out: Vec<(usize, usize)> = self
            .watched
            .iter()
            .filter_map(|key| {
                let (season, episode) = key.strip_prefix(&prefix)?.split_once("::")?;
                Some((season.parse().ok()?, episode.parse().ok()?))
            })
            .collect();
        out.sort_unstable();
        out
    }

    pub fn reconcile_pending_playback_states(&mut self) {
        if let Some(dir) = Self::playback_state_dir() {
            if self.reconcile_from_dir(&dir) {
                self.save();
            }
        }
    }

    pub fn reconcile_from_dir(&mut self, dir: &std::path::Path) -> bool {
        let Ok(entries) = fs::read_dir(dir) else {
            return false;
        };

        let mut pending_files = Vec::new();
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) == Some("json") {
                if let Ok(content) = fs::read_to_string(&path) {
                    if let Ok(state) = serde_json::from_str::<PendingPlaybackState>(&content) {
                        pending_files.push((path, state));
                    }
                }
            }
        }

        pending_files.sort_by_key(|(_, s)| s.timestamp);

        let mut modified = false;
        for (path, state) in pending_files {
            let key = Self::key(
                &state.provider,
                &state.subject_id,
                state.season,
                state.episode,
            );

            if state.completed {
                if self.watched.insert(key.clone()) {
                    modified = true;
                }
            }

            if let Some(existing) = self.recent.iter_mut().find(|i| {
                let same_provider = crate::providers::models::ProviderKind::parse(&i.provider)
                    .zip(crate::providers::models::ProviderKind::parse(
                        &state.provider,
                    ))
                    .map_or_else(
                        || {
                            i.provider
                                .trim()
                                .eq_ignore_ascii_case(state.provider.trim())
                        },
                        |(p1, p2)| p1 == p2,
                    );
                if !same_provider {
                    return false;
                }
                if i.subject_id == state.subject_id {
                    if i.stype == 1 {
                        return true;
                    }
                    return i.season == state.season && i.episode == state.episode;
                }
                false
            }) {
                existing.progress_seconds = state.progress_seconds;
                existing.duration_seconds = state.duration_seconds;
                existing.completed = state.completed;
                existing.timestamp = state.timestamp;
                if !existing.completed {
                    self.watched.remove(&key);
                }
                modified = true;
            } else if let Some(existing_series) = self.recent.iter_mut().find(|i| {
                let same_provider = crate::providers::models::ProviderKind::parse(&i.provider)
                    .zip(crate::providers::models::ProviderKind::parse(
                        &state.provider,
                    ))
                    .map_or_else(
                        || {
                            i.provider
                                .trim()
                                .eq_ignore_ascii_case(state.provider.trim())
                        },
                        |(p1, p2)| p1 == p2,
                    );
                same_provider && i.stype == 2 && i.subject_id == state.subject_id
            }) {
                if (state.season, state.episode)
                    >= (existing_series.season, existing_series.episode)
                    && state.timestamp >= existing_series.timestamp
                {
                    existing_series.season = state.season;
                    existing_series.episode = state.episode;
                    existing_series.progress_seconds = state.progress_seconds;
                    existing_series.duration_seconds = state.duration_seconds;
                    existing_series.completed = state.completed;
                    existing_series.timestamp = state.timestamp;
                    if !existing_series.completed {
                        self.watched.remove(&key);
                    }
                    modified = true;
                }
            }
            let _ = fs::remove_file(&path);
        }

        modified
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
        season: usize,
        episode: usize,
    ) -> WatchHistoryItem {
        WatchHistoryItem {
            provider: provider.to_string(),
            subject_id: subject_id.to_string(),
            title: title.to_string(),
            cover_url: None,
            stype,
            release_year: release_year.to_string(),
            season,
            episode,
            timestamp: 1000,
            duration_seconds: Some(3600),
            progress_seconds: 1800,
            completed: false,
        }
    }

    #[test]
    fn watched_episodes_lists_one_titles_marks_in_order() {
        let mut h = HistoryManager::default();
        h.mark_watched(dummy_item("moviebox", "mb_1", "Show", 2, "2020", 2, 1));
        h.mark_watched(dummy_item("moviebox", "mb_1", "Show", 2, "2020", 1, 3));
        h.mark_watched(dummy_item("moviebox", "mb_1", "Show", 2, "2020", 1, 1));
        h.mark_watched(dummy_item("moviebox", "mb_2", "Other", 2, "2021", 1, 1));
        assert_eq!(
            h.watched_episodes("moviebox", "mb_1"),
            vec![(1, 1), (1, 3), (2, 1)]
        );
        assert_eq!(h.watched_episodes("MovieBox", "mb_2"), vec![(1, 1)]);
        assert!(h.watched_episodes("moviebox", "mb_3").is_empty());
        // Another provider's identical id is a different title.
        assert!(h.watched_episodes("fourkhdhub", "mb_1").is_empty());
    }

    #[test]
    fn test_is_same_show_canonical_identity() {
        let ep1 = dummy_item("moviebox", "mb_100", "Breaking Bad", 2, "2008", 1, 1);
        let ep2 = dummy_item("moviebox", "mb_100", "Breaking Bad", 2, "2008", 1, 2);
        assert!(HistoryManager::is_same_show(&ep1, &ep2));
    }

    #[test]
    fn test_is_same_show_movie_vs_series_differentiation() {
        let movie = dummy_item("moviebox", "mb_1", "Home", 1, "2015", 0, 0);
        let series = dummy_item("moviebox", "mb_2", "Home", 2, "2020", 1, 1);
        assert!(!HistoryManager::is_same_show(&movie, &series));
    }

    #[test]
    fn test_is_same_show_remakes_with_different_years() {
        let classic = dummy_item("moviebox", "mb_old", "Halloween", 1, "1978", 0, 0);
        let remake = dummy_item("moviebox", "mb_new", "Halloween", 1, "2018", 0, 0);
        assert!(!HistoryManager::is_same_show(&classic, &remake));
    }

    #[test]
    fn test_is_same_show_different_providers() {
        let mb = dummy_item("moviebox", "mb_1", "Dune", 1, "2021", 0, 0);
        let addon = dummy_item("addons", "tt1160419", "Dune", 1, "2021", 0, 0);
        assert!(!HistoryManager::is_same_show(&mb, &addon));
    }

    #[test]
    fn test_is_same_show_fallback_when_id_empty() {
        let a = dummy_item("moviebox", "", "Inception", 1, "2010", 0, 0);
        let b = dummy_item("moviebox", "", "Inception", 1, "2010", 0, 0);
        assert!(HistoryManager::is_same_show(&a, &b));

        let c = dummy_item("moviebox", "", "Inception", 1, "2020", 0, 0);
        assert!(!HistoryManager::is_same_show(&a, &c));
    }

    #[test]
    fn test_import_merge_adds_new_and_keeps_newer_timestamp() {
        let mut manager = HistoryManager {
            recent: vec![dummy_item("moviebox", "mb_series", "Show", 2, "2024", 1, 1)],
            watched: HashSet::new(),
        };

        let mut newer_episode = dummy_item("moviebox", "mb_series", "Show", 2, "2024", 1, 2);
        newer_episode.timestamp = 5000;
        let mut incoming = HistoryManager::default();
        incoming.recent.push(newer_episode);
        incoming
            .recent
            .push(dummy_item("moviebox", "mb_other", "Other", 1, "2020", 0, 0));

        let added = manager.import_merge(&incoming);
        assert_eq!(added, 1);
        assert_eq!(manager.recent.len(), 2);
        let show = manager
            .recent
            .iter()
            .find(|i| i.subject_id == "mb_series")
            .unwrap();
        assert_eq!(show.episode, 2);
    }

    #[test]
    fn test_import_merge_does_not_overwrite_newer_local_entry() {
        let mut local_item = dummy_item("moviebox", "mb_series", "Show", 2, "2024", 1, 5);
        local_item.timestamp = 9000;
        let mut manager = HistoryManager {
            recent: vec![local_item],
            watched: HashSet::new(),
        };

        let mut stale_incoming = dummy_item("moviebox", "mb_series", "Show", 2, "2024", 1, 1);
        stale_incoming.timestamp = 1000;
        let mut incoming = HistoryManager::default();
        incoming.recent.push(stale_incoming);

        manager.import_merge(&incoming);
        assert_eq!(manager.recent[0].episode, 5);
    }

    #[test]
    fn test_reconciliation_preserves_completed_episodes_when_recent_advanced() {
        let mut manager = HistoryManager {
            recent: vec![dummy_item("moviebox", "mb_series", "Show", 2, "2024", 1, 2)],
            watched: HashSet::new(),
        };

        let temp_dir = std::env::temp_dir().join(format!("mb_test_hist_{}", std::process::id()));
        std::fs::create_dir_all(&temp_dir).unwrap();

        let state_file = temp_dir.join("moviebox_mb_series_1_1.json");
        let state = PendingPlaybackState {
            provider: "moviebox".to_string(),
            subject_id: "mb_series".to_string(),
            season: 1,
            episode: 1,
            progress_seconds: 3600,
            duration_seconds: Some(3600),
            completed: true,
            timestamp: 2000,
        };
        std::fs::write(&state_file, serde_json::to_string(&state).unwrap()).unwrap();

        let modified = manager.reconcile_from_dir(&temp_dir);
        assert!(modified);
        assert!(manager.is_watched("moviebox", "mb_series", 1, 1));
        assert_eq!(manager.recent.first().unwrap().episode, 2);
        assert!(!state_file.exists());

        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn test_compute_watch_stats_sums_progress_and_counts_by_state() {
        let mut watched = dummy_item("moviebox", "mb_1", "Dune", 1, "2021", 0, 0);
        watched.completed = true;
        watched.progress_seconds = 3600;
        watched.duration_seconds = Some(3600);

        let mut in_progress = dummy_item("moviebox", "mb_2", "Arrival", 1, "2016", 0, 0);
        in_progress.completed = false;
        in_progress.progress_seconds = 1800;
        in_progress.duration_seconds = Some(7200);

        let stats = compute_watch_stats(&[watched, in_progress]);
        assert_eq!(stats.total_watch_seconds, 5400);
        assert_eq!(stats.completed_count, 1);
        assert_eq!(stats.in_progress_count, 1);
    }

    #[test]
    fn test_compute_watch_stats_provider_counts_sorted_desc() {
        let a = dummy_item("moviebox", "mb_1", "A", 1, "2021", 0, 0);
        let b = dummy_item("moviebox", "mb_2", "B", 1, "2021", 0, 0);
        let c = dummy_item("fourkhdhub", "fk_1", "C", 1, "2021", 0, 0);

        let stats = compute_watch_stats(&[a, b, c]);
        assert_eq!(stats.provider_counts[0], ("MovieBox".to_string(), 2));
        assert_eq!(stats.provider_counts[1], ("4KHDHub".to_string(), 1));
    }

    #[test]
    fn test_compute_watch_stats_longest_watch_among_completed_only() {
        let mut short_completed = dummy_item("moviebox", "mb_1", "Short", 1, "2021", 0, 0);
        short_completed.completed = true;
        short_completed.duration_seconds = Some(1800);

        let mut long_in_progress =
            dummy_item("moviebox", "mb_2", "LongUnfinished", 1, "2021", 0, 0);
        long_in_progress.completed = false;
        long_in_progress.duration_seconds = Some(10800);

        let mut long_completed = dummy_item("moviebox", "mb_3", "LongFinished", 1, "2021", 0, 0);
        long_completed.completed = true;
        long_completed.duration_seconds = Some(7200);

        let stats = compute_watch_stats(&[short_completed, long_in_progress, long_completed]);
        assert_eq!(
            stats.longest_watch,
            Some(("LongFinished".to_string(), 7200))
        );
    }

    #[test]
    fn test_history_to_csv_header_and_row() {
        let item = dummy_item("moviebox", "mb_1", "Dune", 1, "2021", 0, 0);
        let csv = history_to_csv(&[item]);
        let mut lines = csv.lines();
        assert_eq!(
            lines.next().unwrap(),
            "Title,Year,Type,Season,Episode,Provider,Completed,Progress Seconds,Duration Seconds,Watched At (Unix)"
        );
        assert_eq!(
            lines.next().unwrap(),
            "Dune,2021,Movie,0,0,moviebox,false,1800,3600,1000"
        );
    }

    #[test]
    fn test_history_to_csv_escapes_commas_and_quotes_in_title() {
        let item = dummy_item(
            "moviebox",
            "mb_1",
            "Dune: Part Two, \"Extended\"",
            1,
            "2021",
            0,
            0,
        );
        let csv = history_to_csv(&[item]);
        assert!(csv.contains("\"Dune: Part Two, \"\"Extended\"\"\""));
    }

    #[test]
    fn test_history_to_csv_series_type_label() {
        let item = dummy_item("moviebox", "mb_1", "Breaking Bad", 2, "2008", 1, 3);
        let csv = history_to_csv(&[item]);
        assert!(csv.lines().nth(1).unwrap().contains(",Series,1,3,"));
    }

    #[test]
    fn test_compute_watch_stats_empty_input() {
        let stats = compute_watch_stats(&[]);
        assert_eq!(stats.total_watch_seconds, 0);
        assert_eq!(stats.completed_count, 0);
        assert_eq!(stats.in_progress_count, 0);
        assert!(stats.provider_counts.is_empty());
        assert!(stats.longest_watch.is_none());
    }
}
