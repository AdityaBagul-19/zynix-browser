//! Per-browser-window host: Slint UI + real WebView2 environment + per-tab controllers.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use slint::{ComponentHandle, ModelRc, VecModel};
use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::System::Com::StructuredStorage::CreateStreamOnHGlobal;
use windows::Win32::UI::HiDpi::GetDpiForWindow;

use webview2_com::Microsoft::Web::WebView2::Win32::{
    CreateCoreWebView2EnvironmentWithOptions, GetAvailableCoreWebView2BrowserVersionString,
    ICoreWebView2, ICoreWebView2Controller, ICoreWebView2Environment,
    ICoreWebView2EnvironmentOptions, ICoreWebView2WebResourceRequestedEventArgs,
    COREWEBVIEW2_PERMISSION_STATE_DENY, COREWEBVIEW2_WEB_RESOURCE_CONTEXT_ALL,
    COREWEBVIEW2_WEB_RESOURCE_CONTEXT_DOCUMENT,
};
use webview2_com::{
    CreateCoreWebView2ControllerCompletedHandler,
    CreateCoreWebView2EnvironmentCompletedHandler, DocumentTitleChangedEventHandler,
    HistoryChangedEventHandler, NavigationCompletedEventHandler,
    NavigationStartingEventHandler, NewWindowRequestedEventHandler,
    PermissionRequestedEventHandler, ProcessFailedEventHandler, SourceChangedEventHandler,
    WebResourceRequestedEventHandler,
};

use zynix_core::private_mode::NormalHistoryVisit;
use zynix_core::url::{fallback_title, parse_address_input, site_key, AddressAction};
use zynix_core::{
    Bookmark, ClearDataSelection, HistoryEntry, InternalRoute, PrivacyMode, TabId, TimeRange,
};

use crate::shared::AppSharedWeak;
use crate::{AppWindow, BookmarkItem, DownloadItem, HistoryItem, TabItem};

fn to_wide(s: &str) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    std::ffi::OsStr::new(s).encode_wide().chain(Some(0)).collect()
}

fn pwstr_to_string(ptr: PWSTR) -> String {
    if ptr.is_null() {
        return String::new();
    }
    unsafe { ptr.to_string().unwrap_or_default() }
}

/// Extract the native Win32 HWND from a Slint window handle.
pub fn extract_hwnd(ui: &AppWindow) -> HWND {
    if let Ok(handle) = ui.window().window_handle().window_handle() {
        if let RawWindowHandle::Win32(win32) = handle.as_raw() {
            return HWND(win32.hwnd.get() as *mut std::ffi::c_void);
        }
    }
    HWND::default()
}

struct TabState {
    id: TabId,
    title: String,
    url: String,
    loading: bool,
    crashed: bool,
    suspended: bool,
    can_back: bool,
    can_forward: bool,
    controller: Option<ICoreWebView2Controller>,
    webview: Option<ICoreWebView2>,
}

impl TabState {
    fn new(url: &str) -> Self {
        let title = fallback_title(url);
        Self {
            id: uuid::Uuid::new_v4().to_string(),
            title,
            url: url.to_string(),
            loading: false,
            crashed: false,
            suspended: false,
            can_back: false,
            can_forward: false,
            controller: None,
            webview: None,
        }
    }
}

/// Cached bounds / visibility so we don't hammer COM SetBounds/SetIsVisible
/// on every 80ms timer tick when nothing changed.
struct ViewportCache {
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
    visible_tab_id: Option<String>,
    dirty: bool,
}

impl ViewportCache {
    fn new() -> Self {
        Self {
            left: 0,
            top: 0,
            right: 0,
            bottom: 0,
            visible_tab_id: None,
            dirty: true,
        }
    }

