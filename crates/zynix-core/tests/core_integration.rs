//! Integration tests for the public `zynix_core` API: migrations against a real SQLite file,
//! persistence across reopen, private-mode non-persistence, bookmark import, session rules,
//! filter cache fallback and the download manager wired to a mock backend.

use std::sync::Arc;
use std::time::Duration;
use zynix_core::downloads::mock::MockDownloadBackend;
use zynix_core::downloads::{DownloadNoticeKind, DownloadStartRequest};
use zynix_core::{
    AddressAction, BrowserDb, ClearDataSelection, ContentBlocker, DownloadError, DownloadManager,
    DownloadSource, DownloadStatus, FilterError, FilterManager, FilterStatus,
    InternalRoute, NormalHistoryVisit, PrivacyMode, SessionSnapshot, Settings, StartupMode,
    TabLayout, TimeRange, Window,
};
use zynix_core::filters::FetchedFilter;

fn visit(url: &str, title: &str, ts: i64) -> NormalHistoryVisit {
    NormalHistoryVisit::from_parts(PrivacyMode::Normal, url, title, ts).unwrap()
}

fn download_request(id: &str, url: &str, dir: &std::path::Path) -> DownloadStartRequest {
    DownloadStartRequest {
        id: id.to_string(),
        url: url.to_string(),
        file_name: None,
        save_dir: dir.to_path_buf(),
        source: DownloadSource::Direct,
        privacy: PrivacyMode::Normal,
        destination_chosen_by_user: false,
        cookies: Some("sid=secret".into()),
        referer: None,
        user_agent: None,
        headers: Vec::new(),
        suggested_size: None,
    }
}

#[test]
fn fresh_database_is_at_latest_schema_version() {
    let db = BrowserDb::open_in_memory().unwrap();
    assert_eq!(db.schema_version().unwrap(), zynix_core::latest_schema_version());
    assert!(zynix_core::latest_schema_version() >= 1);
}

#[test]
fn version_one_database_upgrades_in_place_preserving_rows() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("browser.db");
    {
        // Simulate a database created by the first release (schema v1, no filter_cache.final_url).
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute_batch(zynix_core::MIGRATIONS[0].sql).unwrap();
        conn.pragma_update(None, "user_version", 1).unwrap();
        conn.execute(
            "INSERT INTO history(url, title, visited_at, visit_count) VALUES('https://v1.example/', 'V1', 42, 1)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO filter_lists(id, name, url, builtin, enabled, position) VALUES('easylist', 'EasyList', 'https://easylist.to/easylist/easylist.txt', 1, 1, 0)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO filter_cache(list_id, content, fetched_at, rule_count) VALUES('easylist', '||ads.example^', 100, 1)",
            [],
        )
        .unwrap();
    }

    let db = BrowserDb::open(&path).unwrap();
    assert_eq!(db.schema_version().unwrap(), 2);
    // Existing rows survived the upgrade.
    let history = db.history(10, 0).unwrap();
    assert_eq!(history.len(), 1);
    assert_eq!(history[0].url, "https://v1.example/");
    let cache = db.filter_cache("easylist").unwrap().unwrap();
    assert_eq!(cache.content, "||ads.example^");
    // The v2 column exists and accepts writes.
    db.put_filter_cache(&cache, Some("https://easylist.to/easylist/easylist.txt"))
        .unwrap();
    assert_eq!(
        db.filter_cache_final_url("easylist").unwrap().as_deref(),
        Some("https://easylist.to/easylist/easylist.txt")
    );
    // Reopening is idempotent.
    drop(db);
    let db = BrowserDb::open(&path).unwrap();
    assert_eq!(db.schema_version().unwrap(), 2);
    assert_eq!(db.history(10, 0).unwrap().len(), 1);
}

