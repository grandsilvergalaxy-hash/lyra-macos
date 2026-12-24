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

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use lyra_core::{
    Album, Artist, BackendCapabilities, BrowseHome, Catalog, Credentials, DrmAccount, DrmAuthStep,
    EqualizerSettings, Error, ExternalEqState, Item, LibraryAdd, LosslessStatus, LoudnessSettings,
    Lyrics, Playback, PlaybackPref, PlayerState, PlayerStatus, Playlist, RadioHome, Result,
    SearchResults, Shelf, SingAlongSettings, Station, StationTracks, StreamQuality, Track,
    TransitionMode,
};

pub use controller::{MANUAL_EQ_PRESET, MusicController, MusicSnapshot, OsascriptController};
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
    album_tracks: Vec<Track>,
    transition_seq: u64,
}

impl ActiveTrackState {
    /// Reconciles a live `Music.app` snapshot against the active track and its album
    /// tracklist, advancing `transition_seq` monotonically when `Music.app` switches
    /// to another track in the same album externally.
    fn reconcile_snapshot(&mut self, snap: &MusicSnapshot) -> (Option<String>, u64, u64) {
        let snap_dur_ms = if snap.duration_secs > 0.0 {
            (snap.duration_secs * 1000.0).round() as u64
        } else {
            self.duration_ms
        };

        if let (Some(id), Some(expected_title)) = (&self.track_id, &self.title)
            && match_track(expected_title, self.duration_ms, &snap.name, snap.duration_secs)
                .is_match()
        {
            return (Some(id.clone()), snap_dur_ms, self.transition_seq);
        }

        if let Some(matched) = self.album_tracks.iter().find(|t| {
            match_track(&t.title, t.duration_ms, &snap.name, snap.duration_secs).is_match()
        }) {
            let new_id = matched.id.clone();
            let new_title = matched.title.clone();
            let new_dur = if snap.duration_secs > 0.0 {
                snap_dur_ms
            } else {
                matched.duration_ms
            };
            if self.track_id.as_deref() != Some(new_id.as_str()) {
                self.transition_seq += 1;
            }
            self.track_id = Some(new_id.clone());
            self.title = Some(new_title);
            self.duration_ms = new_dur;
            return (Some(new_id), new_dur, self.transition_seq);
        }

        (None, snap_dur_ms, self.transition_seq)
    }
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
    /// True while a user-initiated `play()` selection loop is muting/skipping in `Music.app`.
    /// Prevents `status()` from reporting intermediate tracks or bumping `transition_seq`.
    selecting: Arc<AtomicBool>,
}

struct SelectingGuard(Arc<AtomicBool>);

impl Drop for SelectingGuard {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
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
            selecting: Arc::new(AtomicBool::new(false)),
        }
    }

    /// Cancels any in-flight track selection loop (its RAII guard restores Music.app volume).
    pub fn cancel_pending(&self) {
        self.cancel.cancel_all();
    }

    /// Resolves the album tracklist and target index from `track.album_id`.
    fn build_request(
        &self,
        track: &Track,
        start_ms: u64,
    ) -> Result<(AlbumSelectionRequest, Vec<Track>)> {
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
            .iter()
            .map(|t| ExpectedTrack {
                title: t.title.clone(),
                duration_ms: t.duration_ms,
            })
            .collect();

        Ok((
            AlbumSelectionRequest {
                storefront: self.itunes.country().to_string(),
                album_id,
                tracks: expected,
                target_index,
                start_ms,
            },
            album.tracks,
        ))
    }

    fn play_request(
        &self,
        track: &Track,
        req: &AlbumSelectionRequest,
        album_tracks: Vec<Track>,
        ticket: &CancelTicket,
    ) -> Result<StreamQuality> {
        let _guard = self.select_lock.lock().unwrap_or_else(|e| e.into_inner());
        self.selecting.store(true, Ordering::Release);
        let _selecting_guard = SelectingGuard(Arc::clone(&self.selecting));
        let verified = select_and_play_album_track(self.ctrl.as_ref(), req, ticket, &self.cfg)?;

        let mut active = self.active.lock().unwrap_or_else(|e| e.into_inner());
        active.track_id = Some(track.id.clone());
        active.title = Some(verified.name);
        active.duration_ms = if verified.duration_secs > 0.0 {
            (verified.duration_secs * 1000.0).round() as u64
        } else {
            track.duration_ms
        };
        active.album_tracks = album_tracks;

        Ok(StreamQuality {
            codec: "music.app".into(),
            ..Default::default()
        })
    }
}

impl Playback for MusicAppPlayback {
    fn capabilities(&self) -> BackendCapabilities {
        BackendCapabilities {
            // Music.app's AppleScript `sound volume` is genuinely app-specific.
            per_app_volume: true,
            output_device_selection: false,
            equalizer: false,
            external_eq: true,
            audio_variant_metadata: false,
            loudness_norm: false,
            sing_along: false,
            crossfade_automix: false,
            // Music.app automation only supports album-context stepping.
            custom_queue: false,
            seeking: true,
        }
    }

