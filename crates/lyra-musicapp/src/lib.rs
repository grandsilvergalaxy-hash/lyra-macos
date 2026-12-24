//! Experimental opt-in macOS `Music.app` hybrid backend.
//!
//! Uses only:
//! - Public unauthenticated iTunes Search & Lookup APIs (`https://itunes.apple.com/...`)
//!   for catalog search, album tracklists, artist lookups, and HTTPS artwork URLs.
//! - LaunchServices (`open -g -a Music music://music.apple.com/...`) and AppleScript
//!   (`/usr/bin/osascript`) to control the user's installed `Music.app`.
//!
//! Guarantees:
//! - Never modifies the user's Apple Music library automatically.
//! - Never changes macOS system volume (uses `Music.app`'s app-specific `sound volume`).
//! - Never reports successful playback until the requested track is verified by
//!   normalized title + duration (±2.5s) against `Music.app` metadata.
//! - Restores `Music.app`'s original `sound volume` and `shuffle enabled` on success,
//!   failure, timeout, or cancellation.
//!
//! Unsupported via this backend (labeled explicitly in errors & UI):
//! - Catalog playlists (order cannot be verified via public unauthenticated endpoints).
//! - Arbitrary multi-song catalog queues (only album-context stepping is supported).
//! - Home / Listen Now, Radio, synced lyrics, and Add to Library.
#![forbid(unsafe_code)]

pub mod controller;
pub mod itunes;
pub mod matcher;
pub mod selector;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use lyra_core::{
    Album, Artist, BrowseHome, Catalog, Credentials, DrmAccount, DrmAuthStep, EqualizerSettings,
    Error, Item, LibraryAdd, LosslessStatus, LoudnessSettings, Lyrics, Playback, PlaybackPref,
    PlayerState, PlayerStatus, Playlist, RadioHome, Result, SearchResults, Shelf,
    SingAlongSettings, Station, StationTracks, StreamQuality, Track, TransitionMode,
};

pub use controller::{MusicController, MusicSnapshot, OsascriptController};
pub use itunes::{
    ALBUM_PREFIX, ARTIST_PREFIX, ItunesClient, PLAYLIST_PREFIX, SONG_PREFIX, is_itunes_id,
    is_itunes_playlist_id, parse_prefixed_id,
};
pub use matcher::{DURATION_TOLERANCE_SECS, MatchOutcome, match_track, normalize_title};
pub use selector::{
    AlbumSelectionRequest, CancelTicket, CancelToken, ExpectedTrack, SelectorConfig,
    select_and_play_album_track,
};

pub const UNSUPPORTED_PLAYLIST_MSG: &str = "Catalog playlists are not supported by the experimental Music.app backend (playlist order cannot be verified without a MusicKit developer token).";
pub const UNSUPPORTED_QUEUE_MSG: &str = "Custom multi-song catalog queues are not supported by Music.app automation. Play an album or a single song at a time.";
pub const UNSUPPORTED_LIBRARY_ADD_MSG: &str = "Automatic library changes are disabled in the experimental Music.app backend. Add items manually in Music.app if desired.";
pub const UNSUPPORTED_DISCOVERY_MSG: &str = "Home, Radio, and Lyrics are unavailable without a MusicKit developer token. Use Search for public iTunes catalog metadata.";

/// Public iTunes Search/Lookup catalog implementation.
#[derive(Clone)]
pub struct MusicAppCatalog {
    client: ItunesClient,
}

impl Default for MusicAppCatalog {
    fn default() -> Self {
        Self::new("us")
    }
}

impl MusicAppCatalog {
    pub fn new(country: &str) -> Self {
        Self {
            client: ItunesClient::new(country),
        }
    }

    pub fn client(&self) -> &ItunesClient {
        &self.client
    }
}

impl Catalog for MusicAppCatalog {
    fn home(&self) -> Result<Vec<Shelf>> {
        Err(Error::Other(UNSUPPORTED_DISCOVERY_MSG.into()))
    }

