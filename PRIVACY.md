# Zynix Browser — Privacy

## No telemetry
Zynix does not collect, transmit, or sell any browsing data. There is no telemetry, no
usage reporting, and no self-updater.

## Data that stays on your device
- History, bookmarks, sessions, settings, and download records are stored in a local SQLite
  database only (normal mode).
- Filter lists are cached locally after download; the last valid cache is kept on failure.

## Private browsing
Private windows use an isolated, non-persistent profile:
- No history, cookies, localStorage, IndexedDB, service-worker, cache-storage, or session data
  is written to disk.
- Private tabs are never saved to or restored from the session file.
- Private download metadata is kept in memory only and is discarded when the private window
  closes; the output file itself may remain where you saved it.
- Camera, microphone, geolocation, and notifications are denied by default.

## Clearing browsing data
You can clear history, cookies/site data, cached files, and download records for a chosen time
range. Clearing download history removes the record only — the files themselves are not deleted.

## Network behavior
- Filter lists are fetched from their publishers over HTTPS; every redirect hop is validated to
  remain HTTPS, with loopback/private/link-local destinations rejected.
- Search uses DuckDuckGo by default via an HTTPS template; you may replace it with another
  HTTPS template.
- External links open in the most recently focused normal window (never a private window).

## Platform limitations
- WebView2 and Android WebView do not expose APIs to clear every storage bucket on all versions;
  some site data may require OS-level clearing. Clearing is attempted where the platform
  supports it.
