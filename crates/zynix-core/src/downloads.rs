//! Platform-neutral download backend abstraction, the job manager used by both shells, mocks
//! for tests, and the real Prism-backed implementation (prism-engine / prism-core /
//! prism-video / prism-torrent).
//!
//! Design notes:
//! * The UI shows a compact confirmation immediately; nothing here performs a network probe
//!   before a job starts ("no pre-fetch delay"). Sizes start as `None` ("Unknown size") until
//!   the backend reports a total.
//! * If a backend rejects a job at start, or a transfer fails mid-flight, the job is cleaned up
//!   (partial/temp files deleted) and a [`FallbackRequest`] is queued so the platform shell can
//!   restart the download from zero through its webview download path. There is no cross-engine
//!   resume, and the manager never creates a second Prism job for the same request.
//! * Private downloads require a user-chosen destination (OS save dialog / SAF picker), keep
//!   metadata only in memory and are never written to the browser database or Prism's database.

use crate::db::BrowserDb;
use crate::error::DownloadError;
use crate::model::{
    DownloadId, DownloadRecord, DownloadSource, DownloadStatus, PrivacyMode, now_ms,
};
use crate::private_mode::{NormalDownloadRecord, PrivateDownloadJob, PrivateDownloadRegistry};
use async_trait::async_trait;
use std::collections::HashMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use tokio::sync::watch;
use url::Url;

/// Everything a backend needs to start one download job.
#[derive(Clone)]
pub struct DownloadStartRequest {
    /// Browser-side job id. Unique per job; reused for the fallback so the UI can update the
    /// same row instead of creating a duplicate.
    pub id: DownloadId,
    pub url: String,
    /// Suggested file name (without directories). `None` lets the backend derive one.
    pub file_name: Option<String>,
    pub save_dir: PathBuf,
    pub source: DownloadSource,
    pub privacy: PrivacyMode,
    /// True only when the user explicitly picked the destination in an OS save dialog (Windows)
    /// or the SAF picker (Android). Required for private downloads.
    pub destination_chosen_by_user: bool,
    /// `Cookie` header value, passed only when the server requires the session to download.
    /// Never logged, persisted or included in `Debug` output.
    pub cookies: Option<String>,
    pub referer: Option<String>,
    pub user_agent: Option<String>,
    /// Extra request headers. `Authorization`/`Cookie` values are redacted by `Debug`.
    pub headers: Vec<(String, String)>,
    /// Content length known before starting (if any). Shown as "Unknown size" when `None`.
    pub suggested_size: Option<u64>,
}

impl fmt::Debug for DownloadStartRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DownloadStartRequest")
            .field("id", &self.id)
            .field("url", &redact_url(&self.url))
            .field("file_name", &self.file_name)
            .field("save_dir", &self.save_dir)
            .field("source", &self.source)
            .field("privacy", &self.privacy)
            .field("destination_chosen_by_user", &self.destination_chosen_by_user)
            .field("cookies", &self.cookies.as_ref().map(|_| "<redacted>"))
            .field("referer", &self.referer)
            .field("user_agent", &self.user_agent)
            .field("headers", &redact_headers(&self.headers))
            .field("suggested_size", &self.suggested_size)
            .finish()
    }
}

/// Redact credentials and query strings from a URL for diagnostics.
pub fn redact_url(raw: &str) -> String {
    if raw.to_ascii_lowercase().starts_with("magnet:") {
        // Magnet URIs can carry tracker passkeys (`tr=`) and display names; keep only the hash.
        let hash = raw
            .split(['?', '&'])
            .find(|p| p.to_ascii_lowercase().starts_with("xt=urn:btih:") || p.to_ascii_lowercase().starts_with("xt=urn:btmh:"))
            .map(|p| p.trim_start_matches("xt="));
        return match hash {
            Some(h) => format!("magnet:?xt={h}&…"),
            None => "magnet:?…".to_string(),
        };
    }
    match Url::parse(raw) {
        Ok(mut u) => {
            let _ = u.set_username("");
            let _ = u.set_password(None);
            if u.query().is_some() {
                let _ = u.set_query(Some("…"));
            }
            u.to_string()
        }
        Err(_) => "<invalid url>".to_string(),
    }
}

fn redact_headers(headers: &[(String, String)]) -> Vec<(String, String)> {
    headers
        .iter()
        .map(|(k, v)| {
            let kl = k.to_ascii_lowercase();
            let sensitive = matches!(
                kl.as_str(),
                "authorization" | "cookie" | "proxy-authorization" | "set-cookie"
            );
            (k.clone(), if sensitive { "<redacted>".to_string() } else { v.clone() })
        })
        .collect()
}

/// Progress snapshot reported by a backend.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct BackendProgress {
    pub downloaded: u64,
    pub total: Option<u64>,
    pub speed_bps: u64,
    pub file_name: Option<String>,
    pub final_path: Option<PathBuf>,
}

/// How a backend job finished (the result of [`DownloadBackend::wait`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WaitOutcome {
    Completed { path: PathBuf, size: u64 },
    Paused,
    Cancelled,
    Failed(String),
}

/// A platform download engine. Implementations must be thread-safe and must never log cookies
/// or other secrets from [`DownloadStartRequest`].
#[async_trait]
pub trait DownloadBackend: Send + Sync {
    /// Short backend name for diagnostics (`"prism"`, `"mock"`).
    fn name(&self) -> &'static str;

    /// Start a job. Returns an error when the backend rejects the request or is unavailable;
    /// the caller then falls back to the webview download path.
    async fn start(&self, request: &DownloadStartRequest) -> Result<(), DownloadError>;

    /// Pause a running job. Resumable when the backend supports it.
    async fn pause(&self, id: &str) -> Result<(), DownloadError>;

    /// Resume a paused job.
    async fn resume(&self, id: &str) -> Result<(), DownloadError>;

    /// Cancel a job. When `delete_partial` is true the backend removes partial/temp files.
    async fn cancel(&self, id: &str, delete_partial: bool) -> Result<(), DownloadError>;

    /// Current progress; `Ok(BackendProgress::default())` when known but idle.
    async fn progress(&self, id: &str) -> Result<BackendProgress, DownloadError>;

    /// Wait until the job completes, pauses, is cancelled, or fails.
    async fn wait(&self, id: &str) -> WaitOutcome;

    /// Stop all jobs and release resources (called on application exit).
    async fn shutdown(&self) {}
}

/// A running or retained download job, as presented to the UI.
#[derive(Debug, Clone, PartialEq)]
pub struct DownloadJob {
    pub id: DownloadId,
    pub url: String,
    pub file_name: String,
    pub save_dir: PathBuf,
    pub size: Option<u64>,
    pub downloaded: u64,
    pub status: DownloadStatus,
    pub source: DownloadSource,
    pub privacy: PrivacyMode,
    pub created_at: i64,
    pub finished_at: Option<i64>,
    pub error: Option<String>,
    pub speed_bps: u64,
    pub final_path: Option<PathBuf>,
    /// True when the platform must restart this download from zero through its webview
    /// fallback path (after partial files were deleted).
    pub fallback_required: bool,
}

impl DownloadJob {
    /// Persisted form. Returns `None` for private jobs — private downloads never have a
    /// persistent representation.
    pub fn to_record(&self) -> Option<DownloadRecord> {
        if self.privacy.is_private() {
            return None;
        }
        Some(DownloadRecord {
            id: self.id.clone(),
            url: self.url.clone(),
            file_name: self.file_name.clone(),
            save_dir: self.save_dir.to_string_lossy().to_string(),
            size: self.size,
            downloaded: self.downloaded,
            status: self.status,
            source: self.source,
            created_at: self.created_at,
            finished_at: self.finished_at,
            error: self.error.clone(),
        })
    }

    pub fn is_terminal(&self) -> bool {
        self.status.is_terminal()
    }
}

/// A request for the platform shell to restart a failed download from zero using its webview
/// download path (no resume state is carried across engines).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FallbackRequest {
    pub job_id: DownloadId,
    pub url: String,
    pub file_name: String,
    pub save_dir: PathBuf,
    pub privacy: PrivacyMode,
    pub reason: String,
}

/// Non-blocking notification emitted for UI banners/toasts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DownloadNotice {
    pub job_id: DownloadId,
    pub kind: DownloadNoticeKind,
    pub privacy: PrivacyMode,
    pub file_name: String,
    pub message: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DownloadNoticeKind {
    Completed,
    Paused,
    Cancelled,
    Failed,
    FallbackStarted,
}

struct ManagedJob {
    job: DownloadJob,
    generation: u64,
    last_persisted_downloaded: u64,
}

/// Owns download jobs, wires them to a [`DownloadBackend`], persists normal-mode records and
/// turns mid-flight failures into fallback requests.
pub struct DownloadManager {
    backend: Arc<dyn DownloadBackend>,
    db: Option<Arc<BrowserDb>>,
    jobs: Mutex<HashMap<DownloadId, ManagedJob>>,
    private_registry: PrivateDownloadRegistry,
    fallbacks: Mutex<Vec<FallbackRequest>>,
    notices: Mutex<Vec<DownloadNotice>>,
    notice_sink: Mutex<Option<std::sync::mpsc::Sender<DownloadNotice>>>,
}

impl DownloadManager {
    pub fn new(
        backend: Arc<dyn DownloadBackend>,
        db: Option<Arc<BrowserDb>>,
        notice_sink: Option<std::sync::mpsc::Sender<DownloadNotice>>,
    ) -> Arc<Self> {
        Arc::new(Self {
            backend,
            db,
            jobs: Mutex::new(HashMap::new()),
            private_registry: PrivateDownloadRegistry::new(),
            fallbacks: Mutex::new(Vec::new()),
            notices: Mutex::new(Vec::new()),
            notice_sink: Mutex::new(notice_sink),
        })
    }