    fn needs_update(
        &mut self,
        left: i32,
        top: i32,
        right: i32,
        bottom: i32,
        visible_tab_id: &str,
    ) -> bool {
        if self.dirty
            || self.left != left
            || self.top != top
            || self.right != right
            || self.bottom != bottom
            || self.visible_tab_id.as_deref() != Some(visible_tab_id)
        {
            self.left = left;
            self.top = top;
            self.right = right;
            self.bottom = bottom;
            self.visible_tab_id = Some(visible_tab_id.to_string());
            self.dirty = false;
            true
        } else {
            false
        }
    }
}

pub struct WindowHost {
    pub ui: AppWindow,
    pub shared: AppSharedWeak,
    pub id: String,
    pub privacy: PrivacyMode,
    tabs: RefCell<Vec<TabState>>,
    active_tab_id: RefCell<Option<String>>,
    env: RefCell<Option<ICoreWebView2Environment>>,
    env_requested: RefCell<bool>,
    pending_urls: RefCell<HashMap<TabId, String>>,
    blocked_count: RefCell<i32>,
    /// Cached viewport so COM calls only happen when geometry/visibility actually changes.
    viewport_cache: RefCell<ViewportCache>,
}

impl WindowHost {
    pub fn new(shared: AppSharedWeak, privacy: PrivacyMode) -> Result<Rc<Self>, slint::PlatformError> {
        let ui = AppWindow::new()?;
        ui.set_private_mode(privacy.is_private());
        ui.set_window_caption(if privacy.is_private() {
            "Zynix Browser - Private".into()
        } else {
            "Zynix Browser".into()
        });

        let host = Rc::new(Self {
            ui,
            shared,
            id: uuid::Uuid::new_v4().to_string(),
            privacy,
            tabs: RefCell::new(Vec::new()),
            active_tab_id: RefCell::new(None),
            env: RefCell::new(None),
            env_requested: RefCell::new(false),
            pending_urls: RefCell::new(HashMap::new()),
            blocked_count: RefCell::new(0),
            viewport_cache: RefCell::new(ViewportCache::new()),
        });

        host.check_webview2_runtime();
        host.refresh_sidebar_lists();
        Ok(host)
    }

    fn check_webview2_runtime(&self) {
        let mut ver = PWSTR::null();
        let ok = unsafe { GetAvailableCoreWebView2BrowserVersionString(PCWSTR::null(), &mut ver) };
        if ok.is_err() || ver.is_null() {
            self.ui.set_banner_text(
                "Microsoft Edge WebView2 Runtime is missing. Install it from https://microsoft.com".into(),
            );
        }
    }

    pub fn open_new_tab(self: &Rc<Self>, url: &str) {
        let tab = TabState::new(url);
        let id = tab.id.clone();
        self.tabs.borrow_mut().push(tab);
        self.select_tab(&id);
        if !url.eq_ignore_ascii_case("zynix://newtab") {
            self.navigate_active(url);
        }
    }

    pub fn select_tab(self: &Rc<Self>, tab_id: &str) {
        // Hide previously active controller
        if let Some(prev_id) = self.active_tab_id.borrow().clone() {
            if prev_id != tab_id {
                self.set_controller_visible(&prev_id, false);
            }
        }
        *self.active_tab_id.borrow_mut() = Some(tab_id.to_string());
        self.sync_ui();
        self.sync_active_webview_visibility_and_bounds();
    }

    pub fn close_tab(self: &Rc<Self>, tab_id: &str) {
        let mut tabs = self.tabs.borrow_mut();
        if let Some(pos) = tabs.iter().position(|t| t.id == tab_id) {
            if let Some(c) = &tabs[pos].controller {
                unsafe {
                    let _ = c.SetIsVisible(false);
                    let _ = c.Close();
                }
            }
            tabs.remove(pos);
            if tabs.is_empty() {
                drop(tabs);
                let _ = self.ui.hide();
                return;
            }
            let next_idx = pos.min(tabs.len() - 1);
            let next_id = tabs[next_idx].id.clone();
            drop(tabs);
            self.select_tab(&next_id);
        }
    }

