//! Shared application state (platform-neutral core + UI glue), shared by all browser windows.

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

        Ok(Self {
            db,
            settings: Mutex::new(settings),
            filter_manager,
            blocker,
            download_mgr,
            notice_tx: Mutex::new(None),
            data_dir,
            profile_dir,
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
}
