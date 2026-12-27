//! Normal session persistence.
//!
//! A [`SessionSnapshot`] contains only window/tab order, URLs and the selected tab. It never
//! contains private windows or tabs, titles, favicons, form contents, scroll positions, cookies
//! or history. [`SessionSnapshot::from_windows`] skips every private window by construction.

use crate::model::{InternalRoute, PrivacyMode, Window};
use serde::{Deserialize, Serialize};
use url::Url;

/// Upper bound per window, to bound startup restore work even on a tampered database.
pub const MAX_RESTORED_TABS_PER_WINDOW: usize = 100;
/// Upper bound on restored windows.
pub const MAX_RESTORED_WINDOWS: usize = 20;

/// A restored tab: only its URL.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PersistedTab {
    pub url: String,
}

/// A restored window: URLs in tab order plus the selected tab.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PersistedWindow {
    pub tabs: Vec<PersistedTab>,
    pub selected: usize,
}

/// All normal windows to restore at next launch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct SessionSnapshot {
    pub windows: Vec<PersistedWindow>,
}

/// Whether a URL is allowed into the session snapshot.
fn restorable_url(url: &str) -> bool {
    if let Some(route) = InternalRoute::parse(url) {
        // Native pages are restorable, except that a lone New Tab is represented anyway.
        let _ = route;
        return true;
    }
    match Url::parse(url) {
        Ok(u) => matches!(u.scheme(), "http" | "https") && u.host_str().is_some(),
        Err(_) => false,
    }
}

impl SessionSnapshot {
    /// Capture normal windows in order. Private windows are skipped entirely; suspended tabs
    /// keep their URL; nothing except URLs, order and selected index is copied.
    pub fn from_windows(windows: &[Window]) -> Self {
        let mut out = Vec::new();
        for window in windows {
            if window.privacy.is_private() {
                continue;
            }
            let mut tabs: Vec<PersistedTab> = Vec::new();
            let mut selected = 0usize;
            for tab in &window.tabs {
                if tab.privacy.is_private() {
                    continue;
                }
                if !restorable_url(&tab.url) {
                    continue;
                }
                if tabs.len() >= MAX_RESTORED_TABS_PER_WINDOW {
                    break;
                }
                if window.selected_tab.as_deref() == Some(tab.id.as_str()) {
                    selected = tabs.len();
                }
                tabs.push(PersistedTab {
                    url: tab.url.clone(),
                });
            }
            if tabs.is_empty() {
                continue;
            }
            let selected = selected.min(tabs.len() - 1);
            out.push(PersistedWindow { tabs, selected });
            if out.len() >= MAX_RESTORED_WINDOWS {
                break;
            }
        }
        Self { windows: out }
    }

    pub fn is_empty(&self) -> bool {
        self.windows.iter().all(|w| w.tabs.is_empty())
    }

    /// Total number of tabs that would be restored.
    pub fn tab_count(&self) -> usize {
        self.windows.iter().map(|w| w.tabs.len()).sum()
    }

    /// Sanitize a snapshot loaded from disk: drop invalid URLs, clamp selected index and limits.
    pub fn sanitize(mut self) -> Self {
        self.windows.truncate(MAX_RESTORED_WINDOWS);
        for w in &mut self.windows {
            w.tabs.retain(|t| restorable_url(&t.url));
            w.tabs.truncate(MAX_RESTORED_TABS_PER_WINDOW);
            if w.tabs.is_empty() {
                w.selected = 0;
            } else {
                w.selected = w.selected.min(w.tabs.len() - 1);
            }
        }
        self.windows.retain(|w| !w.tabs.is_empty());
        self
    }
}

