//! Inactive-tab suspension policy shared by the Windows and Android shells.
//!
//! Suspension releases the platform webview controller for an inactive tab while keeping the
//! tab's URL, title, favicon and strip position in [`Tab`]. Activating the tab recreates the
//! controller from its URL. The rules here are deliberately conservative:
//! * the selected (active) tab is never suspended;
//! * tabs that report audio playback are never suspended;
//! * tabs that are loading, already suspended, or have no webview (native `zynix://` pages)
//!   are skipped;
//! * crashed tabs have no live controller and are not touched.

use crate::model::{Tab, TabId, Window};

/// Default idle interval before an inactive tab is suspended (minutes).
pub const DEFAULT_IDLE_MINUTES: u32 = 12;

/// Whether `tab` is eligible for suspension given the current time.
pub fn is_eligible(tab: &Tab, is_active: bool, now_ms: i64, idle_ms: i64) -> bool {
    if is_active || tab.playing_audio || tab.suspended || tab.crashed || tab.loading {
        return false;
    }
    // Native pages never own a webview, so there is nothing to release.
    if tab.internal_route().is_some() {
        return false;
    }
    now_ms.saturating_sub(tab.last_active_at) >= idle_ms
}

/// Suspend eligible tabs that have been inactive for at least `idle_minutes`. Returns the ids
/// of the tabs that were suspended. Keeps URL, title, favicon and selection intact.
pub fn suspend_idle_tabs(window: &mut Window, idle_minutes: u32, now_ms: i64) -> Vec<TabId> {
    let idle_ms = i64::from(idle_minutes.max(1)) * 60_000;
    let selected = window.selected_tab.clone();
    let mut suspended = Vec::new();
    for tab in &mut window.tabs {
        let is_active = selected.as_deref() == Some(tab.id.as_str());
        if is_eligible(tab, is_active, now_ms, idle_ms) {
            tab.suspended = true;
            tab.loading = false;
            suspended.push(tab.id.clone());
        }
    }
    suspended
}

/// Memory-pressure fallback: suspend the `count` least-recently-used eligible inactive tabs
/// (skipping the active tab and tabs playing audio). Returns the suspended ids, oldest first.
pub fn suspend_under_memory_pressure(window: &mut Window, count: usize) -> Vec<TabId> {
    let selected = window.selected_tab.clone();
    let mut candidates: Vec<(i64, usize)> = window
        .tabs
        .iter()
        .enumerate()
        .filter(|(_, tab)| {
            let is_active = selected.as_deref() == Some(tab.id.as_str());
            !is_active
                && !tab.playing_audio
                && !tab.suspended
                && !tab.crashed
                && !tab.loading
                && tab.internal_route().is_none()
        })
        .map(|(i, tab)| (tab.last_active_at, i))
        .collect();
    candidates.sort_by_key(|(ts, i)| (*ts, *i));
    candidates.truncate(count);
    let mut suspended = Vec::new();
    for (_, index) in candidates {
        let tab = &mut window.tabs[index];
        tab.suspended = true;
        tab.loading = false;
        suspended.push(tab.id.clone());
    }
    suspended
}

/// Bring a suspended tab back: clears the suspended flag so the platform recreates its
/// webview from `url` and marks it active. Returns `true` when the tab was suspended.
pub fn activate_suspended_tab(window: &mut Window, id: &str, now_ms: i64) -> bool {
    let was_suspended = match window.tab_mut(id) {
        Some(tab) => {
            let was = tab.suspended;
            tab.suspended = false;
            tab.last_active_at = now_ms;
            was
        }
        None => return false,
    };
    was_suspended
}