#[test]
fn settings_history_bookmarks_and_filters_persist_across_reopen() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("browser.db");
    {
        let db = BrowserDb::open(&path).unwrap();
        let mut settings = db.load_settings().unwrap();
        assert_eq!(settings.startup, StartupMode::Continue, "default startup mode");
        assert_eq!(settings.appearance.tab_layout, TabLayout::Horizontal);
        assert!(!settings.new_tab.show_top_visited, "top visited off by default");
        settings.startup = StartupMode::NewTab;
        settings.appearance.tab_layout = TabLayout::Vertical;
        settings.appearance.accent_color = Some("#7c5cff".into());
        db.save_settings(&settings).unwrap();
        let updated = db
            .update_settings(|s| {
                s.appearance.compact_toolbar = true;
                Ok(())
            })
            .unwrap();
        assert!(updated.appearance.compact_toolbar);
        assert_eq!(updated.startup, StartupMode::NewTab);

        let _ = db.add_bookmark(&zynix_core::NewBookmark {
            title: "Example".into(),
            url: "https://example.com/".into(),
            folder: Some("Reading".into()),
        })
        .unwrap();
        db.record_history(&visit("https://example.com/", "Example", 1_000))
            .unwrap();
        // Visiting the same URL again bumps the visit count and latest timestamp.
        db.record_history(&visit("https://example.com/", "Example 2", 2_000))
            .unwrap();
        db.record_history(&visit("https://other.example/", "Other", 3_000))
            .unwrap();

        db.seed_default_filter_lists().unwrap();
        db.add_custom_filter_list("My list", "https://lists.example.org/custom.txt")
            .unwrap();
        db.set_filter_enabled("easyprivacy", false).unwrap();
        db.add_site_exception("news.example.com").unwrap();
    }
    let db = BrowserDb::open(&path).unwrap();
    let settings = db.load_settings().unwrap();
    assert_eq!(settings.startup, StartupMode::NewTab);
    assert_eq!(settings.appearance.tab_layout, TabLayout::Vertical);
    assert_eq!(settings.appearance.accent_color.as_deref(), Some("#7C5CFF"));
    assert!(settings.appearance.compact_toolbar);
    assert_eq!(db.bookmarks().unwrap().len(), 1);
    let history = db.history(10, 0).unwrap();
    assert_eq!(history.len(), 2);
    let ex = history.iter().find(|h| h.url == "https://example.com/").unwrap();
    assert_eq!(ex.visit_count, 2);
    assert_eq!(ex.visited_at, 2_000);
    let lists = db.filter_lists().unwrap();
    assert_eq!(lists.len(), 4);
    assert!(!lists.iter().find(|l| l.id == "easyprivacy").unwrap().enabled);
    assert!(lists.iter().any(|l| !l.builtin && l.name == "My list"));
    assert!(db.is_site_excepted("news.example.com").unwrap());
}

#[test]
fn private_mode_data_cannot_enter_persistence_apis() {
    // Type-level guard: private visits and private download records are rejected before DB I/O.
    assert!(NormalHistoryVisit::from_parts(
        PrivacyMode::Private,
        "https://secret.example/",
        "Secret",
        1
    )
    .is_err());
    let record = zynix_core::DownloadRecord {
        id: "p".into(),
        url: "https://secret.example/file.zip".into(),
        file_name: "file.zip".into(),
        save_dir: "C:/Users/me/Desktop".into(),
        size: None,
        downloaded: 0,
        status: DownloadStatus::Active,
        source: DownloadSource::Direct,
        created_at: 1,
        finished_at: None,
        error: None,
    };
    assert!(zynix_core::NormalDownloadRecord::new(PrivacyMode::Private, record).is_err());

    // Session snapshots never include private windows, private tabs or internal new-tab URLs.
    let mut normal = Window::with_new_tab(PrivacyMode::Normal);
    let normal_tab = normal.open_url("https://normal.example/a");
    normal.open_url("https://normal.example/b");
    normal.select(&normal_tab);
    normal.privacy = PrivacyMode::Normal;
    let mut private = Window::with_new_tab(PrivacyMode::Private);
    private.open_url("https://private.example/secret");
    let snapshot = SessionSnapshot::from_windows(&[normal.clone(), private.clone()]);
    // The normal window contributes its New Tab and two web URLs; the private window contributes
    // nothing at all.
    assert_eq!(snapshot.tab_count(), 3);
    let json = serde_json::to_string(&snapshot).unwrap();
    assert!(!json.contains("private.example"));
    assert!(!json.contains("secret"));
    assert_eq!(snapshot.windows.len(), 1);
    // Restoring produces normal windows with only URLs; web tabs stay suspended (never live
    // webviews) and the native New Tab needs no webview.
    let restored = zynix_core::session::restore_windows(&snapshot);
    assert_eq!(restored.len(), 1);
    assert!(restored.iter().all(|w| w.privacy == PrivacyMode::Normal));
    assert!(restored[0]
        .tabs
        .iter()
        .filter(|t| t.internal_route().is_none())
        .all(|t| t.suspended));
    assert!(restored[0].tabs.iter().all(|t| t.needs_webview() == false));
    assert_eq!(restored[0].tabs.len(), 3);
}