    fn play(&self, track: &Track, _pref: PlaybackPref, start_ms: u64) -> Result<StreamQuality> {
        if !is_itunes_id(&track.id) {
            return Err(Error::Other(
                "Music.app backend only handles non-library catalog tracks (itunes: ids)".into(),
            ));
        }
        // Cancel any previous selection immediately so it exits and restores volume.
        self.cancel.cancel_all();
        let ticket = self.cancel.ticket();
        let (req, album_tracks) = self.build_request(track, start_ms)?;
        self.play_request(track, &req, album_tracks, &ticket)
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
        if self.selecting.load(Ordering::Acquire) {
            return Ok(PlayerStatus {
                state: PlayerState::Loading,
                quality: Some(StreamQuality {
                    codec: "music.app".into(),
                    ..Default::default()
                }),
                ..Default::default()
            });
        }
        let snap = self.ctrl.snapshot()?;
        let mut active = self.active.lock().unwrap_or_else(|e| e.into_inner());
        let state = match snap.state.as_str() {
            "playing" => PlayerState::Playing,
            "paused" => PlayerState::Paused,
            "stopped" => PlayerState::Ended,
            _ => PlayerState::Idle,
        };
        let prev_id = active.track_id.clone();
        let prev_seq = active.transition_seq;
        let (track_id, duration_ms, transition_seq) = active.reconcile_snapshot(&snap);
        let _ = (prev_id, prev_seq);
        let position_ms = (snap.position_secs.max(0.0) * 1000.0).round() as u64;
        Ok(PlayerStatus {
            state,
            position: Duration::from_millis(position_ms),
            duration: Duration::from_millis(duration_ms),
            track_id,
            transition_seq,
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
            "Lyra's 10-band EQ is unavailable when Music.app handles playback. Use the Music.app Equalizer controls instead.".into(),
        ))
    }

    fn external_eq_state(&self) -> Result<ExternalEqState> {
        self.ctrl.eq_state()
    }

    fn set_external_eq_enabled(&self, enabled: bool) -> Result<()> {
        self.ctrl.set_eq_enabled(enabled)
    }

    fn set_external_eq_preset(&self, name: &str) -> Result<()> {
        self.ctrl.set_eq_preset(name)
    }

    fn set_external_eq_preamp(&self, db: f32) -> Result<()> {
        self.ctrl.set_eq_preamp(MANUAL_EQ_PRESET, db)
    }

