//! Private-mode data-flow types.
//!
//! Private mode is an explicit property of windows, tabs, history visits and downloads — not a
//! UI flag. Persistent repositories only accept the `Normal*` wrapper types in this module, and
//! those can only be produced from normal-mode data. Private download metadata lives in
//! [`PrivateDownloadRegistry`], which is memory-only and never serialized.

use crate::error::{Result, ZynixError};
use crate::model::{
    DownloadId, DownloadRecord, DownloadSource, DownloadStatus, PrivacyMode, Tab, now_ms,
};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Mutex;

/// A history visit that is allowed into the persistent history table.
///
/// The inner fields are private; the only constructors reject private-mode tabs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NormalHistoryVisit {
    url: String,
    title: String,
    visited_at: i64,
}

impl NormalHistoryVisit {
    /// Build a persistent visit from a normal-mode tab. Private tabs are rejected.
    pub fn from_tab(tab: &Tab, visited_at: i64) -> Result<Self> {
        Self::from_parts(tab.privacy, &tab.url, &tab.title, visited_at)
    }

    /// Build a persistent visit from primitive parts, enforcing the privacy property.
    pub fn from_parts(privacy: PrivacyMode, url: &str, title: &str, visited_at: i64) -> Result<Self> {
        if privacy.is_private() {
            return Err(ZynixError::PrivateDataPersistence("history visit"));
        }
        if !is_recordable_url(url) {
            return Err(ZynixError::InvalidUrl(format!(
                "only http(s) pages are recorded in history (got {url})"
            )));
        }
        Ok(Self {
            url: url.to_string(),
            title: title.chars().take(512).collect(),
            visited_at,
        })
    }

    pub fn url(&self) -> &str {
        &self.url
    }

    pub fn title(&self) -> &str {
        &self.title
    }

    pub fn visited_at(&self) -> i64 {
        self.visited_at
    }
}

/// History recording accepts only http(s) pages; native `zynix://` pages stay out of history.
pub fn is_recordable_url(url: &str) -> bool {
    url::Url::parse(url)
        .map(|u| matches!(u.scheme(), "http" | "https"))
        .unwrap_or(false)
}

/// A download record that is allowed into the persistent downloads table.
///
/// Construct with [`NormalDownloadRecord::new`], which rejects private jobs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NormalDownloadRecord(DownloadRecord);

impl NormalDownloadRecord {
    /// Wrap a record for persistence. `privacy` must be [`PrivacyMode::Normal`].
    pub fn new(privacy: PrivacyMode, record: DownloadRecord) -> Result<Self> {
        if privacy.is_private() {
            return Err(ZynixError::PrivateDataPersistence("download record"));
        }
        Ok(Self(record))
    }

    pub fn record(&self) -> &DownloadRecord {
        &self.0
    }

    pub fn into_record(self) -> DownloadRecord {
        self.0
    }
}

/// In-memory metadata for an active or finished private download. Never serialized.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrivateDownloadJob {
    pub id: DownloadId,
    pub url: String,
    pub file_name: String,
    /// User-chosen destination (always picked through the OS save dialog / SAF picker).
    pub destination: PathBuf,
    pub size: Option<u64>,
    pub downloaded: u64,
    pub status: DownloadStatus,
    pub source: DownloadSource,
    pub created_at: i64,
    pub finished_at: Option<i64>,
    pub error: Option<String>,
}

/// Memory-only registry of private download jobs.
///
/// Jobs are dropped when the private window closes (or the process exits). Nothing in this type
/// touches SQLite, Prism's database, logs or disk; only the user-requested output file may remain.
#[derive(Debug, Default)]
pub struct PrivateDownloadRegistry {
    jobs: Mutex<HashMap<DownloadId, PrivateDownloadJob>>,
}

