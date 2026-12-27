//! Typed domain models shared by the Windows shell, the Android shell and tests.
//!
//! Nothing in this module depends on WebView2, Android WebView or any other platform type.

use serde::{Deserialize, Serialize};
use url::Url;

pub type TabId = String;
pub type WindowId = String;
pub type DownloadId = String;
pub type BookmarkId = String;

/// Milliseconds since the Unix epoch (UTC).
pub fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

/// Whether a window/tab/download lives in the persistent normal profile or in an isolated,
/// non-persistent private profile.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum PrivacyMode {
    #[default]
    Normal,
    Private,
}

impl PrivacyMode {
    pub fn is_private(self) -> bool {
        matches!(self, PrivacyMode::Private)
    }

    pub fn is_normal(self) -> bool {
        matches!(self, PrivacyMode::Normal)
    }
}

/// Internal `zynix://` pages rendered natively (never with a WebView).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InternalRoute {
    NewTab,
    Settings,
    Bookmarks,
    History,
    Downloads,
}

impl InternalRoute {
    pub const ALL: [InternalRoute; 5] = [
        InternalRoute::NewTab,
        InternalRoute::Settings,
        InternalRoute::Bookmarks,
        InternalRoute::History,
        InternalRoute::Downloads,
    ];

    /// Canonical `zynix://` address.
    pub fn url(self) -> &'static str {
        match self {
            InternalRoute::NewTab => "zynix://newtab",
            InternalRoute::Settings => "zynix://settings",
            InternalRoute::Bookmarks => "zynix://bookmarks",
            InternalRoute::History => "zynix://history",
            InternalRoute::Downloads => "zynix://downloads",
        }
    }

    /// Human-readable page title.
    pub fn title(self) -> &'static str {
        match self {
            InternalRoute::NewTab => "New Tab",
            InternalRoute::Settings => "Settings",
            InternalRoute::Bookmarks => "Bookmarks",
            InternalRoute::History => "History",
            InternalRoute::Downloads => "Downloads",
        }
    }

    /// Parse a `zynix://` address. Host matching is ASCII case-insensitive, a trailing slash is
    /// tolerated, and queries/fragments are rejected so stray input never aliases a native page.
    pub fn parse(input: &str) -> Option<Self> {
        let trimmed = input.trim();
        let lower = trimmed.to_ascii_lowercase();
        let rest = lower.strip_prefix("zynix://")?;
        let rest = rest.strip_suffix('/').unwrap_or(rest);
        if rest.contains(['/', '?', '#']) {
            return None;
        }
        match rest {
            "newtab" => Some(InternalRoute::NewTab),
            "settings" => Some(InternalRoute::Settings),
            "bookmarks" => Some(InternalRoute::Bookmarks),
            "history" => Some(InternalRoute::History),
            "downloads" => Some(InternalRoute::Downloads),
            _ => None,
        }
    }

    /// Parse a parsed [`Url`].
    pub fn from_url(url: &Url) -> Option<Self> {
        if !url.scheme().eq_ignore_ascii_case("zynix") {
            return None;
        }
        if url.query().is_some() || url.fragment().is_some() {
            return None;
        }
        let host = url.host_str()?;
        if url.path() != "" && url.path() != "/" {
            return None;
        }
        match host.to_ascii_lowercase().as_str() {
            "newtab" => Some(InternalRoute::NewTab),
            "settings" => Some(InternalRoute::Settings),
            "bookmarks" => Some(InternalRoute::Bookmarks),
            "history" => Some(InternalRoute::History),
            "downloads" => Some(InternalRoute::Downloads),
            _ => None,
        }
    }
}

/// A single browser tab. Suspended tabs keep only this metadata: the platform shell destroys
/// the webview controller and recreates it from `url` when the tab is activated.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Tab {
    pub id: TabId,
    pub window_id: WindowId,
    pub privacy: PrivacyMode,
    /// Current URL, or a `zynix://` route for native pages.
    pub url: String,
    pub title: String,
    pub favicon_url: Option<String>,
    pub loading: bool,
    pub can_go_back: bool,
    pub can_go_forward: bool,
    /// True only for HTTPS pages without a certificate error.
    pub secure: bool,
    /// True when the page was loaded with an invalid certificate (kept visible in the UI).
    pub certificate_error: bool,
    /// Renderer crashed; the platform shell shows the in-tab crash message.
    pub crashed: bool,
    /// True while the platform webview controller has been released to save memory.
    pub suspended: bool,
    /// True while the page reports audio playback (never suspended).
    pub playing_audio: bool,
    pub created_at: i64,
    pub last_active_at: i64,
}

