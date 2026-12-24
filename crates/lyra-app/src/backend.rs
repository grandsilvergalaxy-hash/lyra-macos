//! The two services the UI talks to, behind `lyra_core`'s traits.
//!
//! `--mock` (and every build without the `real` feature) runs on `lyra_core::mock`. With
//! `real`, [`Backend::real`] is the one place that names `lyra_apple` and `lyra_player`; it
//! uses exactly the signatures in `crates/README.md`.

use std::sync::Arc;
#[cfg(all(feature = "real", target_os = "macos"))]
use std::sync::atomic::{AtomicBool, Ordering};

use lyra_core::{Catalog, Credentials, Playback};

#[cfg(all(feature = "real", target_os = "macos"))]
struct HybridState {
    enabled: AtomicBool,
    musicapp_fallback: AtomicBool,
    musicapp_active: AtomicBool,
    musicapp_pb: lyra_musicapp::MusicAppPlayback,
}

/// Hybrid macOS catalog: `MusicKit` is default for library browsing and all requests
/// when experimental `Music.app` catalog mode is off. When opted in, search and `itunes:`
/// album/artist lookups route to the public iTunes Search/Lookup APIs.
#[cfg(all(feature = "real", target_os = "macos"))]
#[derive(Clone)]
struct HybridCatalog {
    musickit: lyra_musickit::MusicKitCatalog,
    musicapp: lyra_musicapp::MusicAppCatalog,
    state: Arc<HybridState>,
}

#[cfg(all(feature = "real", target_os = "macos"))]
impl HybridCatalog {
    fn enabled(&self) -> bool {
        self.state.enabled.load(Ordering::Acquire)
    }
}

#[cfg(all(feature = "real", target_os = "macos"))]
impl Catalog for HybridCatalog {
    fn home(&self) -> lyra_core::Result<Vec<lyra_core::Shelf>> {
        self.musickit.home()
    }

    fn search(&self, query: &str) -> lyra_core::Result<lyra_core::SearchResults> {
        if self.enabled() {
            self.musicapp.search(query)
        } else {
            self.musickit.search(query)
        }
    }

    fn suggestions(&self, query: &str) -> lyra_core::Result<Vec<String>> {
        self.musickit.suggestions(query)
    }

    fn browse(&self) -> lyra_core::Result<lyra_core::BrowseHome> {
        self.musickit.browse()
    }

    fn album(&self, id: &str) -> lyra_core::Result<lyra_core::Album> {
        if lyra_musicapp::is_itunes_id(id) {
            if self.enabled() {
                self.musicapp.album(id)
            } else {
                Err(lyra_core::Error::Other(
                    "Enable Experimental catalog playback (Music.app) in Settings to view catalog albums.".into(),
                ))
            }
        } else {
            self.musickit.album(id)
        }
    }

    fn playlist(&self, id: &str) -> lyra_core::Result<lyra_core::Playlist> {
        if lyra_musicapp::is_itunes_id(id) {
            Err(lyra_core::Error::Other(
                lyra_musicapp::UNSUPPORTED_PLAYLIST_MSG.into(),
            ))
        } else {
            self.musickit.playlist(id)
        }
    }

    fn artist(&self, id: &str) -> lyra_core::Result<lyra_core::Artist> {
        if lyra_musicapp::is_itunes_id(id) {
            if self.enabled() {
                self.musicapp.artist(id)
            } else {
                Err(lyra_core::Error::Other(
                    "Enable Experimental catalog playback (Music.app) in Settings to view catalog artists.".into(),
                ))
            }
        } else {
            self.musickit.artist(id)
        }
    }

    fn lyrics(&self, track_id: &str) -> lyra_core::Result<lyra_core::Lyrics> {
        self.musickit.lyrics(track_id)
    }

    fn library_playlists(&self) -> lyra_core::Result<Vec<lyra_core::Playlist>> {
        self.musickit.library_playlists()
    }

    fn library_albums(&self) -> lyra_core::Result<Vec<lyra_core::Album>> {
        self.musickit.library_albums()
    }

    fn library_songs(&self, offset: usize) -> lyra_core::Result<Vec<lyra_core::Track>> {
        self.musickit.library_songs(offset)
    }

    fn library_songs_paged(
        &self,
        on_page: &mut dyn FnMut(Vec<lyra_core::Track>) -> bool,
    ) -> lyra_core::Result<()> {
        self.musickit.library_songs_paged(on_page)
    }