#[test]
fn session_roundtrip_persists_only_urls_order_and_selection() {
    let db = BrowserDb::open_in_memory().unwrap();
    let mut w = Window::with_new_tab(PrivacyMode::Normal);
    // Native zynix:// pages are restorable by URL like web pages; open two web URLs and one
    // more internal page in addition to the New Tab.
    let a = w.open_url("https://a.example/one");
    let b = w.open_url("https://b.example/two");
    let _settings = w.open_url(InternalRoute::Settings.url());
    w.tab_mut(&a).unwrap().title = "Private title not persisted".into();
    w.select(&b);
    // Move b (index 2) to the front: [b, newtab, a, settings].
    assert!(w.move_tab(2, 0));
    let snapshot = SessionSnapshot::from_windows(&[w.clone()]);
    db.save_session(&snapshot).unwrap();
    let loaded = db.load_session().unwrap();
    assert_eq!(loaded.tab_count(), 4);
    let tabs: Vec<&str> = loaded.windows[0].tabs.iter().map(|t| t.url.as_str()).collect();
    assert_eq!(
        tabs,
        vec![
            "https://b.example/two",
            "zynix://newtab",
            "https://a.example/one",
            "zynix://settings"
        ]
    );
    assert_eq!(loaded.windows[0].selected, 0);
    let json = serde_json::to_string(&loaded).unwrap();
    assert!(!json.contains("Private title"));
    assert!(!json.contains("title"));
    assert!(!json.contains("favicon"));
    // A second snapshot replaces the first entirely.
    let mut single = Window::new(PrivacyMode::Normal);
    single.open_url("https://only.example/");
    db.save_session(&SessionSnapshot::from_windows(&[single])).unwrap();
    assert_eq!(db.load_session().unwrap().tab_count(), 1);
    db.clear_session().unwrap();
    assert!(db.load_session().unwrap().is_empty());
}

#[test]
fn netscape_bookmark_import_adds_new_and_skips_duplicates() {
    let db = BrowserDb::open_in_memory().unwrap();
    let html = r#"<!DOCTYPE NETSCAPE-Bookmark-file-1>
<META HTTP-EQUIV="Content-Type" CONTENT="text/html; charset=UTF-8">
<TITLE>Bookmarks</TITLE>
<H1>Bookmarks</H1>
<DL><p>
    <DT><H3 ADD_DATE="1700000000">Reading</H3>
    <DL><p>
        <DT><A HREF="https://example.com/?a=1&amp;b=2" ADD_DATE="1700000001">Example &amp; Co</A>
        <DT><A HREF="https://rust-lang.org/" ADD_DATE="1700000002">Rust</A>
        <DT><A HREF="javascript:alert(1)" ADD_DATE="1700000003">Bad</A>
        <DT><A HREF="https://rust-lang.org/" ADD_DATE="1700000004">Rust duplicate</A>
    </DL><p>
</DL><p>"#;
    // Duplicates inside the file are collapsed by the parser; duplicates against already-saved
    // bookmarks are counted as skipped by the importer. The `javascript:` link is dropped.
    let summary = db.import_bookmark_html(html).unwrap();
    assert_eq!(summary.imported, 2);
    assert_eq!(summary.skipped_duplicates, 0);
    let bookmarks = db.bookmarks().unwrap();
    assert_eq!(bookmarks.len(), 2);
    let example = bookmarks.iter().find(|b| b.url.starts_with("https://example.com/")).unwrap();
    assert_eq!(example.title, "Example & Co");
    assert_eq!(example.folder.as_deref(), Some("Reading"));
    assert_eq!(example.url, "https://example.com/?a=1&b=2");
    assert!(bookmarks.iter().all(|b| !b.url.contains("javascript")));
    // Importing again adds nothing.
    let again = db.import_bookmark_html(html).unwrap();
    assert_eq!(again.imported, 0);
    assert_eq!(again.skipped_duplicates, 2);
    // Imported bookmarks appear in address-bar autocomplete alongside history.
    db.record_history(&visit("https://rust-lang.org/", "Rust", 5)).unwrap();
    let suggestions = db.suggestions("rust", 10).unwrap();
    assert!(suggestions.iter().any(|s| s.url == "https://rust-lang.org/"));
    assert!(suggestions.iter().any(|s| s.title.contains("Rust")));
}