impl Tab {
    pub fn new(window_id: impl Into<String>, privacy: PrivacyMode, url: impl Into<String>) -> Self {
        let now = now_ms();
        let url = url.into();
        let route = InternalRoute::parse(&url);
        let secure = route.is_none() && is_https_url(&url);
        Self {
            id: uuid::Uuid::new_v4().to_string(),
            window_id: window_id.into(),
            privacy,
            title: route.map(|r| r.title().to_string()).unwrap_or_default(),
            url,
            favicon_url: None,
            loading: false,
            can_go_back: false,
            can_go_forward: false,
            secure,
            certificate_error: false,
            crashed: false,
            suspended: false,
            playing_audio: false,
            created_at: now,
            last_active_at: now,
        }
    }

    /// A fresh normal New Tab.
    pub fn new_tab(window_id: impl Into<String>, privacy: PrivacyMode) -> Self {
        Self::new(window_id, privacy, InternalRoute::NewTab.url())
    }

    /// Internal route if this tab shows a native Zynix page.
    pub fn internal_route(&self) -> Option<InternalRoute> {
        InternalRoute::parse(&self.url)
    }

    /// Whether this tab needs a platform WebView. Native New Tab, Settings, Bookmarks, History and
    /// Downloads pages never create a WebView.
    pub fn needs_webview(&self) -> bool {
        self.internal_route().is_none() && !self.suspended && !self.crashed
    }

    /// Update the URL and reset navigation flags that belong to the previous document.
    pub fn set_url(&mut self, url: impl Into<String>) {
        let url = url.into();
        if let Some(route) = InternalRoute::parse(&url) {
            self.url = route.url().to_string();
            self.title = route.title().to_string();
            self.loading = false;
            self.secure = false;
            self.favicon_url = None;
        } else {
            self.secure = is_https_url(&url) && !self.certificate_error;
            self.url = url;
        }
        self.crashed = false;
        self.last_active_at = now_ms();
    }

    /// Apply a title reported by the web engine (ignored for native pages, which own their title).
    pub fn set_title(&mut self, title: &str) {
        if self.internal_route().is_none() {
            let t = title.trim();
            if !t.is_empty() {
                self.title = t.to_string();
            }
        }
    }
}

/// True when `url` parses and uses `https`.
pub fn is_https_url(url: &str) -> bool {
    Url::parse(url).map(|u| u.scheme() == "https").unwrap_or(false)
}

/// Outcome of closing a tab in a window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CloseTabOutcome {
    /// Tab removed; other tabs remain.
    Closed,
    /// The last tab of the window was closed; the window itself must close.
    WindowShouldClose,
    /// No tab with that id exists in the window.
    NotFound,
}

/// A browser window and its ordered tabs. Private windows are a separate value with
/// [`PrivacyMode::Private`] and are never written to session storage.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Window {
    pub id: WindowId,
    pub privacy: PrivacyMode,
    pub focused: bool,
    pub tabs: Vec<Tab>,
    pub selected_tab: Option<TabId>,
}

impl Window {
    pub fn new(privacy: PrivacyMode) -> Self {
        Self {
            id: uuid::Uuid::new_v4().to_string(),
            privacy,
            focused: false,
            tabs: Vec::new(),
            selected_tab: None,
        }
    }

    /// A window containing one New Tab.
    pub fn with_new_tab(privacy: PrivacyMode) -> Self {
        let mut w = Self::new(privacy);
        w.open_new_tab();
        w
    }

    /// Open a New Tab at the end of the strip and select it.
    pub fn open_new_tab(&mut self) -> TabId {
        let tab = Tab::new_tab(self.id.clone(), self.privacy);
        let id = tab.id.clone();
        self.tabs.push(tab);
        self.selected_tab = Some(id.clone());
        id
    }

    /// Open a URL in a new tab at the end of the strip and select it. Returns the new tab id.
    pub fn open_url(&mut self, url: impl Into<String>) -> TabId {
        let mut tab = Tab::new(self.id.clone(), self.privacy, url);
        let id = tab.id.clone();
        tab.last_active_at = now_ms();
        self.tabs.push(tab);
        self.selected_tab = Some(id.clone());
        id
    }

    /// Insert an existing tab (used by "open pop-up as new tab" and window hand-off).
    pub fn insert_tab(&mut self, mut tab: Tab, select: bool) -> TabId {
        tab.window_id = self.id.clone();
        tab.privacy = self.privacy;
        let id = tab.id.clone();
        self.tabs.push(tab);
        if select {
            self.selected_tab = Some(id.clone());
        }
        id
    }