/// Count tabs whose webview controller is currently expected to exist (for diagnostics and for
/// the performance measurement procedure in BUILD.md).
pub fn live_webview_count(window: &Window) -> usize {
    window
        .tabs
        .iter()
        .filter(|t| t.internal_route().is_none() && !t.suspended && !t.crashed)
        .count()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{InternalRoute, PrivacyMode};

    fn window_with_tabs() -> (Window, Vec<TabId>) {
        let mut w = Window::with_new_tab(PrivacyMode::Normal);
        let a = w.open_url("https://a.example/");
        let b = w.open_url("https://b.example/");
        let c = w.open_url("https://c.example/");
        (w, vec![a, b, c])
    }

    #[test]
    fn suspends_only_inactive_eligible_tabs_and_keeps_metadata() {
        let (mut w, ids) = window_with_tabs();
        // Select c (last opened). Give a and b titles/favicons we expect to be preserved.
        {
            let a = w.tab_mut(&ids[0]).unwrap();
            a.title = "Site A".into();
            a.favicon_url = Some("https://a.example/favicon.ico".into());
            a.last_active_at = 1_000;
        }
        w.tab_mut(&ids[1]).unwrap().last_active_at = 2_000;
        w.tab_mut(&ids[2]).unwrap().last_active_at = 3_000;
        let now = 1_000_000;
        let suspended = suspend_idle_tabs(&mut w, 5, now);
        assert_eq!(suspended.len(), 2);
        assert!(w.tab(&ids[0]).unwrap().suspended);
        assert!(w.tab(&ids[1]).unwrap().suspended);
        // Active tab (c) never suspended.
        assert!(!w.tab(&ids[2]).unwrap().suspended);
        // Native newtab never suspended (nothing to release).
        assert!(!w.tabs[0].suspended);
        assert_eq!(w.tab(&ids[0]).unwrap().title, "Site A");
        assert_eq!(
            w.tab(&ids[0]).unwrap().favicon_url.as_deref(),
            Some("https://a.example/favicon.ico")
        );
        assert_eq!(w.tab(&ids[0]).unwrap().url, "https://a.example/");
        assert_eq!(w.selected_tab.as_deref(), Some(ids[2].as_str()));
        // Suspended tabs don't need a live webview; active one does.
        assert_eq!(live_webview_count(&w), 1);
        assert!(!w.tab(&ids[0]).unwrap().needs_webview());
        assert_eq!(w.tabs.len(), 4);
    }

    #[test]
    fn never_suspends_playing_audio_loading_or_crashed_tabs() {
        let (mut w, ids) = window_with_tabs();
        w.tab_mut(&ids[0]).unwrap().playing_audio = true;
        w.tab_mut(&ids[1]).unwrap().loading = true;
        w.tab_mut(&ids[2]).unwrap().last_active_at = 1;
        let far_future = 10_000_000_000_i64;
        // Make c recent so only a (audio) and b (loading) would otherwise qualify.
        w.tab_mut(&ids[2]).unwrap().last_active_at = far_future;
        let suspended = suspend_idle_tabs(&mut w, 10, far_future);
        assert!(suspended.is_empty(), "{suspended:?}");
        assert!(!w.tab(&ids[0]).unwrap().suspended);
        assert!(!w.tab(&ids[1]).unwrap().suspended);
        // Even if the currently selected tab is playing audio, it is not suspended.
        w.select(&ids[0]);
        w.tab_mut(&ids[0]).unwrap().last_active_at = 1;
        assert!(suspend_idle_tabs(&mut w, 1, far_future).is_empty());
    }

    #[test]
    fn recent_tabs_are_not_suspended_before_the_idle_interval() {
        let (mut w, ids) = window_with_tabs();
        let now = 10_000;
        w.tab_mut(&ids[0]).unwrap().last_active_at = now - 60_000; // 1 minute idle
        w.tab_mut(&ids[1]).unwrap().last_active_at = now - 11 * 60_000; // 11 minutes idle
        let suspended = suspend_idle_tabs(&mut w, 10, now);
        assert_eq!(suspended, vec![ids[1].clone()]);
    }

    #[test]
    fn memory_pressure_suspends_oldest_inactive_first_but_not_audio_or_active() {
        let (mut w, ids) = window_with_tabs();
        w.select(&ids[2]); // c is active
        w.tab_mut(&ids[0]).unwrap().last_active_at = 100; // oldest
        w.tab_mut(&ids[1]).unwrap().last_active_at = 200;
        let suspended = suspend_under_memory_pressure(&mut w, 5);
        assert_eq!(suspended, vec![ids[0].clone(), ids[1].clone()]);
        assert!(!w.tab(&ids[2]).unwrap().suspended);

        // With audio playing on the oldest, it is skipped in favour of the next candidate.
        let (mut w, ids) = window_with_tabs();
        w.select(&ids[2]);
        w.tab_mut(&ids[0]).unwrap().last_active_at = 100;
        w.tab_mut(&ids[0]).unwrap().playing_audio = true;
        w.tab_mut(&ids[1]).unwrap().last_active_at = 200;
        let suspended = suspend_under_memory_pressure(&mut w, 1);
        assert_eq!(suspended, vec![ids[1].clone()]);
        assert!(!w.tab(&ids[0]).unwrap().suspended);
    }

    #[test]
    fn activating_a_suspended_tab_clears_flag_and_updates_activity() {
        let (mut w, ids) = window_with_tabs();
        w.tab_mut(&ids[0]).unwrap().suspended = true;
        w.tab_mut(&ids[0]).unwrap().last_active_at = 1;
        assert!(activate_suspended_tab(&mut w, &ids[0], 500));
        let tab = w.tab(&ids[0]).unwrap();
        assert!(!tab.suspended);
        assert!(tab.needs_webview());
        assert_eq!(tab.last_active_at, 500);
        assert!(!activate_suspended_tab(&mut w, &ids[0], 600));
        assert!(!activate_suspended_tab(&mut w, "missing", 600));
    }

    #[test]
    fn internal_pages_are_not_eligible() {
        let mut w = Window::with_new_tab(PrivacyMode::Normal);
        let settings = w.open_url(InternalRoute::Settings.url());
        w.tab_mut(&settings).unwrap().last_active_at = 1;
        w.open_url("https://active.example/");
        assert!(suspend_idle_tabs(&mut w, 1, i64::MAX / 2).is_empty());
    }
}