    fn recently_played(&self) -> lyra_core::Result<Vec<lyra_core::Item>> {
        self.musickit.recently_played()
    }

    fn recently_added(&self) -> lyra_core::Result<Vec<lyra_core::Item>> {
        self.musickit.recently_added()
    }

    fn add_to_library(&self, kind: lyra_core::LibraryAdd, id: &str) -> lyra_core::Result<()> {
        if lyra_musicapp::is_itunes_id(id) {
            Err(lyra_core::Error::Other(
                lyra_musicapp::UNSUPPORTED_LIBRARY_ADD_MSG.into(),
            ))
        } else {
            self.musickit.add_to_library(kind, id)
        }
    }

    fn library_artists(&self) -> lyra_core::Result<Vec<lyra_core::Artist>> {
        self.musickit.library_artists()
    }

    fn library_artist(&self, id: &str) -> lyra_core::Result<lyra_core::Artist> {
        if lyra_musicapp::is_itunes_id(id) {
            self.artist(id)
        } else {
            self.musickit.library_artist(id)
        }
    }

    fn made_for_you(&self) -> lyra_core::Result<Vec<lyra_core::Playlist>> {
        self.musickit.made_for_you()
    }

    fn image(&self, url: &str) -> lyra_core::Result<Vec<u8>> {
        if lyra_musickit::is_musickit_artwork_url(url) {
            self.musickit.image(url)
        } else {
            self.musicapp.image(url)
        }
    }

    fn radio(&self) -> lyra_core::Result<lyra_core::RadioHome> {
        self.musickit.radio()
    }

    fn station(&self, id: &str) -> lyra_core::Result<lyra_core::Station> {
        self.musickit.station(id)
    }

    fn station_tracks(&self, id: &str, offset: usize) -> lyra_core::Result<lyra_core::StationTracks> {
        self.musickit.station_tracks(id, offset)
    }

    fn can_edit_playlists(&self) -> bool {
        self.musickit.can_edit_playlists()
    }

    fn create_library_playlist(
        &self,
        name: &str,
        description: Option<&str>,
        tracks: &[lyra_core::Track],
    ) -> lyra_core::Result<lyra_core::Playlist> {
        self.musickit
            .create_library_playlist(name, description, tracks)
    }

    fn add_playlist_tracks(&self, id: &str, tracks: &[lyra_core::Track]) -> lyra_core::Result<()> {
        self.musickit.add_playlist_tracks(id, tracks)
    }
}

/// Hybrid macOS playback: routes library tracks to `MusicKit` (`ApplicationMusicPlayer`)
/// and non-library `itunes:` catalog tracks to `Music.app` when opted in.
#[cfg(all(feature = "real", target_os = "macos"))]
#[derive(Clone)]
struct HybridPlayback {
    musickit: lyra_musickit::MusicKitPlayback,
    state: Arc<HybridState>,
}

#[cfg(all(feature = "real", target_os = "macos"))]
impl HybridPlayback {
    fn use_musicapp(&self) -> bool {
        self.state.enabled.load(Ordering::Acquire)
            && self.state.musicapp_fallback.load(Ordering::Acquire)
            && self.state.musicapp_active.load(Ordering::Acquire)
    }
}

#[cfg(all(feature = "real", target_os = "macos"))]
impl Playback for HybridPlayback {
    fn capabilities(&self) -> lyra_core::BackendCapabilities {
        if self.use_musicapp() {
            self.state.musicapp_pb.capabilities()
        } else {
            self.musickit.capabilities()
        }
    }

    fn play(
        &self,
        track: &lyra_core::Track,
        pref: lyra_core::PlaybackPref,
        start_ms: u64,
    ) -> lyra_core::Result<lyra_core::StreamQuality> {
        if lyra_musicapp::is_itunes_id(&track.id) {
            if !self.state.enabled.load(Ordering::Acquire) {
                return Err(lyra_core::Error::Other(
                    "Enable Catalog search (iTunes API) in Settings to play non-library catalog tracks.".into(),
                ));
            }
            if !self.state.musicapp_fallback.load(Ordering::Acquire) {
                self.state.musicapp_pb.cancel_pending();
                if self.state.musicapp_active.swap(false, Ordering::AcqRel) {
                    let _ = self.state.musicapp_pb.stop();
                }
                return self.musickit.play(track, pref, start_ms);
            }
            let _ = self.musickit.pause();
            self.state.musicapp_active.store(true, Ordering::Release);
            match self.state.musicapp_pb.play(track, pref, start_ms) {
                Ok(q) => Ok(q),
                Err(e) => {
                    self.state.musicapp_active.store(false, Ordering::Release);
                    Err(e)
                }
            }
        } else {
            self.state.musicapp_pb.cancel_pending();
            if self.state.musicapp_active.swap(false, Ordering::AcqRel) {
                let _ = self.state.musicapp_pb.stop();
            }
            self.musickit.play(track, pref, start_ms)
        }
    }