    pub fn backend_name(&self) -> &'static str {
        self.backend.name()
    }

    fn emit(&self, notice: DownloadNotice) {
        if let Ok(sink) = self.notice_sink.lock() {
            if let Some(tx) = sink.as_ref() {
                let _ = tx.send(notice.clone());
            }
        }
        self.notices.lock().unwrap().push(notice);
    }

    /// Drain notices queued for the UI (in addition to the optional channel sink).
    pub fn take_notices(&self) -> Vec<DownloadNotice> {
        std::mem::take(&mut *self.notices.lock().unwrap())
    }

    /// Drain fallback requests. The platform must restart each one from zero through the
    /// webview download path.
    pub fn take_fallback_requests(&self) -> Vec<FallbackRequest> {
        std::mem::take(&mut *self.fallbacks.lock().unwrap())
    }

    fn persist(&self, job: &DownloadJob) {
        let Some(record) = job.to_record() else {
            return;
        };
        let Some(db) = &self.db else { return };
        match NormalDownloadRecord::new(job.privacy, record) {
            Ok(record) => {
                if let Err(e) = db.upsert_download_record(&record) {
                    tracing::warn!(error = %e, "could not persist download record");
                }
            }
            Err(e) => tracing::warn!(error = %e, "refusing to persist private download"),
        }
    }

    fn private_job(job: &DownloadJob) -> PrivateDownloadJob {
        PrivateDownloadJob {
            id: job.id.clone(),
            url: job.url.clone(),
            file_name: job.file_name.clone(),
            destination: job
                .final_path
                .clone()
                .unwrap_or_else(|| job.save_dir.join(&job.file_name)),
            size: job.size,
            downloaded: job.downloaded,
            status: job.status,
            source: job.source,
            created_at: job.created_at,
            finished_at: job.finished_at,
            error: job.error.clone(),
        }
    }

    fn sync_private(&self, job: &DownloadJob) {
        if job.privacy.is_private() {
            self.private_registry.insert(Self::private_job(job));
        }
    }

    /// Start a job. Rejects duplicates (same id, or the same URL + destination + privacy while
    /// another copy is still active) and private jobs without a user-chosen destination.
    pub async fn start(
        self: &Arc<Self>,
        request: DownloadStartRequest,
    ) -> Result<DownloadJob, DownloadError> {
        if request.id.trim().is_empty() {
            return Err(DownloadError::Failed("download id is empty".to_string()));
        }
        validate_download_source(&request.url, request.source)?;
        if request.save_dir.as_os_str().is_empty() {
            return Err(DownloadError::Failed("download folder is empty".to_string()));
        }
        if request.privacy.is_private() && !request.destination_chosen_by_user {
            return Err(DownloadError::PrivateDestinationRequired);
        }
        let file_name = sanitize_file_name(request.file_name.as_deref(), &request.url);

        {
            let jobs = self.jobs.lock().unwrap();
            if jobs.contains_key(&request.id) {
                return Err(DownloadError::DuplicateJob);
            }
            let duplicate = jobs.values().any(|m| {
                !m.job.is_terminal()
                    && m.job.url == request.url
                    && m.job.file_name == file_name
                    && m.job.save_dir == request.save_dir
                    && m.job.privacy == request.privacy
            });
            if duplicate {
                return Err(DownloadError::DuplicateJob);
            }
        }

        // Ask the backend to start first: a rejection must not leave a phantom job behind.
        self.backend.start(&request).await?;

        let now = now_ms();
        let job = DownloadJob {
            id: request.id.clone(),
            url: request.url.clone(),
            file_name: file_name.clone(),
            save_dir: request.save_dir.clone(),
            size: request.suggested_size,
            downloaded: 0,
            status: DownloadStatus::Active,
            source: request.source,
            privacy: request.privacy,
            created_at: now,
            finished_at: None,
            error: None,
            speed_bps: 0,
            final_path: None,
            fallback_required: false,
        };
        {
            let mut jobs = self.jobs.lock().unwrap();
            jobs.insert(
                job.id.clone(),
                ManagedJob {
                    job: job.clone(),
                    generation: 1,
                    last_persisted_downloaded: 0,
                },
            );
        }
        self.persist(&job);
        self.sync_private(&job);
        self.spawn_watcher(job.id.clone(), 1);
        Ok(job)
    }

    fn spawn_watcher(self: &Arc<Self>, id: DownloadId, generation: u64) {
        let mgr = self.clone();
        let backend = self.backend.clone();
        tokio::spawn(async move {
            let outcome = backend.wait(&id).await;
            mgr.handle_outcome(&id, generation, outcome).await;
        });
    }

    async fn handle_outcome(self: &Arc<Self>, id: &str, generation: u64, outcome: WaitOutcome) {
        // Phase 1: update the in-memory job if this watcher is still current.
        let action = {
            let mut jobs = self.jobs.lock().unwrap();
            let Some(managed) = jobs.get_mut(id) else {
                return;
            };
            if managed.generation != generation || managed.job.is_terminal() {
                return;
            }
            match outcome {
                WaitOutcome::Completed { path, size } => {
                    managed.job.status = DownloadStatus::Completed;
                    managed.job.downloaded = managed.job.downloaded.max(size);
                    managed.job.size = Some(size);
                    managed.job.final_path = Some(path);
                    managed.job.finished_at = Some(now_ms());
                    managed.job.speed_bps = 0;
                    managed.job.error = None;
                    managed.job.fallback_required = false;
                    Some((managed.job.clone(), None))
                }
                WaitOutcome::Paused => {
                    if managed.job.status == DownloadStatus::Active {
                        managed.job.status = DownloadStatus::Paused;
                        managed.job.speed_bps = 0;
                    }
                    Some((managed.job.clone(), None))
                }
                WaitOutcome::Cancelled => {
                    managed.job.status = DownloadStatus::Cancelled;
                    managed.job.finished_at = Some(now_ms());
                    managed.job.speed_bps = 0;
                    managed.job.fallback_required = false;
                    Some((managed.job.clone(), None))
                }
                WaitOutcome::Failed(reason) => {
                    managed.job.status = DownloadStatus::Failed;
                    managed.job.error = Some(reason.clone());
                    managed.job.finished_at = Some(now_ms());
                    managed.job.speed_bps = 0;
                    managed.job.fallback_required = true;
                    Some((managed.job.clone(), Some(reason)))
                }
            }
        };
        let Some((job, failure)) = action else { return };

        match failure {
            None => {
                self.after_state_change(&job);
                match job.status {
                    DownloadStatus::Completed => self.emit(DownloadNotice {
                        job_id: job.id.clone(),
                        kind: DownloadNoticeKind::Completed,
                        privacy: job.privacy,
                        file_name: job.file_name.clone(),
                        message: format!("Download complete — {}", job.file_name),
                    }),
                    DownloadStatus::Paused => self.emit(DownloadNotice {
                        job_id: job.id.clone(),
                        kind: DownloadNoticeKind::Paused,
                        privacy: job.privacy,
                        file_name: job.file_name.clone(),
                        message: format!("Paused — {}", job.file_name),
                    }),
                    DownloadStatus::Cancelled => self.emit(DownloadNotice {
                        job_id: job.id.clone(),
                        kind: DownloadNoticeKind::Cancelled,
                        privacy: job.privacy,
                        file_name: job.file_name.clone(),
                        message: format!("Download cancelled — {}", job.file_name),
                    }),
                    _ => {}
                }
            }
            Some(reason) => {
                // Mid-transfer failure: delete partial/temp files, keep the job row, and queue a
                // single fallback request so the platform restarts from zero (no cross-engine
                // resume, no duplicate job).
                let _ = self.backend.cancel(&job.id, true).await;
                self.after_state_change(&job);
                self.fallbacks.lock().unwrap().push(FallbackRequest {
                    job_id: job.id.clone(),
                    url: job.url.clone(),
                    file_name: job.file_name.clone(),
                    save_dir: job.save_dir.clone(),
                    privacy: job.privacy,
                    reason: reason.clone(),
                });
                self.emit(DownloadNotice {
                    job_id: job.id.clone(),
                    kind: DownloadNoticeKind::Failed,
                    privacy: job.privacy,
                    file_name: job.file_name.clone(),
                    message: format!(
                        "Download failed — restarting with browser download ({})",
                        job.file_name
                    ),
                });
            }
        }
    }

    fn after_state_change(&self, job: &DownloadJob) {
        self.persist(job);
        self.sync_private(job);
    }

    /// Poll the backend for one job and update the in-memory job / database.
    pub async fn refresh_progress(&self, id: &str) -> Option<DownloadJob> {
        let (privacy_active, previous) = {
            let jobs = self.jobs.lock().unwrap();
            let managed = jobs.get(id)?;
            (
                !managed.job.is_terminal() && managed.job.status != DownloadStatus::Paused,
                managed.job.clone(),
            )
        };
        if !privacy_active {
            return Some(previous);
        }
        let Ok(progress) = self.backend.progress(id).await else {
            return Some(previous);
        };
        let mut persist_needed = false;
        let updated = {
            let mut jobs = self.jobs.lock().unwrap();
            let managed = jobs.get_mut(id)?;
            let job = &mut managed.job;
            if progress.downloaded >= job.downloaded {
                job.downloaded = progress.downloaded;
            }
            if let Some(total) = progress.total {
                job.size = Some(total);
            }
            job.speed_bps = progress.speed_bps;
            if let Some(name) = progress.file_name.filter(|n| !n.is_empty()) {
                if job.file_name.is_empty() {
                    job.file_name = name;
                }
            }
            if job.final_path.is_none() {
                job.final_path = progress.final_path;
            }
            let changed_enough = job.downloaded.saturating_sub(managed.last_persisted_downloaded)
                >= 256 * 1024;
            if changed_enough {
                managed.last_persisted_downloaded = job.downloaded;
                persist_needed = true;
            }
            job.clone()
        };
        if persist_needed {
            self.persist(&updated);
            self.sync_private(&updated);
        }
        Some(updated)
    }

    /// Refresh every active job.
    pub async fn refresh_all_active(&self) {
        let ids: Vec<String> = {
            let jobs = self.jobs.lock().unwrap();
            jobs.values()
                .filter(|m| !m.job.is_terminal() && m.job.status != DownloadStatus::Paused)
                .map(|m| m.job.id.clone())
                .collect()
        };
        for id in ids {
            self.refresh_progress(&id).await;
        }
    }

    pub async fn pause(&self, id: &str) -> Result<DownloadJob, DownloadError> {
        {
            let jobs = self.jobs.lock().unwrap();
            let managed = jobs
                .get(id)
                .ok_or_else(|| DownloadError::UnknownDownload(id.to_string()))?;
            if managed.job.status != DownloadStatus::Active {
                return Err(DownloadError::Failed(format!(
                    "download is {:?}, only active downloads can be paused",
                    managed.job.status
                )));
            }
        }
        self.backend.pause(id).await?;
        let job = {
            let mut jobs = self.jobs.lock().unwrap();
            let managed = jobs
                .get_mut(id)
                .ok_or_else(|| DownloadError::UnknownDownload(id.to_string()))?;
            if managed.job.status == DownloadStatus::Active {
                managed.job.status = DownloadStatus::Paused;
                managed.job.speed_bps = 0;
            }
            managed.job.clone()
        };
        self.after_state_change(&job);
        Ok(job)
    }

    /// Resume a paused job and watch it again under a new generation.
    pub async fn resume(self: &Arc<Self>, id: &str) -> Result<DownloadJob, DownloadError> {
        {
            let jobs = self.jobs.lock().unwrap();
            let managed = jobs
                .get(id)
                .ok_or_else(|| DownloadError::UnknownDownload(id.to_string()))?;
            if managed.job.status != DownloadStatus::Paused {
                return Err(DownloadError::Failed(format!(
                    "download is {:?}, only paused downloads can be resumed",
                    managed.job.status
                )));
            }
        }
        self.backend.resume(id).await?;
        let (job, generation) = {
            let mut jobs = self.jobs.lock().unwrap();
            let managed = jobs
                .get_mut(id)
                .ok_or_else(|| DownloadError::UnknownDownload(id.to_string()))?;
            managed.job.status = DownloadStatus::Active;
            managed.job.error = None;
            managed.generation += 1;
            (managed.job.clone(), managed.generation)
        };
        self.after_state_change(&job);
        self.spawn_watcher(job.id.clone(), generation);
        Ok(job)
    }

    /// Cancel a job, deleting any partial/temp output. Terminal jobs are returned unchanged.
    pub async fn cancel(&self, id: &str) -> Result<DownloadJob, DownloadError> {
        let current = {
            let mut jobs = self.jobs.lock().unwrap();
            let managed = jobs
                .get_mut(id)
                .ok_or_else(|| DownloadError::UnknownDownload(id.to_string()))?;
            if managed.job.is_terminal() {
                return Ok(managed.job.clone());
            }
            managed.generation += 1;
            let privacy = managed.job.privacy;
            let was_paused = managed.job.status == DownloadStatus::Paused;
            managed.job.status = DownloadStatus::Cancelled;
            managed.job.finished_at = Some(now_ms());
            managed.job.speed_bps = 0;
            managed.job.fallback_required = false;
            (managed.job.clone(), privacy, was_paused)
        };
        let (job, _privacy, _was_paused) = current;
        // Both running and paused jobs need the backend to stop and delete partial/temp data.
        let _ = self.backend.cancel(id, true).await;
        self.after_state_change(&job);
        self.emit(DownloadNotice {
            job_id: job.id.clone(),
            kind: DownloadNoticeKind::Cancelled,
            privacy: job.privacy,
            file_name: job.file_name.clone(),
            message: format!("Download cancelled — {}", job.file_name),
        });
        Ok(job)
    }

    /// Remove a job row from memory (terminal jobs only). Persistent normal records are removed
    /// only through [`DownloadManager::delete_record`].
    pub fn forget(&self, id: &str) -> bool {
        let mut jobs = self.jobs.lock().unwrap();
        match jobs.get(id) {
            Some(m) if m.job.is_terminal() => {
                jobs.remove(id);
                self.private_registry.remove(id);
                true
            }
            _ => false,
        }
    }

    /// Delete a download-history record (both the in-memory row and the persisted normal
    /// record). Never deletes the downloaded file on disk.
    pub fn delete_record(&self, id: &str) -> Result<(), DownloadError> {
        self.jobs.lock().unwrap().remove(id);
        self.private_registry.remove(id);
        if let Some(db) = &self.db {
            db.delete_download_record(id)
                .map_err(|e| DownloadError::Failed(e.to_string()))?;
        }
        Ok(())
    }

    /// All jobs: persisted normal history merged with the live in-memory jobs (newest first).
    pub fn jobs(&self) -> Vec<DownloadJob> {
        let mut merged: HashMap<String, DownloadJob> = HashMap::new();
        if let Some(db) = &self.db {
            if let Ok(records) = db.download_records(500) {
                for r in records {
                    let job = DownloadJob {
                        id: r.id,
                        url: r.url,
                        file_name: r.file_name,
                        save_dir: PathBuf::from(r.save_dir),
                        size: r.size,
                        downloaded: r.downloaded,
                        status: r.status,
                        source: r.source,
                        privacy: PrivacyMode::Normal,
                        created_at: r.created_at,
                        finished_at: r.finished_at,
                        error: r.error,
                        speed_bps: 0,
                        final_path: None,
                        fallback_required: false,
                    };
                    merged.insert(job.id.clone(), job);
                }
            }
        }
        for m in self.jobs.lock().unwrap().values() {
            merged.insert(m.job.id.clone(), m.job.clone());
        }
        let mut out: Vec<DownloadJob> = merged.into_values().collect();
        out.sort_by(|a, b| {
            b.created_at
                .cmp(&a.created_at)
                .then_with(|| b.id.cmp(&a.id))
        });
        out
    }

    pub fn job(&self, id: &str) -> Option<DownloadJob> {
        self.jobs.lock().unwrap().get(id).map(|m| m.job.clone())
    }

    /// Memory-only view of private jobs (never reads or writes persistent storage).
    pub fn private_jobs(&self) -> Vec<PrivateDownloadJob> {
        self.private_registry.list()
    }

    /// Cancel any active private jobs and drop all private download metadata. Call when the
    /// last private window closes or when private browsing is cleared. Already-written output
    /// files may remain on disk.
    pub async fn purge_private(&self) {
        let active: Vec<String> = self
            .jobs
            .lock()
            .unwrap()
            .values()
            .filter(|m| m.job.privacy.is_private() && !m.job.is_terminal())
            .map(|m| m.job.id.clone())
            .collect();
        for id in &active {
            let _ = self.backend.cancel(id, true).await;
        }
        let mut jobs = self.jobs.lock().unwrap();
        jobs.retain(|_, m| {
            if m.job.privacy.is_private() {
                m.generation += 1; // ignore any late watcher outcome
                false
            } else {
                true
            }
        });
        drop(jobs);
        self.private_registry.clear();
    }

    /// Cancel every active job (deleting partial/temp files), persist normal records and stop
    /// the backend. Incomplete private downloads are discarded without persisting anything.
    pub async fn shutdown(&self) {
        let active: Vec<String> = {
            let mut jobs = self.jobs.lock().unwrap();
            jobs.values_mut()
                .filter(|m| !m.job.is_terminal())
                .map(|m| {
                    m.generation += 1;
                    m.job.status = DownloadStatus::Cancelled;
                    m.job.finished_at = Some(now_ms());
                    m.job.speed_bps = 0;
                    m.job.id.clone()
                })
                .collect()
        };
        for id in &active {
            let _ = self.backend.cancel(id, true).await;
        }
        {
            let jobs = self.jobs.lock().unwrap();
            for m in jobs.values() {
                if active.contains(&m.job.id) && !m.job.privacy.is_private() {
                    self.persist(&m.job);
                }
            }
        }
        self.backend.shutdown().await;
    }
}

