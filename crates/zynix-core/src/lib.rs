//! # zynix-core
//!
//! Platform-neutral browser domain logic shared by the Zynix Windows shell (Slint + WebView2)
//! and the Zynix Android shell (Kotlin + Android System WebView, via UniFFI):
//!
//! * typed models for tabs, windows, navigation state, bookmarks, history, settings, filter
//!   lists, downloads, sessions and internal `zynix://` routes ([`model`]);
//! * SQLite persistence with versioned migrations ([`db`]);
//! * URL / search parsing with HTTPS-only search templates ([`url`]);
//! * Netscape bookmark import ([`bookmarks`]);
//! * normal session persistence — URLs, tab order and selected tab only ([`session`]);
//! * private-mode data-flow types that cannot enter persistent storage ([`private_mode`]);
//! * filter-list management and adblock-rust content blocking ([`filters`]);
//! * the platform-neutral [`DownloadBackend`] trait, job manager, mocks and the real Prism
//!   backend ([`downloads`]);
//! * inactive-tab suspension policy ([`suspension`]).
//!
//! Nothing in this crate depends on WebView2, Android WebView, Slint or any other UI toolkit.

pub mod bookmarks;
pub mod db;
pub mod downloads;
pub mod error;
pub mod filters;
pub mod model;
pub mod private_mode;
pub mod session;
pub mod settings;
pub mod suspension;
pub mod url;

pub use db::{BrowserDb, MIGRATIONS, latest_schema_version};
pub use downloads::{
    BackendProgress, DownloadBackend, DownloadJob, DownloadManager, DownloadNotice,
    DownloadNoticeKind, DownloadStartRequest, FallbackRequest, PrismDownloadBackend, WaitOutcome,
    mirror_delete_from_prism_db, mirror_job_to_prism_db,
};
pub use error::{DownloadError, FilterError, Result, ZynixError};
pub use filters::{ContentBlocker, FilterManager, MAX_FILTER_LIST_BYTES, MAX_FILTER_RULES_PER_LIST};
pub use model::*;
pub use private_mode::{
    NormalDownloadRecord, NormalHistoryVisit, PrivateDownloadJob, PrivateDownloadRegistry,
};
pub use session::{PersistedTab, PersistedWindow, SessionSnapshot};
pub use settings::{
    AnimationPreference, AppearanceSettings, FilterUpdateInterval, Settings, StartupMode,
    TabLayout, ThemePreference,
};
pub use url::{
    AddressAction, DEFAULT_SEARCH_TEMPLATE, build_search_url, display_url, parse_address_input,
    validate_search_template,
};