    fn pause(&self) -> lyra_core::Result<()> {
        if self.use_musicapp() {
            self.state.musicapp_pb.pause()
        } else {
            self.musickit.pause()
        }
    }

    fn resume(&self) -> lyra_core::Result<()> {
        if self.use_musicapp() {
            self.state.musicapp_pb.resume()
        } else {
            self.musickit.resume()
        }
    }

    fn stop(&self) -> lyra_core::Result<()> {
        self.state.musicapp_pb.cancel_pending();
        if self.state.musicapp_active.swap(false, Ordering::AcqRel) {
            let _ = self.state.musicapp_pb.stop();
        }
        self.musickit.stop()
    }

    fn seek(&self, position_ms: u64) -> lyra_core::Result<()> {
        if self.use_musicapp() {
            self.state.musicapp_pb.seek(position_ms)
        } else {
            self.musickit.seek(position_ms)
        }
    }

    fn set_volume(&self, volume: u8) -> lyra_core::Result<()> {
        if self.use_musicapp() {
            self.state.musicapp_pb.set_volume(volume)
        } else {
            self.musickit.set_volume(volume)
        }
    }

    fn status(&self) -> lyra_core::Result<lyra_core::PlayerStatus> {
        if self.use_musicapp() {
            self.state.musicapp_pb.status()
        } else {
            self.musickit.status()
        }
    }

    fn prefetch(
        &self,
        upcoming: &[lyra_core::Track],
        pref: lyra_core::PlaybackPref,
    ) -> lyra_core::Result<()> {
        if self.use_musicapp() {
            self.state.musicapp_pb.prefetch(upcoming, pref)
        } else {
            self.musickit.prefetch(upcoming, pref)
        }
    }

    fn lossless_status(&self) -> lyra_core::Result<lyra_core::LosslessStatus> {
        self.musickit.lossless_status()
    }

    fn drm_sign_in(&self, apple_id: &str, password: &str) -> lyra_core::Result<lyra_core::DrmAuthStep> {
        self.musickit.drm_sign_in(apple_id, password)
    }

    fn drm_submit_code(&self, code: &str) -> lyra_core::Result<lyra_core::DrmAuthStep> {
        self.musickit.drm_submit_code(code)
    }

    fn drm_sign_out(&self) -> lyra_core::Result<()> {
        self.musickit.drm_sign_out()
    }

    fn drm_account(&self) -> lyra_core::Result<lyra_core::DrmAccount> {
        self.musickit.drm_account()
    }

    fn set_credentials(&self, creds: &Credentials) -> lyra_core::Result<()> {
        self.musickit.set_credentials(creds)
    }

    fn set_equalizer(&self, eq: &lyra_core::EqualizerSettings) -> lyra_core::Result<()> {
        self.musickit.set_equalizer(eq)
    }

    fn external_eq_state(&self) -> lyra_core::Result<lyra_core::ExternalEqState> {
        if self.use_musicapp() {
            self.state.musicapp_pb.external_eq_state()
        } else {
            Err(lyra_core::Error::Other(
                "Music.app equalizer is only available when Music.app is the active playback backend.".into(),
            ))
        }
    }

    fn set_external_eq_enabled(&self, enabled: bool) -> lyra_core::Result<()> {
        if self.use_musicapp() {
            self.state.musicapp_pb.set_external_eq_enabled(enabled)
        } else {
            Err(lyra_core::Error::Other(
                "Music.app equalizer is only available when Music.app is the active playback backend.".into(),
            ))
        }
    }