    pub fn navigate_active(self: &Rc<Self>, raw_input: &str) {
        let template = self
            .shared
            .upgrade()
            .map(|s| s.settings().search.template.clone())
            .unwrap_or_else(|| zynix_core::DEFAULT_SEARCH_TEMPLATE.to_string());

        let action = match parse_address_input(raw_input, &template) {
            Ok(a) => a,
            Err(e) => {
                self.ui.set_banner_text(format!("Invalid address: {e}").into());
                return;
            }
        };

        let target_url = match action {
            AddressAction::Internal(route) => {
                if route == InternalRoute::Settings {
                    self.ui.set_sidebar_visible(true);
                    self.ui.set_sidebar_tab(3);
                    self.sync_active_webview_visibility_and_bounds();
                    return;
                } else if route == InternalRoute::Bookmarks {
                    self.ui.set_sidebar_visible(true);
                    self.ui.set_sidebar_tab(0);
                    self.sync_active_webview_visibility_and_bounds();
                    return;
                } else if route == InternalRoute::History {
                    self.ui.set_sidebar_visible(true);
                    self.ui.set_sidebar_tab(1);
                    self.sync_active_webview_visibility_and_bounds();
                    return;
                } else if route == InternalRoute::Downloads {
                    self.ui.set_sidebar_visible(true);
                    self.ui.set_sidebar_tab(2);
                    self.sync_active_webview_visibility_and_bounds();
                    return;
                }
                route.url().to_string()
            }
            AddressAction::Navigate(u) => u.to_string(),
            AddressAction::Search { url, .. } => url.to_string(),
            AddressAction::Torrent(magnet) => {
                self.ui.set_banner_text(
                    format!("Magnet link queued for Prism: {}", &magnet[..magnet.len().min(60)]).into(),
                );
                return;
            }
        };

        let Some(active_id) = self.active_tab_id.borrow().clone() else {
            return;
        };

        {
            let mut tabs = self.tabs.borrow_mut();
            if let Some(tab) = tabs.iter_mut().find(|t| t.id == active_id) {
                tab.url = target_url.clone();
                tab.title = fallback_title(&target_url);
                tab.crashed = false;
                tab.suspended = false;
                tab.loading = !target_url.eq_ignore_ascii_case("zynix://newtab");
            }
        }

        self.sync_ui();

        if target_url.eq_ignore_ascii_case("zynix://newtab") {
            self.set_controller_visible(&active_id, false);
            return;
        }

        // Check if controller already exists for this tab
        let existing_wv = self
            .tabs
            .borrow()
            .iter()
            .find(|t| t.id == active_id)
            .and_then(|t| t.webview.clone());

        if let Some(wv) = existing_wv {
            self.sync_active_webview_visibility_and_bounds();
            let wide = to_wide(&target_url);
            let _ = unsafe { wv.Navigate(PCWSTR::from_raw(wide.as_ptr())) };
        } else {
            self.pending_urls
                .borrow_mut()
                .insert(active_id.clone(), target_url);
            self.ensure_environment_and_controller(&active_id);
        }
    }

