# Zynix Browser
[](~)

A privacy-focused web browser for Windows (Slint + WebView2) and Android (System WebView +
Kotlin + Rust/UniFFI), with Prism-powered downloads, adblock-rust filter lists, and first-class
private browsing.

## Status

This is a buildable, tested implementation (not a roadmap). See RELEASE_CHECKLIST.md for the
manual verification steps that still require a physical Windows/Android device.

## Crates

- `zynix-core` — platform-neutral domain logic (tabs, storage, filters, downloads, sessions,
  URL/search parsing, suspension). No UI toolkit dependency.
- `zynix-desktop` — Windows shell: Slint chrome + WebView2 rendering + Prism downloads.
- `zynix-android` — UniFFI bridge exposing `zynix-core` to the Kotlin/Android System WebView shell.

## Build (Windows)

Requires Rust 1.88+ and the GNU MinGW toolchain on PATH (MSVC linker is not installed on this
dev machine; CI uses MSVC on windows-latest):

```
$env:PATH="D:\mingw64\bin;$env:PATH"
cargo +stable-x86_64-pc-windows-gnu check
cargo +stable-x86_64-pc-windows-gnu test
```

## Build (Android)

Requires Android SDK/NDK, the Rust Android targets, and `cargo-ndk` (none installed on this dev
machine). See BUILD.md.

## Repository layout

```
Cargo.toml              workspace manifest (Prism pinned as git deps)
crates/
  zynix-core/           shared domain logic + tests
  zynix-desktop/        Windows Slint + WebView2 shell
  zynix-android/        UniFFI bridge (+ android/ Gradle project to be added)
assets/                 branding (icon.ico, icon.png, logo.svg)
.github/workflows/      CI + release workflows
```

## License

MIT. See LICENSE.

## Privacy

No telemetry. No self-updater. Private browsing never persists to SQLite/Prism. See PRIVACY.md.