/// Build the startup window list from a snapshot using only normal-mode New Tab pages as
/// placeholders. Returns an empty vector when the snapshot has nothing to restore.
pub fn restore_windows(snapshot: &SessionSnapshot) -> Vec<Window> {
    let mut windows = Vec::new();
    for pw in &snapshot.windows {
        let mut window = Window::new(PrivacyMode::Normal);
        for (index, tab) in pw.tabs.iter().enumerate() {
            let mut t = crate::model::Tab::new(window.id.clone(), PrivacyMode::Normal, tab.url.clone());
            t.suspended = t.needs_webview();
            if index == pw.selected {
                window.selected_tab = Some(t.id.clone());
            }
            window.tabs.push(t);
        }
        if window.tabs.is_empty() {
            continue;
        }
        if window.selected_tab.is_none() {
            window.selected_tab = window.tabs.first().map(|t| t.id.clone());
        }
        windows.push(window);
    }
    windows
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_windows() -> Vec<Window> {
        let mut normal = Window::with_new_tab(PrivacyMode::Normal);
        normal.open_url("https://example.com/a");
        let third = normal.open_url("https://example.com/b");
        // change tab order and selection
        normal.move_tab(2, 0);
        normal.select(&third);
        if let Some(tab) = normal.tab_mut("missing") {
            tab.title = "x".into();
        }
        for tab in &mut normal.tabs {
            tab.title = "Secret page title".into();
            tab.crashed = false;
        }
        let mut private = Window::with_new_tab(PrivacyMode::Private);
        private.open_url("https://private.example/secret");
        vec![normal, private]
    }

    #[test]
    fn snapshot_excludes_private_windows_and_non_url_fields() {
        let windows = sample_windows();
        let snapshot = SessionSnapshot::from_windows(&windows);
        assert_eq!(snapshot.windows.len(), 1, "private window must be skipped");
        let w = &snapshot.windows[0];
        assert_eq!(w.tabs.len(), 3);
        let urls: Vec<&str> = w.tabs.iter().map(|t| t.url.as_str()).collect();
        assert_eq!(urls, vec!["https://example.com/b", "zynix://newtab", "https://example.com/a"]);
        assert_eq!(w.tabs[w.selected].url, "https://example.com/b");
        let json = serde_json::to_string(&snapshot).unwrap();
        assert!(!json.contains("private.example"));
        assert!(!json.contains("Secret page title"));
        assert!(!json.contains("title"));
        assert!(!json.contains("favicon"));
    }

    #[test]
    fn snapshot_of_only_private_windows_is_empty() {
        let mut private = Window::with_new_tab(PrivacyMode::Private);
        private.open_url("https://private.example/secret");
        let snapshot = SessionSnapshot::from_windows(&[private]);
        assert!(snapshot.is_empty());
        assert_eq!(snapshot.tab_count(), 0);
        assert!(restore_windows(&snapshot).is_empty());
    }

    #[test]
    fn restore_keeps_tab_order_and_selection_without_private_state() {
        let windows = sample_windows();
        let snapshot = SessionSnapshot::from_windows(&windows);
        let restored = restore_windows(&snapshot);
        assert_eq!(restored.len(), 1);
        let w = &restored[0];
        assert_eq!(w.privacy, PrivacyMode::Normal);
        assert_eq!(w.tabs.len(), 3);
        assert_eq!(w.tabs[0].url, "https://example.com/b");
        assert_eq!(w.tabs[1].url, "zynix://newtab");
        assert_eq!(w.tabs[2].url, "https://example.com/a");
        assert_eq!(w.selected().unwrap().url, "https://example.com/b");
        // Web tabs are restored suspended; the platform recreates controllers on demand.
        assert!(w.tabs[0].suspended);
        assert!(!w.tabs[1].suspended, "native New Tab never needs a webview");
        assert!(w.tabs.iter().all(|t| t.privacy == PrivacyMode::Normal));
        assert!(w.tabs.iter().all(|t| t.title != "Secret page title"));
    }

    #[test]
    fn sanitize_drops_invalid_entries_and_clamps_selection() {
        let snapshot = SessionSnapshot {
            windows: vec![PersistedWindow {
                tabs: vec![
                    PersistedTab { url: "https://ok.example/".into() },
                    PersistedTab { url: "javascript:alert(1)".into() },
                    PersistedTab { url: "file:///etc/passwd".into() },
                    PersistedTab { url: "zynix://settings".into() },
                ],
                selected: 99,
            }],
        }
        .sanitize();
        assert_eq!(snapshot.tab_count(), 2);
        assert_eq!(snapshot.windows[0].selected, 1);
        assert_eq!(snapshot.windows[0].tabs[0].url, "https://ok.example/");
        assert_eq!(snapshot.windows[0].tabs[1].url, "zynix://settings");
    }

    #[test]
    fn suspended_tabs_restore_by_url() {
        let mut w = Window::with_new_tab(PrivacyMode::Normal);
        let id = w.open_url("https://example.com/long-page");
        w.tab_mut(&id).unwrap().suspended = true;
        let snapshot = SessionSnapshot::from_windows(&[w]);
        assert_eq!(snapshot.windows[0].tabs[1].url, "https://example.com/long-page");
        let restored = restore_windows(&snapshot);
        assert!(restored[0].tab(&id).is_none());
        assert_eq!(restored[0].tabs[1].url, "https://example.com/long-page");
    }
}