    fn search(&self, query: &str) -> Result<SearchResults> {
        self.client.search(query)
    }

    fn suggestions(&self, _query: &str) -> Result<Vec<String>> {
        Ok(Vec::new())
    }

    fn browse(&self) -> Result<BrowseHome> {
        Err(Error::Other(UNSUPPORTED_DISCOVERY_MSG.into()))
    }

    fn album(&self, id: &str) -> Result<Album> {
        let num = parse_prefixed_id(id, ALBUM_PREFIX)
            .ok_or_else(|| Error::Other(format!("invalid iTunes album id: {id}")))?;
        self.client.lookup_album(num)
    }

    fn playlist(&self, _id: &str) -> Result<Playlist> {
        Err(Error::Other(UNSUPPORTED_PLAYLIST_MSG.into()))
    }

    fn artist(&self, id: &str) -> Result<Artist> {
        let num = parse_prefixed_id(id, ARTIST_PREFIX)
            .ok_or_else(|| Error::Other(format!("invalid iTunes artist id: {id}")))?;
        self.client.lookup_artist(num)
    }

    fn lyrics(&self, _track_id: &str) -> Result<Lyrics> {
        Err(Error::Other(UNSUPPORTED_DISCOVERY_MSG.into()))
    }

    fn library_playlists(&self) -> Result<Vec<Playlist>> {
        Ok(Vec::new())
    }

    fn library_albums(&self) -> Result<Vec<Album>> {
        Ok(Vec::new())
    }

    fn library_songs(&self, _offset: usize) -> Result<Vec<Track>> {
        Ok(Vec::new())
    }

    fn recently_played(&self) -> Result<Vec<Item>> {
        Err(Error::Other(UNSUPPORTED_DISCOVERY_MSG.into()))
    }

    fn recently_added(&self) -> Result<Vec<Item>> {
        Err(Error::Other(UNSUPPORTED_DISCOVERY_MSG.into()))
    }

    fn add_to_library(&self, _kind: LibraryAdd, _id: &str) -> Result<()> {
        Err(Error::Other(UNSUPPORTED_LIBRARY_ADD_MSG.into()))
    }

    fn library_artists(&self) -> Result<Vec<Artist>> {
        Ok(Vec::new())
    }

    fn library_artist(&self, id: &str) -> Result<Artist> {
        self.artist(id)
    }

    fn made_for_you(&self) -> Result<Vec<Playlist>> {
        Err(Error::Other(UNSUPPORTED_DISCOVERY_MSG.into()))
    }

    fn image(&self, url: &str) -> Result<Vec<u8>> {
        self.client.fetch_image(url)
    }

    fn radio(&self) -> Result<RadioHome> {
        Err(Error::Other(UNSUPPORTED_DISCOVERY_MSG.into()))
    }

    fn station(&self, _id: &str) -> Result<Station> {
        Err(Error::Other(UNSUPPORTED_DISCOVERY_MSG.into()))
    }

    fn station_tracks(&self, _id: &str, _offset: usize) -> Result<StationTracks> {
        Err(Error::Other(UNSUPPORTED_DISCOVERY_MSG.into()))
    }
}

#[derive(Default)]
struct ActiveTrackState {
    track_id: Option<String>,
    title: Option<String>,
    duration_ms: u64,
}

/// Experimental `Music.app` automation playback backend for non-library `itunes:` tracks.
#[derive(Clone)]
pub struct MusicAppPlayback {
    ctrl: Arc<dyn MusicController>,
    itunes: ItunesClient,
    cancel: CancelToken,
    cfg: SelectorConfig,
    active: Arc<Mutex<ActiveTrackState>>,
    /// Serializes album selection attempts so two `open -g` / `next track` loops never interleave.
    select_lock: Arc<Mutex<()>>,
}

impl Default for MusicAppPlayback {
    fn default() -> Self {
        Self::new()
    }
}