    fn ensure_environment_and_controller(self: &Rc<Self>, tab_id: &str) {
        if let Some(env) = self.env.borrow().clone() {
            self.create_controller_for_tab(&env, tab_id);
            return;
        }

        if *self.env_requested.borrow() {
            return;
        }
        *self.env_requested.borrow_mut() = true;

        let host_weak = Rc::downgrade(self);
        let data_folder = if self.privacy.is_private() {
            std::env::temp_dir().join(format!("zynix-private-{}", self.id))
        } else {
            self.shared
                .upgrade()
                .map(|s| s.profile_dir.join("WebView2"))
                .unwrap_or_else(|| std::env::temp_dir().join("zynix-webview2"))
        };
        let _ = std::fs::create_dir_all(&data_folder);
        let folder_wide = to_wide(&data_folder.to_string_lossy());

        let handler = CreateCoreWebView2EnvironmentCompletedHandler::create(Box::new(
            move |res, env_opt| {
                if let Some(host) = host_weak.upgrade() {
                    *host.env_requested.borrow_mut() = false;
                    match (res, env_opt) {
                        (Ok(()), Some(env)) => {
                            *host.env.borrow_mut() = Some(env.clone());
                            let pending: Vec<String> =
                                host.pending_urls.borrow().keys().cloned().collect();
                            for tid in pending {
                                host.create_controller_for_tab(&env, &tid);
                            }
                        }
                        (Err(e), _) => {
                            host.ui.set_banner_text(
                                format!("WebView2 initialization failed: {e}").into(),
                            );
                        }
                        _ => {}
                    }
                }
                Ok(())
            },
        ));

        let hr = unsafe {
            CreateCoreWebView2EnvironmentWithOptions(
                PCWSTR::null(),
                PCWSTR::from_raw(folder_wide.as_ptr()),
                None::<&ICoreWebView2EnvironmentOptions>,
                &handler,
            )
        };
        if let Err(e) = hr {
            *self.env_requested.borrow_mut() = false;
            self.ui
                .set_banner_text(format!("Could not start WebView2: {e}").into());
        }
    }

    fn create_controller_for_tab(self: &Rc<Self>, env: &ICoreWebView2Environment, tab_id: &str) {
        let hwnd = extract_hwnd(&self.ui);
        if hwnd.0.is_null() {
            self.ui
                .set_banner_text("Window handle not ready yet - try navigating again.".into());
            return;
        }

        let host_weak = Rc::downgrade(self);
        let tid = tab_id.to_string();

        let handler = CreateCoreWebView2ControllerCompletedHandler::create(Box::new(
            move |res, ctrl_opt| {
                if let Some(host) = host_weak.upgrade() {
                    match (res, ctrl_opt) {
                        (Ok(()), Some(ctrl)) => {
                            if let Ok(wv) = unsafe { ctrl.CoreWebView2() } {
                                host.wire_webview_events(&tid, &wv);
                                let nav_url = host.pending_urls.borrow_mut().remove(&tid);
                                {
                                    let mut tabs = host.tabs.borrow_mut();
                                    if let Some(t) = tabs.iter_mut().find(|t| t.id == tid) {
                                        t.controller = Some(ctrl);
                                        t.webview = Some(wv.clone());
                                    }
                                }
                                host.sync_active_webview_visibility_and_bounds();
                                if let Some(u) = nav_url {
                                    let wide = to_wide(&u);
                                    let _ = unsafe { wv.Navigate(PCWSTR::from_raw(wide.as_ptr())) };
                                }
                            }
                        }
                        (Err(e), _) => {
                            host.ui.set_banner_text(
                                format!("Failed to create tab WebView2 controller: {e}").into(),
                            );
                        }
                        _ => {}
                    }
                }
                Ok(())
            },
        ));

        let _ = unsafe { env.CreateCoreWebView2Controller(hwnd, &handler) };
    }

