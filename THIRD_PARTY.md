# Zynix Browser — Third-party notices

Zynix Browser depends on the following third-party components. Each retains its own license.

## Runtime dependencies
- Prism Download Manager (prism-engine, prism-core, prism-video, prism-torrent)
  — MPL-2.0 — https://github.com/FortoGraphy/prism-download-manager
- adblock-rust — MPL-2.0 — https://github.com/gerhardlazu/adblock-rust
- rusqlite / bundled SQLite — public domain / MIT-like — https://github.com/rusqlite/rusqlite
- Slint — various (see slint license) — https://slint.dev
- webview2-com / webview2-com-sys — MIT — https://github.com/widgety/webview2-rs
- windows-rs — MIT — https://github.com/microsoft/windows-rs
- tokio, reqwest, serde, url, uuid, chrono, regex, dirs, tempfile, async-trait, thiserror,
  tracing — MIT/Apache-2.0

## Build tools (optional)
- cargo-deny — MPL-2.0 — https://github.com/EmbarkStudios/cargo-deny
- cargo-ndk — MPL-2.0 — https://github.com/filosottile/cargo-ndk (community)
- WiX / Inno Setup — various — used only for Windows packaging

## Filter lists (fetched at runtime, not shipped)
- EasyList — https://easylist.to/easylist/easylist.txt
- EasyPrivacy — https://easylist.to/easylist/easyprivacy.txt
- uBlock Annoyances — https://ublockorigin.github.io/uAssets/filters/annoyances.txt

Each list is distributed under its own terms; enabling a list constitutes acceptance of its
license. Built-in lists are enabled by default and individually toggleable.
