# Lyra — Native macOS Apple Silicon (`aarch64-apple-darwin`) Port

Status: **Unofficial local build verified on Apple M2 Pro (macOS 27.3, arm64, Swift 6.4.4, Command Line Tools only).**

> See [`README.md`](README.md) for the user-facing overview, limitations, and manual update steps.

## Build & Run (No Paid Apple Developer Membership Required)

Prerequisites:
- Apple Silicon Mac running **macOS 14.0+**
- Xcode Command Line Tools (`xcode-select --install`) — full `Xcode.app` is **not** required
- Rust toolchain (`rustup` / `cargo`, edition 2024)

Build and ad-hoc sign `dist/Lyra.app`:

```bash
# Release build (default)
bash scripts/build-macos.sh

# Fast debug build
LYRA_PROFILE=debug bash scripts/build-macos.sh
```

Launch:

```bash
# Live macOS MusicKit mode (library browsing & playback)
open dist/Lyra.app

# Offline mock mode (full UI demo with sample library)
dist/Lyra.app/Contents/MacOS/lyra --mock
```

> `crates/lyra-app/build.rs` and `scripts/build-macos.sh` add `-Wl,-rpath,/usr/lib/swift` so `@rpath/libswift_Concurrency.dylib` resolves at runtime on macOS.

---

## Architecture Changes (Linux Preserved)

| Area | Change | Linux Impact |
|---|---|---|
| `crates/lyra-fairplay` | `build.rs` skips `guard.c` and ELF `sret_aarch64.S` outside `linux`/`android`. Added `src/android_stub.rs` for non-Linux targets; gated `android/aarch64` discovery in `paths.rs`. | **Unchanged** — Linux `libhybris` + FairPlay path untouched. |
| `crates/lyra-audio` | Moved `pipewire` to `[target.'cfg(target_os = "linux")'.dependencies]`. Added non-Linux stubs `devices_stub.rs` and `output_stub.rs`; gated `rates.rs`, `Error::PipeWire`, `wake_tx`, and `volume::props_pod`. | **Unchanged** — PipeWire backend untouched. |
| `crates/lyra-musickit` *(new)* | Swift bridge (`swift/LyraMusicKit.swift`, built via `swiftc` in `build.rs`) implementing `lyra_core::Catalog` and `lyra_core::Playback` over Apple's `MusicKit` (`MusicAuthorization`, `MusicSubscription`, `MusicLibraryRequest`, `ApplicationMusicPlayer.shared`), including direct catalog song playback from public iTunes Search metadata and `Song.audioVariants` encoding. | **Zero impact** — only pulled into `lyra-app` under `[target.'cfg(target_os = "macos")'.dependencies]`. |
| `crates/lyra-mpris` | Added `build.rs`, `src/macos.rs`, and `swift/LyraMediaControls.swift` for native `MPNowPlayingInfoCenter` / `MPRemoteCommandCenter` media controls on macOS. | **Unchanged** — Linux D-Bus/MPRIS2 path untouched; `build.rs` exits immediately outside macOS. |
| `crates/lyra-app` | `backend.rs` selects `MusicKitCatalog` + `MusicKitPlayback` (with optional `lyra-musicapp` hybrid fallback) on `target_os = "macos"` (`--mock` unchanged). `app/account.rs` uses `MusicAuthorization`/`MusicSubscription`. `app/prefs.rs` defaults macOS to Library → Albums. `update.rs`/`app/updates.rs`/`ui/settings.rs` disable the upstream Linux updater on macOS (`UPSTREAM_UPDATES_SUPPORTED`). `ui/menu.rs`/`ui/playlists.rs`/`app/playlist_edit.rs` hide unsupported playlist writes when `!catalog.can_edit_playlists()`. | **Unchanged** — Linux account/FairPlay/playlist/updater flow untouched. |
| `packaging/macos/Info.plist`, `scripts/build-macos.sh` | Bundles `dist/Lyra.app` with `NSAppleMusicUsageDescription`, `LSMinimumSystemVersion = 14.0`, and ad-hoc signing (`codesign --force --sign -`). | Linux-only packaging untouched. |

---

## Locally Verified vs. Unavailable vs. Distribution Requirements

### Locally Verified on M2 Pro (Ad-Hoc Signed, No Paid Developer Account)

