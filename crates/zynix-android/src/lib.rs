//! Zynix Android bridge — UniFFI FFI exposing `zynix-core` to Kotlin via Android System WebView.

use zynix_core::{
    AddressAction, ContentBlocker, DownloadManager, FilterManager, FilterStatus,
    InternalRoute, PrivacyMode, Settings, Tab, TabId, TimeRange,
};

uniffi::setup_scaffolding!();

/// Top-level engine type exported to Kotlin.
#[uniffi::export]
pub struct ZynixMobileEngine {
    /// Reference to the core browser state (db, settings, filters, downloads).
    core: zynix_core::SharedState,
}

#[uniffi::export]
impl ZynixMobileEngine {
    /// Create a new engine with the given profile directory.
    pub fn new(profile_dir: String) -> Result<Self, String> {
        let core = zynix_core::SharedState::new(profile_dir)
            .map_err(|e| format!("Failed to initialize core: {}", e))?;
        Ok(Self { core })
    }

    /// Returns the list of top sites (most visited).
    pub fn top_sites(&self) -> Vec<String> {
        self.core.top_visited(50).into_iter().map(|s| s.to_string()).collect()
    }

    /// Returns the list of bookmarks.
    pub fn bookmarks(&self) -> Vec<String> {
        self.core.bookmarks().into_iter().map(|b| format!("{}: {}", b.title, b.url)).collect()
    }

    /// Opens a URL in a new tab (normal or private).
    pub fn open_url(&self, url: String, privacy: PrivacyMode) -> Result<TabId, String> {
        self.core.open_url(url, privacy).map_err(|e| format!("{}", e))
    }

    /// Closes a tab.
    pub fn close_tab(&self, tab_id: String) -> Result<(), String> {
        self.core.close_tab(tab_id).map_err(|e| format!("{}", e))
    }

    /// Suspends a tab.
    pub fn suspend_tab(&self, tab_id: String) -> Result<(), String> {
        self.core.suspend_tab(tab_id).map_err(|e| format!("{}", e))
    }

    /// Resumes a suspended tab.
    pub fn resume_tab(&self, tab_id: String, url: String) -> Result<(), String> {
        self.core.resume_tab(tab_id, url).map_err(|e| format!("{}", e))
    }

    /// Inject CSS for ad blocking into a tab.
    pub fn inject_css(&self, tab_id: String, css: String) -> Result<(), String> {
        self.core.inject_css(tab_id, css).map_err(|e| format!("{}", e))
    }

    /// Inject JavaScript into a tab.
    pub fn inject_script(&self, tab_id: String, script: String) -> Result<(), String> {
        self.core.inject_script(tab_id, script).map_err(|e| format!("{}", e))
    }

    /// Get the URL of a tab.
    pub fn tab_url(&self, tab_id: String) -> Result<String, String> {
        self.core.tab_url(tab_id).map_err(|e| format!("{}", e))
    }

    /// Set the URL of a tab.
    pub fn set_tab_url(&self, tab_id: String, url: String) -> Result<(), String> {
        self.core.set_tab_url(tab_id, url).map_err(|e| format!("{}", e))
    }

    /// Cycles to the next tab.
    pub fn select_next_tab(&self) -> Result<String, String> {
        self.core.select_next_tab().map(|id| id.to_string()).map_err(|e| format!("{}", e))
    }

    /// Cycles to the previous tab.
    pub fn select_previous_tab(&self) -> Result<String, String> {
        self.core.select_previous_tab().map(|id| id.to_string()).map_err(|e| format!("{}", e))
    }

    /// Evaluates JavaScript in a tab and returns the result.
    pub fn eval_js(&self, tab_id: String, script: String) -> Result<String, String> {
        self.core.eval_js(tab_id, script).map_err(|e| format!("{}", e))
    }

    /// Gets the current settings.
    pub fn settings(&self) -> Settings {
        self.core.settings().clone()
    }

    /// Updates the search template.
    pub fn set_search_template(&self, template: String) -> Result<(), String> {
        self.core.set_search_template(&template).map_err(|e| format!("{}", e))
    }

    /// Clears browsing data for a selection and time range.
    pub fn clear_local_data(
        &self,
        selection: zynix_core::ClearDataSelection,
        range: zynix_core::TimeRange,
        now: i64,
    ) -> Result<zynix_core::ClearReport, String> {
        self.core
            .clear_local_data(selection, range, now)
            .map_err(|e| format!("{}", e))
    }

    /// Toggles the shield (ad blocking) for a site.
    pub fn toggle_shield(&self, site: String) -> Result<(), String> {
        self.core.toggle_shield(site).map_err(|e| format!("{}", e))
    }

    /// Gets the list of filter lists with their status.
    pub fn filter_lists(&self) -> Vec<String> {
        self.core
            .filter_lists()
            .into_iter()
            .map(|f| format!("{}: enabled={}", f.name, f.enabled))
            .collect()
    }

    /// Updates the filter update interval.
    pub fn set_filter_interval(&self, interval: String) -> Result<(), String> {
        self.core.set_filter_interval(&interval).map_err(|e| format!("{}", e))
    }

    /// Uploads a file via Prism (media, torrent, video page).
    pub fn upload_file(
        &self,
        url: String,
        source: zynix_core::DownloadSource,
        path: String,
    ) -> Result<(), String> {
        self.core
            .upload_file(url, source, path)
            .map_err(|e| format!("{}", e))
    }

    /// Download a file via Prism or WebView2 fallback.
    pub fn download_file(
        &self,
        url: String,
        source: zynix_core::DownloadSource,
        privacy: zynix_core::PrivacyMode,
    ) -> Result<String, String> {
        self.core
            .download_file(url, source, privacy)
            .map_err(|e| format!("{}", e))
    }
}

/// Shared state internal to the engine.
#[uniffi::export]
pub struct SharedState {
    /// SQLite database for persistence.
    db: zynix_core::BrowserDb,
    /// Current browser settings.
    settings: zynix_core::Settings,
    /// Filter manager for ad blocking.
    filter_manager: zynix_core::FilterManager,
    /// Download manager.
    download_mgr: zynix_core::DownloadManager,
}

#[uniffi::export]
impl SharedState {
    pub fn new(profile_dir: String) -> Result<Self, String> {
        let profile_path = std::path::Path::new(&profile_dir);
        std::fs::create_dir_all(profile_path).ok();
        let db_path = profile_path.join("browser.db");
        let db = zynix_core::BrowserDb::open(&db_path)
            .map_err(|e| format!("Failed to open database: {}", e))?;
        db.migrate().map_err(|e| format!("Migration failed: {}", e))?;
        db.seed_default_filter_lists().map_err(|e| format!("Seed failed: {}", e))?;

        let settings = db.load_settings().map_err(|e| format!("Load settings failed: {}", e))?;
        let filter_manager = zynix_core::FilterManager::new(zynix_core::Arc::new(db.clone()));
        let blocker = filter_manager.build_blocker().map_err(|e| format!("Blocker build failed: {}", e))?;
        let download_mgr = zynix_core::DownloadManager::new(
            zynix_core::downloads::mock::MockDownloadBackend::new(),
            Some(zynix_core::Arc::new(db.clone())),
            None,
        );

        Ok(Self {
            db,
            settings,
            filter_manager,
            download_mgr,
        })
    }
}