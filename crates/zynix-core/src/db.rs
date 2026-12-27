//! SQLite persistence for normal-mode browser data, with versioned migrations.
//!
//! Every write path for private-mode data is either rejected at the type level (history,
//! downloads) or simply never invoked (session snapshots exclude private windows by
//! construction). See [`crate::private_mode`].

use crate::bookmarks::parse_netscape_bookmarks;
use crate::error::{Result, ZynixError};
use crate::model::*;
use crate::private_mode::{NormalDownloadRecord, NormalHistoryVisit};
use crate::session::SessionSnapshot;
use crate::settings::Settings;
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::sync::Mutex;

/// A versioned schema migration. Versions are applied in ascending order inside a transaction.
pub struct Migration {
    pub version: i64,
    pub name: &'static str,
    pub sql: &'static str,
}

/// All migrations, in order. `PRAGMA user_version` tracks the last applied version.
pub const MIGRATIONS: &[Migration] = &[
    Migration {
        version: 1,
        name: "initial_browser_schema",
        sql: r#"
CREATE TABLE history (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    url         TEXT    NOT NULL UNIQUE,
    title       TEXT    NOT NULL DEFAULT '',
    visited_at  INTEGER NOT NULL,
    visit_count INTEGER NOT NULL DEFAULT 1
);
CREATE INDEX idx_history_visited_at ON history(visited_at DESC);

CREATE TABLE bookmarks (
    id       TEXT    PRIMARY KEY,
    url      TEXT    NOT NULL UNIQUE,
    title    TEXT    NOT NULL,
    folder   TEXT,
    added_at INTEGER NOT NULL,
    position INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX idx_bookmarks_position ON bookmarks(position, added_at);

CREATE TABLE settings (
    key   TEXT PRIMARY KEY,
    value TEXT NOT NULL
);

CREATE TABLE session_windows (
    id       INTEGER PRIMARY KEY AUTOINCREMENT,
    position INTEGER NOT NULL
);
CREATE TABLE session_tabs (
    id        INTEGER PRIMARY KEY AUTOINCREMENT,
    window_id INTEGER NOT NULL REFERENCES session_windows(id) ON DELETE CASCADE,
    position  INTEGER NOT NULL,
    url       TEXT    NOT NULL,
    selected  INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX idx_session_tabs_window ON session_tabs(window_id, position);

CREATE TABLE filter_lists (
    id       TEXT    PRIMARY KEY,
    name     TEXT    NOT NULL,
    url      TEXT    NOT NULL,
    builtin  INTEGER NOT NULL DEFAULT 0,
    enabled  INTEGER NOT NULL DEFAULT 1,
    position INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE filter_cache (
    list_id       TEXT    PRIMARY KEY REFERENCES filter_lists(id) ON DELETE CASCADE,
    content       TEXT    NOT NULL,
    etag          TEXT,
    last_modified TEXT,
    fetched_at    INTEGER NOT NULL,
    rule_count    INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE filter_status (
    list_id     TEXT    PRIMARY KEY REFERENCES filter_lists(id) ON DELETE CASCADE,
    status      TEXT    NOT NULL,
    last_updated INTEGER,
    rule_count  INTEGER NOT NULL DEFAULT 0,
    using_cache INTEGER NOT NULL DEFAULT 0,
    last_error  TEXT,
    final_url   TEXT
);

CREATE TABLE downloads (
    id          TEXT    PRIMARY KEY,
    url         TEXT    NOT NULL,
    file_name   TEXT    NOT NULL,
    save_dir    TEXT    NOT NULL,
    size        INTEGER,
    downloaded  INTEGER NOT NULL DEFAULT 0,
    status      TEXT    NOT NULL,
    source      TEXT    NOT NULL,
    created_at  INTEGER NOT NULL,
    finished_at INTEGER,
    error       TEXT
);
CREATE INDEX idx_downloads_created_at ON downloads(created_at DESC);

CREATE TABLE site_exceptions (
    site       TEXT    PRIMARY KEY,
    created_at INTEGER NOT NULL
);
"#,
    },
    Migration {
        version: 2,
        name: "filter_cache_final_url",
        sql: r#"
ALTER TABLE filter_cache ADD COLUMN final_url TEXT;
"#,
    },
];

/// Latest schema version known to this build.
pub fn latest_schema_version() -> i64 {
    MIGRATIONS.last().map(|m| m.version).unwrap_or(0)
}

/// Summary of a bookmark import.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ImportSummary {
    pub imported: usize,
    pub skipped_duplicates: usize,
}

/// A frequently visited site for the opt-in "Top visited sites" section of New Tab.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TopSite {
    pub url: String,
    pub title: String,
    pub visit_count: i64,
}

/// Thread-safe handle to the browser SQLite database.
pub struct BrowserDb {
    conn: Mutex<Connection>,
}

impl std::fmt::Debug for BrowserDb {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BrowserDb").finish_non_exhaustive()
    }
}

impl BrowserDb {
    /// Open (or create) the database file and run migrations.
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let conn = Connection::open(path)?;
        Self::from_conn(conn)
    }

    /// In-memory database for tests.
    pub fn open_in_memory() -> Result<Self> {
        let conn = Connection::open_in_memory()?;
        Self::from_conn(conn)
    }

    fn from_conn(conn: Connection) -> Result<Self> {
        conn.execute_batch("PRAGMA foreign_keys = ON; PRAGMA busy_timeout = 5000;")?;
        // WAL is a no-op error for in-memory databases; ignore failure there.
        let _ = conn.pragma_update(None, "journal_mode", "WAL");
        let _ = conn.pragma_update(None, "synchronous", "NORMAL");
        let db = Self {
            conn: Mutex::new(conn),
        };
        db.migrate()?;
        Ok(db)
    }

    /// Apply pending migrations. Each migration runs in its own transaction and updates
    /// `PRAGMA user_version` atomically.
    pub fn migrate(&self) -> Result<()> {
        let mut conn = self.conn.lock().unwrap();
        let current: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        if current > latest_schema_version() {
            return Err(ZynixError::Database(rusqlite::Error::InvalidQuery));
        }
        for migration in MIGRATIONS.iter().filter(|m| m.version > current) {
            let tx = conn.transaction()?;
            tx.execute_batch(migration.sql)?;
            tx.pragma_update(None, "user_version", migration.version)?;
            tx.commit()?;
            tracing::debug!(version = migration.version, name = migration.name, "applied migration");
        }
        Ok(())
    }

    /// Current schema version (`PRAGMA user_version`).
    pub fn schema_version(&self) -> Result<i64> {
        let conn = self.conn.lock().unwrap();
        Ok(conn.query_row("PRAGMA user_version", [], |r| r.get(0))?)
    }

    // ------------------------------------------------------------------ settings

    /// Load settings. Missing or unreadable documents fall back to defaults; invalid values are
    /// repaired by validating individual fields.
    pub fn load_settings(&self) -> Result<Settings> {
        let conn = self.conn.lock().unwrap();
        let raw: Option<String> = conn
            .query_row("SELECT value FROM settings WHERE key = 'settings'", [], |r| r.get(0))
            .optional()?;
        let mut settings = match raw {
            Some(json) => serde_json::from_str::<Settings>(&json).unwrap_or_default(),
            None => Settings::default(),
        };
        if settings.normalize().is_err() {
            settings = Settings::default();
        }
        Ok(settings)
    }

    /// Validate and persist the complete settings document.
    pub fn save_settings(&self, settings: &Settings) -> Result<()> {
        let mut normalized = settings.clone();
        normalized.normalize()?;
        let json = serde_json::to_string(&normalized)?;
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO settings(key, value) VALUES('settings', ?1)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![json],
        )?;
        Ok(())
    }

    /// Atomically load, modify, validate and save settings.
    pub fn update_settings<F>(&self, f: F) -> Result<Settings>
    where
        F: FnOnce(&mut Settings) -> Result<()>,
    {
        let mut settings = self.load_settings()?;
        f(&mut settings)?;
        settings.normalize()?;
        self.save_settings(&settings)?;
        Ok(settings)
    }

    // ------------------------------------------------------------------ history

    /// Insert or update a normal-mode history visit. Private visits cannot reach this method
    /// because [`NormalHistoryVisit`] cannot be constructed from private data.
    pub fn record_history(&self, visit: &NormalHistoryVisit) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO history(url, title, visited_at, visit_count) VALUES(?1, ?2, ?3, 1)
             ON CONFLICT(url) DO UPDATE SET
                 title = CASE WHEN excluded.title <> '' THEN excluded.title ELSE history.title END,
                 visited_at = excluded.visited_at,
                 visit_count = history.visit_count + 1",
            params![visit.url(), visit.title(), visit.visited_at()],
        )?;
        Ok(())
    }

    /// Most recent history entries first.
    pub fn history(&self, limit: usize, offset: usize) -> Result<Vec<HistoryEntry>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT id, url, title, visited_at, visit_count FROM history
             ORDER BY visited_at DESC, id DESC LIMIT ?1 OFFSET ?2",
        )?;
        let rows = stmt
            .query_map(params![limit as i64, offset as i64], row_to_history)?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// History entries at or after `cutoff_ms` (`None` = no cutoff).
    pub fn history_since(&self, cutoff_ms: Option<i64>, limit: usize) -> Result<Vec<HistoryEntry>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT id, url, title, visited_at, visit_count FROM history
             WHERE visited_at >= ?1 ORDER BY visited_at DESC, id DESC LIMIT ?2",
        )?;
        let rows = stmt
            .query_map(params![cutoff_ms.unwrap_or(i64::MIN), limit as i64], row_to_history)?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// Case-insensitive substring search over URL and title.
    pub fn search_history(&self, query: &str, limit: usize) -> Result<Vec<HistoryEntry>> {
        let pattern = format!("%{}%", escape_like(query.trim()));
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT id, url, title, visited_at, visit_count FROM history
             WHERE url LIKE ?1 ESCAPE '\\' OR title LIKE ?1 ESCAPE '\\'
             ORDER BY visit_count DESC, visited_at DESC LIMIT ?2",
        )?;
        let rows = stmt
            .query_map(params![pattern, limit as i64], row_to_history)?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// Delete history at or after `cutoff_ms` (`None` = all). Returns rows removed.
    pub fn clear_history(&self, cutoff_ms: Option<i64>) -> Result<usize> {
        let conn = self.conn.lock().unwrap();
        let n = match cutoff_ms {
            Some(cutoff) => conn.execute("DELETE FROM history WHERE visited_at >= ?1", params![cutoff])?,
            None => conn.execute("DELETE FROM history", [])?,
        };
        Ok(n)
    }

    /// Remove a single URL from history.
    pub fn delete_history_url(&self, url: &str) -> Result<bool> {
        let conn = self.conn.lock().unwrap();
        Ok(conn.execute("DELETE FROM history WHERE url = ?1", params![url])? > 0)
    }

    /// Most visited sites (opt-in New Tab section).
    pub fn top_visited(&self, limit: usize) -> Result<Vec<TopSite>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT url, title, visit_count FROM history
             ORDER BY visit_count DESC, visited_at DESC LIMIT ?1",
        )?;
        let rows = stmt
            .query_map(params![limit as i64], |r| {
                Ok(TopSite {
                    url: r.get(0)?,
                    title: r.get(1)?,
                    visit_count: r.get(2)?,
                })
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// Address-bar autocomplete from local bookmarks and normal-mode history. Private windows
    /// must not call this (their platform layer only calls `parse_address_input`).
    pub fn suggestions(&self, query: &str, limit: usize) -> Result<Vec<AddressSuggestion>> {
        let q = query.trim();
        if q.is_empty() || limit == 0 {
            return Ok(Vec::new());
        }
        let pattern = format!("%{}%", escape_like(q));
        let prefix = format!("{}%", escape_like(q));
        let conn = self.conn.lock().unwrap();
        let mut merged: Vec<AddressSuggestion> = Vec::new();
        let mut stmt = conn.prepare(
            "SELECT url, title FROM bookmarks
             WHERE url LIKE ?1 ESCAPE '\\' OR title LIKE ?1 ESCAPE '\\'
             ORDER BY CASE WHEN url LIKE ?2 ESCAPE '\\' OR title LIKE ?2 ESCAPE '\\' THEN 0 ELSE 1 END,
                      position, added_at DESC
             LIMIT ?3",
        )?;
        let bookmarks = stmt
            .query_map(params![pattern, prefix, limit as i64], |r| {
                Ok(AddressSuggestion {
                    url: r.get(0)?,
                    title: r.get(1)?,
                    is_bookmark: true,
                    visit_count: 0,
                })
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        merged.extend(bookmarks);

        let mut stmt = conn.prepare(
            "SELECT url, title, visit_count FROM history
             WHERE url LIKE ?1 ESCAPE '\\' OR title LIKE ?1 ESCAPE '\\'
             ORDER BY CASE WHEN url LIKE ?2 ESCAPE '\\' OR title LIKE ?2 ESCAPE '\\' THEN 0 ELSE 1 END,
                      visit_count DESC, visited_at DESC
             LIMIT ?3",
        )?;
        let history = stmt
            .query_map(params![pattern, prefix, limit as i64], |r| {
                Ok(AddressSuggestion {
                    url: r.get(0)?,
                    title: r.get(1)?,
                    is_bookmark: false,
                    visit_count: r.get(2)?,
                })
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        for h in history {
            if let Some(existing) = merged.iter_mut().find(|s| s.url == h.url) {
                if !existing.is_bookmark {
                    existing.visit_count = h.visit_count;
                }
            } else {
                merged.push(h);
            }
        }
        // Bookmarks first, then higher visit counts; stable within equal ranks.
        merged.sort_by(|a, b| {
            b.is_bookmark
                .cmp(&a.is_bookmark)
                .then(b.visit_count.cmp(&a.visit_count))
        });
        merged.truncate(limit);
        Ok(merged)
    }

    // ------------------------------------------------------------------ bookmarks

    /// Add a bookmark, or update the title/folder when the URL is already bookmarked.
    pub fn add_bookmark(&self, input: &NewBookmark) -> Result<Bookmark> {
        let url = validate_bookmark_url(&input.url)?;
        let title = {
            let t = input.title.trim();
            if t.is_empty() {
                fallback_bookmark_title(&url)
            } else {
                t.chars().take(512).collect()
            }
        };
        let folder = input
            .folder
            .as_ref()
            .map(|f| f.trim().to_string())
            .filter(|f| !f.is_empty());
        let conn = self.conn.lock().unwrap();
        let existing: Option<Bookmark> = conn
            .query_row(
                "SELECT id, url, title, folder, added_at FROM bookmarks WHERE url = ?1",
                params![url],
                row_to_bookmark,
            )
            .optional()?;
        if let Some(mut bm) = existing {
            conn.execute(
                "UPDATE bookmarks SET title = ?1, folder = ?2 WHERE id = ?3",
                params![title, folder, bm.id],
            )?;
            bm.title = title;
            bm.folder = folder;
            return Ok(bm);
        }
        let position: i64 = conn.query_row(
            "SELECT COALESCE(MAX(position), -1) + 1 FROM bookmarks",
            [],
            |r| r.get(0),
        )?;
        let bm = Bookmark {
            id: uuid::Uuid::new_v4().to_string(),
            url,
            title,
            folder,
            added_at: now_ms(),
        };
        conn.execute(
            "INSERT INTO bookmarks(id, url, title, folder, added_at, position)
             VALUES(?1, ?2, ?3, ?4, ?5, ?6)",
            params![bm.id, bm.url, bm.title, bm.folder, bm.added_at, position],
        )?;
        Ok(bm)
    }

    /// Remove a bookmark by id.
    pub fn remove_bookmark(&self, id: &str) -> Result<bool> {
        let conn = self.conn.lock().unwrap();
        Ok(conn.execute("DELETE FROM bookmarks WHERE id = ?1", params![id])? > 0)
    }

    /// All bookmarks in display order.
    pub fn bookmarks(&self) -> Result<Vec<Bookmark>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT id, url, title, folder, added_at FROM bookmarks ORDER BY position, added_at",
        )?;
        let rows = stmt
            .query_map([], row_to_bookmark)?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// Import already-parsed bookmarks, skipping URLs that are already bookmarked.
    pub fn import_bookmarks(&self, items: &[ImportedBookmark]) -> Result<ImportSummary> {
        let mut summary = ImportSummary::default();
        for item in items {
            let Ok(url) = validate_bookmark_url(&item.url) else {
                continue;
            };
            let exists: bool = {
                let conn = self.conn.lock().unwrap();
                conn.query_row(
                    "SELECT EXISTS(SELECT 1 FROM bookmarks WHERE url = ?1)",
                    params![url],
                    |r| r.get(0),
                )?
            };
            if exists {
                summary.skipped_duplicates += 1;
                continue;
            }
            let bm = NewBookmark {
                title: item.title.clone(),
                url,
                folder: item.folder.clone(),
            };
            // Preserve the original ADD_DATE when present.
            let added = self.add_bookmark(&bm)?;
            if let Some(ts) = item.added_at {
                let conn = self.conn.lock().unwrap();
                conn.execute(
                    "UPDATE bookmarks SET added_at = ?1 WHERE id = ?2",
                    params![ts.min(now_ms()), added.id],
                )?;
            }
            summary.imported += 1;
        }
        Ok(summary)
    }

    /// Parse Netscape bookmark HTML and import it.
    pub fn import_bookmark_html(&self, html: &str) -> Result<ImportSummary> {
        let parsed = parse_netscape_bookmarks(html)?;
        self.import_bookmarks(&parsed)
    }

    // ------------------------------------------------------------------ session

    /// Replace the persisted normal session. Only URLs, tab order and the selected tab index
    /// are stored (see [`SessionSnapshot`]).
    pub fn save_session(&self, snapshot: &SessionSnapshot) -> Result<()> {
        let snapshot = snapshot.clone().sanitize();
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction()?;
        tx.execute("DELETE FROM session_tabs", [])?;
        tx.execute("DELETE FROM session_windows", [])?;
        for (w_index, window) in snapshot.windows.iter().enumerate() {
            tx.execute(
                "INSERT INTO session_windows(position) VALUES(?1)",
                params![w_index as i64],
            )?;
            let window_id = tx.last_insert_rowid();
            for (t_index, tab) in window.tabs.iter().enumerate() {
                tx.execute(
                    "INSERT INTO session_tabs(window_id, position, url, selected) VALUES(?1, ?2, ?3, ?4)",
                    params![
                        window_id,
                        t_index as i64,
                        tab.url,
                        if t_index == window.selected { 1_i64 } else { 0_i64 }
                    ],
                )?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// Load the persisted normal session.
    pub fn load_session(&self) -> Result<SessionSnapshot> {
        let conn = self.conn.lock().unwrap();
        let mut windows = Vec::new();
        let mut wstmt = conn.prepare("SELECT id FROM session_windows ORDER BY position, id")?;
        let window_ids: Vec<i64> = wstmt
            .query_map([], |r| r.get(0))?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        let mut tstmt = conn.prepare(
            "SELECT url, selected FROM session_tabs WHERE window_id = ?1 ORDER BY position, id",
        )?;
        for window_id in window_ids {
            let rows: Vec<(String, i64)> = tstmt
                .query_map(params![window_id], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<std::result::Result<Vec<_>, _>>()?;
            let mut tabs = Vec::new();
            let mut selected = 0usize;
            for (index, (url, sel)) in rows.into_iter().enumerate() {
                if sel != 0 {
                    selected = index;
                }
                tabs.push(crate::session::PersistedTab { url });
            }
            windows.push(crate::session::PersistedWindow { tabs, selected });
        }
        Ok(SessionSnapshot { windows }.sanitize())
    }

    /// Forget the saved session entirely.
    pub fn clear_session(&self) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute("DELETE FROM session_tabs", [])?;
        conn.execute("DELETE FROM session_windows", [])?;
        Ok(())
    }

    // ------------------------------------------------------------------ filters

    /// Insert the three built-in filter lists if they do not exist yet (enabled by default).
    /// Existing rows are left untouched so user toggles survive upgrades.
    pub fn seed_default_filter_lists(&self) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        for (position, def) in crate::filters::default_filter_lists().into_iter().enumerate() {
            conn.execute(
                "INSERT OR IGNORE INTO filter_lists(id, name, url, builtin, enabled, position)
                 VALUES(?1, ?2, ?3, 1, ?4, ?5)",
                params![def.id, def.name, def.url, def.enabled as i64, position as i64],
            )?;
        }
        Ok(())
    }

    /// All filter list definitions in display order.
    pub fn filter_lists(&self) -> Result<Vec<FilterListDefinition>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT id, name, url, builtin, enabled, position FROM filter_lists
             ORDER BY position, id",
        )?;
        let rows = stmt
            .query_map([], |r| {
                Ok(FilterListDefinition {
                    id: r.get(0)?,
                    name: r.get(1)?,
                    url: r.get(2)?,
                    builtin: r.get::<_, i64>(3)? != 0,
                    enabled: r.get::<_, i64>(4)? != 0,
                    position: r.get(5)?,
                })
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// A single filter list definition.
    pub fn filter_list(&self, id: &str) -> Result<Option<FilterListDefinition>> {
        Ok(self.filter_lists()?.into_iter().find(|l| l.id == id))
    }

    /// Enable or disable a filter list.
    pub fn set_filter_enabled(&self, id: &str, enabled: bool) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        let n = conn.execute(
            "UPDATE filter_lists SET enabled = ?1 WHERE id = ?2",
            params![enabled as i64, id],
        )?;
        if n == 0 {
            return Err(ZynixError::FilterList(crate::error::FilterError::UnknownList(
                id.to_string(),
            )));
        }
        Ok(())
    }

    /// Add a custom HTTPS filter list. The URL is statically validated (HTTPS, no credentials,
    /// public host); redirect/destination checks happen at fetch time.
    pub fn add_custom_filter_list(&self, name: &str, url: &str) -> Result<FilterListDefinition> {
        let url = crate::filters::validate_list_url_static(url)?;
        let name = name.trim();
        if name.is_empty() || name.chars().count() > 100 {
            return Err(ZynixError::FilterList(crate::error::FilterError::InvalidList(
                "list name must be 1–100 characters".into(),
            )));
        }
        let conn = self.conn.lock().unwrap();
        let dup: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM filter_lists WHERE url = ?1)",
            params![url],
            |r| r.get(0),
        )?;
        if dup {
            return Err(ZynixError::FilterList(crate::error::FilterError::InvalidList(
                "a filter list with this URL already exists".into(),
            )));
        }
        let count: i64 = conn.query_row("SELECT COUNT(*) FROM filter_lists", [], |r| r.get(0))?;
        if count >= 64 {
            return Err(ZynixError::FilterList(crate::error::FilterError::InvalidList(
                "too many filter lists (limit 64)".into(),
            )));
        }
        let position: i64 = conn.query_row(
            "SELECT COALESCE(MAX(position), -1) + 1 FROM filter_lists",
            [],
            |r| r.get(0),
        )?;
        let def = FilterListDefinition {
            id: format!("custom-{}", uuid::Uuid::new_v4()),
            name: name.to_string(),
            url,
            builtin: false,
            enabled: true,
            position,
        };
        conn.execute(
            "INSERT INTO filter_lists(id, name, url, builtin, enabled, position)
             VALUES(?1, ?2, ?3, 0, 1, ?4)",
            params![def.id, def.name, def.url, def.position],
        )?;
        Ok(def)
    }

    /// Remove a custom filter list and its cache/status rows. Built-in lists cannot be removed.
    pub fn remove_custom_filter_list(&self, id: &str) -> Result<()> {
        let mut conn = self.conn.lock().unwrap();
        let builtin: Option<i64> = conn
            .query_row(
                "SELECT builtin FROM filter_lists WHERE id = ?1",
                params![id],
                |r| r.get(0),
            )
            .optional()?;
        match builtin {
            None => Err(ZynixError::FilterList(crate::error::FilterError::UnknownList(
                id.to_string(),
            ))),
            Some(1) => Err(ZynixError::FilterList(
                crate::error::FilterError::BuiltinCannotBeRemoved,
            )),
            Some(_) => {
                let tx = conn.transaction()?;
                tx.execute("DELETE FROM filter_cache WHERE list_id = ?1", params![id])?;
                tx.execute("DELETE FROM filter_status WHERE list_id = ?1", params![id])?;
                tx.execute("DELETE FROM filter_lists WHERE id = ?1", params![id])?;
                tx.commit()?;
                Ok(())
            }
        }
    }

    /// Cached last-known-good content for a list.
    pub fn filter_cache(&self, list_id: &str) -> Result<Option<FilterListCache>> {
        let conn = self.conn.lock().unwrap();
        let row = conn
            .query_row(
                "SELECT list_id, content, etag, last_modified, fetched_at, rule_count
                 FROM filter_cache WHERE list_id = ?1",
                params![list_id],
                |r| {
                    Ok(FilterListCache {
                        list_id: r.get(0)?,
                        content: r.get(1)?,
                        etag: r.get(2)?,
                        last_modified: r.get(3)?,
                        fetched_at: r.get(4)?,
                        rule_count: r.get::<_, i64>(5)? as u32,
                    })
                },
            )
            .optional()?;
        Ok(row)
    }

    /// Final URL recorded for a cached list (after HTTPS redirects).
    pub fn filter_cache_final_url(&self, list_id: &str) -> Result<Option<String>> {
        let conn = self.conn.lock().unwrap();
        Ok(conn
            .query_row(
                "SELECT final_url FROM filter_cache WHERE list_id = ?1",
                params![list_id],
                |r| r.get(0),
            )
            .optional()?
            .flatten())
    }

    /// Replace the cached valid content for a list.
    pub fn put_filter_cache(&self, cache: &FilterListCache, final_url: Option<&str>) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO filter_cache(list_id, content, etag, last_modified, fetched_at, rule_count, final_url)
             VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT(list_id) DO UPDATE SET
                 content = excluded.content, etag = excluded.etag,
                 last_modified = excluded.last_modified, fetched_at = excluded.fetched_at,
                 rule_count = excluded.rule_count, final_url = excluded.final_url",
            params![
                cache.list_id,
                cache.content,
                cache.etag,
                cache.last_modified,
                cache.fetched_at,
                cache.rule_count as i64,
                final_url
            ],
        )?;
        Ok(())
    }

    /// Record the outcome of the latest update attempt for a list.
    #[allow(clippy::too_many_arguments)]
    pub fn set_filter_status(
        &self,
        list_id: &str,
        status: FilterStatus,
        last_updated: Option<i64>,
        rule_count: u32,
        using_cache: bool,
        last_error: Option<&str>,
        final_url: Option<&str>,
    ) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO filter_status(list_id, status, last_updated, rule_count, using_cache, last_error, final_url)
             VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT(list_id) DO UPDATE SET
                 status = excluded.status, last_updated = excluded.last_updated,
                 rule_count = excluded.rule_count, using_cache = excluded.using_cache,
                 last_error = excluded.last_error, final_url = excluded.final_url",
            params![
                list_id,
                status.as_str(),
                last_updated,
                rule_count as i64,
                using_cache as i64,
                last_error,
                final_url
            ],
        )?;
        Ok(())
    }

    /// Filter list state joined with cache/status for the Settings UI.
    pub fn filter_states(&self) -> Result<Vec<FilterListState>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT l.id, l.name, l.url, l.builtin, l.enabled, l.position,
                    s.status, s.last_updated, s.rule_count, s.using_cache, s.last_error,
                    s.final_url, c.fetched_at, c.rule_count, c.final_url
             FROM filter_lists l
             LEFT JOIN filter_status s ON s.list_id = l.id
             LEFT JOIN filter_cache  c ON c.list_id = l.id
             ORDER BY l.position, l.id",
        )?;
        let rows = stmt
            .query_map([], |r| {
                let status: Option<String> = r.get(6)?;
                let s_last_updated: Option<i64> = r.get(7)?;
                let s_rule_count: Option<i64> = r.get(8)?;
                let s_using_cache: Option<i64> = r.get(9)?;
                let s_error: Option<String> = r.get(10)?;
                let s_final_url: Option<String> = r.get(11)?;
                let c_fetched_at: Option<i64> = r.get(12)?;
                let c_rule_count: Option<i64> = r.get(13)?;
                let c_final_url: Option<String> = r.get(14)?;
                let status = status
                    .as_deref()
                    .and_then(FilterStatus::parse)
                    .unwrap_or(FilterStatus::Idle);
                Ok(FilterListState {
                    id: r.get(0)?,
                    name: r.get(1)?,
                    url: r.get(2)?,
                    builtin: r.get::<_, i64>(3)? != 0,
                    enabled: r.get::<_, i64>(4)? != 0,
                    position: r.get(5)?,
                    status,
                    last_updated: s_last_updated.or(c_fetched_at),
                    rule_count: s_rule_count
                        .or(c_rule_count)
                        .unwrap_or(0)
                        .max(0) as u32,
                    using_cache: s_using_cache.map(|v| v != 0).unwrap_or(false),
                    last_error: s_error,
                    final_url: s_final_url.or(c_final_url),
                })
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// State of a single filter list.
    pub fn filter_state(&self, id: &str) -> Result<Option<FilterListState>> {
        Ok(self.filter_states()?.into_iter().find(|s| s.id == id))
    }

    /// Timestamp of the most recent successful list update (used for the startup due check).
    pub fn last_filter_success(&self) -> Result<Option<i64>> {
        let conn = self.conn.lock().unwrap();
        Ok(conn.query_row(
            "SELECT MAX(c.fetched_at) FROM filter_cache c
             JOIN filter_lists l ON l.id = c.list_id WHERE l.enabled = 1",
            [],
            |r| r.get(0),
        )?)
    }

    // ------------------------------------------------------------------ downloads

    /// Insert or update a persistent download record. Only [`NormalDownloadRecord`] is accepted.
    pub fn upsert_download_record(&self, record: &NormalDownloadRecord) -> Result<()> {
        let r = record.record();
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO downloads(id, url, file_name, save_dir, size, downloaded, status, source, created_at, finished_at, error)
             VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
             ON CONFLICT(id) DO UPDATE SET
                 url = excluded.url, file_name = excluded.file_name, save_dir = excluded.save_dir,
                 size = excluded.size, downloaded = excluded.downloaded, status = excluded.status,
                 source = excluded.source, created_at = excluded.created_at,
                 finished_at = excluded.finished_at, error = excluded.error",
            params![
                r.id,
                r.url,
                r.file_name,
                r.save_dir,
                r.size.map(|v| v.min(i64::MAX as u64) as i64),
                r.downloaded.min(i64::MAX as u64) as i64,
                r.status.as_str(),
                r.source.as_str(),
                r.created_at,
                r.finished_at,
                r.error
            ],
        )?;
        Ok(())
    }

    /// Download records, newest first.
    pub fn download_records(&self, limit: usize) -> Result<Vec<DownloadRecord>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT id, url, file_name, save_dir, size, downloaded, status, source, created_at, finished_at, error
             FROM downloads ORDER BY created_at DESC, id DESC LIMIT ?1",
        )?;
        let rows = stmt
            .query_map(params![limit as i64], row_to_download)?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// A single download record.
    pub fn download_record(&self, id: &str) -> Result<Option<DownloadRecord>> {
        let conn = self.conn.lock().unwrap();
        Ok(conn
            .query_row(
                "SELECT id, url, file_name, save_dir, size, downloaded, status, source, created_at, finished_at, error
                 FROM downloads WHERE id = ?1",
                params![id],
                row_to_download,
            )
            .optional()?)
    }

    /// Remove download-history records only (never touches files on disk).
    /// `cutoff_ms = None` removes everything.
    pub fn clear_download_records(&self, cutoff_ms: Option<i64>) -> Result<usize> {
        let conn = self.conn.lock().unwrap();
        let n = match cutoff_ms {
            Some(cutoff) => conn.execute("DELETE FROM downloads WHERE created_at >= ?1", params![cutoff])?,
            None => conn.execute("DELETE FROM downloads", [])?,
        };
        Ok(n)
    }

    /// Remove one download-history record (never touches the file on disk).
    pub fn delete_download_record(&self, id: &str) -> Result<bool> {
        let conn = self.conn.lock().unwrap();
        Ok(conn.execute("DELETE FROM downloads WHERE id = ?1", params![id])? > 0)
    }

    // ------------------------------------------------------------------ clear data

    /// Clear local (SQLite) browsing data for the given selection and time range.
    ///
    /// * `history` removes history rows visited within the range.
    /// * `downloads` removes download-history rows created within the range; files on disk are
    ///   never touched.
    /// * `cookies_site_data` and `cached_files` live in the web engine's storage rather than in
    ///   this database, so they are handled by the platform shell (WebView2 / Android WebView).
    pub fn clear_local_data(
        &self,
        selection: ClearDataSelection,
        range: TimeRange,
        now: i64,
    ) -> Result<ClearReport> {
        let cutoff = range.cutoff_ms(now);
        let mut report = ClearReport::default();
        if selection.history {
            report.history_removed = self.clear_history(cutoff)?;
        }
        if selection.downloads {
            report.downloads_removed = self.clear_download_records(cutoff)?;
        }
        Ok(report)
    }

    /// Remove every site shield exception (used by tests and by a "reset shields" action).
    pub fn clear_site_exceptions(&self) -> Result<usize> {
        let conn = self.conn.lock().unwrap();
        Ok(conn.execute("DELETE FROM site_exceptions", [])?)
    }

    // ------------------------------------------------------------------ shield exceptions

    /// Save a whole-site shield exception (local, persistent).
    pub fn add_site_exception(&self, site: &str) -> Result<()> {
        let site = site.trim().to_ascii_lowercase();
        if site.is_empty() || site.len() > 253 {
            return Err(ZynixError::InvalidUrl("invalid site exception".into()));
        }
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO site_exceptions(site, created_at) VALUES(?1, ?2)
             ON CONFLICT(site) DO NOTHING",
            params![site, now_ms()],
        )?;
        Ok(())
    }

    /// Remove a whole-site shield exception.
    pub fn remove_site_exception(&self, site: &str) -> Result<bool> {
        let conn = self.conn.lock().unwrap();
        Ok(conn.execute(
            "DELETE FROM site_exceptions WHERE site = ?1",
            params![site.trim().to_ascii_lowercase()],
        )? > 0)
    }

    /// All whole-site shield exceptions.
    pub fn site_exceptions(&self) -> Result<Vec<SiteException>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare("SELECT site, created_at FROM site_exceptions ORDER BY site")?;
        let rows = stmt
            .query_map([], |r| {
                Ok(SiteException {
                    site: r.get(0)?,
                    created_at: r.get(1)?,
                })
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// Whether the site is excepted from ad/tracker blocking.
    pub fn is_site_excepted(&self, site: &str) -> Result<bool> {
        let conn = self.conn.lock().unwrap();
        Ok(conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM site_exceptions WHERE site = ?1)",
            params![site.trim().to_ascii_lowercase()],
            |r| r.get(0),
        )?)
    }
}