- Full workspace compilation (`cargo check --workspace --offline`) on `aarch64-apple-darwin`
- Native `Mach-O thin (arm64)` bundle built and ad-hoc signed (`dist/Lyra.app`)
- Native **Metal GPU** Rune UI rendering in both `--mock` and live `--real` modes
- Unit tests passing: `lyra-core` (42/42), `lyra-mpris` (13/13), `lyra-musickit` (3/3 unit tests), `lyra-scrobble` (42/42)
- `MusicAuthorization.request()` → `.authorized`
- `MusicSubscription.current` → `can_play_catalog: true`, `has_cloud_library: true`
- `MusicLibraryRequest` live loading inside `Lyra.app` (albums, playlists, artists, and songs verified against a real Apple Music library)
- **Artwork verified visually in `dist/Lyra.app`**: MusicKit on macOS returns ephemeral `musicKit://artwork/transient/600x600?id=...` URLs (not `https://`). Retaining each `MusicKit.Artwork` object in `ArtworkStore` inside `LyraMusicKit.swift`, fetching via `URLSession.shared.data(from:)`, re-encoding ~2.4 MB PNGs to compact JPEGs (~230–550 KB), and routing `musicKit://artwork/` through `be.catalog.image(url)` in `crates/lyra-app/src/art.rs` renders album covers and playlist thumbnails in `Lyra.app`.
- **Library playback diagnosis & queue support**:
  - `iTunesLibrary` testing confirmed that `"Apple Music AAC audio file"` tracks stream cleanly via `ApplicationMusicPlayer.shared`, whereas un-downloaded cloud-only uploaded/matched `"MPEG-4"`/`"AAC"` files (`isCloud=true, hasLocation=false`) return `MPMusicPlayerControllerErrorDomain Code=6`.
  - `LyraMusicKit.swift` now formats `Code=6` errors with a clear explanation instead of a raw error code, adds `lyra_mk_play_queue` (`ApplicationMusicPlayer.Queue(for:startingAt:)`), and updates `lyra_mk_status_json` from `player.queue.currentEntry`. Multi-track `Queue` + `skipToNextEntry()` was verified in a standalone `.app` diagnostic (`DiagCompare.app`).
- **Volume slider honesty**:
  - Linux (`lyra-audio/src/volume.rs`) sets per-stream `SPA_PROP_channelVolumes` cubic software gain on PipeWire.
  - On macOS, `MusicKit.framework` exposes **no** per-player volume API on `ApplicationMusicPlayer`/`MusicPlayer`, and `MPMusicPlayerController.volume` is deprecated (`ios(3.0, 7.0)`) and system-wide. `MusicKitPlayback::set_volume` now returns an explicit error, `Lyra::set_volume` is a no-op on macOS MusicKit mode (never mutating macOS system volume), and `volume_slider` renders a non-interactive **`System vol`** indicator with an accessible explanation.

### Known Runtime Limitations (No Paid Developer Token / Black-Box DRM)

- **Unavailable without a MusicKit developer token** (returns explicit `DEV_TOKEN_REQUIRED_MSG` error in UI):
  - Catalog Search (`MusicCatalogSearchRequest`)
  - Catalog resource lookups (`MusicCatalogResourceRequest`, `MusicDataRequest`)
  - Home, New, Radio, Made for You, Recently Played, Lyrics, Add to Library
  - Playing arbitrary catalog tracks not in the user's Apple Music library
  - In `cargo test`, `DefaultMusicTokenProvider`, `MusicCatalogSearchRequest`, `MusicCatalogResourceRequest`, and `MusicDataRequest` all fail with `MusicKit.MusicTokenRequestError.developerTokenRequestFailed` (`code=5`).
- **Unavailable with black-box `ApplicationMusicPlayer` DRM** (no raw PCM exposed):
  - 10-band EQ, Sing-Along vocal reduction, AutoMix beat-aligned blending, Sound Check DSP, OpenJOC binaural Dolby Atmos
  - Offline encrypted catalog downloads
  - Audio output device picker (controlled by macOS Sound settings)
  - In-app volume slider (controlled by macOS system volume)