    fn wire_webview_events(self: &Rc<Self>, tab_id: &str, wv: &ICoreWebView2) {
        // 1. SourceChanged (update URL bar)
        {
            let host_weak = Rc::downgrade(self);
            let tid = tab_id.to_string();
            let mut token = 0i64;
            let handler = SourceChangedEventHandler::create(Box::new(move |sender, _| {
                if let (Some(host), Some(wv)) = (host_weak.upgrade(), sender) {
                    let mut uri = PWSTR::null();
                    if unsafe { wv.Source(&mut uri) }.is_ok() {
                        let url_str = pwstr_to_string(uri);
                        if !url_str.is_empty() && !url_str.starts_with("about:") {
                            let mut tabs = host.tabs.borrow_mut();
                            if let Some(t) = tabs.iter_mut().find(|t| t.id == tid) {
                                t.url = url_str;
                            }
                            drop(tabs);
                            host.sync_ui();
                        }
                    }
                }
                Ok(())
            }));
            let _ = unsafe { wv.add_SourceChanged(&handler, &mut token) };
        }

        // 2. DocumentTitleChanged
        {
            let host_weak = Rc::downgrade(self);
            let tid = tab_id.to_string();
            let mut token = 0i64;
            let handler = DocumentTitleChangedEventHandler::create(Box::new(move |sender, _| {
                if let (Some(host), Some(wv)) = (host_weak.upgrade(), sender) {
                    let mut title_ptr = PWSTR::null();
                    if unsafe { wv.DocumentTitle(&mut title_ptr) }.is_ok() {
                        let title = pwstr_to_string(title_ptr);
                        if !title.is_empty() {
                            let mut tabs = host.tabs.borrow_mut();
                            if let Some(t) = tabs.iter_mut().find(|t| t.id == tid) {
                                t.title = title;
                            }
                            drop(tabs);
                            host.sync_ui();
                        }
                    }
                }
                Ok(())
            }));
            let _ = unsafe { wv.add_DocumentTitleChanged(&handler, &mut token) };
        }

        // 3. HistoryChanged (Back / Forward button state)
        {
            let host_weak = Rc::downgrade(self);
            let tid = tab_id.to_string();
            let mut token = 0i64;
            let handler = HistoryChangedEventHandler::create(Box::new(move |sender, _| {
                if let (Some(host), Some(wv)) = (host_weak.upgrade(), sender) {
                    let mut back = windows::core::BOOL(0);
                    let mut fwd = windows::core::BOOL(0);
                    let _ = unsafe { wv.CanGoBack(&mut back) };
                    let _ = unsafe { wv.CanGoForward(&mut fwd) };
                    let mut tabs = host.tabs.borrow_mut();
                    if let Some(t) = tabs.iter_mut().find(|t| t.id == tid) {
                        t.can_back = back.as_bool();
                        t.can_forward = fwd.as_bool();
                    }
                    drop(tabs);
                    host.sync_ui();
                }
                Ok(())
            }));
            let _ = unsafe { wv.add_HistoryChanged(&handler, &mut token) };
        }

        // 4. NavigationStarting & NavigationCompleted (loading spinner + normal-mode history)
        {
            let host_weak = Rc::downgrade(self);
            let tid = tab_id.to_string();
            let mut token = 0i64;
            let handler = NavigationStartingEventHandler::create(Box::new(move |_, _| {
                if let Some(host) = host_weak.upgrade() {
                    if let Some(t) = host.tabs.borrow_mut().iter_mut().find(|t| t.id == tid) {
                        t.loading = true;
                    }
                    host.sync_ui();
                }
                Ok(())
            }));
            let _ = unsafe { wv.add_NavigationStarting(&handler, &mut token) };
        }
        {
            let host_weak = Rc::downgrade(self);
            let tid = tab_id.to_string();
            let mut token = 0i64;
            let handler = NavigationCompletedEventHandler::create(Box::new(move |_, _| {
                if let Some(host) = host_weak.upgrade() {
                    let (url, title) = {
                        let mut tabs = host.tabs.borrow_mut();
                        if let Some(t) = tabs.iter_mut().find(|t| t.id == tid) {
                            t.loading = false;
                            (t.url.clone(), t.title.clone())
                        } else {
                            (String::new(), String::new())
                        }
                    };
                    if !host.privacy.is_private()
                        && (url.starts_with("http://") || url.starts_with("https://"))
                    {
                        if let Some(shared) = host.shared.upgrade() {
                            if let Some(visit) = NormalHistoryVisit::from_parts(
                                host.privacy,
                                &url,
                                &title,
                                zynix_core::now_ms(),
                            ).ok() {
                                let _ = shared.db.record_history(&visit);
                            }
                        }
                    }
                    host.refresh_sidebar_lists();
                    host.sync_ui();
                }
                Ok(())
            }));
            let _ = unsafe { wv.add_NavigationCompleted(&handler, &mut token) };
        }

        // 5. NewWindowRequested (open pop-ups as new tabs)
        {
            let host_weak = Rc::downgrade(self);
            let mut token = 0i64;
            let handler = NewWindowRequestedEventHandler::create(Box::new(move |_, args_opt| {
                if let (Some(host), Some(args)) = (host_weak.upgrade(), args_opt) {
                    let mut uri = PWSTR::null();
                    if unsafe { args.Uri(&mut uri) }.is_ok() {
                        let url = pwstr_to_string(uri);
                        let _ = unsafe { args.SetHandled(true) };
                        if !url.is_empty() {
                            host.open_new_tab(&url);
                        }
                    }
                }
                Ok(())
            }));
            let _ = unsafe { wv.add_NewWindowRequested(&handler, &mut token) };
        }

        // 6. PermissionRequested (deny camera, mic, geolocation, notifications by default)
        {
            let mut token = 0i64;
            let handler = PermissionRequestedEventHandler::create(Box::new(move |_, args_opt| {
                if let Some(args) = args_opt {
                    let _ = unsafe { args.SetState(COREWEBVIEW2_PERMISSION_STATE_DENY) };
                }
                Ok(())
            }));
            let _ = unsafe { wv.add_PermissionRequested(&handler, &mut token) };
        }

        // 7. ProcessFailed (in-tab crash overlay without killing shell)
        {
            let host_weak = Rc::downgrade(self);
            let tid = tab_id.to_string();
            let mut token = 0i64;
            let handler = ProcessFailedEventHandler::create(Box::new(move |_, _| {
                if let Some(host) = host_weak.upgrade() {
                    if let Some(t) = host.tabs.borrow_mut().iter_mut().find(|t| t.id == tid) {
                        t.crashed = true;
                        t.loading = false;
                        t.controller = None;
                        t.webview = None;
                    }
                    host.sync_ui();
                }
                Ok(())
            }));
            let _ = unsafe { wv.add_ProcessFailed(&handler, &mut token) };
        }

        // 8. WebResourceRequested (adblock-rust ContentBlocker with in-memory shield cache)
        {
            let filter_all = to_wide("*"); 
            let _ = unsafe {
                wv.AddWebResourceRequestedFilter(
                    PCWSTR::from_raw(filter_all.as_ptr()),
                    COREWEBVIEW2_WEB_RESOURCE_CONTEXT_ALL,
                )
            };
            let host_weak = Rc::downgrade(self);
            let tid = tab_id.to_string();
            let mut token = 0i64;
            let handler = WebResourceRequestedEventHandler::create(Box::new(
                move |_, args_opt: Option<ICoreWebView2WebResourceRequestedEventArgs>| {
                    let (Some(host), Some(args)) = (host_weak.upgrade(), args_opt) else {
                        return Ok(());
                    };
                    if !host.ui.get_shield_enabled() {
                        return Ok(());
                    }
                    let mut ctx = COREWEBVIEW2_WEB_RESOURCE_CONTEXT_ALL;
                    let _ = unsafe { args.ResourceContext(&mut ctx) };
                    if ctx == COREWEBVIEW2_WEB_RESOURCE_CONTEXT_DOCUMENT {
                        return Ok(());
                    }
                    let Ok(req) = (unsafe { args.Request() }) else {
                        return Ok(());
                    };
                    let mut uri_ptr = PWSTR::null();
                    if unsafe { req.Uri(&mut uri_ptr) }.is_err() {
                        return Ok(());
                    }
                    let req_url = pwstr_to_string(uri_ptr);
                    let page_url = host
                        .tabs
                        .borrow()
                        .iter()
                        .find(|t| t.id == tid)
                        .map(|t| t.url.clone())
                        .unwrap_or_default();

                    if let Some(shared) = host.shared.upgrade() {
                        // In-memory shield exception check — zero DB lock contention.
                        if let Some(site) = site_key(&page_url) {
                            if shared.is_site_excepted_cached(&site) {
                                return Ok(());
                            }
                        }
                        let should_block = shared
                            .blocker()
                            .should_block(&req_url, &page_url, "other", "GET");
                        if should_block {
                            if let (Some(env), Ok(stream)) = (
                                host.env.borrow().clone(),
                                unsafe { CreateStreamOnHGlobal(Default::default(), true) },
                            ) {
                                let empty = to_wide("");
                                let status = to_wide("Blocked by Zynix Shield");
                                if let Ok(resp) = unsafe {
                                    env.CreateWebResourceResponse(
                                        &stream,
                                        403,
                                        PCWSTR::from_raw(status.as_ptr()),
                                        PCWSTR::from_raw(empty.as_ptr()),
                                    )
                                } {
                                    let _ = unsafe { args.SetResponse(&resp) };
                                    *host.blocked_count.borrow_mut() += 1;
                                    host.ui.set_blocked_count(*host.blocked_count.borrow());
                                }
                            }
                        }
                    }
                    Ok(())
                },
            ));
            let _ = unsafe { wv.add_WebResourceRequested(&handler, &mut token) };
        }
    }

