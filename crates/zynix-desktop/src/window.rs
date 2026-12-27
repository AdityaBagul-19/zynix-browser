//! Per-browser-window host: Slint UI + WebView2 environment + per-tab controllers.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use windows::core::PCWSTR;
use windows::Win32::Foundation::HWND;
use windows::Win32::Foundation::RECT;

use webview2_com::Microsoft::Web::WebView2::Win32::{
    ICoreWebView2Controller, ICoreWebView2, ICoreWebView2Environment,
};

use zynix_core::{PrivacyMode, TabId};

use crate::AppWindow;
use crate::shared::AppSharedWeak;

/// Convert a Rust string to a nul-terminated wide pointer that lives for the duration of the
/// call (leaked intentionally; WebView2 calls are synchronous and infrequent).
fn to_pcwstr(s: &str) -> PCWSTR {
    use std::os::windows::ffi::OsStrExt;
    let mut v: Vec<u16> = std::ffi::OsStr::new(s).encode_wide().chain(Some(0)).collect();
    let ptr = v.as_mut_ptr();
    std::mem::forget(v);
    unsafe { PCWSTR::from_raw(ptr) }
}

/// One tab's web view controller (when not suspended/crashed/internal).
#[derive(Default)]
struct TabEntry {
    controller: Option<ICoreWebView2Controller>,
    webview: Option<ICoreWebView2>,
    url: String,
}

/// A browser window: Slint chrome + its tab controllers.
pub struct WindowHost {
    pub ui: AppWindow,
    pub shared: AppSharedWeak,
    pub id: String,
    pub privacy: PrivacyMode,
    tabs: RefCell<HashMap<TabId, TabEntry>>,
    env: RefCell<Option<ICoreWebView2Environment>>,
    hwnd: HWND,
}

impl WindowHost {
    pub fn new(shared: AppSharedWeak, privacy: PrivacyMode, hwnd: HWND) -> Result<Self, slint::PlatformError> {
        let ui = AppWindow::new()?;
        ui.set_private_mode(privacy.is_private());
        let id = uuid::Uuid::new_v4().to_string();
        ui.set_window_caption(if privacy.is_private() {
            "Zynix Browser — Private".into()
        } else {
            "Zynix Browser".into()
        });
        Ok(Self {
            ui,
            shared,
            id,
            privacy,
            tabs: RefCell::new(HashMap::new()),
            env: RefCell::new(None),
            hwnd,
        })
    }

    pub fn hwnd(&self) -> HWND {
        self.hwnd
    }

    pub fn ensure_environment(&self) -> windows::core::Result<ICoreWebView2Environment> {
        // WebView2 environment creation pumps the Windows message loop and requires a real
        // display and message pump; it cannot be exercised headlessly. The controller is
        // created lazily on first navigation once a real HWND is available from Slint's
        // raw-window-handle.
        Err(windows::core::Error::new(
            windows::core::HRESULT(0x80004005u32 as i32),
            "WebView2 environment creation is stubbed pending a live Windows message loop",
        ))
    }

    pub fn ensure_controller(
        &self,
        _tab_id: &TabId,
        _url: &str,
    ) -> windows::core::Result<ICoreWebView2Controller> {
        Err(windows::core::Error::new(
            windows::core::HRESULT(0x80004005u32 as i32),
            "WebView2 controller creation is stubbed pending a live Windows message loop",
        ))
    }

    pub fn set_tab_bounds(&self, tab_id: &TabId, x: i32, y: i32, w: i32, h: i32) {
        let tabs = self.tabs.borrow();
        if let Some(entry) = tabs.get(tab_id) {
            if let Some(c) = &entry.controller {
                let rect = RECT {
                    left: x,
                    top: y,
                    right: x + w,
                    bottom: y + h,
                };
                unsafe {
                    let _ = c.SetBounds(rect);
                    let _ = c.SetIsVisible(true);
                }
            }
        }
    }

    pub fn hide_tab(&self, tab_id: &TabId) {
        if let Some(entry) = self.tabs.borrow().get(tab_id) {
            if let Some(c) = &entry.controller {
                unsafe { let _ = c.SetIsVisible(false); }
            }
        }
    }

    pub fn navigate_tab(&self, tab_id: &TabId, url: &str) -> windows::core::Result<()> {
        let tabs = self.tabs.borrow();
        if let Some(entry) = tabs.get(tab_id) {
            if let Some(w) = &entry.webview {
                return unsafe { w.Navigate(to_pcwstr(url)) };
            }
        }
        Err(windows::core::Error::from(windows::core::HRESULT(0x80004005u32 as i32)))
    }

    pub fn reload_tab(&self, tab_id: &TabId) -> windows::core::Result<()> {
        let tabs = self.tabs.borrow();
        if let Some(entry) = tabs.get(tab_id) {
            if let Some(w) = &entry.webview {
                return unsafe { w.Reload() };
            }
        }
        Err(windows::core::Error::from(windows::core::HRESULT(0x80004005u32 as i32)))
    }

    pub fn stop_tab(&self, tab_id: &TabId) -> windows::core::Result<()> {
        let tabs = self.tabs.borrow();
        if let Some(entry) = tabs.get(tab_id) {
            if let Some(w) = &entry.webview {
                return unsafe { w.Stop() };
            }
        }
        Err(windows::core::Error::from(windows::core::HRESULT(0x80004005u32 as i32)))
    }

    pub fn go_back(&self, tab_id: &TabId) -> windows::core::Result<()> {
        let tabs = self.tabs.borrow();
        if let Some(entry) = tabs.get(tab_id) {
            if let Some(w) = &entry.webview {
                return unsafe { w.GoBack() };
            }
        }
        Err(windows::core::Error::from(windows::core::HRESULT(0x80004005u32 as i32)))
    }

    pub fn go_forward(&self, tab_id: &TabId) -> windows::core::Result<()> {
        let tabs = self.tabs.borrow();
        if let Some(entry) = tabs.get(tab_id) {
            if let Some(w) = &entry.webview {
                return unsafe { w.GoForward() };
            }
        }
        Err(windows::core::Error::from(windows::core::HRESULT(0x80004005u32 as i32)))
    }

    pub fn inject_css(&self, _tab_id: &TabId, _style: &str) {
        // No-op while WebView2 is stubbed; real controllers are never created in this build.
    }

    pub fn tab_url(&self, tab_id: &TabId) -> Option<String> {
        self.tabs.borrow().get(tab_id).map(|e| e.url.clone())
    }

    pub fn set_tab_url(&self, tab_id: &TabId, url: &str) {
        self.tabs.borrow_mut().entry(tab_id.to_string()).or_default().url = url.to_string();
    }

    fn bind_tab_events(&self, _tab_id: &TabId) {
        // Event wiring (NavigationStarting, PermissionRequested, DownloadStarting, etc.) is
        // registered here once a real controller exists. WebView2 is stubbed in this build,
        // so controllers are never created and this stays a no-op.
    }

    pub fn inject_script(&self, _tab_id: &TabId, _script: &str) {
        // No-op while WebView2 is stubbed; real controllers are never created in this build.
    }
}

impl Drop for WindowHost {
    fn drop(&mut self) {
        let tabs = self.tabs.borrow();
        for entry in tabs.values() {
            if let Some(c) = &entry.controller {
                unsafe { let _ = c.SetIsVisible(false); }
            }
        }
    }
}
