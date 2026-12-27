//! Typed error hierarchy for Zynix's shared browser core.

use thiserror::Error;

/// Convenience alias used across the crate.
pub type Result<T> = std::result::Result<T, ZynixError>;

/// Top-level error type for browser-domain operations.
#[derive(Debug, Error)]
pub enum ZynixError {
    #[error("database error: {0}")]
    Database(#[from] rusqlite::Error),
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("serialization error: {0}")]
    Serde(#[from] serde_json::Error),
    #[error("invalid URL: {0}")]
    InvalidUrl(String),
    #[error("invalid search template: {0}")]
    InvalidSearchTemplate(String),
    /// Attempted to write private-mode data into a persistent repository.
    #[error("private browsing data cannot be persisted: {0}")]
    PrivateDataPersistence(&'static str),
    #[error("bookmark import failed: {0}")]
    BookmarkImport(String),
    #[error("filter list error: {0}")]
    FilterList(#[from] FilterError),
    #[error("download error: {0}")]
    Download(#[from] DownloadError),
    #[error("not found: {0}")]
    NotFound(String),
    #[error("invalid settings: {0}")]
    InvalidSettings(String),
    #[error("session error: {0}")]
    Session(String),
    #[error("operation cancelled")]
    Cancelled,
}

/// Errors raised by filter-list management, fetching and parsing.
#[derive(Debug, Clone, Error, PartialEq, Eq)]
pub enum FilterError {
    #[error("filter list URL must use https:// (got {0})")]
    HttpsOnly(String),
    #[error("filter list URL must not contain credentials")]
    CredentialsNotAllowed,
    #[error("filter list URL is not a public destination: {0}")]
    NonPublicDestination(String),
    #[error("filter list redirect limit ({0}) exceeded")]
    TooManyRedirects(u32),
    #[error("filter list exceeded the {limit} byte download cap")]
    TooLarge { limit: usize },
    #[error("filter list exceeded the rule/parse limit: {0}")]
    TooManyRules(String),
    #[error("filter list could not be parsed: {0}")]
    Parse(String),
    #[error("filter list is not valid HTTPS text: {0}")]
    InvalidContent(String),
    #[error("network error: {0}")]
    Network(String),
    #[error("invalid filter list: {0}")]
    InvalidList(String),
    #[error("unknown filter list: {0}")]
    UnknownList(String),
    #[error("built-in filter lists cannot be removed")]
    BuiltinCannotBeRemoved,
    #[error("could not persist filter list configuration: {0}")]
    Persistence(String),
    #[error("filter list update cancelled")]
    Cancelled,
}

/// Errors raised by the download subsystem.
#[derive(Debug, Clone, Error, PartialEq, Eq)]
pub enum DownloadError {
    #[error("download backend rejected the job: {0}")]
    Rejected(String),
    #[error("unsupported download source: {0}")]
    UnsupportedSource(String),
    #[error("download failed: {0}")]
    Failed(String),
    #[error("unknown download: {0}")]
    UnknownDownload(String),
    #[error("operation not supported by this backend: {0}")]
    Unsupported(String),
    #[error("a duplicate download is already active for this job")]
    DuplicateJob,
    #[error("private downloads require an explicit user-chosen destination")]
    PrivateDestinationRequired,
    #[error("download cancelled")]
    Cancelled,
    #[error("I/O error: {0}")]
    Io(String),
}