    fn set_external_eq_preset(&self, name: &str) -> lyra_core::Result<()> {
        if self.use_musicapp() {
            self.state.musicapp_pb.set_external_eq_preset(name)
        } else {
            Err(lyra_core::Error::Other(
                "Music.app equalizer is only available when Music.app is the active playback backend.".into(),
            ))
        }
    }

    fn set_external_eq_preamp(&self, db: f32) -> lyra_core::Result<()> {
        if self.use_musicapp() {
            self.state.musicapp_pb.set_external_eq_preamp(db)
        } else {
            Err(lyra_core::Error::Other(
                "Music.app equalizer is only available when Music.app is the active playback backend.".into(),
            ))
        }
    }

    fn set_external_eq_band(&self, band: usize, db: f32) -> lyra_core::Result<()> {
        if self.use_musicapp() {
            self.state.musicapp_pb.set_external_eq_band(band, db)
        } else {
            Err(lyra_core::Error::Other(
                "Music.app equalizer is only available when Music.app is the active playback backend.".into(),
            ))
        }
    }

    fn set_transition_mode(&self, mode: lyra_core::TransitionMode) -> lyra_core::Result<()> {
        self.musickit.set_transition_mode(mode)
    }

    fn set_loudness_norm(&self, settings: lyra_core::LoudnessSettings) -> lyra_core::Result<()> {
        self.musickit.set_loudness_norm(settings)
    }

    fn set_sing_along(&self, settings: lyra_core::SingAlongSettings) -> lyra_core::Result<()> {
        self.musickit.set_sing_along(settings)
    }
}

#[derive(Clone)]
pub struct Backend {
    pub catalog: Arc<dyn Catalog>,
    pub playback: Arc<dyn Playback>,
    pub mock: bool,
    #[cfg(feature = "real")]
    apple: Option<lyra_apple::AppleMusic>,
    #[cfg(feature = "real")]
    pub native: Option<Arc<lyra_player::NativePlayback>>,
    #[cfg(all(feature = "real", target_os = "macos"))]
    hybrid: Option<Arc<HybridState>>,
}

impl Backend {
    pub fn mock() -> Self {
        Self {
            catalog: Arc::new(lyra_core::mock::MockCatalog::default()),
            playback: Arc::new(lyra_core::mock::MockPlayback::default()),
            mock: true,
            #[cfg(feature = "real")]
            apple: None,
            #[cfg(feature = "real")]
            native: None,
            #[cfg(all(feature = "real", target_os = "macos"))]
            hybrid: None,
        }
    }

    /// The mock catalog with a test's own playback (no keyring, no real player).
    #[cfg(test)]
    pub fn with_playback(playback: Arc<dyn Playback>) -> Self {
        Self {
            playback,
            ..Self::mock()
        }
    }

    /// Apple Music + native playback. Cheap: a saved FairPlay session restores on a
    /// background thread, so the window never waits for it.
    #[cfg(all(feature = "real", not(target_os = "macos")))]
    pub fn real(creds: Credentials, offline_mode: bool) -> Self {
        let apple = lyra_apple::AppleMusic::new(creds);
        let native = Arc::new(lyra_player::NativePlayback::new_with_offline(offline_mode));
        Self {
            catalog: Arc::new(apple.clone()),
            playback: native.clone(),
            mock: false,
            apple: Some(apple),
            native: Some(native),
            #[cfg(all(feature = "real", target_os = "macos"))]
            hybrid: None,
        }
    }

    /// Experimental macOS MusicKit backend (default) with optional opt-in
    /// `Music.app` hybrid mode for non-library catalog search & album-context playback.
    #[cfg(all(feature = "real", target_os = "macos"))]
    pub fn real(
        _creds: Credentials,
        _offline_mode: bool,
        musicapp_catalog: bool,
        musicapp_fallback: bool,
    ) -> Self {
        let state = Arc::new(HybridState {
            enabled: AtomicBool::new(musicapp_catalog),
            musicapp_fallback: AtomicBool::new(musicapp_fallback),
            musicapp_active: AtomicBool::new(false),
            musicapp_pb: lyra_musicapp::MusicAppPlayback::new(),
        });
        let musickit_cat = lyra_musickit::MusicKitCatalog::new();
        let musickit_pb = lyra_musickit::MusicKitPlayback::new();
        let musicapp_cat = lyra_musicapp::MusicAppCatalog::default();
        Self {
            catalog: Arc::new(HybridCatalog {
                musickit: musickit_cat,
                musicapp: musicapp_cat,
                state: Arc::clone(&state),
            }),
            playback: Arc::new(HybridPlayback {
                musickit: musickit_pb,
                state: Arc::clone(&state),
            }),
            mock: false,
            apple: None,
            native: None,
            hybrid: Some(state),
        }
    }