#[test]
fn filter_cache_fallback_survives_database_reopen() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("browser.db");
    let db = Arc::new(BrowserDb::open(&path).unwrap());
    db.seed_default_filter_lists().unwrap();
    let mgr = FilterManager::new(db.clone());
    let good = "! Title: Test\n||ads.example^\npage.example.org##.ad-slot\n";
    let state = mgr
        .apply_fetch_result(
            "easylist",
            Ok(FetchedFilter {
                content: Some(good.to_string()),
                not_modified: false,
                final_url: "https://easylist.to/easylist/easylist.txt".into(),
                etag: Some("\"v1\"".into()),
                last_modified: None,
                rule_count: 3,
            }),
        )
        .unwrap();
    assert_eq!(state.status, FilterStatus::UpToDate);
    // Oversized body is rejected by validation without touching the cache.
    let failure = mgr
        .apply_fetch_result(
            "easylist",
            Err(FilterError::TooLarge {
                limit: zynix_core::MAX_FILTER_LIST_BYTES,
            }),
        )
        .unwrap();
    assert_eq!(failure.status, FilterStatus::CachedFallback);
    assert!(failure.using_cache);
    assert!(failure.last_error.unwrap().contains("byte download cap"));
    assert_eq!(failure.last_updated, state.last_updated);
    drop(mgr);
    drop(db);

    // Reopen: cache and fallback status are still there, and a blocker builds from the cache.
    let db = Arc::new(BrowserDb::open(&path).unwrap());
    let state = db.filter_state("easylist").unwrap().unwrap();
    assert_eq!(state.status, FilterStatus::CachedFallback);
    assert!(state.using_cache);
    let mgr = FilterManager::new(db);
    let blocker = mgr.build_blocker().unwrap();
    assert_eq!(blocker.list_count(), 1);
    assert!(blocker.should_block(
        "https://ads.example/banner.js",
        "https://page.example.org/article",
        "script",
        "GET"
    ));
    // A cosmetic script is generated for a page that has cosmetic rules, and only there.
    let script = blocker.content_script_for_url("https://page.example.org/").unwrap();
    assert!(script.contains(".ad-slot"));
    assert!(blocker.content_script_for_url("zynix://settings").is_none());
}

#[test]
fn shield_exception_roundtrips_through_database_and_blocker() {
    let db = Arc::new(BrowserDb::open_in_memory().unwrap());
    db.seed_default_filter_lists().unwrap();
    let mgr = FilterManager::new(db.clone());
    mgr.apply_fetch_result(
        "easylist",
        Ok(FetchedFilter {
            content: Some("||ads.example^\n".into()),
            not_modified: false,
            final_url: "https://easylist.to/easylist/easylist.txt".into(),
            etag: None,
            last_modified: None,
            rule_count: 1,
        }),
    )
    .unwrap();
    let blocker = mgr.build_blocker().unwrap();
    assert!(blocker.should_block("https://ads.example/x", "https://site.example/", "script", "GET"));
    // The shell toggles the shield: persist exception and update the live blocker.
    db.add_site_exception("site.example").unwrap();
    blocker.set_site_excepted("site.example", true);
    assert!(!blocker.should_block("https://ads.example/x", "https://site.example/", "script", "GET"));
    // Subdomains of the excepted site are covered, unrelated sites are not.
    assert!(!blocker.should_block("https://ads.example/x", "https://www.site.example/", "script", "GET"));
    assert!(blocker.should_block("https://ads.example/x", "https://other.example/", "script", "GET"));
    // Removing the exception restores blocking.
    db.remove_site_exception("site.example").unwrap();
    let rebuilt = mgr.build_blocker().unwrap();
    assert!(rebuilt.should_block("https://ads.example/x", "https://site.example/", "script", "GET"));
}