    pub fn tab(&self, id: &str) -> Option<&Tab> {
        self.tabs.iter().find(|t| t.id == id)
    }

    pub fn tab_mut(&mut self, id: &str) -> Option<&mut Tab> {
        self.tabs.iter_mut().find(|t| t.id == id)
    }

    pub fn selected_index(&self) -> Option<usize> {
        let id = self.selected_tab.as_deref()?;
        self.tabs.iter().position(|t| t.id == id)
    }

    pub fn selected(&self) -> Option<&Tab> {
        self.selected_index().and_then(|i| self.tabs.get(i))
    }

    pub fn selected_mut(&mut self) -> Option<&mut Tab> {
        let i = self.selected_index()?;
        self.tabs.get_mut(i)
    }

    /// Select a tab by id. Returns true when the selection changed.
    pub fn select(&mut self, id: &str) -> bool {
        if self.tabs.iter().any(|t| t.id == id) && self.selected_tab.as_deref() != Some(id) {
            self.selected_tab = Some(id.to_string());
            if let Some(tab) = self.tab_mut(id) {
                tab.last_active_at = now_ms();
            }
            true
        } else {
            false
        }
    }

    /// Select the next tab, wrapping around (used by Ctrl+Tab).
    pub fn select_next(&mut self) -> Option<TabId> {
        if self.tabs.is_empty() {
            return None;
        }
        let next = match self.selected_index() {
            Some(i) => (i + 1) % self.tabs.len(),
            None => 0,
        };
        let id = self.tabs[next].id.clone();
        self.select(&id);
        Some(id)
    }

    /// Select the previous tab, wrapping around.
    pub fn select_previous(&mut self) -> Option<TabId> {
        if self.tabs.is_empty() {
            return None;
        }
        let prev = match self.selected_index() {
            Some(i) => (i + self.tabs.len() - 1) % self.tabs.len(),
            None => 0,
        };
        let id = self.tabs[prev].id.clone();
        self.select(&id);
        Some(id)
    }

    /// Close a tab. Closing the last tab asks the caller to close the window.
    pub fn close_tab(&mut self, id: &str) -> CloseTabOutcome {
        let Some(index) = self.tabs.iter().position(|t| t.id == id) else {
            return CloseTabOutcome::NotFound;
        };
        let was_selected = self.selected_tab.as_deref() == Some(id);
        self.tabs.remove(index);
        if self.tabs.is_empty() {
            self.selected_tab = None;
            return CloseTabOutcome::WindowShouldClose;
        }
        if was_selected {
            let next = index.min(self.tabs.len() - 1);
            let next_id = self.tabs[next].id.clone();
            self.selected_tab = Some(next_id.clone());
            if let Some(tab) = self.tab_mut(&next_id) {
                tab.last_active_at = now_ms();
            }
        }
        CloseTabOutcome::Closed
    }

    /// Duplicate a tab right after the original and select the duplicate. Pinned tabs are out of
    /// scope for v1. A suspended tab's duplicate starts fresh (not suspended) at the same URL.
    pub fn duplicate_tab(&mut self, id: &str) -> Option<TabId> {
        let index = self.tabs.iter().position(|t| t.id == id)?;
        let source = self.tabs[index].clone();
        let mut copy = Tab::new(self.id.clone(), self.privacy, source.url.clone());
        copy.title = if copy.internal_route().is_some() {
            copy.title.clone()
        } else {
            source.title.clone()
        };
        copy.favicon_url = source.favicon_url.clone();
        copy.secure = source.secure;
        copy.certificate_error = source.certificate_error;
        copy.can_go_back = false;
        copy.can_go_forward = false;
        let new_id = copy.id.clone();
        self.tabs.insert(index + 1, copy);
        self.selected_tab = Some(new_id.clone());
        Some(new_id)
    }

    /// Move a tab from one index to another (drag-to-reorder). Selection follows the tab id.
    pub fn move_tab(&mut self, from: usize, to: usize) -> bool {
        let len = self.tabs.len();
        if from >= len || to >= len || from == to {
            return false;
        }
        let tab = self.tabs.remove(from);
        self.tabs.insert(to, tab);
        true
    }

    /// Returns true when this window is private.
    pub fn is_private(&self) -> bool {
        self.privacy.is_private()
    }
}

