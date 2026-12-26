//! Persisted recent-projects list behind a small [`ProjectStore`] seam.
//!
//! In production the list is serialized as JSON into [`eframe::Storage`]
//! (files natively, `localStorage` on web) under [`RECENTS_STORAGE_KEY`].
//! Tests inject [`MemoryProjectStore`] so persistence, deduplication by name,
//! and the [`MAX_RECENTS`] cap are exercised without touching the filesystem
//! or a browser.

use std::cell::RefCell;
use std::rc::Rc;

use serde::{Deserialize, Serialize};

/// Maximum number of entries kept in the recent-projects list.
pub const MAX_RECENTS: usize = 10;

/// Storage key used inside [`eframe::Storage`].
pub const RECENTS_STORAGE_KEY: &str = "aluda_recent_projects_v1";

/// One entry in the persisted recent-projects list.
///
/// Carries the full model `source` so a recent project can always be reopened
/// on the web (where browsers retain no persistent file handle).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecentProject {
    /// Human-readable project / model name (also the deduplication key).
    pub name: String,
    /// UTC timestamp string recorded when the project was last opened or saved.
    pub last_modified: String,
    /// Full model source text so reopening works without a filesystem handle.
    pub source: String,
    /// Optional primary domain label chosen when the project was created.
    #[serde(default)]
    pub domain: Option<String>,
    /// Optional native filesystem path (always `None` on web).
    #[serde(default)]
    pub path: Option<String>,
}

/// Backing store for the recent-projects list.
pub trait ProjectStore {
    /// Load persisted recent projects, newest first.
    fn load(&self) -> Vec<RecentProject>;
    /// Persist `entries` in order (newest first).
    fn save(&mut self, entries: &[RecentProject]);
}

/// In-memory [`ProjectStore`] for headless UI and unit tests.
///
/// Cloning shares the same backing vector so tests can drop an app instance,
/// construct a fresh one with the cloned store, and verify persistence.
#[derive(Debug, Clone, Default)]
pub struct MemoryProjectStore {
    inner: Rc<RefCell<Vec<RecentProject>>>,
}

impl MemoryProjectStore {
    /// Create an empty in-memory store.
    pub fn new() -> Self {
        Self::default()
    }

    /// Create an in-memory store seeded with `entries`.
    pub fn with_entries(entries: Vec<RecentProject>) -> Self {
        Self {
            inner: Rc::new(RefCell::new(entries)),
        }
    }

    /// Copy of the currently persisted entries.
    pub fn snapshot(&self) -> Vec<RecentProject> {
        self.inner.borrow().clone()
    }
}

impl ProjectStore for MemoryProjectStore {
    fn load(&self) -> Vec<RecentProject> {
        self.inner.borrow().clone()
    }

    fn save(&mut self, entries: &[RecentProject]) {
        *self.inner.borrow_mut() = entries.to_vec();
    }
}

/// Production [`ProjectStore`] synced with [`eframe::Storage`].
///
/// `eframe` hands out `&dyn Storage` at startup and `&mut dyn Storage` on
/// frame/save callbacks rather than an owned handle, so this store caches the
/// loaded list and mirrors writes back through [`read_from_storage`] and
/// [`write_to_storage`].
#[derive(Debug, Default)]
pub struct EframeProjectStore {
    cached: Vec<RecentProject>,
}

impl EframeProjectStore {
    /// Seed the store from `eframe`'s startup storage, if available.
    pub fn from_storage(storage: Option<&dyn eframe::Storage>) -> Self {
        let cached = storage.map(read_from_storage).unwrap_or_default();
        Self { cached }
    }
}

impl ProjectStore for EframeProjectStore {
    fn load(&self) -> Vec<RecentProject> {
        self.cached.clone()
    }

    fn save(&mut self, entries: &[RecentProject]) {
        self.cached = entries.to_vec();
    }
}

/// Read the recent-projects list from an [`eframe::Storage`] backend.
///
/// Corrupt or missing data yields an empty list rather than failing startup.
pub fn read_from_storage(storage: &dyn eframe::Storage) -> Vec<RecentProject> {
    let Some(raw) = storage.get_string(RECENTS_STORAGE_KEY) else {
        return Vec::new();
    };
    serde_json::from_str(&raw).unwrap_or_default()
}

/// Write `entries` as JSON into an [`eframe::Storage`] backend.
pub fn write_to_storage(entries: &[RecentProject], storage: &mut dyn eframe::Storage) {
    if let Ok(json) = serde_json::to_string(entries) {
        storage.set_string(RECENTS_STORAGE_KEY, json);
    }
}

/// In-memory view over a [`ProjectStore`] that enforces deduplication by name
/// and the [`MAX_RECENTS`] cap on every update.
pub struct RecentList {
    store: Box<dyn ProjectStore>,
    entries: Vec<RecentProject>,
    eframe_dirty: bool,
}

impl RecentList {
    /// Construct a recent list backed by `store`, normalizing any loaded data.
    pub fn new(store: Box<dyn ProjectStore>) -> Self {
        let entries = normalize_entries(store.load());
        Self {
            store,
            entries,
            eframe_dirty: false,
        }
    }

    /// Construct a recent list seeded from `eframe`'s storage.
    pub fn from_eframe_storage(storage: Option<&dyn eframe::Storage>) -> Self {
        Self::new(Box::new(EframeProjectStore::from_storage(storage)))
    }