#[test]
fn window_tab_operations_cover_duplicate_reorder_and_close_last() {
    let mut w = Window::with_new_tab(PrivacyMode::Normal);
    // Native new tab present, no webview needed.
    assert!(w.tabs[0].internal_route().is_some());
    assert!(!w.tabs[0].needs_webview());
    let a = w.open_url("https://a.example/");
    let b = w.open_url("https://b.example/");
    let c = w.open_url("https://c.example/");
    assert_eq!(w.tabs.len(), 4);
    assert_eq!(w.selected_tab.as_deref(), Some(c.as_str()));

    // Duplicate inserts right after the original and selects the copy.
    let dup = w.duplicate_tab(&a).unwrap();
    let ids: Vec<&str> = w.tabs.iter().map(|t| t.id.as_str()).collect();
    let a_idx = ids.iter().position(|id| *id == a).unwrap();
    assert_eq!(ids[a_idx + 1], dup);
    assert_eq!(w.selected_tab.as_deref(), Some(dup.as_str()));
    assert_eq!(w.tab(&dup).unwrap().url, "https://a.example/");

    // Reorder: selection follows the tab id.
    assert!(w.move_tab(0, 2));
    assert_eq!(w.tabs[2].url, "zynix://newtab");
    assert_eq!(w.selected_tab.as_deref(), Some(dup.as_str()));
    assert!(!w.move_tab(0, 99));

    // Ctrl+Tab style next/previous wrap around.
    let first = w.tabs[0].id.clone();
    w.select(&first);
    assert_eq!(w.select_previous(), Some(w.tabs.last().unwrap().id.clone()));
    assert_eq!(w.select_next(), Some(first.clone()));

    // Closing the selected tab selects a neighbour; closing every tab asks to close the window.
    let before = w.tabs.len();
    assert_eq!(w.close_tab(first.as_str()), zynix_core::CloseTabOutcome::Closed);
    assert_eq!(w.tabs.len(), before - 1);
    assert!(w.selected_tab.is_some());
    let remaining: Vec<String> = w.tabs.iter().map(|t| t.id.clone()).collect();
    for (i, id) in remaining.iter().enumerate() {
        let outcome = w.close_tab(id);
        if i + 1 == remaining.len() {
            assert_eq!(outcome, zynix_core::CloseTabOutcome::WindowShouldClose);
        } else {
            assert_eq!(outcome, zynix_core::CloseTabOutcome::Closed);
        }
    }
    assert!(w.tabs.is_empty());
    assert_eq!(w.close_tab("missing"), zynix_core::CloseTabOutcome::NotFound);
    let _ = (b, c);
}

#[test]
fn clear_data_honours_selection_and_range_without_touching_bookmarks_or_files() {
    let db = BrowserDb::open_in_memory().unwrap();
    let now = 10_000_000_000_i64;
    let day = 24 * 3600 * 1000;
    db.record_history(&visit("https://today.example/", "Today", now - 1000))
        .unwrap();
    db.record_history(&visit("https://week.example/", "Week", now - 3 * day))
        .unwrap();
    db.record_history(&visit("https://month.example/", "Month", now - 20 * day))
        .unwrap();
    db.add_bookmark(&zynix_core::NewBookmark {
        title: "Keep".into(),
        url: "https://keep.example/".into(),
        folder: None,
    })
    .unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let downloaded_file = tmp.path().join("keep.bin");
    std::fs::write(&downloaded_file, b"data").unwrap();
    let mut record = zynix_core::DownloadRecord {
        id: "d-old".into(),
        url: "https://files.example/old.bin".into(),
        file_name: "old.bin".into(),
        save_dir: tmp.path().to_string_lossy().to_string(),
        size: Some(4),
        downloaded: 4,
        status: DownloadStatus::Completed,
        source: DownloadSource::Direct,
        created_at: now - 20 * day,
        finished_at: Some(now - 20 * day),
        error: None,
    };
    db.upsert_download_record(&zynix_core::NormalDownloadRecord::new(PrivacyMode::Normal, record.clone()).unwrap())
        .unwrap();
    record.id = "d-new".into();
    record.created_at = now - 1000;
    record.finished_at = Some(now - 1000);
    db.upsert_download_record(&zynix_core::NormalDownloadRecord::new(PrivacyMode::Normal, record).unwrap())
        .unwrap();

    // Clear history + download records from the last 24 hours only.
    let report = db
        .clear_local_data(
            ClearDataSelection {
                history: true,
                downloads: true,
                ..Default::default()
            },
            TimeRange::Last24Hours,
            now,
        )
        .unwrap();
    assert_eq!(report.history_removed, 1);
    assert_eq!(report.downloads_removed, 1);
    let remaining: Vec<String> = db.history(10, 0).unwrap().into_iter().map(|h| h.url).collect();
    assert_eq!(remaining.len(), 2);
    assert!(!remaining.contains(&"https://today.example/".to_string()));
    assert_eq!(db.bookmarks().unwrap().len(), 1, "bookmarks are never cleared");
    assert!(db.download_record("d-old").unwrap().is_some());
    assert!(db.download_record("d-new").unwrap().is_none());
    assert!(downloaded_file.exists(), "clearing download history keeps files");

    // Empty selection removes nothing.
    let report = db
        .clear_local_data(
            ClearDataSelection {
                history: false,
                cookies_site_data: false,
                cached_files: false,
                downloads: false,
            },
            TimeRange::AllTime,
            now,
        )
        .unwrap();
    assert_eq!(report.history_removed, 0);
    assert_eq!(report.downloads_removed, 0);
    // Clear everything.
    let report = db
        .clear_local_data(
            ClearDataSelection {
                history: true,
                downloads: true,
                ..Default::default()
            },
            TimeRange::AllTime,
            now,
        )
        .unwrap();
    assert_eq!(report.history_removed, 2);
    assert_eq!(report.downloads_removed, 1);
    assert!(db.history(10, 0).unwrap().is_empty());
    assert!(db.download_record("d-old").unwrap().is_none());
}

