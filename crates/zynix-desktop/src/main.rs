//! Zynix Browser — Windows desktop entry point.

mod shared;
mod window;

slint::include_modules!();

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::{Arc, Weak};
use std::time::Duration;

use slint::{ComponentHandle, Timer, TimerMode};
use tokio::runtime::Runtime;
use windows::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED};

use zynix_core::{PrivacyMode, StartupMode};

use crate::shared::AppShared;
use crate::window::WindowHost;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };

    let rt = Runtime::new()?;
    let data_dir = dirs::data_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join("Zynix Browser");
    let shared = Arc::new(AppShared::new(data_dir)?);
    let shared_weak: Weak<AppShared> = Arc::downgrade(&shared);
    let settings = shared.settings().clone();

    let windows: Rc<RefCell<Vec<Rc<WindowHost>>>> = Rc::new(RefCell::new(Vec::new()));
    let main_host = spawn_window(&shared_weak, PrivacyMode::Normal, &settings, &windows)?;

    // Open initial tab(s)
    match settings.startup {
        StartupMode::Continue => {
            if let Ok(snap) = shared.db.load_session() {
                if let Some(win) = snap.windows.first() {
                    if !win.tabs.is_empty() {
                        for t in &win.tabs {
                            main_host.open_new_tab(&t.url);
                        }
                    } else {
                        main_host.open_new_tab("zynix://newtab");
                    }
                } else {
                    main_host.open_new_tab("zynix://newtab");
                }
            } else {
                main_host.open_new_tab("zynix://newtab");
            }
        }
        StartupMode::NewTab => {
            main_host.open_new_tab("zynix://newtab");
        }
    }

    main_host.ui.show()?;
    main_host.sync_active_webview_visibility_and_bounds();

    // Keep WebView2 bounds synced when the window is resized
    let resize_timer = Timer::default();
    let wins_for_timer = Rc::clone(&windows);
    resize_timer.start(TimerMode::Repeated, Duration::from_millis(80), move || {
        for w in wins_for_timer.borrow().iter() {
            w.sync_active_webview_visibility_and_bounds();
        }
    });

    slint::run_event_loop()?;
    drop(rt);
    Ok(())
}

fn spawn_window(
    shared_weak: &Weak<AppShared>,
    privacy: PrivacyMode,
    settings: &zynix_core::Settings,
    windows: &Rc<RefCell<Vec<Rc<WindowHost>>>>,
) -> Result<Rc<WindowHost>, slint::PlatformError> {
    let host = WindowHost::new(shared_weak.clone(), privacy)?;
    apply_appearance(&host.ui, settings, privacy);

    {
        let h = Rc::clone(&host);
        host.ui.on_address_submitted(move |text| {
            h.navigate_active(text.as_str());
        });
    }
    {
        let h = Rc::clone(&host);
        host.ui.on_open_url(move |url| {
            h.navigate_active(url.as_str());
        });
    }
    {
        let h = Rc::clone(&host);
        host.ui.on_new_tab(move || {
            h.open_new_tab("zynix://newtab");
        });
    }
    {
        let h = Rc::clone(&host);
        host.ui.on_tab_clicked(move |id| {
            h.select_tab(id.as_str());
        });
    }
    {
        let h = Rc::clone(&host);
        host.ui.on_tab_closed(move |id| {
            h.close_tab(id.as_str());
        });
    }
    {
        let h = Rc::clone(&host);
        host.ui.on_nav_back(move || h.go_back());
    }
    {
        let h = Rc::clone(&host);
        host.ui.on_nav_forward(move || h.go_forward());
    }
    {
        let h = Rc::clone(&host);
        host.ui.on_reload_stop(move || h.reload_or_stop());
    }
    {
        let h = Rc::clone(&host);
        host.ui.on_shield_toggle(move || h.toggle_shield());
    }
    {
        let h = Rc::clone(&host);
        host.ui.on_sidebar_toggle(move || {
            let next = !h.ui.get_sidebar_visible();
            h.ui.set_sidebar_visible(next);
            h.sync_active_webview_visibility_and_bounds();
        });
    }
    {
        let h = Rc::clone(&host);
        host.ui.on_banner_dismiss(move || {
            h.ui.set_banner_text("".into());
            h.sync_active_webview_visibility_and_bounds();
        });
    }
    {
        let h = Rc::clone(&host);
        host.ui.on_clear_all_data(move || h.clear_all_data());
    }
    {
        let h = Rc::clone(&host);
        host.ui.on_toggle_theme(move || {
            let theme = h.ui.global::<Theme>();
            theme.set_dark(!theme.get_dark());
        });
    }
    {
        let h = Rc::clone(&host);
        host.ui.on_crash_reload(move || {
            if let Some(url) = Some(h.ui.get_url_text().to_string()) {
                if !url.is_empty() {
                    h.navigate_active(&url);
                }
            }
        });
    }
    {
        let sw = shared_weak.clone();
        let wins = Rc::clone(windows);
        host.ui.on_new_private_window(move || {
            if let Some(shared) = sw.upgrade() {
                let s = shared.settings().clone();
                if let Ok(pw) = spawn_window(&sw, PrivacyMode::Private, &s, &wins) {
                    pw.open_new_tab("zynix://newtab");
                    let _ = pw.ui.show();
                    pw.sync_active_webview_visibility_and_bounds();
                }
            }
        });
    }

    windows.borrow_mut().push(Rc::clone(&host));
    Ok(host)
}

fn apply_appearance(ui: &AppWindow, settings: &zynix_core::Settings, privacy: PrivacyMode) {
    let theme = ui.global::<Theme>();
    theme.set_private_mode(privacy.is_private());
    theme.set_dark(match settings.appearance.theme {
        zynix_core::ThemePreference::Dark | zynix_core::ThemePreference::System => true,
        zynix_core::ThemePreference::Light => false,
    });
    if let Some(accent) = &settings.appearance.accent_color {
        if accent.len() == 7 && accent.starts_with('#') {
            let r = u8::from_str_radix(&accent[1..3], 16).unwrap_or(0x8B);
            let g = u8::from_str_radix(&accent[3..5], 16).unwrap_or(0x5C);
            let b = u8::from_str_radix(&accent[5..7], 16).unwrap_or(0xF6);
            theme.set_accent(slint::Color::from_rgb_u8(r, g, b));
        }
    }
    ui.set_compact(settings.appearance.compact_toolbar);
    ui.set_sidebar_visible(settings.appearance.sidebar_visible);
}