- **Current macOS status updates (since initial MusicKit bring-up):**
  - Direct full-song playback and multi-track queuing of non-library catalog tracks via `ApplicationMusicPlayer.shared` (decoded from public iTunes Search metadata; no dev token, no WebKit, no temporary playlists, no library modifications).
  - Catalog auto-start bug resolved by treating transitional `.paused`/`.stopped` states during `prepareToPlay()` as `Loading` (`isStartingPlay` + `waitForPlayingTransition` in `LyraMusicKit.swift`, and ignoring `Paused` while `Loading` in `app/playback.rs`).
  - Native macOS Now Playing & media keys implemented via `MPNowPlayingInfoCenter` / `MPRemoteCommandCenter` in `crates/lyra-mpris`.
  - Music.app native EQ control (enable/disable, presets, Manual preamp/bands) available when `Music.app` fallback mode is active.
  - Available `Song.audioVariants` badges exposed honestly without claiming active stream codec, bit depth, or sample rate.
  - Playlist editing is honestly disabled and hidden on macOS (`MusicLibrary` write APIs are `@available(macOS, unavailable)` and Apple Music API writes require a paid developer token).
  - Upstream Linux software updater is disabled on macOS (`UPSTREAM_UPDATES_SUPPORTED = !cfg!(target_os = "macos")`).
- **Remaining macOS gaps not yet implemented:**
  - `ApplicationMusicPlayer` playback test inside bare `cargo test` binary hangs because `cargo test` lacks an `.app` bundle (`Info.plist`) and AppKit runloop — the `live_musickit_bridge_smoke` test is marked `#[ignore]`; playback must be tested inside a `.app` bundle.
  - Native macOS notifications (`UNUserNotificationCenter`) are currently stubbed.
  - CoreAudio direct PCM output for unencrypted local/uploaded files is currently stubbed (`output_stub.rs`).
  - App icon (`.icns`) and `.dmg` packaging are not yet added.
  - Note: on restart, cached `~/Library/Caches/lyra/startup/albums.json` holds ephemeral `musicKit://artwork/transient/...` URLs from the previous process until `reload_for_account()` refreshes the library list in-memory.

### Distribution & Paid Account Requirements (Not Needed for Local Builds)

To distribute publicly or enable full MusicKit catalog search/playback:
- **Paid Apple Developer Program membership (\$99/year)**
- Register an explicit **App ID** with the **MusicKit** App Service enabled (for automatic developer tokens via `DefaultMusicTokenProvider`) or register a **Media ID + `.p8` private key** (for signed ES256 developer tokens)
- **Developer ID Application** certificate + **Apple Notarization** (`notarytool`) + stapling so Gatekeeper accepts the `.app`/`.dmg` on other Macs without warnings
- Note: ad-hoc signed builds (`codesign --sign -`, `TeamIdentifier=not set`) only run locally on the build machine and cannot carry restricted Apple Developer entitlements or pass Gatekeeper notarization.

---

## Experimental Opt-In `lyra-musicapp` Hybrid Backend (`feat/macos-musicapp-hybrid`)

Adds a pure-Rust (`#![forbid(unsafe_code)]`, zero Swift) opt-in backend in `crates/lyra-musicapp` alongside the default `MusicKit` backend:

- **Default:** `MusicKit` library-only mode (`musicapp_catalog = false` in prefs).
- **Opt-in toggle:** **Settings → Experimental catalog playback (Music.app)** (also adds `NSAppleEventsUsageDescription` to `packaging/macos/Info.plist`).
- **Catalog metadata & artwork:** Public unauthenticated iTunes Search & Lookup APIs (`itunes:song:` / `itunes:album:` / `itunes:artist:` prefixed IDs, HTTPS `{w}x{h}bb.jpg` artwork templates).
- **Verified album track selection:** LaunchServices `open -g -a Music music://music.apple.com/...` (never AppleScript `open location`), temporary mute of `Music.app` app-specific `sound volume`, disables `shuffle enabled`, steps `next track` verifying normalized title + duration (`±2.5s`), seeks, verifies active `playing` state, and restores volume/shuffle via RAII `Drop` guard on success, error, timeout, or cancellation.
- **Honest limitations:** Never modifies macOS system volume or automatically modifies the library. Catalog playlists (order unverified) and arbitrary multi-song catalog queues are explicitly unsupported.
- **Unit tests:** `cargo test -p lyra-musicapp` (15/15 passed) and `cargo test -p lyra-app --bin lyra musicapp_catalog_defaults_off_and_round_trips` (1/1 passed).