    pub fn sync_active_webview_visibility_and_bounds(&self) {
        let Some(active_id) = self.active_tab_id.borrow().clone() else {
            return;
        };
        let hwnd = extract_hwnd(&self.ui);
        let scale = if !hwnd.0.is_null() {
            let dpi = unsafe { GetDpiForWindow(hwnd) };
            if dpi > 0 { dpi as f32 / 96.0 } else { self.ui.window().scale_factor() }
        } else {
            self.ui.window().scale_factor()
        };

        let left = (self.ui.get_content_x() * scale).round() as i32;
        let top = (self.ui.get_content_y() * scale).round() as i32;
        let width = (self.ui.get_content_w() * scale).round().max(1.0) as i32;
        let height = (self.ui.get_content_h() * scale).round().max(1.0) as i32;
        let right = left + width;
        let bottom = top + height;

        let mut cache = self.viewport_cache.borrow_mut();
        let needs_update = cache.needs_update(left, top, right, bottom, &active_id);

        if !needs_update {
            return;
        }
        drop(cache);

        let tabs = self.tabs.borrow();
        for t in tabs.iter() {
            let is_active_web =
                t.id == active_id && !t.url.eq_ignore_ascii_case("zynix://newtab") && !t.crashed;
            if let Some(c) = &t.controller {
                unsafe {
                    if is_active_web {
                        let _ = c.SetBounds(RECT { left, top, right, bottom });
                        let _ = c.SetIsVisible(true);
                    } else {
                        let _ = c.SetIsVisible(false);
                    }
                }
            }
        }
    }