/// Snapshot of the active document's navigation state, used by the Slint shell.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NavigationState {
    pub url: String,
    pub title: String,
    pub can_go_back: bool,
    pub can_go_forward: bool,
    pub is_loading: bool,
    pub secure: bool,
    pub certificate_error: bool,
    pub is_internal: bool,
    pub privacy: PrivacyMode,
}

impl NavigationState {
    pub fn from_tab(tab: &Tab) -> Self {
        Self {
            url: tab.url.clone(),
            title: tab.title.clone(),
            can_go_back: tab.can_go_back,
            can_go_forward: tab.can_go_forward,
            is_loading: tab.loading,
            secure: tab.secure,
            certificate_error: tab.certificate_error,
            is_internal: tab.internal_route().is_some(),
            privacy: tab.privacy,
        }
    }

    pub fn empty(privacy: PrivacyMode) -> Self {
        Self {
            url: String::new(),
            title: String::new(),
            can_go_back: false,
            can_go_forward: false,
            is_loading: false,
            secure: false,
            certificate_error: false,
            is_internal: false,
            privacy,
        }
    }
}

/// A saved bookmark (normal mode only).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Bookmark {
    pub id: BookmarkId,
    pub title: String,
    pub url: String,
    pub folder: Option<String>,
    pub added_at: i64,
}

/// Input for creating a bookmark.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NewBookmark {
    pub title: String,
    pub url: String,
    pub folder: Option<String>,
}

/// A history row stored in SQLite (normal mode only).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryEntry {
    pub id: i64,
    pub url: String,
    pub title: String,
    pub visited_at: i64,
    pub visit_count: i64,
}

/// One address-bar suggestion from local bookmarks and normal-mode history.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AddressSuggestion {
    pub url: String,
    pub title: String,
    pub is_bookmark: bool,
    pub visit_count: i64,
}

/// A bookmark imported from Netscape bookmark HTML before it is stored.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportedBookmark {
    pub title: String,
    pub url: String,
    pub folder: Option<String>,
    pub added_at: Option<i64>,
}

/// A persisted download-history record (normal mode only; private jobs are never represented by
/// this type and can never reach the database).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DownloadRecord {
    pub id: DownloadId,
    pub url: String,
    pub file_name: String,
    pub save_dir: String,
    pub size: Option<u64>,
    pub downloaded: u64,
    pub status: DownloadStatus,
    pub source: DownloadSource,
    pub created_at: i64,
    pub finished_at: Option<i64>,
    pub error: Option<String>,
}

/// Lifecycle status of a download job.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DownloadStatus {
    Pending,
    Active,
    Paused,
    Completed,
    Failed,
    Cancelled,
}

impl DownloadStatus {
    pub fn is_terminal(self) -> bool {
        matches!(
            self,
            DownloadStatus::Completed | DownloadStatus::Failed | DownloadStatus::Cancelled
        )
    }

    pub fn as_str(self) -> &'static str {
        match self {
            DownloadStatus::Pending => "pending",
            DownloadStatus::Active => "active",
            DownloadStatus::Paused => "paused",
            DownloadStatus::Completed => "completed",
            DownloadStatus::Failed => "failed",
            DownloadStatus::Cancelled => "cancelled",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "pending" => DownloadStatus::Pending,
            "active" => DownloadStatus::Active,
            "paused" => DownloadStatus::Paused,
            "completed" => DownloadStatus::Completed,
            "failed" => DownloadStatus::Failed,
            "cancelled" => DownloadStatus::Cancelled,
            _ => return None,
        })
    }
}

/// How a download was routed to a backend.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum DownloadSource {
    /// A standard file download intercepted from the webview (routed through prism-engine).
    #[default]
    Direct,
    /// A direct HLS/DASH/audio/video URL explicitly handed to Prism by the user.
    Media,
    /// A magnet link or .torrent URL explicitly handed to Prism by the user.
    Torrent,
    /// A supported video page handed to Prism's yt-dlp integration by the user.
    VideoPage,
}

impl DownloadSource {
    pub fn as_str(self) -> &'static str {
        match self {
            DownloadSource::Direct => "direct",
            DownloadSource::Media => "media",
            DownloadSource::Torrent => "torrent",
            DownloadSource::VideoPage => "video_page",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "direct" => DownloadSource::Direct,
            "media" => DownloadSource::Media,
            "torrent" => DownloadSource::Torrent,
            "video_page" => DownloadSource::VideoPage,
            _ => return None,
        })
    }
}