    /// Updates the experimental `Music.app` catalog toggle at runtime on macOS.
    pub fn set_musicapp_catalog(&self, enabled: bool) {
        #[cfg(all(feature = "real", target_os = "macos"))]
        if let Some(h) = &self.hybrid {
            h.enabled.store(enabled, Ordering::Release);
            if !enabled {
                h.musicapp_pb.cancel_pending();
                if h.musicapp_active.swap(false, Ordering::AcqRel) {
                    let _ = h.musicapp_pb.stop();
                }
            }
        }
        #[cfg(not(all(feature = "real", target_os = "macos")))]
        let _ = enabled;
    }

    /// Updates the optional `Music.app` playback fallback toggle at runtime on macOS.
    pub fn set_musicapp_playback_fallback(&self, enabled: bool) {
        #[cfg(all(feature = "real", target_os = "macos"))]
        if let Some(h) = &self.hybrid {
            h.musicapp_fallback.store(enabled, Ordering::Release);
            if !enabled {
                h.musicapp_pb.cancel_pending();
                if h.musicapp_active.swap(false, Ordering::AcqRel) {
                    let _ = h.musicapp_pb.stop();
                }
            }
        }
        #[cfg(not(all(feature = "real", target_os = "macos")))]
        let _ = enabled;
    }

    /// Reports capabilities of the currently active playback backend.
    pub fn capabilities(&self) -> lyra_core::BackendCapabilities {
        self.playback.capabilities()
    }

    /// Cancels any pending non-blocking playback selection immediately (lock-free atomic bump).
    pub fn cancel_pending_play(&self) {
        #[cfg(all(feature = "real", target_os = "macos"))]
        if let Some(h) = &self.hybrid {
            h.musicapp_pb.cancel_pending();
        }
    }

    /// True when `Music.app` is currently handling playback (so app-specific volume is active).
    pub fn musicapp_playback_active(&self) -> bool {
        #[cfg(all(feature = "real", target_os = "macos"))]
        if let Some(h) = &self.hybrid {
            return h.enabled.load(Ordering::Acquire)
                && h.musicapp_fallback.load(Ordering::Acquire)
                && h.musicapp_active.load(Ordering::Acquire);
        }
        false
    }

    /// Picks the backend for this launch: mock with `--mock` or without the `real` feature.
    #[cfg(not(target_os = "macos"))]
    pub fn for_launch(mock_flag: bool, offline_mode: bool) -> Self {
        #[cfg(feature = "real")]
        if !mock_flag {
            return Self::real(Credentials::default(), offline_mode);
        }
        let _ = (mock_flag, offline_mode);
        Self::mock()
    }

    /// Picks the backend for this launch on macOS (MusicKit default, optional Music.app hybrid).
    #[cfg(target_os = "macos")]
    pub fn for_launch(
        mock_flag: bool,
        offline_mode: bool,
        musicapp_catalog: bool,
        musicapp_fallback: bool,
    ) -> Self {
        #[cfg(feature = "real")]
        if !mock_flag {
            return Self::real(
                Credentials::default(),
                offline_mode,
                musicapp_catalog,
                musicapp_fallback,
            );
        }
        let _ = (mock_flag, offline_mode, musicapp_catalog, musicapp_fallback);
        Self::mock()
    }

    #[cfg(feature = "real")]
    pub fn history(&self) -> Option<lyra_apple::activity::History> {
        self.apple
            .clone()
            .and_then(lyra_apple::activity::History::new)
    }

    /// Hands new credentials to both catalog and playback. Blocking: call it on a worker.
    pub fn apply_credentials(&self, creds: &Credentials) -> lyra_core::Result<()> {
        #[cfg(feature = "real")]
        if let Some(apple) = &self.apple {
            apple.set_credentials(creds.clone());
        }
        self.playback.set_credentials(creds)
    }

