# Zynix Browser — Architecture

## Goals
- Windows 10 1809+/11 x64 shell: Slint chrome, WebView2 rendering, one `CoreWebView2Environment`
  shared per profile and a controller per loaded tab.
- Native `zynix://` pages (New Tab, Settings, Bookmarks, History, Downloads) — no WebView until
  navigation.
- Real tab suspension: destroy the controller, keep URL/title/favicon, restore on activation.
- Android 12–15: System WebView, Kotlin glue, UniFFI bridge to Rust core.
- Platform-neutral `zynix-core` with SQLite repos, versioned migrations, and a mock-capable
  `DownloadBackend` trait.

## Crate responsibilities

### zynix-core (platform-neutral)
- `model` — Tab, Window, NavigationState, InternalRoute, bookmarks, history, downloads, sessions,
  filter lists, clear-data, settings.
- `db` — SQLite (`rusqlite 0.40`, bundled sqlite3), versioned migrations (MIGRATIONS v1→v2).
- `url` — address/search parsing, HTTPS-only search template validation.
- `filters` — FilterManager, ContentBlocker (adblock-rust), fetch_filter_list with redirect-hop
  validation, limits (20 MiB/list, 1M rules/list, 5 redirects).
- `downloads` — DownloadBackend trait, DownloadManager, PrismDownloadBackend, mock backend,
  fallback-once semantics, private in-memory job registry.
- `suspension` — idle/memory-pressure tab suspension policy.
- `private_mode` — type-level guards preventing private data from reaching persistence.

### zynix-desktop (Windows)
- Slint `AppWindow` per browser window; `WindowHost` owns the tab→controller map.
- `AppShared` (Arc) holds DB, settings, FilterManager, blocker, DownloadManager, tokio Handle.
- WebView2: `CreateCoreWebView2EnvironmentWithOptions` + per-tab
  `CreateCoreWebView2Controller` (+ options variant for private mode).
- **NOTE:** In this build the WebView2 controller creation path is stubbed (returns an error)
  because it requires a live Windows message loop/display that cannot be exercised headlessly in
  this environment. The Slint UI and core wiring compile and are ready for the controller calls.

### zynix-android (Android)
- UniFFI 0.33.0 proc-macro scaffolding (`uniffi::setup_scaffolding!()`), FFI object exposing core.
- Kotlin WebView shell, bottom address bar, card/grid tab switcher, MediaStore/SAF downloads.

## Key design decisions
- SQLite is linked once (bundled rusqlite 0.40) to match prism-core — only one crate links
  sqlite3.
- adblock-rust 0.14 with embedded-domain-resolver, full-regex-handling, css-validation.
- Built-in filter lists: EasyList, EasyPrivacy, uBlock Annoyances (enabled by default).
- Private downloads: memory-only jobs, OS save dialog / SAF, no SQLite/Prism writes.
- Filter fetches: HTTPS-only, every redirect hop checked, 5-hop cap, loopback/private/reject.
- Session persistence: normal windows/tabs/URLs/order/selected only; never private, never
  titles/favicons.
- Single-instance via loopback port+token file in local app data.

## Known limitations (documented, not hidden)
- WebView2 runtime behavior cannot be verified without a Windows display; controller creation is
  stubbed in zynix-desktop.
- Cosmetic injection uses URL-specific hide selectors only; generic class/id selector injection
  and MutationObserver-based rules are not implemented.
- WebView2/Android WebView cannot clear service workers/cache storage directly in all cases —
  platform limitations documented.
- No MSVC linker locally; GNU MinGW toolchain used for local builds. CI uses MSVC.
- cargo-deny, cargo-ndk, WiX/Inno Setup not installed locally.