fn escape_like(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if matches!(c, '%' | '_' | '\\') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

fn validate_bookmark_url(raw: &str) -> Result<String> {
    let trimmed = raw.trim();
    let parsed = url::Url::parse(trimmed)
        .map_err(|e| ZynixError::InvalidUrl(format!("invalid bookmark URL: {e}")))?;
    if !matches!(parsed.scheme(), "http" | "https") || parsed.host_str().is_none() {
        return Err(ZynixError::InvalidUrl(
            "bookmarks must use http:// or https://".into(),
        ));
    }
    Ok(parsed.to_string())
}

fn fallback_bookmark_title(url: &str) -> String {
    url::Url::parse(url)
        .ok()
        .map(|u| u.as_str().trim_start_matches("https://").trim_start_matches("http://").to_string())
        .unwrap_or_else(|| url.to_string())
}

fn row_to_history(r: &rusqlite::Row<'_>) -> rusqlite::Result<HistoryEntry> {
    Ok(HistoryEntry {
        id: r.get(0)?,
        url: r.get(1)?,
        title: r.get(2)?,
        visited_at: r.get(3)?,
        visit_count: r.get(4)?,
    })
}

fn row_to_bookmark(r: &rusqlite::Row<'_>) -> rusqlite::Result<Bookmark> {
    Ok(Bookmark {
        id: r.get(0)?,
        url: r.get(1)?,
        title: r.get(2)?,
        folder: r.get(3)?,
        added_at: r.get(4)?,
    })
}

fn row_to_download(r: &rusqlite::Row<'_>) -> rusqlite::Result<DownloadRecord> {
    let size: Option<i64> = r.get(4)?;
    let downloaded: i64 = r.get(5)?;
    let status: String = r.get(6)?;
    let source: String = r.get(7)?;
    Ok(DownloadRecord {
        id: r.get(0)?,
        url: r.get(1)?,
        file_name: r.get(2)?,
        save_dir: r.get(3)?,
        size: size.map(|v| v.max(0) as u64),
        downloaded: downloaded.max(0) as u64,
        status: DownloadStatus::parse(&status).unwrap_or(DownloadStatus::Failed),
        source: DownloadSource::parse(&source).unwrap_or(DownloadSource::Direct),
        created_at: r.get(8)?,
        finished_at: r.get(9)?,
        error: r.get(10)?,
    })
}
