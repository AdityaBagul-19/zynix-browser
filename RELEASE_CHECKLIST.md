# Zynix Browser — Release checklist

All manual checks below MUST be performed and ticked before cutting a release. Items marked
"(device)" require a physical Windows/Android device and cannot be verified in this headless CI
environment.

## Before tagging
- [ ] `cargo +stable-x86_64-pc-windows-gnu check` passes (workspace).
- [ ] `cargo +stable-x86_64-pc-windows-gnu test -p zynix-core` passes (63 unit + 14 integration).
- [ ] `cargo +stable-x86_64-pc-windows-gnu check -p zynix-desktop` passes.
- [ ] `cargo +stable-x86_64-pc-windows-gnu check -p zynix-android` passes.
- [ ] No secrets or private data committed (scan repo).
- [ ] MIT LICENSE present; original Zynix branding only.
- [ ] Required docs present: ARCHITECTURE.md, BUILD.md, CONTRIBUTING.md, this file, README.md,
    PRIVACY.md, THIRD_PARTY.md.
- [ ] `.github/workflows/ci.yml` and release workflow present.
- [ ] `deny.toml` present (cargo-deny not installed locally — run in CI).

## Windows (device)
- [ ] Installer builds (WiX/Inno) and installs/uninstalls cleanly.
- [ ] Portable build runs from a removable drive without writing outside its folder.
- [ ] WebView2 rendering: navigation, back/forward/reload, title/favicon, audio indicator.
- [ ] New Tab page: Zynix logo, centered search, bookmark tiles, starfield respects Reduce Motion.
- [ ] Tabs: horizontal/vertical, close/duplicate/drag-reorder, close-last-closes-window.
- [ ] Shortcuts: Ctrl+T/W/Tab/L/R, Alt+Left/Right, Ctrl+Shift+N.
- [ ] Pop-ups open as new tabs; external links open in most-recently-focused normal window.
- [ ] Tab suspension after idle interval; never suspends active/audio tabs.
- [ ] Crash view: "Tab crashed — Reload" for renderer crashes.
- [ ] Ad blocking: built-in lists load, shield toggle saves exception + reload, custom lists
    HTTPS-only.
- [ ] Filter updates: startup check, "Update now", intervals 24h/48h/7d/manual, status shown.
- *Private browsing:* violet/slate tint, no history/cookies/storage persisted, clear-on-exit.
- *Downloads:* confirmation dialog, pause/resume/cancel, Prism fallback, private download
    no-persistence proof.
- [ ] Set-as-default-browser via Windows settings UI only.
- [ ] First-run "Import bookmarks" banner.
- [ ] Netscape bookmark import; session restore ("Continue where you left off").

## Android (device)
- [ ] Debug APK/AAB builds with cargo-ndk + Gradle (unsigned artifacts on `v*` tags).
- [ ] System WebView rendering on Android 12, 13, 14, 15.
- [ ] Bottom address bar, card/grid tab switcher, share sheet, Open-in-app.
- [ ] Shield toggle, filter lists, download notifications.
- [ ] SAF picker for private downloads; private download no-persistence proof.
- [ ] No crashes on rotation / low memory.

## CI
- [ ] GitHub Actions: cargo test, core integration, Windows release, Android build.
- [ ] Unsigned artifacts published on `v*` tags.
- [ ] cargo-deny license/advisory/source checks pass.