    fn set_external_eq_band(&self, band: usize, db: f32) -> Result<()> {
        self.ctrl.set_eq_band(MANUAL_EQ_PRESET, band, db)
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

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_track(id: &str, title: &str, duration_ms: u64) -> Track {
        Track {
            id: id.into(),
            title: title.into(),
            duration_ms,
            ..Track::default()
        }
    }

    #[test]
    fn reconcile_snapshot_tracks_external_album_advances_monotonically() {
        let t1 = mk_track("itunes:song:1", "Blue Rondo À la Turk", 409_400);
        let t2 = mk_track("itunes:song:2", "Strange Meadow Lark", 446_300);
        let t3 = mk_track("itunes:song:3", "Take Five", 328_800);
        let mut active = ActiveTrackState {
            track_id: Some(t1.id.clone()),
            title: Some(t1.title.clone()),
            duration_ms: t1.duration_ms,
            album_tracks: vec![t1, t2, t3],
            transition_seq: 0,
        };

        // Repeated poll of same track keeps transition_seq = 0.
        let (id, dur, seq) = active.reconcile_snapshot(&MusicSnapshot {
            state: "playing".into(),
            position_secs: 12.0,
            duration_secs: 409.4,
            name: "Blue Rondo À la Turk".into(),
            ..Default::default()
        });
        assert_eq!(id.as_deref(), Some("itunes:song:1"));
        assert_eq!(dur, 409_400);
        assert_eq!(seq, 0);

        // External advance to track 2 increments transition_seq to 1.
        let (id, dur, seq) = active.reconcile_snapshot(&MusicSnapshot {
            state: "playing".into(),
            position_secs: 2.0,
            duration_secs: 446.4,
            name: "Strange Meadow Lark".into(),
            ..Default::default()
        });
        assert_eq!(id.as_deref(), Some("itunes:song:2"));
        assert_eq!(dur, 446_400);
        assert_eq!(seq, 1);

        // Unrelated song outside the album reports None instead of stale track id.
        let (id, _, seq) = active.reconcile_snapshot(&MusicSnapshot {
            state: "playing".into(),
            position_secs: 5.0,
            duration_secs: 200.0,
            name: "Completely Different Song".into(),
            ..Default::default()
        });
        assert_eq!(id, None);
        assert_eq!(seq, 1);
    }

    #[test]
    fn musicapp_capabilities_match_supported_apis() {
        let caps = MusicAppPlayback::new().capabilities();
        assert!(caps.per_app_volume);
        assert!(!caps.output_device_selection);
        assert!(!caps.equalizer);
        assert!(caps.external_eq);
        assert!(!caps.audio_variant_metadata);
        assert!(!caps.loudness_norm);
        assert!(!caps.sing_along);
        assert!(!caps.crossfade_automix);
        assert!(!caps.custom_queue);
        assert!(caps.seeking);
    }

    #[test]
    fn musicapp_external_eq_delegates_without_touching_playback_or_queue() {
        struct MockEqController {
            state: Mutex<ExternalEqState>,
            playback_calls: Mutex<usize>,
            unavailable: bool,
        }
        impl MusicController for MockEqController {
            fn open_url_background(&self, _: &str) -> Result<()> {
                *self.playback_calls.lock().unwrap() += 1;
                Ok(())
            }
            fn get_volume(&self) -> Result<u8> {
                Ok(50)
            }
            fn set_volume(&self, _: u8) -> Result<()> {
                Ok(())
            }
            fn get_shuffle(&self) -> Result<bool> {
                Ok(false)
            }
            fn set_shuffle(&self, _: bool) -> Result<()> {
                Ok(())
            }
            fn play(&self) -> Result<()> {
                *self.playback_calls.lock().unwrap() += 1;
                Ok(())
            }
            fn pause(&self) -> Result<()> {
                *self.playback_calls.lock().unwrap() += 1;
                Ok(())
            }
            fn resume(&self) -> Result<()> {
                *self.playback_calls.lock().unwrap() += 1;
                Ok(())
            }
            fn stop(&self) -> Result<()> {
                *self.playback_calls.lock().unwrap() += 1;
                Ok(())
            }
            fn next_track(&self) -> Result<()> {
                *self.playback_calls.lock().unwrap() += 1;
                Ok(())
            }
            fn prev_track(&self) -> Result<()> {
                *self.playback_calls.lock().unwrap() += 1;
                Ok(())
            }
            fn seek(&self, _: f64) -> Result<()> {
                *self.playback_calls.lock().unwrap() += 1;
                Ok(())
            }
            fn snapshot(&self) -> Result<MusicSnapshot> {
                Ok(MusicSnapshot::default())
            }
            fn eq_state(&self) -> Result<ExternalEqState> {
                if self.unavailable {
                    return Err(Error::Other("Music.app is not running".into()));
                }
                Ok(self.state.lock().unwrap().clone())
            }
            fn set_eq_enabled(&self, enabled: bool) -> Result<()> {
                if self.unavailable {
                    return Err(Error::Other("Music.app is not running".into()));
                }
                self.state.lock().unwrap().enabled = enabled;
                Ok(())
            }
            fn set_eq_preset(&self, name: &str) -> Result<()> {
                if self.unavailable {
                    return Err(Error::Other("Music.app is not running".into()));
                }
                let mut st = self.state.lock().unwrap();
                st.current_preset = name.to_string();
                st.editable_bands = name == MANUAL_EQ_PRESET;
                Ok(())
            }
            fn set_eq_preamp(&self, preset: &str, db: f32) -> Result<()> {
                assert_eq!(preset, MANUAL_EQ_PRESET);
                self.state.lock().unwrap().preamp = controller::clamp_eq_db(db);
                Ok(())
            }
            fn set_eq_band(&self, preset: &str, band: usize, db: f32) -> Result<()> {
                assert_eq!(preset, MANUAL_EQ_PRESET);
                self.state.lock().unwrap().bands[band] = controller::clamp_eq_db(db);
                Ok(())
            }
        }

        let ctrl = Arc::new(MockEqController {
            state: Mutex::new(ExternalEqState {
                enabled: false,
                current_preset: "Flat".into(),
                presets: vec!["Manual".into(), "Flat".into(), "Rock".into()],
                preamp: 0.0,
                bands: [0.0; 10],
                editable_bands: false,
            }),
            playback_calls: Mutex::new(0),
            unavailable: false,
        });
        let pb = MusicAppPlayback::with_controller(
            ctrl.clone(),
            ItunesClient::default(),
            SelectorConfig::default(),
        );
        assert!(!pb.external_eq_state().unwrap().enabled);
        pb.set_external_eq_enabled(true).unwrap();
        assert!(pb.external_eq_state().unwrap().enabled);
        pb.set_external_eq_preset("Rock").unwrap();
        let st = pb.external_eq_state().unwrap();
        assert_eq!(st.current_preset, "Rock");
        assert!(!st.editable_bands);
        pb.set_external_eq_preset("Manual").unwrap();
        pb.set_external_eq_preamp(2.5).unwrap();
        pb.set_external_eq_band(0, 4.0).unwrap();
        let st = pb.external_eq_state().unwrap();
        assert!(st.editable_bands);
        assert_eq!(st.preamp, 2.5);
        assert_eq!(st.bands[0], 4.0);
        // Zero playback commands issued!
        assert_eq!(*ctrl.playback_calls.lock().unwrap(), 0);

        // Unavailable Music.app returns a clean error.
        let closed = Arc::new(MockEqController {
            state: Mutex::new(ExternalEqState::default()),
            playback_calls: Mutex::new(0),
            unavailable: true,
        });
        let pb_closed = MusicAppPlayback::with_controller(
            closed,
            ItunesClient::default(),
            SelectorConfig::default(),
        );
        assert!(pb_closed.external_eq_state().is_err());
    }
}