    /// Current recent entries, newest first.
    pub fn entries(&self) -> &[RecentProject] {
        &self.entries
    }

    /// Record `entry` at the front of the list, deduplicating by `name` and
    /// enforcing the [`MAX_RECENTS`] cap, then persist immediately.
    pub fn record(&mut self, entry: RecentProject) {
        self.entries.retain(|e| e.name != entry.name);
        self.entries.insert(0, entry);
        self.entries.truncate(MAX_RECENTS);
        self.store.save(&self.entries);
        self.eframe_dirty = true;
    }

    /// Flush pending changes into `eframe`'s storage when modified.
    pub fn flush_eframe(&mut self, storage: &mut dyn eframe::Storage) {
        if self.eframe_dirty {
            write_to_storage(&self.entries, storage);
            self.eframe_dirty = false;
        }
    }

    /// Unconditionally write the list into `eframe`'s storage (for `App::save`).
    pub fn save_eframe(&self, storage: &mut dyn eframe::Storage) {
        write_to_storage(&self.entries, storage);
    }
}

/// Deduplicate by `name` (keeping the first occurrence) and cap at
/// [`MAX_RECENTS`].
fn normalize_entries(raw: Vec<RecentProject>) -> Vec<RecentProject> {
    let mut out: Vec<RecentProject> = Vec::with_capacity(raw.len().min(MAX_RECENTS));
    for entry in raw {
        if out.len() >= MAX_RECENTS {
            break;
        }
        if !out.iter().any(|existing| existing.name == entry.name) {
            out.push(entry);
        }
    }
    out
}

/// Current wall-clock timestamp formatted as `"YYYY-MM-DD HH:MM UTC"`.
pub fn current_timestamp() -> String {
    format_unix_utc(unix_epoch_secs())
}

#[cfg(not(target_arch = "wasm32"))]
fn unix_epoch_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

#[cfg(target_arch = "wasm32")]
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn unix_epoch_secs() -> u64 {
    let ms = js_sys::Date::now();
    if ms.is_finite() && ms >= 0.0 {
        (ms / 1000.0) as u64
    } else {
        0
    }
}

/// Format Unix epoch seconds as `"YYYY-MM-DD HH:MM UTC"` (Howard Hinnant's
/// civil-from-days algorithm, avoiding an external date crate).
pub fn format_unix_utc(secs: u64) -> String {
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let hour = rem / 3_600;
    let minute = (rem % 3_600) / 60;

    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let mut year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    if month <= 2 {
        year += 1;
    }
    format!("{year:04}-{month:02}-{day:02} {hour:02}:{minute:02} UTC")
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

    use std::collections::HashMap;

    use super::*;

    fn sample(name: &str, source: &str) -> RecentProject {
        RecentProject {
            name: name.to_owned(),
            last_modified: "2026-12-14 12:00 UTC".to_owned(),
            source: source.to_owned(),
            domain: None,
            path: None,
        }
    }

    #[test]
    fn recent_list_deduplicates_and_caps_at_max() {
        let store = MemoryProjectStore::new();
        let mut list = RecentList::new(Box::new(store.clone()));

        for i in 0..14 {
            list.record(sample(&format!("model_{i}"), &format!("src_{i}")));
        }
        assert_eq!(list.entries().len(), MAX_RECENTS);
        assert_eq!(list.entries()[0].name, "model_13");
        assert_eq!(list.entries()[MAX_RECENTS - 1].name, "model_4");

        // Re-recording an existing entry moves it to the top with new source.
        list.record(sample("model_5", "updated_src"));
        assert_eq!(list.entries().len(), MAX_RECENTS);
        assert_eq!(list.entries()[0].name, "model_5");
        assert_eq!(list.entries()[0].source, "updated_src");

        // A fresh RecentList over the same backing store sees the persisted entries.
        let reloaded = RecentList::new(Box::new(store));
        assert_eq!(reloaded.entries(), list.entries());
    }

    #[derive(Default)]
    struct FakeEframeStorage {
        map: HashMap<String, String>,
    }

    impl eframe::Storage for FakeEframeStorage {
        fn get_string(&self, key: &str) -> Option<String> {
            self.map.get(key).cloned()
        }

        fn set_string(&mut self, key: &str, value: String) {
            self.map.insert(key.to_owned(), value);
        }

        fn remove_string(&mut self, key: &str) {
            self.map.remove(key);
        }

        fn flush(&mut self) {}
    }

    #[test]
    fn eframe_storage_round_trips_recents() {
        let mut storage = FakeEframeStorage::default();
        let mut list = RecentList::from_eframe_storage(Some(&storage));
        list.record(sample("robot", "schema_version = 1\nname = \"robot\"\n"));
        list.flush_eframe(&mut storage);

        let reloaded = RecentList::from_eframe_storage(Some(&storage));
        assert_eq!(reloaded.entries().len(), 1);
        assert_eq!(reloaded.entries()[0].name, "robot");
    }

    #[test]
    fn format_unix_utc_matches_known_dates() {
        assert_eq!(format_unix_utc(0), "1970-01-01 00:00 UTC");
        // 2024-02-29 14:30:00 UTC (leap day)
        assert_eq!(format_unix_utc(1_709_217_000), "2024-02-29 14:30 UTC");
    }
}