    /// Signed-out catalog access needs only the developer token Apple's web player uses.
    /// Blocking.
    pub fn developer_token(&self) -> lyra_core::Result<String> {
        #[cfg(feature = "real")]
        if self.apple.is_some() {
            return lyra_apple::AppleMusic::fetch_developer_token();
        }
        #[cfg(target_os = "macos")]
        if !self.mock {
            return Err(lyra_core::Error::Other(
                lyra_musickit::DEV_TOKEN_REQUIRED_MSG.into(),
            ));
        }
        Ok(if self.mock {
            "mock".into()
        } else {
            String::new()
        })
    }

    /// Adds one catalog resource to the signed-in library. Blocking.
    ///
    /// Mock catalogs record the add so a later library fetch includes it.
    /// `fail-library` is the mock failure id used by tests.
    pub fn add_to_library(&self, kind: lyra_core::LibraryAdd, id: &str) -> lyra_core::Result<()> {
        self.catalog.add_to_library(kind, id)
    }

    /// Adds a catalog song to the signed-in user's favorites. Blocking. Mock builds have no
    /// Apple client.
    pub fn add_favorite_song(&self, catalog_id: &str) -> lyra_core::Result<()> {
        #[cfg(feature = "real")]
        if let Some(apple) = &self.apple {
            return apple.add_favorite_song(catalog_id);
        }
        let _ = catalog_id;
        Err(lyra_core::Error::Other(
            "apple music favorites unavailable".into(),
        ))
    }

    /// The account's storefront once signed in. Blocking.
    pub fn account_storefront(&self) -> lyra_core::Result<String> {
        #[cfg(feature = "real")]
        if let Some(apple) = &self.apple {
            return apple.account_storefront();
        }
        Ok("us".into())
    }
}

impl crate::account::AccountServices for Backend {
    fn drm_account(&self) -> lyra_core::Result<lyra_core::DrmAccount> {
        self.playback.drm_account()
    }
    fn developer_token(&self) -> lyra_core::Result<String> {
        Backend::developer_token(self)
    }
    fn apply_credentials(&self, creds: &Credentials) -> lyra_core::Result<()> {
        Backend::apply_credentials(self, creds)
    }
    fn account_storefront(&self) -> lyra_core::Result<String> {
        Backend::account_storefront(self)
    }
}

#[cfg(all(test, feature = "real", target_os = "macos"))]
mod tests {
    use super::*;

    #[test]
    fn hybrid_capabilities_switch_with_active_backend() {
        let state = Arc::new(HybridState {
            enabled: AtomicBool::new(false),
            musicapp_fallback: AtomicBool::new(false),
            musicapp_active: AtomicBool::new(false),
            musicapp_pb: lyra_musicapp::MusicAppPlayback::new(),
        });
        let pb = HybridPlayback {
            musickit: lyra_musickit::MusicKitPlayback::new(),
            state: Arc::clone(&state),
        };

        // Default: MusicKit capabilities.
        let mk = pb.capabilities();
        assert!(!mk.per_app_volume);
        assert!(!mk.equalizer);
        assert!(!mk.external_eq);
        assert!(mk.audio_variant_metadata);
        assert!(mk.custom_queue);
        assert!(mk.seeking);
        assert!(pb.external_eq_state().is_err());

        // Catalog search enabled, native MusicKit playback default -> still MusicKit capabilities.
        state.enabled.store(true, Ordering::Release);
        assert_eq!(pb.capabilities(), mk);
        assert!(pb.external_eq_state().is_err());

        // Even if musicapp_active flag were set, fallback=false keeps MusicKit authoritative.
        state.musicapp_active.store(true, Ordering::Release);
        assert_eq!(pb.capabilities(), mk);

        // Enable Music.app fallback -> Music.app capabilities (EQ + per-app volume).
        state.musicapp_fallback.store(true, Ordering::Release);
        let ma = pb.capabilities();
        assert!(ma.per_app_volume);
        assert!(!ma.custom_queue);
        assert!(!ma.equalizer);
        assert!(ma.external_eq);
        assert!(!ma.audio_variant_metadata);
        assert!(ma.seeking);

        // Disable fallback -> falls back to MusicKit capabilities immediately.
        state.musicapp_fallback.store(false, Ordering::Release);
        assert_eq!(pb.capabilities(), mk);
        assert!(pb.external_eq_state().is_err());

        // Disable catalog toggle -> stays on MusicKit.
        state.enabled.store(false, Ordering::Release);
        assert_eq!(pb.capabilities(), mk);
    }
}