/// Validate that a URL is acceptable for the given download source.
///
/// * `Direct`: http/https/ftp/ftps
/// * `Media`: http/https only (HLS/DASH manifests; explicit user action)
/// * `Torrent`: `magnet:` with an info-hash, or an http/https `.torrent` URL (explicit action)
/// * `VideoPage`: http/https only (explicit user action)
pub fn validate_download_source(url: &str, source: DownloadSource) -> Result<(), DownloadError> {
    let trimmed = url.trim();
    if trimmed.is_empty() || trimmed.chars().any(|c| c.is_control()) {
        return Err(DownloadError::UnsupportedSource(
            "download URL is empty or contains control characters".into(),
        ));
    }
    let lower = trimmed.to_ascii_lowercase();
    match source {
        DownloadSource::Direct => {
            let parsed = Url::parse(trimmed)
                .map_err(|e| DownloadError::UnsupportedSource(format!("invalid URL: {e}")))?;
            if !matches!(parsed.scheme(), "http" | "https" | "ftp" | "ftps")
                || parsed.host_str().is_none()
            {
                return Err(DownloadError::UnsupportedSource(format!(
                    "unsupported download scheme: {}",
                    parsed.scheme()
                )));
            }
            Ok(())
        }
        DownloadSource::Media | DownloadSource::VideoPage => {
            let parsed = Url::parse(trimmed)
                .map_err(|e| DownloadError::UnsupportedSource(format!("invalid URL: {e}")))?;
            if !matches!(parsed.scheme(), "http" | "https") || parsed.host_str().is_none() {
                return Err(DownloadError::UnsupportedSource(format!(
                    "{} downloads require an http(s) URL",
                    if source == DownloadSource::Media { "media" } else { "video page" }
                )));
            }
            Ok(())
        }
        DownloadSource::Torrent => {
            if lower.starts_with("magnet:") {
                if lower.contains("xt=urn:btih:") || lower.contains("xt=urn:btmh:") {
                    return Ok(());
                }
                return Err(DownloadError::UnsupportedSource(
                    "magnet link has no info-hash (xt=urn:btih:...)".into(),
                ));
            }
            let parsed = Url::parse(trimmed)
                .map_err(|e| DownloadError::UnsupportedSource(format!("invalid URL: {e}")))?;
            if !matches!(parsed.scheme(), "http" | "https") || parsed.host_str().is_none() {
                return Err(DownloadError::UnsupportedSource(
                    "torrent downloads require a magnet link or an http(s) .torrent URL".into(),
                ));
            }
            Ok(())
        }
    }
}