#[test]
fn settings_defaults_and_validation() {
    let s = Settings::default();
    assert_eq!(s.startup, StartupMode::Continue);
    assert_eq!(s.filters.update_interval.as_str(), "24h");
    assert_eq!(s.suspension.idle_minutes, 12);
    assert!(s.suspension.enabled);
    assert!(s.address_bar.hide_https_when_unfocused);
    assert!(!s.new_tab.show_top_visited);
    assert!(s.first_run.import_banner_dismissed == false);
    s.validate().unwrap();
    let mut bad = Settings::default();
    assert!(bad.set_search_template("http://insecure.example/?q={query}").is_err());
    assert!(bad.set_search_template("https://ok.example/?q={query}").is_ok());
    assert!(bad.set_accent_color(Some("red")).is_err());
    assert!(bad.set_accent_color(Some("#a1b2c3")).is_ok());
    assert_eq!(bad.appearance.accent_color.as_deref(), Some("#A1B2C3"));
    // Startup filter due check: never updated is due; within interval is not.
    let mut s = Settings::default();
    let now = 1_000_000_000_i64;
    assert!(s.filter_update_due(None, now));
    assert!(!s.filter_update_due(Some(now - 1000), now));
    assert!(s.filter_update_due(Some(now - 25 * 3600 * 1000), now));
    s.filters.update_interval = zynix_core::FilterUpdateInterval::Days7;
    assert!(!s.filter_update_due(Some(now - 25 * 3600 * 1000), now));
    assert!(s.filter_update_due(Some(now - 8 * 24 * 3600 * 1000), now));
    s.filters.update_interval = zynix_core::FilterUpdateInterval::ManualOnly;
    assert!(!s.filter_update_due(None, now));
    // Clear-on-exit settings.
    let mut s = Settings::default();
    assert!(!s.clear_on_exit_active());
    s.clear_on_exit.enabled = true;
    assert!(s.clear_on_exit_active());
    s.clear_on_exit.time_range = TimeRange::LastHour;
    assert_eq!(s.clear_on_exit_range(), TimeRange::LastHour);
}

#[test]
fn address_parsing_stays_https_only_for_searches() {
    let template = zynix_core::DEFAULT_SEARCH_TEMPLATE;
    match zynix_core::parse_address_input("zynix browser privacy", template).unwrap() {
        AddressAction::Search { query, url } => {
            assert_eq!(query, "zynix browser privacy");
            assert_eq!(url.scheme(), "https");
        }
        other => panic!("unexpected {other:?}"),
    }
    match zynix_core::parse_address_input("zynix://bookmarks", template).unwrap() {
        AddressAction::Internal(InternalRoute::Bookmarks) => {}
        other => panic!("unexpected {other:?}"),
    }
    // Corrupted HTTP template cannot be used to build a search URL.
    assert!(zynix_core::build_search_url("http://evil.example/?q={query}", "x").is_err());
    // Unfocused address bar hides https:// only for ordinary HTTPS URLs.
    assert_eq!(
        zynix_core::display_url("https://example.com/a", false, true),
        "example.com/a"
    );
    assert_eq!(
        zynix_core::display_url("http://example.com/a", false, true),
        "http://example.com/a"
    );
    assert_eq!(
        zynix_core::display_url("https://example.com/a", true, true),
        "https://example.com/a"
    );
}