impl PrivateDownloadRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn insert(&self, mut job: PrivateDownloadJob) {
        if job.created_at == 0 {
            job.created_at = now_ms();
        }
        self.jobs.lock().unwrap().insert(job.id.clone(), job);
    }

    pub fn update<F: FnOnce(&mut PrivateDownloadJob)>(&self, id: &str, f: F) -> bool {
        let mut jobs = self.jobs.lock().unwrap();
        match jobs.get_mut(id) {
            Some(job) => {
                f(job);
                true
            }
            None => false,
        }
    }

    pub fn remove(&self, id: &str) -> Option<PrivateDownloadJob> {
        self.jobs.lock().unwrap().remove(id)
    }

    pub fn get(&self, id: &str) -> Option<PrivateDownloadJob> {
        self.jobs.lock().unwrap().get(id).cloned()
    }

    pub fn list(&self) -> Vec<PrivateDownloadJob> {
        let mut v: Vec<_> = self.jobs.lock().unwrap().values().cloned().collect();
        v.sort_by_key(|j| j.created_at);
        v
    }

    pub fn clear(&self) {
        self.jobs.lock().unwrap().clear();
    }

    pub fn len(&self) -> usize {
        self.jobs.lock().unwrap().len()
    }

    pub fn is_empty(&self) -> bool {
        self.jobs.lock().unwrap().is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Window;

    #[test]
    fn private_tabs_cannot_become_history_visits() {
        let window = Window::with_new_tab(PrivacyMode::Private);
        let tab = window.selected().unwrap();
        let err = NormalHistoryVisit::from_tab(tab, now_ms()).unwrap_err();
        assert!(matches!(err, ZynixError::PrivateDataPersistence("history visit")));
        let err = NormalHistoryVisit::from_parts(PrivacyMode::Private, "https://example.com/", "x", 1)
            .unwrap_err();
        assert!(matches!(err, ZynixError::PrivateDataPersistence(_)));
    }

    #[test]
    fn normal_tabs_can_become_history_visits_only_for_web_pages() {
        let mut window = Window::with_new_tab(PrivacyMode::Normal);
        let newtab = window.selected().unwrap();
        // Native New Tab pages are not recordable.
        assert!(NormalHistoryVisit::from_tab(newtab, now_ms()).is_err());
        window.open_url("https://example.com/page");
        let tab = window.selected().unwrap();
        let visit = NormalHistoryVisit::from_tab(tab, 1234).unwrap();
        assert_eq!(visit.url(), "https://example.com/page");
        assert_eq!(visit.visited_at(), 1234);
    }

    #[test]
    fn private_download_records_are_rejected_for_persistence() {
        let record = DownloadRecord {
            id: "d1".into(),
            url: "https://example.com/file.bin".into(),
            file_name: "file.bin".into(),
            save_dir: "C:/Users/me/Downloads".into(),
            size: Some(10),
            downloaded: 0,
            status: DownloadStatus::Active,
            source: DownloadSource::Direct,
            created_at: 1,
            finished_at: None,
            error: None,
        };
        let err = NormalDownloadRecord::new(PrivacyMode::Private, record.clone()).unwrap_err();
        assert!(matches!(err, ZynixError::PrivateDataPersistence("download record")));
        assert!(NormalDownloadRecord::new(PrivacyMode::Normal, record).is_ok());
    }

    #[test]
    fn private_registry_is_memory_only() {
        let registry = PrivateDownloadRegistry::new();
        registry.insert(PrivateDownloadJob {
            id: "p1".into(),
            url: "https://example.com/secret.zip".into(),
            file_name: "secret.zip".into(),
            destination: PathBuf::from("D:/private/picked/secret.zip"),
            size: None,
            downloaded: 0,
            status: DownloadStatus::Active,
            source: DownloadSource::Direct,
            created_at: 0,
            finished_at: None,
            error: None,
        });
        assert_eq!(registry.len(), 1);
        assert!(registry.update("p1", |j| j.downloaded = 5));
        assert_eq!(registry.get("p1").unwrap().downloaded, 5);
        assert_eq!(registry.list()[0].file_name, "secret.zip");
        let removed = registry.remove("p1").unwrap();
        assert_eq!(removed.destination, PathBuf::from("D:/private/picked/secret.zip"));
        assert!(registry.is_empty());
    }
}
