//! Shared application state (platform-neutral core + UI glue), shared by all browser windows.

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, RwLock};

use zynix_core::{
    BrowserDb, ContentBlocker, DownloadManager, FilterManager, Settings,
};

/// Weak handle to shared state, stored in each `WindowHost` to break the reference cycle.
pub type AppSharedWeak = std::sync::Weak<AppShared>;

pub struct AppShared {
    pub db: Arc<BrowserDb>,
    pub settings: Mutex<Settings>,
    pub filter_manager: FilterManager,
    pub blocker: RwLock<Arc<ContentBlocker>>,
    pub download_mgr: Arc<DownloadManager>,
    pub notice_tx: Mutex<Option<std::sync::mpsc::Sender<zynix_core::DownloadNotice>>>,
    pub data_dir: PathBuf,
    pub profile_dir: PathBuf,
    /// In-memory cache of whole-site shield exceptions (hostnames).
    /// Loaded once at startup and updated when toggle_shield runs — avoids DB lock contention
    /// inside the WebResourceRequested hot path.
    pub shield_exceptions: RwLock<HashSet<String>>,
}

impl AppShared {
    pub fn new(data_dir: PathBuf) -> zynix_core::Result<Self> {
        let profile_dir = data_dir.join("Profile");
        std::fs::create_dir_all(&profile_dir).ok();
        let db_path = profile_dir.join("browser.db");
        let db = Arc::new(BrowserDb::open(&db_path)?);
        db.migrate()?;
        let settings = db.load_settings()?;
        db.seed_default_filter_lists()?;

        let filter_manager = FilterManager::new(Arc::clone(&db));
        let blocker = filter_manager.build_blocker()?;
        let blocker = RwLock::new(Arc::new(blocker));

        let download_mgr = DownloadManager::new(
            zynix_core::downloads::mock::MockDownloadBackend::new(),
            Some(Arc::clone(&db)),
            None,
        );

        // Load site exceptions into the in-memory cache.
        let exceptions: HashSet<String> = db
            .site_exceptions()
            .map(|rows| rows.into_iter().map(|se| se.site).collect())
            .unwrap_or_default();

        Ok(Self {
            db,
            settings: Mutex::new(settings),
            filter_manager,
            blocker,
            download_mgr,
            notice_tx: Mutex::new(None),
            data_dir,
            profile_dir,
            shield_exceptions: RwLock::new(exceptions),
        })
    }

    pub fn settings(&self) -> std::sync::MutexGuard<'_, Settings> {
        self.settings.lock().unwrap()
    }

    pub fn rebuild_blocker(&self) -> zynix_core::Result<()> {
        let blocker = self.filter_manager.build_blocker()?;
        *self.blocker.write().unwrap() = Arc::new(blocker);
        Ok(())
    }

    pub fn blocker(&self) -> std::sync::RwLockReadGuard<'_, Arc<ContentBlocker>> {
        self.blocker.read().unwrap()
    }

    /// Check the in-memory shield-exception cache (zero DB contention).
    pub fn is_site_excepted_cached(&self, site: &str) -> bool {
        self.shield_exceptions.read().unwrap().contains(site)
    }

    /// Add a site to both the DB and the in-memory cache.
    pub fn add_site_exception_cached(&self, site: &str) -> zynix_core::Result<()> {
        self.db.add_site_exception(site)?;
        self.shield_exceptions.write().unwrap().insert(site.to_string());
        Ok(())
    }

    /// Remove a site from both the DB and the in-memory cache.
    pub fn remove_site_exception_cached(&self, site: &str) -> zynix_core::Result<()> {
        self.db.remove_site_exception(site)?;
        self.shield_exceptions.write().unwrap().remove(site);
        Ok(())
    }
}