#[tokio::test]
async fn download_manager_falls_back_once_and_persists_only_normal_jobs() {
    let tmp = tempfile::tempdir().unwrap();
    let db = Arc::new(BrowserDb::open(tmp.path().join("browser.db")).unwrap());
    let backend = MockDownloadBackend::new();
    let mgr = DownloadManager::new(backend.clone(), Some(db.clone()), None);
    let out = tmp.path().join("out");
    std::fs::create_dir_all(&out).unwrap();

    // Normal job, never reports total: shown as unknown size until the backend knows.
    let job = mgr
        .start(download_request("n1", "https://files.example/report.pdf", &out))
        .await
        .unwrap();
    assert_eq!(job.file_name, "report.pdf");
    assert_eq!(job.size, None);
    // Duplicate start while active is rejected and never reaches the backend twice.
    assert_eq!(
        mgr.start(download_request("n1", "https://files.example/report.pdf", &out))
            .await
            .unwrap_err(),
        DownloadError::DuplicateJob
    );
    assert_eq!(
        backend.ops().iter().filter(|o| o.starts_with("start:")).count(),
        1
    );

    backend.test_advance("n1", 2048, Some(4096));
    let progressed = mgr.refresh_progress("n1").await.unwrap();
    assert_eq!(progressed.downloaded, 2048);
    assert_eq!(progressed.size, Some(4096));
    backend.test_fail("n1", "connection reset by peer");
    for _ in 0..200 {
        if mgr.job("n1").map(|j| j.status == DownloadStatus::Failed).unwrap_or(false) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let failed = mgr.job("n1").unwrap();
    assert!(failed.fallback_required);
    let fallbacks = mgr.take_fallback_requests();
    assert_eq!(fallbacks.len(), 1);
    assert_eq!(fallbacks[0].job_id, "n1");
    assert_eq!(fallbacks[0].save_dir, out);
    assert!(mgr.take_fallback_requests().is_empty());
    // Partial data was removed via cancel(delete_partial=true).
    assert!(backend.ops().iter().any(|o| o == "cancel:n1:true"));
    // Only one persisted job row exists for the failed job.
    assert_eq!(db.download_records(50).unwrap().len(), 1);
    assert_eq!(db.download_record("n1").unwrap().unwrap().status, DownloadStatus::Failed);

    // Backend rejection at start leaves no job and no row; the caller falls back to webview.
    backend.reject_url("reject.example", DownloadError::Rejected("unsupported".into()));
    let err = mgr
        .start(download_request("n2", "https://reject.example/x.bin", &out))
        .await
        .unwrap_err();
    assert!(matches!(err, DownloadError::Rejected(_)));
    assert!(mgr.job("n2").is_none());
    assert!(db.download_record("n2").unwrap().is_none());

    // Private download: requires a chosen destination, stays in memory only.
    let mut private_req = download_request("p1", "https://files.example/secret.zip", &out);
    private_req.privacy = PrivacyMode::Private;
    assert_eq!(
        mgr.start(private_req.clone()).await.unwrap_err(),
        DownloadError::PrivateDestinationRequired
    );
    private_req.destination_chosen_by_user = true;
    mgr.start(private_req).await.unwrap();
    backend.test_complete("p1", out.join("secret.zip"), 10);
    for _ in 0..200 {
        if mgr.job("p1").map(|j| j.status == DownloadStatus::Completed).unwrap_or(false) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert_eq!(mgr.job("p1").unwrap().status, DownloadStatus::Completed);
    assert!(db.download_record("p1").unwrap().is_none());
    let notices = mgr.take_notices();
    assert!(notices.iter().any(|n| n.kind == DownloadNoticeKind::Failed && n.job_id == "n1"));
    assert!(notices.iter().any(|n| n.kind == DownloadNoticeKind::Completed && n.job_id == "p1" && n.privacy == PrivacyMode::Private));

    // Shutdown cleans up the remaining private job metadata without persisting it.
    mgr.purge_private().await;
    assert!(mgr.private_jobs().is_empty());
    assert!(db.download_record("p1").unwrap().is_none());
    mgr.shutdown().await;
}

#[test]
fn empty_blocker_is_safe() {
    let blocker = ContentBlocker::empty();
    assert!(!blocker.should_block("https://ads.example/a.js", "https://site.example/", "script", "GET"));
    assert!(blocker.content_script_for_url("https://site.example/").is_none());
}