    fn set_controller_visible(&self, tab_id: &str, visible: bool) {
        if let Some(t) = self.tabs.borrow().iter().find(|t| t.id == tab_id) {
            if let Some(c) = &t.controller {
                unsafe {
                    let _ = c.SetIsVisible(visible);
                }
            }
        }
    }

    pub fn go_back(&self) {
        if let Some(active_id) = self.active_tab_id.borrow().clone() {
            if let Some(t) = self.tabs.borrow().iter().find(|t| t.id == active_id) {
                if let Some(w) = &t.webview {
                    let _ = unsafe { w.GoBack() };
                }
            }
        }
    }

    pub fn go_forward(&self) {
        if let Some(active_id) = self.active_tab_id.borrow().clone() {
            if let Some(t) = self.tabs.borrow().iter().find(|t| t.id == active_id) {
                if let Some(w) = &t.webview {
                    let _ = unsafe { w.GoForward() };
                }
            }
        }
    }

    pub fn reload_or_stop(&self) {
        if let Some(active_id) = self.active_tab_id.borrow().clone() {
            if let Some(t) = self.tabs.borrow().iter().find(|t| t.id == active_id) {
                if let Some(w) = &t.webview {
                    unsafe {
                        if t.loading {
                            let _ = w.Stop();
                        } else {
                            let _ = w.Reload();
                        }
                    }
                }
            }
        }
    }