impl MusicAppPlayback {
    pub fn new() -> Self {
        Self::with_controller(
            Arc::new(OsascriptController::new()),
            ItunesClient::default(),
            SelectorConfig::default(),
        )
    }

    pub fn with_controller(
        ctrl: Arc<dyn MusicController>,
        itunes: ItunesClient,
        cfg: SelectorConfig,
    ) -> Self {
        Self {
            ctrl,
            itunes,
            cancel: CancelToken::new(),
            cfg,
            active: Arc::new(Mutex::new(ActiveTrackState::default())),
            select_lock: Arc::new(Mutex::new(())),
        }
    }

    /// Cancels any in-flight track selection loop (its RAII guard restores Music.app volume).
    pub fn cancel_pending(&self) {
        self.cancel.cancel_all();
    }

    /// Resolves the album tracklist and target index from `track.album_id`.
    fn build_request(&self, track: &Track, start_ms: u64) -> Result<AlbumSelectionRequest> {
        let album_id_str = track
            .album_id
            .as_deref()
            .ok_or_else(|| Error::Other("catalog track is missing album id required for Music.app album-context playback".into()))?;
        let album_id = parse_prefixed_id(album_id_str, ALBUM_PREFIX).ok_or_else(|| {
            Error::Other(format!(
                "invalid catalog album id '{album_id_str}' for Music.app playback"
            ))
        })?;
        let album = self.itunes.lookup_album(album_id)?;
        if album.tracks.is_empty() {
            return Err(Error::Other(format!(
                "catalog album '{}' returned no tracks from iTunes Lookup API",
                album.title
            )));
        }
        let target_index = album
            .tracks
            .iter()
            .position(|t| t.id == track.id)
            .or_else(|| {
                album.tracks.iter().position(|t| {
                    match_track(&track.title, track.duration_ms, &t.title, t.duration_ms as f64 / 1000.0)
                        .is_match()
                })
            })
            .ok_or_else(|| {
                Error::Other(format!(
                    "requested track '{}' was not found in album '{}'",
                    track.title, album.title
                ))
            })?;

        let expected = album
            .tracks
            .into_iter()
            .map(|t| ExpectedTrack {
                title: t.title,
                duration_ms: t.duration_ms,
            })
            .collect();

        Ok(AlbumSelectionRequest {
            storefront: self.itunes.country().to_string(),
            album_id,
            tracks: expected,
            target_index,
            start_ms,
        })
    }

    fn play_request(&self, track: &Track, req: &AlbumSelectionRequest, ticket: &CancelTicket) -> Result<StreamQuality> {
        let _guard = self.select_lock.lock().unwrap_or_else(|e| e.into_inner());
        let verified = select_and_play_album_track(self.ctrl.as_ref(), req, ticket, &self.cfg)?;

        let mut active = self.active.lock().unwrap_or_else(|e| e.into_inner());
        active.track_id = Some(track.id.clone());
        active.title = Some(verified.name);
        active.duration_ms = if verified.duration_secs > 0.0 {
            (verified.duration_secs * 1000.0).round() as u64
        } else {
            track.duration_ms
        };

        Ok(StreamQuality {
            codec: "music.app".into(),
            ..Default::default()
        })
    }
}

impl Playback for MusicAppPlayback {
    fn play(&self, track: &Track, _pref: PlaybackPref, start_ms: u64) -> Result<StreamQuality> {
        if !is_itunes_id(&track.id) {
            return Err(Error::Other(
                "Music.app backend only handles non-library catalog tracks (itunes: ids)".into(),
            ));
        }
        // Cancel any previous selection immediately so it exits and restores volume.
        self.cancel.cancel_all();
        let ticket = self.cancel.ticket();
        let req = self.build_request(track, start_ms)?;
        self.play_request(track, &req, &ticket)
    }

    fn pause(&self) -> Result<()> {
        self.cancel.cancel_all();
        self.ctrl.pause()
    }

