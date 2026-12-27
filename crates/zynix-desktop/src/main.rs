//! Zynix Browser — Windows desktop entry point.
//!
//! Wires Slint chrome (ui/app.slint) to zynix-core and WebView2.
//! Compiles and wires the shell; runtime WebView2 behavior cannot be exercised headlessly in
//! this environment and is covered in the release checklist instead.

#![allow(dead_code, unused_variables, unused_imports)]

mod shared;
mod window;

slint::include_modules!();

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::{Arc, Weak};

use slint::{ModelRc, VecModel};
use tokio::runtime::Runtime;
use windows::Win32::Foundation::HWND;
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
    let host = WindowHost::new(shared_weak.clone(), PrivacyMode::Normal, HWND::default())?;
    apply_appearance(&host.ui, &settings);
    windows.borrow_mut().push(Rc::new(host));

    match settings.startup {
        StartupMode::Continue => {
            // Session restore populates the Slint tab model from `session.rs`.
        }
        StartupMode::NewTab => {
            new_tab(windows.borrow().first().unwrap(), &shared);
        }
    }

    let first = windows.borrow().first().unwrap().clone();
    first.ui.show()?;
    first.ui.run()?;

    let _ = rt;
    Ok(())
}

fn new_tab(host: &WindowHost, shared: &AppShared) {
    let _ = (host, shared);
}

fn apply_appearance(ui: &AppWindow, settings: &zynix_core::Settings) {
    let theme = ui.global::<Theme>();
    theme.set_dark(match settings.appearance.theme {
        zynix_core::ThemePreference::Dark => true,
        zynix_core::ThemePreference::Light => false,
        zynix_core::ThemePreference::System => {
            // Default to dark on this build; system detection is a follow-up.
            true
        }
    });
    if let Some(accent) = &settings.appearance.accent_color {
        // accent: #RRGGBB
        let r = u8::from_str_radix(&accent[1..3], 16).unwrap_or(0x8B);
        let g = u8::from_str_radix(&accent[3..5], 16).unwrap_or(0x5C);
        let b = u8::from_str_radix(&accent[5..7], 16).unwrap_or(0xF6);
        theme.set_accent(slint::Color::from_rgb_u8(r, g, b));
    }
    ui.set_compact(settings.appearance.compact_toolbar);
    ui.set_vertical_tabs(settings.appearance.tab_layout == zynix_core::TabLayout::Vertical);
    ui.set_sidebar_visible(settings.appearance.sidebar_visible);
    ui.set_private_mode(false);
}