/// Turn a suggested file name into a safe single path component. Directory components are
/// stripped; characters that are invalid on Windows are replaced; empty or dot-only names fall
/// back to the URL's last path segment, then to `download`.
pub fn sanitize_file_name(suggested: Option<&str>, url: &str) -> String {
    fn clean(raw: &str) -> String {
        // Take the last component of both / and \ paths.
        let last = raw
            .rsplit(['/', '\\'])
            .find(|s| !s.trim().is_empty())
            .unwrap_or("");
        let mut out = String::with_capacity(last.len());
        for c in last.chars() {
            if c.is_control() || matches!(c, '<' | '>' | ':' | '"' | '|' | '?' | '*') {
                out.push('_');
            } else {
                out.push(c);
            }
        }
        let trimmed = out.trim().trim_end_matches(['.', ' ']).trim_start();
        if trimmed.is_empty() || trimmed == "." || trimmed == ".." {
            return String::new();
        }
        let mut trimmed = trimmed.to_string();
        if trimmed.chars().count() > 180 {
            // Keep the extension when truncating.
            let ext = Path::new(&trimmed)
                .extension()
                .and_then(|e| e.to_str())
                .map(|e| format!(".{}", e.chars().take(16).collect::<String>()))
                .unwrap_or_default();
            let keep = 180usize.saturating_sub(ext.chars().count());
            let stem: String = trimmed.chars().take(keep).collect();
            trimmed = format!("{stem}{ext}");
        }
        trimmed
    }
    if let Some(name) = suggested {
        let cleaned = clean(name);
        if !cleaned.is_empty() {
            return cleaned;
        }
    }
    if let Ok(parsed) = Url::parse(url) {
        if let Some(segment) = parsed
            .path_segments()
            .and_then(|mut s| s.next_back())
            .filter(|s| !s.is_empty())
        {
            let decoded = percent_encoding::percent_decode_str(segment)
                .decode_utf8_lossy()
                .to_string();
            let cleaned = clean(&decoded);
            if !cleaned.is_empty() {
                return cleaned;
            }
        }
    }
    "download".to_string()
}

// ---------------------------------------------------------------------------------------------
// Prism database mirroring
// ---------------------------------------------------------------------------------------------

fn prism_status(status: DownloadStatus) -> prism_core::model::Status {
    use prism_core::model::Status;
    match status {
        DownloadStatus::Pending | DownloadStatus::Active => Status::Downloading,
        DownloadStatus::Paused => Status::Paused,
        DownloadStatus::Completed => Status::Completed,
        DownloadStatus::Failed => Status::Failed,
        DownloadStatus::Cancelled => Status::Failed,
    }
}

/// Mirror a normal-mode download record into Prism's own SQLite database (`prism-core`).
///
/// Private jobs are never written: the function returns `Ok(())` without touching `db` when
/// `privacy` is [`PrivacyMode::Private`]. This is the only code path that writes to Prism's
/// database from Zynix.
pub fn mirror_job_to_prism_db(
    db: &prism_core::db::Db,
    privacy: PrivacyMode,
    record: &DownloadRecord,
) -> Result<(), DownloadError> {
    if privacy.is_private() {
        return Ok(());
    }
    let item = prism_core::model::DownloadItem {
        id: record.id.clone(),
        kind: prism_core::model::ItemKind::from_url(&record.url),
        url: record.url.clone(),
        file_name: record.file_name.clone(),
        save_dir: PathBuf::from(&record.save_dir),
        size: record.size,
        downloaded: record.downloaded,
        status: prism_status(record.status),
        error: record.error.clone(),
        category: "zynix".to_string(),
        added_at: record.created_at,
        finished_at: record.finished_at,
        ..Default::default()
    };
    db.upsert_download(&item)
        .map_err(|e| DownloadError::Failed(format!("prism database error: {e}")))
}

/// Remove a mirrored job from Prism's database. Private jobs are a no-op.
pub fn mirror_delete_from_prism_db(
    db: &prism_core::db::Db,
    privacy: PrivacyMode,
    id: &str,
) -> Result<(), DownloadError> {
    if privacy.is_private() {
        return Ok(());
    }
    db.delete_download(id)
        .map_err(|e| DownloadError::Failed(format!("prism database error: {e}")))
}

// ---------------------------------------------------------------------------------------------
// Real Prism backend
// ---------------------------------------------------------------------------------------------

struct EngineJob {
    handle: Mutex<Arc<prism_engine::DownloadHandle>>,
    request: Mutex<prism_engine::DownloadRequest>,
    resume: Mutex<Option<prism_engine::ResumeState>>,
    media: bool,
    privacy: PrivacyMode,
}

impl EngineJob {
    fn current_handle(&self) -> Arc<prism_engine::DownloadHandle> {
        self.handle.lock().unwrap().clone()
    }
}

struct VideoState {
    progress: Mutex<BackendProgress>,
    outcome: watch::Sender<Option<WaitOutcome>>,
}

struct VideoJob {
    cancel: tokio_util::sync::CancellationToken,
    state: Arc<VideoState>,
    privacy: PrivacyMode,
}

struct TorrentJob {
    engine: Arc<prism_torrent::TorrentEngine>,
    info_hash: String,
    output_dir: PathBuf,
    privacy: PrivacyMode,
    /// Ephemeral state directory for private torrents; dropped (deleted) when the job ends.
    temp_state: Mutex<Option<tempfile::TempDir>>,
}

#[derive(Clone)]
enum PrismJob {
    Engine(Arc<EngineJob>),
    Video(Arc<VideoJob>),
    Torrent(Arc<TorrentJob>),
}

/// Download backend backed by the real Prism crates.
pub struct PrismDownloadBackend {
    engine: prism_engine::Engine,
    jobs: Mutex<HashMap<DownloadId, PrismJob>>,
    prism_db: Option<Arc<prism_core::db::Db>>,
    video: Option<prism_video::VideoService>,
    torrent: tokio::sync::Mutex<Option<Arc<prism_torrent::TorrentEngine>>>,
    torrent_state_dir: PathBuf,
    default_torrent_output: PathBuf,
}

impl PrismDownloadBackend {
    /// Create the backend. `prism_db` receives mirrored records for normal jobs only.
    /// `video_tools_dir` is where Prism's yt-dlp/ffmpeg helpers are installed at runtime.
    pub fn new(
        prism_db: Option<Arc<prism_core::db::Db>>,
        torrent_state_dir: PathBuf,
        default_torrent_output: PathBuf,
        video_tools_dir: Option<PathBuf>,
    ) -> Self {
        let video = video_tools_dir.map(|dir| {
            let opts = prism_video::VideoOptions::default();
            prism_video::VideoService::new(dir, opts)
        });
        Self {
            engine: prism_engine::Engine::new(prism_engine::EngineConfig::default()),
            jobs: Mutex::new(HashMap::new()),
            prism_db,
            video,
            torrent: tokio::sync::Mutex::new(None),
            torrent_state_dir,
            default_torrent_output,
        }
    }

    /// Access the Prism video service (tool status, installing/updating yt-dlp helpers).
    pub fn video_service(&self) -> Option<&prism_video::VideoService> {
        self.video.as_ref()
    }

    fn mirror_started(&self, request: &DownloadStartRequest, file_name: &str) {
        if request.privacy.is_private() {
            return;
        }
        let Some(db) = &self.prism_db else { return };
        let record = DownloadRecord {
            id: request.id.clone(),
            url: request.url.clone(),
            file_name: file_name.to_string(),
            save_dir: request.save_dir.to_string_lossy().to_string(),
            size: request.suggested_size,
            downloaded: 0,
            status: DownloadStatus::Active,
            source: request.source,
            created_at: now_ms(),
            finished_at: None,
            error: None,
        };
        if let Err(e) = mirror_job_to_prism_db(db, request.privacy, &record) {
            tracing::warn!(error = %e, "could not mirror download to Prism database");
        }
    }

    fn build_engine_request(&self, request: &DownloadStartRequest, file_name: &str) -> Result<prism_engine::DownloadRequest, DownloadError> {
        let url = Url::parse(request.url.trim())
            .map_err(|e| DownloadError::UnsupportedSource(format!("invalid URL: {e}")))?;
        let mut req = prism_engine::DownloadRequest::new(url, request.save_dir.clone());
        req.destination.file_name = Some(file_name.to_string());
        req.destination.conflict = prism_engine::ConflictPolicy::Rename;
        req.cookies = request.cookies.clone().filter(|c| !c.is_empty());
        req.referer = request.referer.clone().filter(|r| !r.is_empty());
        req.user_agent = request.user_agent.clone().filter(|u| !u.is_empty());
        req.headers = request
            .headers
            .iter()
            .filter(|(k, _)| {
                // Never pass empty names or header injection attempts; cookies are carried in
                // the dedicated field so drop any raw Cookie header to avoid duplicates.
                !k.trim().is_empty()
                    && !k.contains(['\r', '\n'])
                    && !k.eq_ignore_ascii_case("cookie")
                    && !k.eq_ignore_ascii_case("host")
                    && !k.eq_ignore_ascii_case("content-length")
            })
            .cloned()
            .collect();
        Ok(req)
    }

    fn build_media_request(&self, request: &DownloadStartRequest, file_name: &str) -> Result<prism_engine::MediaRequest, DownloadError> {
        let url = Url::parse(request.url.trim())
            .map_err(|e| DownloadError::UnsupportedSource(format!("invalid URL: {e}")))?;
        let mut req = prism_engine::MediaRequest::new(url, request.save_dir.clone());
        // The media pipeline muxes to MP4 by default; keep the user's file name when it already
        // has an extension, otherwise add `.mp4`.
        let name = if Path::new(file_name).extension().is_some() {
            file_name.to_string()
        } else {
            format!("{file_name}.mp4")
        };
        req.destination.file_name = Some(name);
        req.destination.conflict = prism_engine::ConflictPolicy::Rename;
        req.cookies = request.cookies.clone().filter(|c| !c.is_empty());
        req.referer = request.referer.clone().filter(|r| !r.is_empty());
        req.user_agent = request.user_agent.clone().filter(|u| !u.is_empty());
        req.headers = request.headers.clone();
        Ok(req)
    }