    fn resume(&self) -> Result<()> {
        self.ctrl.resume()
    }

    fn stop(&self) -> Result<()> {
        self.cancel.cancel_all();
        let res = self.ctrl.stop();
        let mut active = self.active.lock().unwrap_or_else(|e| e.into_inner());
        *active = ActiveTrackState::default();
        res
    }

    fn seek(&self, position_ms: u64) -> Result<()> {
        self.ctrl.seek(position_ms as f64 / 1000.0)
    }

    fn set_volume(&self, volume: u8) -> Result<()> {
        // Strictly Music.app's app-specific `sound volume` (never macOS system volume).
        self.ctrl.set_volume(volume.min(100))
    }

    fn status(&self) -> Result<PlayerStatus> {
        let snap = self.ctrl.snapshot()?;
        let active = self.active.lock().unwrap_or_else(|e| e.into_inner());
        let state = match snap.state.as_str() {
            "playing" => PlayerState::Playing,
            "paused" => PlayerState::Paused,
            "stopped" => PlayerState::Ended,
            _ => PlayerState::Idle,
        };
        let duration_ms = if snap.duration_secs > 0.0 {
            (snap.duration_secs * 1000.0).round() as u64
        } else {
            active.duration_ms
        };
        let position_ms = (snap.position_secs.max(0.0) * 1000.0).round() as u64;
        // Only attach our tracked `itunes:song:` ID if Music.app is still on the
        // expected track title.
        let track_id = match (&active.track_id, &active.title) {
            (Some(id), Some(expected_title))
                if match_track(expected_title, duration_ms, &snap.name, snap.duration_secs)
                    .is_match() =>
            {
                Some(id.clone())
            }
            _ => None,
        };
        Ok(PlayerStatus {
            state,
            position: Duration::from_millis(position_ms),
            duration: Duration::from_millis(duration_ms),
            track_id,
            quality: Some(StreamQuality {
                codec: "music.app".into(),
                ..Default::default()
            }),
            ..Default::default()
        })
    }

    fn prefetch(&self, _upcoming: &[Track], _pref: PlaybackPref) -> Result<()> {
        // Music.app has no supported API to queue arbitrary upcoming catalog tracks.
        Ok(())
    }

    fn lossless_status(&self) -> Result<LosslessStatus> {
        Ok(LosslessStatus {
            available: cfg!(target_os = "macos"),
            active: cfg!(target_os = "macos"),
            restoring: false,
            detail: "Experimental Music.app catalog backend (public iTunes Search/Lookup + app-specific volume).".into(),
        })
    }

    fn drm_sign_in(&self, _apple_id: &str, _password: &str) -> Result<DrmAuthStep> {
        Err(Error::Other(
            "Music.app backend uses the existing macOS Music.app session.".into(),
        ))
    }

    fn drm_submit_code(&self, _code: &str) -> Result<DrmAuthStep> {
        Err(Error::Other(
            "Music.app backend does not require separate sign-in.".into(),
        ))
    }

    fn drm_sign_out(&self) -> Result<()> {
        Ok(())
    }

    fn drm_account(&self) -> Result<DrmAccount> {
        Err(Error::Other(
            "Music.app backend has no direct DRM account session.".into(),
        ))
    }

    fn set_credentials(&self, _creds: &Credentials) -> Result<()> {
        Ok(())
    }

    fn set_equalizer(&self, _eq: &EqualizerSettings) -> Result<()> {
        Err(Error::Other(
            "Lyra's 10-band EQ is unavailable when Music.app handles playback.".into(),
        ))
    }

    fn set_transition_mode(&self, _mode: TransitionMode) -> Result<()> {
        Ok(())
    }

    fn set_loudness_norm(&self, _settings: LoudnessSettings) -> Result<()> {
        Ok(())
    }

    fn set_sing_along(&self, _settings: SingAlongSettings) -> Result<()> {
        Ok(())
    }
}