/// Current status of a filter list.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum FilterStatus {
    /// Never fetched or not yet attempted.
    #[default]
    Idle,
    /// A fetch is currently in flight.
    Updating,
    /// The last update succeeded.
    UpToDate,
    /// The last update failed but the last valid cached list is still active.
    CachedFallback,
    /// No cached list exists and the last update failed.
    Failed,
}

impl FilterStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            FilterStatus::Idle => "idle",
            FilterStatus::Updating => "updating",
            FilterStatus::UpToDate => "up_to_date",
            FilterStatus::CachedFallback => "cached_fallback",
            FilterStatus::Failed => "failed",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "idle" => FilterStatus::Idle,
            "updating" => FilterStatus::Updating,
            "up_to_date" => FilterStatus::UpToDate,
            "cached_fallback" => FilterStatus::CachedFallback,
            "failed" => FilterStatus::Failed,
            _ => return None,
        })
    }
}

/// A built-in or custom filter list definition.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FilterListDefinition {
    pub id: String,
    pub name: String,
    /// Custom lists always have an HTTPS URL. Built-in lists carry their canonical URL too.
    pub url: String,
    pub builtin: bool,
    pub enabled: bool,
    pub position: i64,
}

/// The cached, last-known-good text of a filter list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FilterListCache {
    pub list_id: String,
    pub content: String,
    pub etag: Option<String>,
    pub last_modified: Option<String>,
    pub fetched_at: i64,
    pub rule_count: u32,
}

/// Filter list state presented to the UI next to "Update now".
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FilterListState {
    pub id: String,
    pub name: String,
    pub url: String,
    pub builtin: bool,
    pub enabled: bool,
    pub position: i64,
    pub status: FilterStatus,
    pub last_updated: Option<i64>,
    pub rule_count: u32,
    /// True when `rule_count` / `last_updated` come from a still-active cached copy.
    pub using_cache: bool,
    pub last_error: Option<String>,
    /// True when the source URL was updated after a redirect chain that stayed HTTPS end to end.
    pub final_url: Option<String>,
}

/// Time range for "Clear browsing data".
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum TimeRange {
    LastHour,
    Last24Hours,
    Last7Days,
    #[default]
    Last4Weeks,
    AllTime,
}

impl TimeRange {
    pub const ALL: [TimeRange; 5] = [
        TimeRange::LastHour,
        TimeRange::Last24Hours,
        TimeRange::Last7Days,
        TimeRange::Last4Weeks,
        TimeRange::AllTime,
    ];

    /// Cutoff timestamp in ms; `None` means "everything".
    pub fn cutoff_ms(self, now: i64) -> Option<i64> {
        match self {
            TimeRange::LastHour => Some(now - 60 * 60 * 1000),
            TimeRange::Last24Hours => Some(now - 24 * 60 * 60 * 1000),
            TimeRange::Last7Days => Some(now - 7 * 24 * 60 * 60 * 1000),
            TimeRange::Last4Weeks => Some(now - 28 * 24 * 60 * 60 * 1000),
            TimeRange::AllTime => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            TimeRange::LastHour => "last_hour",
            TimeRange::Last24Hours => "last_24_hours",
            TimeRange::Last7Days => "last_7_days",
            TimeRange::Last4Weeks => "last_4_weeks",
            TimeRange::AllTime => "all_time",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "last_hour" => TimeRange::LastHour,
            "last_24_hours" => TimeRange::Last24Hours,
            "last_7_days" => TimeRange::Last7Days,
            "last_4_weeks" => TimeRange::Last4Weeks,
            "all_time" => TimeRange::AllTime,
            _ => return None,
        })
    }
}

/// Checkboxes for clearing browsing data.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ClearDataSelection {
    pub history: bool,
    pub cookies_site_data: bool,
    pub cached_files: bool,
    pub downloads: bool,
}

impl Default for ClearDataSelection {
    fn default() -> Self {
        Self {
            history: true,
            cookies_site_data: false,
            cached_files: false,
            downloads: false,
        }
    }
}

impl ClearDataSelection {
    pub fn any(&self) -> bool {
        self.history || self.cookies_site_data || self.cached_files || self.downloads
    }
}

/// Result of clearing local (SQLite) data for a selection/time range.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ClearReport {
    pub history_removed: usize,
    pub downloads_removed: usize,
}

/// A persisted form of the selection for settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct ClearOnExitSettings {
    pub enabled: bool,
    pub selection: ClearDataSelection,
    pub time_range: TimeRange,
}

/// A whole-site shield exception (persisted, normal profile only because there is only one
/// shield configuration shared by normal and private windows).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SiteException {
    pub site: String,
    pub created_at: i64,
}