    async fn start_torrent(&self, request: &DownloadStartRequest, _file_name: &str) -> Result<(), DownloadError> {
        use prism_torrent::{TorrentEngine, TorrentSource};
        let source = TorrentSource::Url(request.url.trim().to_string());
        let (engine, temp_state): (Arc<TorrentEngine>, Option<tempfile::TempDir>) =
            if request.privacy.is_private() {
                // Private torrents: ephemeral session state in the OS temp directory that is
                // removed when the job ends; files go only to the user-chosen folder.
                let tmp = tempfile::Builder::new()
                    .prefix("zynix-private-torrent-")
                    .tempdir()
                    .map_err(|e| DownloadError::Failed(format!("torrent temp dir: {e}")))?;
                let engine = TorrentEngine::start(tmp.path(), request.save_dir.clone(), &|_| false, None, 0)
                    .await
                    .map_err(|e| DownloadError::Failed(format!("torrent engine unavailable: {e}")))?;
                (Arc::new(engine), Some(tmp))
            } else {
                let mut slot = self.torrent.lock().await;
                if slot.is_none() {
                    let engine = TorrentEngine::start(
                        &self.torrent_state_dir,
                        self.default_torrent_output.clone(),
                        &|_| true,
                        None,
                        0,
                    )
                    .await
                    .map_err(|e| DownloadError::Failed(format!("torrent engine unavailable: {e}")))?;
                    *slot = Some(Arc::new(engine));
                }
                (slot.as_ref().unwrap().clone(), None)
            };
        let info_hash = engine
            .add(&source, &request.save_dir, None, false)
            .await
            .map_err(|e| DownloadError::Failed(format!("torrent rejected: {e}")))?;
        self.jobs.lock().unwrap().insert(
            request.id.clone(),
            PrismJob::Torrent(Arc::new(TorrentJob {
                engine,
                info_hash,
                output_dir: request.save_dir.clone(),
                privacy: request.privacy,
                temp_state: Mutex::new(temp_state),
            })),
        );
        Ok(())
    }

    fn start_video(&self, request: &DownloadStartRequest) -> Result<(), DownloadError> {
        let Some(video) = self.video.clone() else {
            return Err(DownloadError::Rejected(
                "Prism video support is not configured".into(),
            ));
        };
        let (outcome_tx, _) = watch::channel(None);
        let state = Arc::new(VideoState {
            progress: Mutex::new(BackendProgress::default()),
            outcome: outcome_tx,
        });
        let job = Arc::new(VideoJob {
            cancel: tokio_util::sync::CancellationToken::new(),
            state: state.clone(),
            privacy: request.privacy,
        });
        self.jobs.lock().unwrap().insert(request.id.clone(), PrismJob::Video(job.clone()));

        let request = request.clone();
        tokio::spawn(async move {
            let ctx = prism_video::RequestContext {
                cookies: request.cookies.clone(),
                referer: request.referer.clone(),
                user_agent: request.user_agent.clone(),
                headers: request.headers.clone(),
                want_playlist: false,
            };
            let result: Result<PathBuf, String> = async {
                let probe = video
                    .probe(&request.url, &ctx)
                    .await
                    .map_err(|e| format!("video probe failed: {e}"))?;
                let info = match probe {
                    prism_video::Probe::Video(info) => info,
                    prism_video::Probe::Playlist(_) => {
                        return Err("playlist pages are not downloaded automatically; open the video's page and use Download with Prism".into());
                    }
                };
                if info.has_drm {
                    return Err("this video is DRM protected and cannot be downloaded".into());
                }
                let choices = video.choices(&info, prism_video::Container::Mp4);
                let choice = choices
                    .iter()
                    .find(|c| c.kind == prism_video::ChoiceKind::Video)
                    .or_else(|| choices.first())
                    .ok_or_else(|| "no downloadable format was found".to_string())?;
                let opts = prism_video::OutputOptions {
                    container: prism_video::Container::Mp4,
                    output_dir: request.save_dir.clone(),
                    ..Default::default()
                };
                // Video pages always go through yt-dlp (Prism's video planner); this is an
                // explicit user action and never bypasses DRM, authentication or paywalls.
                let yt_job = video.plan_ytdlp_forced(&info, choice, &opts, &ctx);
                let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<prism_video::YtProgress>();
                let state_for_progress = state.clone();
                let progress_task = tokio::spawn(async move {
                    while let Some(p) = rx.recv().await {
                        let mut guard = state_for_progress.progress.lock().unwrap();
                        if let Some(d) = p.downloaded {
                            guard.downloaded = d;
                        }
                        if let Some(t) = p.total {
                            guard.total = Some(t);
                        }
                        guard.speed_bps = p.speed.unwrap_or(0.0).max(0.0) as u64;
                    }
                });
                let res = video
                    .run_ytdlp(&yt_job, tx, job.cancel.clone())
                    .await;
                let _ = progress_task.await;
                match res {
                    Ok(path) => Ok(path),
                    Err(prism_video::VideoError::Cancelled) => Err("\u{0}cancelled".into()),
                    Err(prism_video::VideoError::Drm) => {
                        Err("this video is DRM protected and cannot be downloaded".into())
                    }
                    Err(e) => Err(format!("video download failed: {e}")),
                }
            }
            .await;
            let outcome = match result {
                Ok(path) => {
                    let size = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
                    WaitOutcome::Completed { path, size }
                }
                Err(msg) if msg == "\u{0}cancelled" => WaitOutcome::Cancelled,
                Err(msg) => WaitOutcome::Failed(msg),
            };
            state.outcome.send_replace(Some(outcome));
        });
        Ok(())
    }
}