    pub fn toggle_shield(&self) {
        let Some(active_id) = self.active_tab_id.borrow().clone() else {
            return;
        };
        let url = self
            .tabs
            .borrow()
            .iter()
            .find(|t| t.id == active_id)
            .map(|t| t.url.clone())
            .unwrap_or_default();

        if let (Some(shared), Some(site)) = (self.shared.upgrade(), site_key(&url)) {
            let currently_excepted = shared.is_site_excepted_cached(&site);
            if currently_excepted {
                let _ = shared.remove_site_exception_cached(&site);
            } else {
                let _ = shared.add_site_exception_cached(&site);
            }
            self.sync_ui();
            self.reload_or_stop();
        }
    }

    pub fn clear_all_data(&self) {
        if let Some(shared) = self.shared.upgrade() {
            let _ = shared.db.clear_local_data(
                ClearDataSelection {
                    history: true,
                    cookies_site_data: true,
                    cached_files: true,
                    downloads: true,
                },
                TimeRange::AllTime,
                zynix_core::now_ms(),
            );
            self.refresh_sidebar_lists();
            self.ui
                .set_banner_text("Cleared local browsing and download history.".into());
        }
    }

    pub fn refresh_sidebar_lists(&self) {
        let Some(shared) = self.shared.upgrade() else {
            return;
        };
        if let Ok(bms) = shared.db.bookmarks() {
            let items: Vec<BookmarkItem> = bms
                .into_iter()
                .map(|b: Bookmark| BookmarkItem {
                    id: b.id.into(),
                    title: b.title.into(),
                    url: b.url.into(),
                })
                .collect();
            self.ui.set_bookmarks(ModelRc::new(VecModel::from(items)));
        }
        if !self.privacy.is_private() {
            if let Ok(hist) = shared.db.history(50, 0) {
                let items: Vec<HistoryItem> = hist
                    .into_iter()
                    .map(|h: HistoryEntry| HistoryItem {
                        id: h.id.to_string().into(),
                        title: h.title.into(),
                        url: h.url.into(),
                        when: String::new().into(),
                    })
                    .collect();
                self.ui.set_history(ModelRc::new(VecModel::from(items)));
            }
        }
        if let Ok(dls) = shared.db.download_records(30) {
            let items: Vec<DownloadItem> = dls
                .into_iter()
                .map(|d| DownloadItem {
                    id: d.id.into(),
                    name: d.file_name.into(),
                    status: d.status.as_str().into(),
                    progress: 1.0,
                    detail: d.save_dir.into(),
                })
                .collect();
            self.ui.set_downloads(ModelRc::new(VecModel::from(items)));
        }
    }

    pub fn sync_ui(&self) {
        let tabs = self.tabs.borrow();
        let active_id = self.active_tab_id.borrow().clone().unwrap_or_default();

        let slint_tabs: Vec<TabItem> = tabs
            .iter()
            .map(|t| TabItem {
                id: t.id.clone().into(),
                title: t.title.clone().into(),
                url: t.url.clone().into(),
                loading: t.loading,
                crashed: t.crashed,
                suspended: t.suspended,
                is_private: self.privacy.is_private(),
            })
            .collect();

        self.ui.set_tabs(ModelRc::new(VecModel::from(slint_tabs)));
        self.ui.set_active_tab(active_id.clone().into());

        if let Some(active) = tabs.iter().find(|t| t.id == active_id) {
            let is_newtab = active.url.eq_ignore_ascii_case("zynix://newtab");
            self.ui.set_url_text(if is_newtab {
                "".into()
            } else {
                active.url.clone().into()
            });
            self.ui.set_can_back(active.can_back);
            self.ui.set_can_forward(active.can_forward);
            self.ui.set_loading(active.loading);
            self.ui.set_page_kind(if active.crashed {
                2
            } else if is_newtab {
                1
            } else {
                0
            });

            let shield_on = if let (Some(shared), Some(site)) =
                (self.shared.upgrade(), site_key(&active.url))
            {
                !shared.is_site_excepted_cached(&site)
            } else {
                true
            };
            self.ui.set_shield_enabled(shield_on);
        }
    }
}