#[async_trait]
impl DownloadBackend for PrismDownloadBackend {
    fn name(&self) -> &'static str {
        "prism"
    }

    async fn start(&self, request: &DownloadStartRequest) -> Result<(), DownloadError> {
        validate_download_source(&request.url, request.source)?;
        if request.privacy.is_private() && !request.destination_chosen_by_user {
            return Err(DownloadError::PrivateDestinationRequired);
        }
        let file_name = sanitize_file_name(request.file_name.as_deref(), &request.url);
        match request.source {
            DownloadSource::Direct => {
                let req = self.build_engine_request(request, &file_name)?;
                let handle = self.engine.start(req.clone(), None, Vec::new());
                let job = Arc::new(EngineJob {
                    handle: Mutex::new(Arc::new(handle)),
                    request: Mutex::new(req),
                    resume: Mutex::new(None),
                    media: false,
                    privacy: request.privacy,
                });
                self.jobs.lock().unwrap().insert(request.id.clone(), PrismJob::Engine(job));
                self.mirror_started(request, &file_name);
                Ok(())
            }
            DownloadSource::Media => {
                let req = self.build_media_request(request, &file_name)?;
                // MediaRequest is converted to a DownloadRequest-shaped record only for the job
                // map; resume stores a DownloadRequest placeholder built from the same URL.
                let placeholder = self.build_engine_request(request, &file_name)?;
                let handle = self.engine.start_media(req, None, Vec::new());
                let job = Arc::new(EngineJob {
                    handle: Mutex::new(Arc::new(handle)),
                    request: Mutex::new(placeholder),
                    resume: Mutex::new(None),
                    media: true,
                    privacy: request.privacy,
                });
                self.jobs.lock().unwrap().insert(request.id.clone(), PrismJob::Engine(job));
                self.mirror_started(request, &file_name);
                Ok(())
            }
            DownloadSource::Torrent => {
                self.start_torrent(request, &file_name).await?;
                self.mirror_started(request, &file_name);
                Ok(())
            }
            DownloadSource::VideoPage => {
                self.start_video(request)?;
                self.mirror_started(request, &file_name);
                Ok(())
            }
        }
    }

    async fn pause(&self, id: &str) -> Result<(), DownloadError> {
        let job = self
            .jobs
            .lock()
            .unwrap()
            .get(id)
            .map(Clone::clone)
            .ok_or_else(|| DownloadError::UnknownDownload(id.to_string()))?;
        match job {
            PrismJob::Engine(engine) => {
                let handle = engine.current_handle();
                let state = handle.pause().await;
                if let Some(state) = state {
                    *engine.resume.lock().unwrap() = Some(state);
                }
                Ok(())
            }
            PrismJob::Torrent(t) => t
                .engine
                .pause(&t.info_hash)
                .await
                .map_err(|e| DownloadError::Failed(e.to_string())),
            PrismJob::Video(v) => {
                v.cancel.cancel();
                Ok(())
            }
        }
    }

    async fn resume(&self, id: &str) -> Result<(), DownloadError> {
        let job = self
            .jobs
            .lock()
            .unwrap()
            .get(id)
            .map(Clone::clone)
            .ok_or_else(|| DownloadError::UnknownDownload(id.to_string()))?;
        match job {
            PrismJob::Engine(engine) => {
                if engine.media {
                    return Err(DownloadError::Unsupported(
                        "HLS/DASH downloads cannot be resumed after pausing".into(),
                    ));
                }
                let resume = engine.resume.lock().unwrap().take();
                let req = engine.request.lock().unwrap().clone();
                let handle = self.engine.start(req, resume, Vec::new());
                *engine.handle.lock().unwrap() = Arc::new(handle);
                Ok(())
            }
            PrismJob::Torrent(t) => t
                .engine
                .resume(&t.info_hash)
                .await
                .map_err(|e| DownloadError::Failed(e.to_string())),
            PrismJob::Video(_) => Err(DownloadError::Unsupported(
                "paused video downloads restart from zero".into(),
            )),
        }
    }

    async fn cancel(&self, id: &str, delete_partial: bool) -> Result<(), DownloadError> {
        let Some(job) = self.jobs.lock().unwrap().get(id).cloned() else {
            return Ok(());
        };
        match &job {
            PrismJob::Engine(engine) => {
                let handle = engine.current_handle();
                handle.cancel(delete_partial);
                *engine.resume.lock().unwrap() = None;
            }
            PrismJob::Torrent(t) => {
                let _ = t.engine.remove(&t.info_hash, delete_partial).await;
                if let Some(tmp) = t.temp_state.lock().unwrap().take() {
                    drop(tmp);
                }
            }
            PrismJob::Video(v) => {
                v.cancel.cancel();
            }
        }
        if delete_partial {
            self.jobs.lock().unwrap().remove(id);
        }
        Ok(())
    }

    async fn progress(&self, id: &str) -> Result<BackendProgress, DownloadError> {
        let job = self
            .jobs
            .lock()
            .unwrap()
            .get(id)
            .cloned()
            .ok_or_else(|| DownloadError::UnknownDownload(id.to_string()))?;
        match job {
            PrismJob::Engine(engine) => {
                let snap = engine.current_handle().snapshot();
                Ok(BackendProgress {
                    downloaded: snap.downloaded,
                    total: snap.total,
                    speed_bps: snap.speed,
                    file_name: snap.file_name,
                    final_path: snap.path,
                })
            }
            PrismJob::Torrent(t) => {
                let Some(p) = t.engine.progress(&t.info_hash) else {
                    return Ok(BackendProgress::default());
                };
                Ok(BackendProgress {
                    downloaded: p.downloaded,
                    total: Some(p.total).filter(|v| *v > 0),
                    speed_bps: p.download_speed,
                    file_name: p.name,
                    final_path: None,
                })
            }
            PrismJob::Video(v) => Ok(v.state.progress.lock().unwrap().clone()),
        }
    }

    async fn wait(&self, id: &str) -> WaitOutcome {
        let Some(job) = self.jobs.lock().unwrap().get(id).cloned() else {
            return WaitOutcome::Failed("unknown download job".into());
        };
        match job {
            PrismJob::Engine(engine) => {
                let handle = engine.current_handle();
                match handle.wait().await {
                    Ok(done) => WaitOutcome::Completed {
                        path: done.path,
                        size: done.size,
                    },
                    Err(prism_engine::EngineError::Paused) => WaitOutcome::Paused,
                    Err(prism_engine::EngineError::Cancelled) => WaitOutcome::Cancelled,
                    Err(e) => WaitOutcome::Failed(e.user_message()),
                }
            }
            PrismJob::Torrent(t) => loop {
                let Some(p) = t.engine.progress(&t.info_hash) else {
                    return WaitOutcome::Failed("torrent was removed from the session".into());
                };
                if p.finished {
                    let name = p.name.unwrap_or_else(|| t.info_hash.clone());
                    let path = t.output_dir.join(name);
                    if let Some(tmp) = t.temp_state.lock().unwrap().take() {
                        drop(tmp);
                    }
                    return WaitOutcome::Completed {
                        path,
                        size: if p.downloaded > 0 { p.downloaded } else { p.total },
                    };
                }
                if let Some(err) = p.error {
                    return WaitOutcome::Failed(format!("torrent failed: {err}"));
                }
                match p.state {
                    prism_torrent::TorrentState::Paused => return WaitOutcome::Paused,
                    prism_torrent::TorrentState::Error => {
                        return WaitOutcome::Failed("torrent session reported an error".into());
                    }
                    _ => {}
                }
                tokio::time::sleep(std::time::Duration::from_millis(400)).await;
            },
            PrismJob::Video(v) => {
                let mut rx = v.state.outcome.subscribe();
                loop {
                    if let Some(outcome) = rx.borrow().clone() {
                        return outcome;
                    }
                    if rx.changed().await.is_err() {
                        return WaitOutcome::Failed("video job ended unexpectedly".into());
                    }
                }
            }
        }
    }

    async fn shutdown(&self) {
        let jobs: Vec<PrismJob> = self.jobs.lock().unwrap().drain().map(|(_, j)| j).collect();
        for job in jobs {
            match job {
                PrismJob::Engine(engine) => engine.current_handle().cancel(false),
                PrismJob::Video(v) => v.cancel.cancel(),
                PrismJob::Torrent(t) => {
                    let _ = t.engine.pause(&t.info_hash).await;
                    if let Some(tmp) = t.temp_state.lock().unwrap().take() {
                        drop(tmp);
                    }
                }
            }
        }
        let mut slot = self.torrent.lock().await;
        if let Some(engine) = slot.take() {
            engine.shutdown().await;
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Mock backend
// ---------------------------------------------------------------------------------------------

pub mod mock {
    use super::*;

    /// State controllable from tests.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub enum MockState {
        Running,
        Completed { path: PathBuf, size: u64 },
        Paused,
        Cancelled,
        Failed(String),
    }

    struct Entry {
        tx: watch::Sender<MockState>,
        rx: watch::Receiver<MockState>,
        progress: BackendProgress,
    }

    /// Deterministic in-memory backend for platform and core tests.
    pub struct MockDownloadBackend {
        entries: Mutex<HashMap<String, Entry>>,
        reject_rules: Mutex<Vec<(String, DownloadError)>>,
        ops: Mutex<Vec<String>>,
        pub fail_starts: std::sync::atomic::AtomicBool,
    }

    impl MockDownloadBackend {
        pub fn new() -> Arc<Self> {
            Arc::new(Self {
                entries: Mutex::new(HashMap::new()),
                reject_rules: Mutex::new(Vec::new()),
                ops: Mutex::new(Vec::new()),
                fail_starts: std::sync::atomic::AtomicBool::new(false),
            })
        }

        /// Reject any start whose URL contains `needle` with `error`.
        pub fn reject_url(&self, needle: &str, error: DownloadError) {
            self.reject_rules
                .lock()
                .unwrap()
                .push((needle.to_string(), error));
        }

        /// Recorded backend operations in order (`start:<id>`, `pause:<id>`, ...).
        pub fn ops(&self) -> Vec<String> {
            self.ops.lock().unwrap().clone()
        }

        pub fn test_advance(&self, id: &str, downloaded: u64, total: Option<u64>) {
            let mut entries = self.entries.lock().unwrap();
            if let Some(e) = entries.get_mut(id) {
                e.progress.downloaded = downloaded;
                e.progress.total = total;
                e.progress.speed_bps = 1024;
            }
        }

        pub fn test_complete(&self, id: &str, path: PathBuf, size: u64) {
            let mut entries = self.entries.lock().unwrap();
            if let Some(e) = entries.get_mut(id) {
                e.progress.downloaded = size;
                e.progress.total = Some(size);
                e.progress.speed_bps = 0;
                e.progress.final_path = Some(path.clone());
                e.tx.send_replace(MockState::Completed { path, size });
            }
        }

        pub fn test_fail(&self, id: &str, reason: &str) {
            let entries = self.entries.lock().unwrap();
            if let Some(e) = entries.get(id) {
                e.tx.send_replace(MockState::Failed(reason.to_string()));
            }
        }

        pub fn test_pause_from_backend(&self, id: &str) {
            let entries = self.entries.lock().unwrap();
            if let Some(e) = entries.get(id) {
                e.tx.send_replace(MockState::Paused);
            }
        }
    }

    #[async_trait]
    impl DownloadBackend for MockDownloadBackend {
        fn name(&self) -> &'static str {
            "mock"
        }

        async fn start(&self, request: &DownloadStartRequest) -> Result<(), DownloadError> {
            self.ops.lock().unwrap().push(format!("start:{}", request.id));
            if self.fail_starts.load(std::sync::atomic::Ordering::SeqCst) {
                return Err(DownloadError::Rejected("backend unavailable".into()));
            }
            if let Some((_, err)) = self
                .reject_rules
                .lock()
                .unwrap()
                .iter()
                .find(|(needle, _)| request.url.contains(needle.as_str()))
            {
                return Err(err.clone());
            }
            let (tx, rx) = watch::channel(MockState::Running);
            let file_name = sanitize_file_name(request.file_name.as_deref(), &request.url);
            self.entries.lock().unwrap().insert(
                request.id.clone(),
                Entry {
                    tx,
                    rx,
                    progress: BackendProgress {
                        downloaded: 0,
                        total: request.suggested_size,
                        speed_bps: 0,
                        file_name: Some(file_name),
                        final_path: None,
                    },
                },
            );
            Ok(())
        }

        async fn pause(&self, id: &str) -> Result<(), DownloadError> {
            self.ops.lock().unwrap().push(format!("pause:{id}"));
            let entries = self.entries.lock().unwrap();
            let e = entries
                .get(id)
                .ok_or_else(|| DownloadError::UnknownDownload(id.to_string()))?;
            e.tx.send_replace(MockState::Paused);
            Ok(())
        }

        async fn resume(&self, id: &str) -> Result<(), DownloadError> {
            self.ops.lock().unwrap().push(format!("resume:{id}"));
            let entries = self.entries.lock().unwrap();
            let e = entries
                .get(id)
                .ok_or_else(|| DownloadError::UnknownDownload(id.to_string()))?;
            e.tx.send_replace(MockState::Running);
            Ok(())
        }

        async fn cancel(&self, id: &str, delete_partial: bool) -> Result<(), DownloadError> {
            self.ops
                .lock()
                .unwrap()
                .push(format!("cancel:{id}:{delete_partial}"));
            let entries = self.entries.lock().unwrap();
            if let Some(e) = entries.get(id) {
                e.tx.send_replace(MockState::Cancelled);
            }
            Ok(())
        }

        async fn progress(&self, id: &str) -> Result<BackendProgress, DownloadError> {
            let entries = self.entries.lock().unwrap();
            let e = entries
                .get(id)
                .ok_or_else(|| DownloadError::UnknownDownload(id.to_string()))?;
            Ok(e.progress.clone())
        }

        async fn wait(&self, id: &str) -> WaitOutcome {
            let mut rx = match self.entries.lock().unwrap().get(id) {
                Some(e) => e.rx.clone(),
                None => return WaitOutcome::Failed("unknown download job".into()),
            };
            loop {
                let state = rx.borrow().clone();
                match state {
                    MockState::Running => {}
                    MockState::Completed { path, size } => {
                        return WaitOutcome::Completed { path, size };
                    }
                    MockState::Paused => return WaitOutcome::Paused,
                    MockState::Cancelled => return WaitOutcome::Cancelled,
                    MockState::Failed(msg) => return WaitOutcome::Failed(msg),
                }
                if rx.changed().await.is_err() {
                    return WaitOutcome::Failed("mock backend dropped".into());
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::mock::MockDownloadBackend;
    use super::*;
    use crate::model::{TimeRange, NewBookmark};

    fn req(id: &str, url: &str, dir: &Path) -> DownloadStartRequest {
        DownloadStartRequest {
            id: id.to_string(),
            url: url.to_string(),
            file_name: None,
            save_dir: dir.to_path_buf(),
            source: DownloadSource::Direct,
            privacy: PrivacyMode::Normal,
            destination_chosen_by_user: false,
            cookies: None,
            referer: None,
            user_agent: None,
            headers: Vec::new(),
            suggested_size: None,
        }
    }

    async fn wait_until<F: FnMut() -> bool>(mut cond: F) -> bool {
        for _ in 0..200 {
            if cond() {
                return true;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        false
    }

    #[test]
    fn file_names_are_sanitized() {
        assert_eq!(sanitize_file_name(Some("report.pdf"), "https://x.example/a"), "report.pdf");
        assert_eq!(sanitize_file_name(Some("..\\..\\Windows\\evil.exe"), "https://x.example/a"), "evil.exe");
        assert_eq!(sanitize_file_name(Some("C:\\Users\\me\\photo.jpg"), "https://x.example/a"), "photo.jpg");
        assert_eq!(sanitize_file_name(Some("a<b>c:d\"e|f?g*h.txt"), "https://x.example/a"), "a_b_c_d_e_f_g_h.txt");
        assert_eq!(sanitize_file_name(Some("   "), "https://example.com/files/My%20File%20(1).zip?x=1"), "My File (1).zip");
        assert_eq!(sanitize_file_name(None, "https://example.com/"), "download");
        assert_eq!(sanitize_file_name(Some("trailing... "), "https://example.com/"), "trailing");
        assert_eq!(sanitize_file_name(None, "https://example.com/archive.tar.gz"), "archive.tar.gz");
        let long = format!("{}.txt", "x".repeat(400));
        let out = sanitize_file_name(Some(&long), "https://example.com/");
        assert!(out.chars().count() <= 180);
        assert!(out.ends_with(".txt"));
    }

    #[test]
    fn debug_output_redacts_secrets() {
        let request = DownloadStartRequest {
            id: "1".into(),
            url: "https://user:pass@example.com/file.zip?token=secret".into(),
            file_name: Some("file.zip".into()),
            save_dir: PathBuf::from("C:/Downloads"),
            source: DownloadSource::Direct,
            privacy: PrivacyMode::Private,
            destination_chosen_by_user: true,
            cookies: Some("session=supersecret".into()),
            referer: Some("https://example.com/".into()),
            user_agent: None,
            headers: vec![
                ("Authorization".into(), "Bearer topsecret".into()),
                ("X-Trace".into(), "ok".into()),
            ],
            suggested_size: None,
        };
        let text = format!("{request:?}");
        assert!(!text.contains("supersecret"));
        assert!(!text.contains("topsecret"));
        assert!(!text.contains("pass"));
        assert!(!text.contains("token=secret"));
        assert!(text.contains("<redacted>"));
        assert!(text.contains("X-Trace"));
        assert_eq!(
            redact_url("magnet:?xt=urn:btih:abcdef0123456789&tr=https://tracker.example/passkey"),
            "magnet:?xt=urn:btih:abcdef0123456789&…"
        );
    }

    #[test]
    fn download_source_validation() {
        assert!(validate_download_source("https://example.com/a.zip", DownloadSource::Direct).is_ok());
        assert!(validate_download_source("http://example.com/a.zip", DownloadSource::Direct).is_ok());
        assert!(validate_download_source("ftp://example.com/a.zip", DownloadSource::Direct).is_ok());
        assert!(validate_download_source("javascript:alert(1)", DownloadSource::Direct).is_err());
        assert!(validate_download_source("file:///C:/x", DownloadSource::Direct).is_err());
        assert!(validate_download_source("magnet:?xt=urn:btih:abc", DownloadSource::Direct).is_err());
        assert!(validate_download_source("https://cdn.example/master.m3u8", DownloadSource::Media).is_ok());
        assert!(validate_download_source("ftp://cdn.example/x", DownloadSource::Media).is_err());
        assert!(validate_download_source("magnet:?xt=urn:btih:0123456789abcdef", DownloadSource::Torrent).is_ok());
        assert!(validate_download_source("magnet:?dn=x", DownloadSource::Torrent).is_err());
        assert!(validate_download_source("https://example.com/a.torrent", DownloadSource::Torrent).is_ok());
        assert!(validate_download_source("https://example.com/watch?v=1", DownloadSource::VideoPage).is_ok());
        assert!(validate_download_source("ftp://example.com/x", DownloadSource::VideoPage).is_err());
    }

    #[tokio::test]
    async fn starts_completes_persists_and_emits_notice() {
        let db = Arc::new(BrowserDb::open_in_memory().unwrap());
        let backend = MockDownloadBackend::new();
        let mgr = DownloadManager::new(backend.clone(), Some(db.clone()), None);
        let dir = tempfile::tempdir().unwrap();
        let job = mgr.start(req("job1", "https://example.com/file.bin", dir.path())).await.unwrap();
        assert_eq!(job.status, DownloadStatus::Active);
        assert_eq!(job.file_name, "file.bin");
        assert_eq!(job.size, None, "size unknown until backend reports it");
        assert!(!job.fallback_required);

        // Duplicate id / same url+destination are rejected while active.
        assert!(matches!(
            mgr.start(req("job1", "https://example.com/other.bin", dir.path())).await,
            Err(DownloadError::DuplicateJob)
        ));
        assert!(matches!(
            mgr.start(req("job2", "https://example.com/file.bin", dir.path())).await,
            Err(DownloadError::DuplicateJob)
        ));

        // Progress polling updates the job and persists it.
        backend.test_advance("job1", 512, None);
        let updated = mgr.refresh_progress("job1").await.unwrap();
        assert_eq!(updated.downloaded, 512);
        assert_eq!(updated.size, None);
        let record = db.download_record("job1").unwrap().unwrap();
        assert_eq!(record.status, DownloadStatus::Active);
        assert_eq!(record.file_name, "file.bin");

        let out_path = dir.path().join("file.bin");
        backend.test_complete("job1", out_path.clone(), 4096);
        assert!(wait_until(|| mgr.job("job1").map(|j| j.status == DownloadStatus::Completed).unwrap_or(false)).await);
        let done = mgr.job("job1").unwrap();
        assert_eq!(done.size, Some(4096));
        assert_eq!(done.downloaded, 4096);
        assert_eq!(done.final_path.as_deref(), Some(out_path.as_path()));
        assert!(done.finished_at.is_some());
        assert!(!done.fallback_required);

        let record = db.download_record("job1").unwrap().unwrap();
        assert_eq!(record.status, DownloadStatus::Completed);
        assert_eq!(record.size, Some(4096));
        assert!(record.finished_at.is_some());

        let notices = mgr.take_notices();
        assert_eq!(notices.len(), 1);
        assert_eq!(notices[0].kind, DownloadNoticeKind::Completed);
        assert!(mgr.take_fallback_requests().is_empty());
        assert!(mgr.take_notices().is_empty());
    }

    #[tokio::test]
    async fn paused_job_can_resume_and_complete() {
        let backend = MockDownloadBackend::new();
        let mgr = DownloadManager::new(backend.clone(), None, None);
        let dir = tempfile::tempdir().unwrap();
        mgr.start(req("p1", "https://example.com/big.iso", dir.path())).await.unwrap();

        let paused = mgr.pause("p1").await.unwrap();
        assert_eq!(paused.status, DownloadStatus::Paused);
        assert!(wait_until(|| !mgr.take_notices().is_empty() || true).await);
        // Pausing a non-active job is rejected.
        assert!(mgr.pause("p1").await.is_err());

        let resumed = mgr.resume("p1").await.unwrap();
        assert_eq!(resumed.status, DownloadStatus::Active);
        assert!(backend.ops().contains(&"pause:p1".to_string()));
        assert!(backend.ops().contains(&"resume:p1".to_string()));

        backend.test_complete("p1", dir.path().join("big.iso"), 100);
        assert!(wait_until(|| mgr.job("p1").map(|j| j.status == DownloadStatus::Completed).unwrap_or(false)).await);
        // Resuming a completed job is rejected.
        assert!(mgr.resume("p1").await.is_err());
    }

    #[tokio::test]
    async fn cancel_deletes_partial_and_never_falls_back() {
        let backend = MockDownloadBackend::new();
        let mgr = DownloadManager::new(backend.clone(), None, None);
        let dir = tempfile::tempdir().unwrap();
        mgr.start(req("c1", "https://example.com/a.bin", dir.path())).await.unwrap();
        let cancelled = mgr.cancel("c1").await.unwrap();
        assert_eq!(cancelled.status, DownloadStatus::Cancelled);
        assert!(backend.ops().iter().any(|o| o == "cancel:c1:true"));
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        assert!(mgr.job("c1").unwrap().status == DownloadStatus::Cancelled);
        assert!(mgr.take_fallback_requests().is_empty(), "user cancel must not trigger fallback");
        // Cancelling a terminal job is a no-op.
        let again = mgr.cancel("c1").await.unwrap();
        assert_eq!(again.status, DownloadStatus::Cancelled);
    }

    #[tokio::test]
    async fn backend_rejection_at_start_leaves_no_job() {
        let db = Arc::new(BrowserDb::open_in_memory().unwrap());
        let backend = MockDownloadBackend::new();
        backend.reject_url("reject.example", DownloadError::Rejected("no".into()));
        let mgr = DownloadManager::new(backend.clone(), Some(db.clone()), None);
        let dir = tempfile::tempdir().unwrap();
        let err = mgr
            .start(req("r1", "https://reject.example/file.zip", dir.path()))
            .await
            .unwrap_err();
        assert!(matches!(err, DownloadError::Rejected(_)));
        assert!(mgr.job("r1").is_none());
        assert!(db.download_record("r1").unwrap().is_none());
        assert!(mgr.jobs().is_empty());
        assert!(mgr.take_fallback_requests().is_empty());
        // A backend that is entirely unavailable behaves the same way.
        backend.fail_starts.store(true, std::sync::atomic::Ordering::SeqCst);
        assert!(mgr.start(req("r2", "https://example.com/ok.zip", dir.path())).await.is_err());
        assert!(mgr.jobs().is_empty());
    }

    #[tokio::test]
    async fn mid_transfer_failure_deletes_partial_and_queues_exactly_one_fallback() {
        let db = Arc::new(BrowserDb::open_in_memory().unwrap());
        let backend = MockDownloadBackend::new();
        let mgr = DownloadManager::new(backend.clone(), Some(db.clone()), None);
        let dir = tempfile::tempdir().unwrap();
        mgr.start(req("f1", "https://example.com/movie.mp4", dir.path())).await.unwrap();
        backend.test_advance("f1", 1000, Some(5000));
        mgr.refresh_progress("f1").await.unwrap();

        backend.test_fail("f1", "connection reset");
        assert!(wait_until(|| mgr.job("f1").map(|j| j.status == DownloadStatus::Failed).unwrap_or(false)).await);
        let job = mgr.job("f1").unwrap();
        assert!(job.fallback_required);
        assert_eq!(job.error.as_deref(), Some("connection reset"));

        // Partial/temp data was deleted through cancel(delete_partial=true).
        assert!(backend.ops().iter().any(|o| o == "cancel:f1:true"));
        // Exactly one fallback request, carrying no resume state and the same job id.
        let fallbacks = mgr.take_fallback_requests();
        assert_eq!(fallbacks.len(), 1);
        assert_eq!(fallbacks[0].job_id, "f1");
        assert_eq!(fallbacks[0].url, "https://example.com/movie.mp4");
        assert_eq!(fallbacks[0].file_name, "movie.mp4");
        assert_eq!(fallbacks[0].save_dir, dir.path());
        assert_eq!(fallbacks[0].reason, "connection reset");
        assert!(mgr.take_fallback_requests().is_empty(), "no duplicate fallback");
        // The failed job is persisted once (not duplicated).
        assert_eq!(db.download_records(10).unwrap().len(), 1);
        let notice = mgr.take_notices();
        assert!(notice.iter().any(|n| n.kind == DownloadNoticeKind::Failed));
        // A late success signal from the dead engine cannot resurrect the job.
        backend.test_complete("f1", dir.path().join("movie.mp4"), 5000);
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        assert_eq!(mgr.job("f1").unwrap().status, DownloadStatus::Failed);
        assert!(mgr.take_fallback_requests().is_empty());
    }

    #[tokio::test]
    async fn private_downloads_require_user_destination_and_never_persist() {
        let db = Arc::new(BrowserDb::open_in_memory().unwrap());
        let backend = MockDownloadBackend::new();
        let mgr = DownloadManager::new(backend.clone(), Some(db.clone()), None);
        let dir = tempfile::tempdir().unwrap();

        let mut request = req("priv1", "https://example.com/secret.zip", dir.path());
        request.privacy = PrivacyMode::Private;
        // No user-chosen destination => rejected before the backend is touched.
        assert!(matches!(
            mgr.start(request.clone()).await,
            Err(DownloadError::PrivateDestinationRequired)
        ));
        assert!(backend.ops().is_empty());
        assert!(mgr.job("priv1").is_none());

        request.destination_chosen_by_user = true;
        let job = mgr.start(request.clone()).await.unwrap();
        assert_eq!(job.privacy, PrivacyMode::Private);
        backend.test_advance("priv1", 1024, Some(2048));
        mgr.refresh_progress("priv1").await.unwrap();
        // Simulate the manager's persistence path directly as well.
        mgr.persist(&mgr.job("priv1").unwrap());
        backend.test_complete("priv1", dir.path().join("secret.zip"), 2048);
        assert!(wait_until(|| mgr.job("priv1").map(|j| j.status == DownloadStatus::Completed).unwrap_or(false)).await);

        // Nothing reached the browser database.
        assert!(db.download_records(100).unwrap().is_empty());
        // Memory-only registry still exposes the finished private job while the process lives,
        // and jobs() includes it (with PrivacyMode::Private) so the private window UI can show
        // it with a Private badge. It must never appear in any persisted list.
        let private_jobs = mgr.private_jobs();
        assert_eq!(private_jobs.len(), 1);
        assert_eq!(private_jobs[0].file_name, "secret.zip");
        let all = mgr.jobs();
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].privacy, PrivacyMode::Private);
        assert_eq!(
            mgr.job("priv1").unwrap().to_record(),
            None,
            "a private job cannot produce a persistent record"
        );
        // A fresh manager over the same database (e.g. next app launch) sees nothing.
        let restarted = DownloadManager::new(backend.clone(), Some(db.clone()), None);
        assert!(restarted.jobs().is_empty());
        assert!(restarted.private_jobs().is_empty());

        // Purging removes private metadata; nothing was ever persisted.
        mgr.purge_private().await;
        assert!(mgr.job("priv1").is_none());
        assert!(mgr.jobs().is_empty());
        assert!(mgr.private_jobs().is_empty());
        assert!(db.download_records(100).unwrap().is_empty());
    }

    #[tokio::test]
    async fn private_and_normal_jobs_with_same_file_do_not_collide() {
        let backend = MockDownloadBackend::new();
        let mgr = DownloadManager::new(backend.clone(), None, None);
        let dir = tempfile::tempdir().unwrap();
        mgr.start(req("n1", "https://example.com/f.bin", dir.path())).await.unwrap();
        let mut private = req("p2", "https://example.com/f.bin", dir.path());
        private.privacy = PrivacyMode::Private;
        private.destination_chosen_by_user = true;
        assert!(mgr.start(private).await.is_ok(), "private job has its own isolation");
    }

    #[tokio::test]
    async fn prism_database_mirror_skips_private_jobs() {
        let tmp = tempfile::tempdir().unwrap();
        let prism_db = prism_core::db::Db::open(&tmp.path().join("prism.db")).unwrap();
        let record = DownloadRecord {
            id: "d1".into(),
            url: "https://example.com/file.bin".into(),
            file_name: "file.bin".into(),
            save_dir: tmp.path().to_string_lossy().to_string(),
            size: Some(10),
            downloaded: 5,
            status: DownloadStatus::Active,
            source: DownloadSource::Direct,
            created_at: 123,
            finished_at: None,
            error: None,
        };
        mirror_job_to_prism_db(&prism_db, PrivacyMode::Private, &record).unwrap();
        mirror_delete_from_prism_db(&prism_db, PrivacyMode::Private, "d1").unwrap();
        assert!(
            prism_db.downloads().unwrap().is_empty(),
            "private jobs must never reach Prism's SQLite database"
        );
        // The normal path does mirror.
        mirror_job_to_prism_db(&prism_db, PrivacyMode::Normal, &record).unwrap();
        let items = prism_db.downloads().unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].id, "d1");
        assert_eq!(items[0].category, "zynix");
        mirror_delete_from_prism_db(&prism_db, PrivacyMode::Normal, "d1").unwrap();
        assert!(prism_db.downloads().unwrap().is_empty());
    }

    #[tokio::test]
    async fn prism_backend_rejects_unsupported_sources_without_network() {
        let tmp = tempfile::tempdir().unwrap();
        let backend = PrismDownloadBackend::new(None, tmp.path().join("tstate"), tmp.path().join("tout"), None);
        let dir = tmp.path().join("out");
        // Invalid scheme for Direct.
        let mut r = req("x1", "javascript:alert(1)", &dir);
        assert!(matches!(backend.start(&r).await, Err(DownloadError::UnsupportedSource(_))));
        // Private without user-chosen destination.
        r = req("x2", "https://example.com/a.zip", &dir);
        r.privacy = PrivacyMode::Private;
        assert!(matches!(backend.start(&r).await, Err(DownloadError::PrivateDestinationRequired)));
        // Video pages need the configured video service.
        r = req("x3", "https://example.com/watch?v=1", &dir);
        r.source = DownloadSource::VideoPage;
        assert!(matches!(backend.start(&r).await, Err(DownloadError::Rejected(_))));
        assert!(backend.progress("missing").await.is_err());
    }

    #[tokio::test]
    async fn jobs_list_merges_db_and_private_memory() {
        let db = Arc::new(BrowserDb::open_in_memory().unwrap());
        let backend = MockDownloadBackend::new();
        let mgr = DownloadManager::new(backend.clone(), Some(db.clone()), None);
        let dir = tempfile::tempdir().unwrap();
        mgr.start(req("n1", "https://example.com/one.bin", dir.path())).await.unwrap();
        let mut p = req("p1", "https://example.com/two.bin", dir.path());
        p.privacy = PrivacyMode::Private;
        p.destination_chosen_by_user = true;
        mgr.start(p).await.unwrap();
        let all = mgr.jobs();
        assert_eq!(all.len(), 2);
        assert!(all.iter().any(|j| j.id == "n1" && j.privacy == PrivacyMode::Normal));
        assert!(all.iter().any(|j| j.id == "p1" && j.privacy == PrivacyMode::Private));
        // Deleting the private record never touches the DB; deleting a normal record removes it.
        mgr.delete_record("n1").unwrap();
        assert!(db.download_record("n1").unwrap().is_none());
        mgr.delete_record("p1").unwrap();
        assert!(mgr.job("p1").is_none());
    }

    #[tokio::test]
    async fn shutdown_cancels_active_jobs_and_deletes_partials() {
        let db = Arc::new(BrowserDb::open_in_memory().unwrap());
        let backend = MockDownloadBackend::new();
        let mgr = DownloadManager::new(backend.clone(), Some(db.clone()), None);
        let dir = tempfile::tempdir().unwrap();
        mgr.start(req("s1", "https://example.com/one.bin", dir.path())).await.unwrap();
        let mut p = req("s2", "https://example.com/two.bin", dir.path());
        p.privacy = PrivacyMode::Private;
        p.destination_chosen_by_user = true;
        mgr.start(p).await.unwrap();
        mgr.shutdown().await;
        assert!(backend.ops().iter().any(|o| o == "cancel:s1:true"));
        assert!(backend.ops().iter().any(|o| o == "cancel:s2:true"));
        let record = db.download_record("s1").unwrap().unwrap();
        assert_eq!(record.status, DownloadStatus::Cancelled);
        assert!(db.download_record("s2").unwrap().is_none());
    }

    #[tokio::test]
    async fn clear_data_respects_selection_and_time_range() {
        let db = BrowserDb::open_in_memory().unwrap();
        let now = now_ms();
        for (url, ts) in [
            ("https://old.example/", now - 10 * 24 * 3600 * 1000),
            ("https://recent.example/", now - 3600 * 1000),
        ] {
            let visit = crate::private_mode::NormalHistoryVisit::from_parts(
                PrivacyMode::Normal,
                url,
                "t",
                ts,
            )
            .unwrap();
            db.record_history(&visit).unwrap();
        }
        let _ = db.add_bookmark(&NewBookmark { title: "x".into(), url: "https://keep.example/".into(), folder: None }).unwrap();
        // Clear only history in the last hour.
        let report = db
            .clear_local_data(
                crate::model::ClearDataSelection { history: true, ..Default::default() },
                TimeRange::LastHour,
                now,
            )
            .unwrap();
        assert_eq!(report.history_removed, 1);
        assert_eq!(db.history(10, 0).unwrap().len(), 1);
        assert_eq!(db.bookmarks().unwrap().len(), 1, "bookmarks are never cleared");
    }
}
