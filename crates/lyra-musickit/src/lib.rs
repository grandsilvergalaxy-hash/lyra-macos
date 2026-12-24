//! Experimental macOS MusicKit bridge implementing `lyra_core::Catalog` and
//! `lyra_core::Playback` via Swift `MusicKit` (`MusicLibraryRequest` +
//! `ApplicationMusicPlayer`).
//!
//! No paid Apple Developer membership or developer token is required for:
//! - `MusicAuthorization.request()`
//! - `MusicSubscription.current`
//! - Reading the user's Apple Music library (`MusicLibraryRequest`)
//! - Full-song playback of library tracks via `ApplicationMusicPlayer.shared`
//!
//! Endpoints that require a MusicKit developer token (catalog search, Home,
//! New, Radio, lyrics, catalog-only tracks not in the user's library) return
//! explicit errors identifying the missing developer token.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use lyra_core::{
    Album, Artist, Artwork, AudioOutputDevice, AudioTraits, AudioVariant, BackendCapabilities, BrowseHome,
    Catalog, Credentials, DrmAccount, DrmAuthStep, EqualizerSettings, Error, Item, LibraryAdd,
    LosslessStatus, LoudnessSettings, Lyrics, Playback, PlaybackPref, PlayerState, PlayerStatus,
    Playlist, RadioHome, Result, SearchResults, Shelf, SingAlongSettings, Station, StationTracks,
    StreamQuality, Track, TransitionMode,
};
use serde::Deserialize;

/// True for macOS MusicKit transient artwork URLs (`musicKit://artwork/...`).
pub fn is_musickit_artwork_url(url: &str) -> bool {
    let lower = url.trim().to_ascii_lowercase();
    lower.starts_with("musickit://artwork/")
}

/// Extracts the numeric Apple Music catalog ID from an `"itunes:song:<id>"` track identifier.
pub fn parse_itunes_song_id(id: &str) -> Option<&str> {
    let rest = id.strip_prefix("itunes:song:")?;
    (!rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit())).then_some(rest)
}

fn normalize_status_track_id(last_track_id: Option<&str>, raw_track_id: Option<String>) -> Option<String> {
    if let (Some(last), Some(raw)) = (last_track_id, raw_track_id.as_deref())
        && parse_itunes_song_id(last) == Some(raw)
    {
        return Some(last.to_string());
    }
    raw_track_id
}

/// Message returned when a playlist write is attempted on native macOS `MusicKit`
/// (Apple marks `MusicLibrary` write APIs `@available(macOS, unavailable)`).
pub const PLAYLIST_EDIT_UNAVAILABLE_MSG: &str = "Playlist editing is unavailable via native macOS MusicKit (Apple marks MusicLibrary write APIs unavailable on macOS, and Apple Music API playlist writes require a paid developer token). Edit playlists directly in Music.app.";

/// Message returned for features that require a MusicKit developer token
/// (paid Apple Developer Program membership + MusicKit App Service).
pub const DEV_TOKEN_REQUIRED_MSG: &str = "Unavailable without a MusicKit developer token (requires a paid Apple Developer membership with MusicKit enabled). Library browsing and playback work directly via MusicKit on macOS.";

/// Authorization status returned by `MusicAuthorization`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AuthStatus {
    NotDetermined,
    Denied,
    Restricted,
    Authorized,
}

impl AuthStatus {
    fn from_code(code: i32) -> Self {
        match code {
            1 => Self::Denied,
            2 => Self::Restricted,
            3 => Self::Authorized,
            _ => Self::NotDetermined,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::NotDetermined => "Not determined",
            Self::Denied => "Denied",
            Self::Restricted => "Restricted",
            Self::Authorized => "Authorized",
        }
    }
}

/// Subscription status reported by `MusicSubscription.current`.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq)]
pub struct SubscriptionStatus {
    pub can_play_catalog: bool,
    pub can_become_subscriber: bool,
    pub has_cloud_library: bool,
}

#[cfg(target_os = "macos")]
mod imp {
    use super::*;
    use std::ffi::{CStr, CString, c_char};

    unsafe extern "C" {
        fn lyra_mk_free_string(ptr: *mut c_char);
        fn lyra_mk_free_bytes(ptr: *mut u8);
        fn lyra_mk_fetch_artwork(url: *const c_char, out_len: *mut usize) -> *mut u8;
        fn lyra_mk_auth_status() -> i32;
        fn lyra_mk_authorize() -> i32;
        fn lyra_mk_subscription_json() -> *mut c_char;
        fn lyra_mk_library_songs_json(limit: i32, offset: i32) -> *mut c_char;
        fn lyra_mk_library_albums_json(limit: i32, offset: i32) -> *mut c_char;
        fn lyra_mk_library_album_json(id: *const c_char) -> *mut c_char;
        fn lyra_mk_library_artists_json(limit: i32, offset: i32) -> *mut c_char;
        fn lyra_mk_library_artist_json(id: *const c_char) -> *mut c_char;
        fn lyra_mk_library_playlists_json(limit: i32, offset: i32) -> *mut c_char;
        fn lyra_mk_library_playlist_json(id: *const c_char) -> *mut c_char;
        fn lyra_mk_play_song(id: *const c_char, start_ms: u64) -> *mut c_char;
        fn lyra_mk_play_catalog_song(
            catalog_id: *const c_char,
            title: *const c_char,
            artist: *const c_char,
            album: *const c_char,
            duration_ms: u64,
            start_ms: u64,
        ) -> *mut c_char;
        fn lyra_mk_pause();
        fn lyra_mk_resume() -> *mut c_char;
        fn lyra_mk_stop();
        fn lyra_mk_seek(position_ms: u64);
        fn lyra_mk_status_json() -> *mut c_char;
    }

    fn take_string(ptr: *mut c_char) -> Option<String> {
        if ptr.is_null() {
            return None;
        }
        // SAFETY: Swift allocates via strdup and expects lyra_mk_free_string.
        let s = unsafe { CStr::from_ptr(ptr) }.to_string_lossy().into_owned();
        // SAFETY: ptr came from strdup in Swift.
        unsafe { lyra_mk_free_string(ptr) };
        Some(s)
    }

    fn parse_json<T: for<'de> Deserialize<'de>>(raw: *mut c_char) -> Result<T> {
        let json = take_string(raw).ok_or_else(|| Error::Other("MusicKit returned null".into()))?;
        #[derive(Deserialize)]
        struct ErrWrap {
            error: String,
        }
        if let Ok(err) = serde_json::from_str::<ErrWrap>(&json) {
            if err.error == "not_found" {
                return Err(Error::NotFound);
            }
            return Err(Error::Other(err.error));
        }
        serde_json::from_str(&json)
            .map_err(|e| Error::Other(format!("MusicKit JSON decode failed: {e}")))
    }

    pub fn auth_status() -> AuthStatus {
        // SAFETY: pure FFI query.
        AuthStatus::from_code(unsafe { lyra_mk_auth_status() })
    }

    pub fn authorize() -> AuthStatus {
        // SAFETY: calls MusicAuthorization.request() via DispatchSemaphore.
        AuthStatus::from_code(unsafe { lyra_mk_authorize() })
    }

    pub fn subscription_status() -> Result<SubscriptionStatus> {
        // SAFETY: returns owned strdup JSON string.
        parse_json(unsafe { lyra_mk_subscription_json() })
    }

    pub fn library_songs_page(limit: i32, offset: i32) -> Result<RawPage<RawSong>> {
        // SAFETY: returns owned strdup JSON string.
        parse_json(unsafe { lyra_mk_library_songs_json(limit, offset) })
    }

    pub fn library_albums_page(limit: i32, offset: i32) -> Result<RawPage<RawAlbum>> {
        // SAFETY: returns owned strdup JSON string.
        parse_json(unsafe { lyra_mk_library_albums_json(limit, offset) })
    }

    pub fn library_album(id: &str) -> Result<RawAlbum> {
        let c = CString::new(id).map_err(|_| Error::Other("invalid album id".into()))?;
        // SAFETY: valid CString pointer for duration of call.
        parse_json(unsafe { lyra_mk_library_album_json(c.as_ptr()) })
    }

    pub fn library_artists_page(limit: i32, offset: i32) -> Result<RawPage<RawArtist>> {
        // SAFETY: returns owned strdup JSON string.
        parse_json(unsafe { lyra_mk_library_artists_json(limit, offset) })
    }

    pub fn library_artist(id: &str) -> Result<RawArtist> {
        let c = CString::new(id).map_err(|_| Error::Other("invalid artist id".into()))?;
        // SAFETY: valid CString pointer for duration of call.
        parse_json(unsafe { lyra_mk_library_artist_json(c.as_ptr()) })
    }

    pub fn library_playlists_page(limit: i32, offset: i32) -> Result<RawPage<RawPlaylist>> {
        // SAFETY: returns owned strdup JSON string.
        parse_json(unsafe { lyra_mk_library_playlists_json(limit, offset) })
    }

    pub fn library_playlist(id: &str) -> Result<RawPlaylist> {
        let c = CString::new(id).map_err(|_| Error::Other("invalid playlist id".into()))?;
        // SAFETY: valid CString pointer for duration of call.
        parse_json(unsafe { lyra_mk_library_playlist_json(c.as_ptr()) })
    }

    pub fn fetch_artwork(url: &str) -> Result<Vec<u8>> {
        let c = CString::new(url).map_err(|_| Error::Other("invalid artwork URL".into()))?;
        let mut len: usize = 0;
        // SAFETY: Swift allocates via malloc and sets `len`; we copy and free via lyra_mk_free_bytes.
        let ptr = unsafe { lyra_mk_fetch_artwork(c.as_ptr(), &mut len) };
        if ptr.is_null() || len == 0 {
            if !ptr.is_null() {
                // SAFETY: non-null pointer allocated by Swift malloc.
                unsafe { lyra_mk_free_bytes(ptr) };
            }
            return Err(Error::Other("MusicKit artwork fetch failed".into()));
        }
        // SAFETY: `ptr` holds `len` valid bytes until freed below.
        let bytes = unsafe { std::slice::from_raw_parts(ptr, len) }.to_vec();
        // SAFETY: `ptr` came from Swift malloc.
        unsafe { lyra_mk_free_bytes(ptr) };
        Ok(bytes)
    }

    pub fn play_song(id: &str, start_ms: u64) -> Result<()> {
        let c = CString::new(id).map_err(|_| Error::Other("invalid song id".into()))?;
        // SAFETY: valid CString pointer; NULL return means success.
        match take_string(unsafe { lyra_mk_play_song(c.as_ptr(), start_ms) }) {
            None => Ok(()),
            Some(err) => Err(Error::Other(err)),
        }
    }

    pub fn play_catalog_song(
        catalog_id: &str,
        title: &str,
        artist: &str,
        album: &str,
        duration_ms: u64,
        start_ms: u64,
    ) -> Result<()> {
        let c_id = CString::new(catalog_id).map_err(|_| Error::Other("invalid catalog song id".into()))?;
        let c_title = CString::new(title.replace('\0', "")).unwrap_or_default();
        let c_artist = CString::new(artist.replace('\0', "")).unwrap_or_default();
        let c_album = CString::new(album.replace('\0', "")).unwrap_or_default();
        // SAFETY: valid CString pointers for duration of call; NULL return means success.
        match take_string(unsafe {
            lyra_mk_play_catalog_song(
                c_id.as_ptr(),
                c_title.as_ptr(),
                c_artist.as_ptr(),
                c_album.as_ptr(),
                duration_ms,
                start_ms,
            )
        }) {
            None => Ok(()),
            Some(err) => Err(Error::Other(err)),
        }
    }

    pub fn pause() {
        // SAFETY: delegates to ApplicationMusicPlayer.shared.pause().
        unsafe { lyra_mk_pause() };
    }

    pub fn resume() -> Result<()> {
        // SAFETY: NULL return means success.
        match take_string(unsafe { lyra_mk_resume() }) {
            None => Ok(()),
            Some(err) => Err(Error::Other(err)),
        }
    }

    pub fn stop() {
        // SAFETY: delegates to ApplicationMusicPlayer.shared.stop().
        unsafe { lyra_mk_stop() };
    }

    pub fn seek(position_ms: u64) {
        // SAFETY: delegates to ApplicationMusicPlayer.shared.playbackTime.
        unsafe { lyra_mk_seek(position_ms) };
    }

    pub fn status() -> Result<RawStatus> {
        // SAFETY: returns owned strdup JSON string.
        parse_json(unsafe { lyra_mk_status_json() })
    }
}

#[cfg(not(target_os = "macos"))]
mod imp {
    use super::*;

    pub fn auth_status() -> AuthStatus {
        AuthStatus::NotDetermined
    }
    pub fn authorize() -> AuthStatus {
        AuthStatus::NotDetermined
    }
    pub fn subscription_status() -> Result<SubscriptionStatus> {
        Err(Error::Other("MusicKit is only available on macOS".into()))
    }
    pub fn library_songs_page(_limit: i32, _offset: i32) -> Result<RawPage<RawSong>> {
        Err(Error::Other("MusicKit is only available on macOS".into()))
    }
    pub fn library_albums_page(_limit: i32, _offset: i32) -> Result<RawPage<RawAlbum>> {
        Err(Error::Other("MusicKit is only available on macOS".into()))
    }
    pub fn library_album(_id: &str) -> Result<RawAlbum> {
        Err(Error::Other("MusicKit is only available on macOS".into()))
    }
    pub fn library_artists_page(_limit: i32, _offset: i32) -> Result<RawPage<RawArtist>> {
        Err(Error::Other("MusicKit is only available on macOS".into()))
    }
    pub fn library_artist(_id: &str) -> Result<RawArtist> {
        Err(Error::Other("MusicKit is only available on macOS".into()))
    }
    pub fn library_playlists_page(_limit: i32, _offset: i32) -> Result<RawPage<RawPlaylist>> {
        Err(Error::Other("MusicKit is only available on macOS".into()))
    }
    pub fn library_playlist(_id: &str) -> Result<RawPlaylist> {
        Err(Error::Other("MusicKit is only available on macOS".into()))
    }
    pub fn fetch_artwork(_url: &str) -> Result<Vec<u8>> {
        Err(Error::Other("MusicKit is only available on macOS".into()))
    }
    pub fn play_song(_id: &str, _start_ms: u64) -> Result<()> {
        Err(Error::Other("MusicKit is only available on macOS".into()))
    }
    pub fn play_catalog_song(
        _catalog_id: &str,
        _title: &str,
        _artist: &str,
        _album: &str,
        _duration_ms: u64,
        _start_ms: u64,
    ) -> Result<()> {
        Err(Error::Other("MusicKit is only available on macOS".into()))
    }
    pub fn pause() {}
    pub fn resume() -> Result<()> {
        Err(Error::Other("MusicKit is only available on macOS".into()))
    }
    pub fn stop() {}
    pub fn seek(_position_ms: u64) {}
    pub fn status() -> Result<RawStatus> {
        Err(Error::Other("MusicKit is only available on macOS".into()))
    }
}

#[derive(Debug, Deserialize)]
struct RawPage<T> {
    items: Vec<T>,
    #[serde(default)]
    has_more: bool,
}

#[derive(Debug, Deserialize)]
struct RawSong {
    id: String,
    title: String,
    #[serde(default)]
    artist: String,
    #[serde(default)]
    album: String,
    #[serde(default)]
    album_id: Option<String>,
    #[serde(default)]
    artist_id: Option<String>,
    #[serde(default)]
    duration_ms: u64,
    #[serde(default)]
    track_number: Option<u32>,
    #[serde(default)]
    disc_number: Option<u32>,
    #[serde(default)]
    explicit: bool,
    #[serde(default)]
    artwork_url: Option<String>,
    #[serde(default)]
    date_added: Option<String>,
    #[serde(default)]
    audio_variants: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct RawAlbum {
    id: String,
    title: String,
    #[serde(default)]
    artist: String,
    #[serde(default)]
    explicit: bool,
    #[serde(default)]
    artwork_url: Option<String>,
    #[serde(default)]
    release_year: Option<u32>,
    #[serde(default)]
    release_date: Option<String>,
    #[serde(default)]
    editorial_notes: Option<String>,
    #[serde(default)]
    tracks: Option<Vec<RawSong>>,
    #[serde(default)]
    audio_variants: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct RawArtist {
    id: String,
    name: String,
    #[serde(default)]
    artwork_url: Option<String>,
    #[serde(default)]
    albums: Option<Vec<RawAlbum>>,
}

#[derive(Debug, Deserialize)]
struct RawPlaylist {
    id: String,
    name: String,
    #[serde(default)]
    curator: String,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    artwork_url: Option<String>,
    #[serde(default)]
    tracks: Option<Vec<RawSong>>,
}

#[derive(Debug, Deserialize)]
struct RawStatus {
    state: String,
    #[serde(default)]
    position_ms: u64,
    #[serde(default)]
    duration_ms: u64,
    #[serde(default)]
    track_id: Option<String>,
    #[serde(default)]
    error: Option<String>,
}

fn artwork_from_url(url: Option<String>) -> Option<Artwork> {
    url.filter(|u| !u.is_empty()).map(|url_template| Artwork {
        url_template,
        width: 600,
        height: 600,
        ..Default::default()
    })
}

/// Maps verified MusicKit `Song.audioVariants` tokens into Lyra's `AudioTraits` and
/// ordered `AudioVariant` list without inferring active stream quality, bit depth, or sample rate.
pub fn map_audio_variants(raw: &[String]) -> (AudioTraits, Vec<AudioVariant>) {
    let mut traits = AudioTraits::default();
    let mut variants = Vec::new();
    let mut push_unique = |v: AudioVariant| {
        if !variants.contains(&v) {
            variants.push(v);
        }
    };
    for token in raw {
        match token.as_str() {
            "lossless" => {
                traits.lossless = true;
                push_unique(AudioVariant::Lossless);
            }
            "hi-res-lossless" => {
                traits.hi_res_lossless = true;
                traits.lossless = true;
                push_unique(AudioVariant::HiResLossless);
            }
            "dolby-atmos" => {
                traits.atmos = true;
                push_unique(AudioVariant::DolbyAtmos);
            }
            "dolby-audio" => {
                push_unique(AudioVariant::DolbyAudio);
            }
            "spatial-audio" => {
                push_unique(AudioVariant::SpatialAudio);
            }
            "lossy-stereo" => {
                push_unique(AudioVariant::LossyStereo);
            }
            _ => {}
        }
    }
    (traits, variants)
}

fn map_song(r: RawSong) -> Track {
    let (traits, audio_variants) = map_audio_variants(&r.audio_variants);
    Track {
        id: r.id,
        title: r.title,
        artist: r.artist,
        album: r.album,
        album_id: r.album_id,
        artist_id: r.artist_id,
        duration_ms: r.duration_ms,
        track_number: r.track_number,
        disc_number: r.disc_number,
        explicit: r.explicit,
        artwork: artwork_from_url(r.artwork_url),
        traits,
        audio_variants,
        is_music_video: false,
        in_library: true,
        date_added: r.date_added,
        ..Track::default()
    }
}

fn map_album(r: RawAlbum) -> Album {
    let (traits, _) = map_audio_variants(&r.audio_variants);
    let tracks = r
        .tracks
        .unwrap_or_default()
        .into_iter()
        .map(map_song)
        .collect();
    Album {
        id: r.id,
        title: r.title,
        artist: r.artist,
        artist_id: None,
        release_year: r.release_year,
        release_date: r.release_date,
        genre: None,
        explicit: r.explicit,
        artwork: artwork_from_url(r.artwork_url),
        editorial_notes: r.editorial_notes,
        tracks,
        traits,
        in_library: true,
        ..Album::default()
    }
}

fn map_artist(r: RawArtist) -> Artist {
    let albums = r
        .albums
        .unwrap_or_default()
        .into_iter()
        .map(map_album)
        .collect();
    Artist {
        id: r.id,
        name: r.name,
        artwork: artwork_from_url(r.artwork_url),
        albums,
        ..Artist::default()
    }
}

fn map_playlist(r: RawPlaylist) -> Playlist {
    let tracks = r
        .tracks
        .unwrap_or_default()
        .into_iter()
        .map(map_song)
        .collect();
    Playlist {
        id: r.id,
        title: r.name,
        curator: r.curator,
        description: r.description,
        artwork: artwork_from_url(r.artwork_url),
        is_library: true,
        in_library: true,
        can_edit: false,
        date_added: None,
        tracks,
    }
}

pub fn auth_status() -> AuthStatus {
    imp::auth_status()
}

pub fn authorize() -> AuthStatus {
    imp::authorize()
}

pub fn subscription_status() -> Result<SubscriptionStatus> {
    imp::subscription_status()
}

fn ensure_authorized() -> Result<()> {
    match auth_status() {
        AuthStatus::Authorized => Ok(()),
        AuthStatus::NotDetermined => match authorize() {
            AuthStatus::Authorized => Ok(()),
            other => Err(Error::Other(format!(
                "MusicKit authorization status: {}",
                other.label()
            ))),
        },
        _ => Err(Error::Unauthorized),
    }
}

/// Native macOS MusicKit catalog backend (library-only without a developer token).
#[derive(Clone)]
pub struct MusicKitCatalog {
    http: ureq::Agent,
}

impl Default for MusicKitCatalog {
    fn default() -> Self {
        Self::new()
    }
}

impl MusicKitCatalog {
    pub fn new() -> Self {
        let http = ureq::Agent::config_builder()
            .https_only(true)
            .timeout_connect(Some(Duration::from_secs(10)))
            .timeout_recv_response(Some(Duration::from_secs(20)))
            .build()
            .into();
        Self { http }
    }
}

impl Catalog for MusicKitCatalog {
    fn home(&self) -> Result<Vec<Shelf>> {
        Err(Error::Other(DEV_TOKEN_REQUIRED_MSG.into()))
    }

    fn search(&self, _query: &str) -> Result<SearchResults> {
        Err(Error::Other(DEV_TOKEN_REQUIRED_MSG.into()))
    }

    fn suggestions(&self, _query: &str) -> Result<Vec<String>> {
        Ok(Vec::new())
    }

    fn browse(&self) -> Result<BrowseHome> {
        Err(Error::Other(DEV_TOKEN_REQUIRED_MSG.into()))
    }

    fn album(&self, id: &str) -> Result<Album> {
        ensure_authorized()?;
        imp::library_album(id).map(map_album)
    }

    fn playlist(&self, id: &str) -> Result<Playlist> {
        ensure_authorized()?;
        imp::library_playlist(id).map(map_playlist)
    }

    fn artist(&self, id: &str) -> Result<Artist> {
        ensure_authorized()?;
        imp::library_artist(id).map(map_artist)
    }

    fn lyrics(&self, _track_id: &str) -> Result<Lyrics> {
        Err(Error::Other(DEV_TOKEN_REQUIRED_MSG.into()))
    }

    fn library_playlists(&self) -> Result<Vec<Playlist>> {
        ensure_authorized()?;
        let mut out = Vec::new();
        let mut offset = 0i32;
        loop {
            let page = imp::library_playlists_page(100, offset)?;
            let count = page.items.len() as i32;
            out.extend(page.items.into_iter().map(map_playlist));
            if !page.has_more || count == 0 {
                break;
            }
            offset += count;
        }
        Ok(out)
    }

    fn library_albums(&self) -> Result<Vec<Album>> {
        ensure_authorized()?;
        let mut out = Vec::new();
        let mut offset = 0i32;
        loop {
            let page = imp::library_albums_page(100, offset)?;
            let count = page.items.len() as i32;
            out.extend(page.items.into_iter().map(map_album));
            if !page.has_more || count == 0 {
                break;
            }
            offset += count;
        }
        Ok(out)
    }

    fn library_songs(&self, offset: usize) -> Result<Vec<Track>> {
        ensure_authorized()?;
        let page = imp::library_songs_page(100, offset as i32)?;
        Ok(page.items.into_iter().map(map_song).collect())
    }

    fn library_songs_paged(&self, on_page: &mut dyn FnMut(Vec<Track>) -> bool) -> Result<()> {
        ensure_authorized()?;
        let mut offset = 0i32;
        loop {
            let page = imp::library_songs_page(100, offset)?;
            let count = page.items.len() as i32;
            let has_more = page.has_more;
            let tracks: Vec<Track> = page.items.into_iter().map(map_song).collect();
            if tracks.is_empty() || !on_page(tracks) || !has_more {
                return Ok(());
            }
            offset += count;
        }
    }

    fn recently_played(&self) -> Result<Vec<Item>> {
        Err(Error::Other(DEV_TOKEN_REQUIRED_MSG.into()))
    }

    fn recently_added(&self) -> Result<Vec<Item>> {
        let albums = self.library_albums()?;
        Ok(albums.into_iter().take(24).map(Item::Album).collect())
    }

    fn add_to_library(&self, _kind: LibraryAdd, _id: &str) -> Result<()> {
        Err(Error::Other(DEV_TOKEN_REQUIRED_MSG.into()))
    }

    fn library_artists(&self) -> Result<Vec<Artist>> {
        ensure_authorized()?;
        let mut out = Vec::new();
        let mut offset = 0i32;
        loop {
            let page = imp::library_artists_page(100, offset)?;
            let count = page.items.len() as i32;
            out.extend(page.items.into_iter().map(map_artist));
            if !page.has_more || count == 0 {
                break;
            }
            offset += count;
        }
        Ok(out)
    }

    fn library_artist(&self, id: &str) -> Result<Artist> {
        ensure_authorized()?;
        imp::library_artist(id).map(map_artist)
    }

    fn made_for_you(&self) -> Result<Vec<Playlist>> {
        Err(Error::Other(DEV_TOKEN_REQUIRED_MSG.into()))
    }

    fn image(&self, url: &str) -> Result<Vec<u8>> {
        if is_musickit_artwork_url(url) {
            return imp::fetch_artwork(url);
        }
        if !url.starts_with("https://") {
            return Err(Error::Other("refusing non-HTTPS artwork URL".into()));
        }
        let mut resp = self
            .http
            .get(url)
            .call()
            .map_err(|e| Error::Other(format!("artwork fetch failed: {e}")))?;
        let bytes = resp
            .body_mut()
            .with_config()
            .limit(8 * 1024 * 1024)
            .read_to_vec()
            .map_err(|e| Error::Other(format!("artwork read failed: {e}")))?;
        Ok(bytes)
    }

    fn radio(&self) -> Result<RadioHome> {
        Err(Error::Other(DEV_TOKEN_REQUIRED_MSG.into()))
    }

    fn station(&self, _id: &str) -> Result<Station> {
        Err(Error::Other(DEV_TOKEN_REQUIRED_MSG.into()))
    }

    fn station_tracks(&self, _id: &str, _offset: usize) -> Result<StationTracks> {
        Err(Error::Other(DEV_TOKEN_REQUIRED_MSG.into()))
    }

    fn can_edit_playlists(&self) -> bool {
        false
    }

    fn create_library_playlist(
        &self,
        _name: &str,
        _description: Option<&str>,
        _tracks: &[Track],
    ) -> Result<Playlist> {
        Err(Error::Other(PLAYLIST_EDIT_UNAVAILABLE_MSG.into()))
    }

    fn add_playlist_tracks(&self, _id: &str, _tracks: &[Track]) -> Result<()> {
        Err(Error::Other(PLAYLIST_EDIT_UNAVAILABLE_MSG.into()))
    }
}

/// Native macOS MusicKit playback backend powered by `ApplicationMusicPlayer.shared`.
#[derive(Clone, Default)]
pub struct MusicKitPlayback {
    last_track_id: Arc<Mutex<Option<String>>>,
}

impl MusicKitPlayback {
    pub fn new() -> Self {
        Self::default()
    }
}

impl Playback for MusicKitPlayback {
    fn capabilities(&self) -> BackendCapabilities {
        BackendCapabilities {
            // ApplicationMusicPlayer exposes no per-player volume API on macOS.
            per_app_volume: false,
            output_device_selection: false,
            equalizer: false,
            external_eq: false,
            audio_variant_metadata: true,
            loudness_norm: false,
            sing_along: false,
            crossfade_automix: false,
            custom_queue: true,
            seeking: true,
        }
    }

    fn play(&self, track: &Track, _pref: PlaybackPref, start_ms: u64) -> Result<StreamQuality> {
        ensure_authorized()?;
        // Set last_track_id before invoking Swift so any concurrent status check knows
        // which track was requested; clear on error.
        *self.last_track_id.lock().unwrap_or_else(|e| e.into_inner()) = Some(track.id.clone());
        let res = if let Some(catalog_id) = parse_itunes_song_id(&track.id) {
            imp::play_catalog_song(
                catalog_id,
                &track.title,
                &track.artist,
                &track.album,
                track.duration_ms,
                start_ms,
            )
        } else {
            imp::play_song(&track.id, start_ms)
        };
        if let Err(err) = res {
            log::warn!("MusicKit play failed (track_id={}): {err}", track.id);
            return Err(err);
        }
        // ApplicationMusicPlayer manages format/bitrate negotiation internally and does not
        // expose the active PCM stream parameters.
        Ok(StreamQuality {
            codec: "musickit".into(),
            ..Default::default()
        })
    }

    fn pause(&self) -> Result<()> {
        imp::pause();
        Ok(())
    }

    fn resume(&self) -> Result<()> {
        let res = imp::resume();
        if let Err(ref err) = res {
            log::warn!("MusicKit resume failed: {err}");
        }
        res
    }

    fn stop(&self) -> Result<()> {
        imp::stop();
        *self.last_track_id.lock().unwrap_or_else(|e| e.into_inner()) = None;
        Ok(())
    }

    fn seek(&self, position_ms: u64) -> Result<()> {
        imp::seek(position_ms);
        Ok(())
    }

    fn set_volume(&self, _volume: u8) -> Result<()> {
        // ApplicationMusicPlayer on macOS has no supported per-player volume API
        // (MPMusicPlayerController.volume is deprecated and system-wide).
        Err(Error::Other(
            "Per-player volume control is unavailable for MusicKit ApplicationMusicPlayer on macOS. Use macOS system volume controls.".into(),
        ))
    }

    fn status(&self) -> Result<PlayerStatus> {
        let raw = imp::status()?;
        let state = match raw.state.as_str() {
            "playing" => PlayerState::Playing,
            "paused" => PlayerState::Paused,
            "loading" => PlayerState::Loading,
            "stopped" => PlayerState::Ended,
            "error" => {
                if let Some(err) = raw.error {
                    log::warn!("MusicKit playback status error: {err}");
                }
                PlayerState::Error
            }
            _ => PlayerState::Idle,
        };
        // Do NOT synthesize `transition_seq` from polled `queue.currentEntry`: during
        // async `play_song()` swaps, `currentEntry` momentarily lags on the previous song,
        // which caused `maybe_accept_seamless_transition` to cascade-skip the queue.
        let last_id = self
            .last_track_id
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let track_id = normalize_status_track_id(last_id.as_deref(), raw.track_id);
        Ok(PlayerStatus {
            state,
            position: Duration::from_millis(raw.position_ms),
            duration: Duration::from_millis(raw.duration_ms),
            track_id,
            transition_seq: 0,
            quality: Some(StreamQuality {
                codec: "musickit".into(),
                ..Default::default()
            }),
            ..Default::default()
        })
    }

    fn prefetch(&self, _upcoming: &[Track], _pref: PlaybackPref) -> Result<()> {
        Ok(())
    }

    fn lossless_status(&self) -> Result<LosslessStatus> {
        let auth = auth_status();
        let sub = if auth == AuthStatus::Authorized {
            subscription_status().ok()
        } else {
            None
        };
        let ready = auth == AuthStatus::Authorized
            && sub.as_ref().is_some_and(|s| s.can_play_catalog);
        let detail = match (auth, sub) {
            (AuthStatus::Authorized, Some(s)) if s.can_play_catalog => {
                "MusicKit active (library playback via ApplicationMusicPlayer; catalog search/EQ/raw PCM require a developer token or CoreAudio).".into()
            }
            (AuthStatus::Authorized, Some(_)) => {
                "Apple Music subscription required for catalog/library streaming.".into()
            }
            (AuthStatus::Authorized, None) => {
                "Authorized with MusicKit; unable to read subscription status.".into()
            }
            (other, _) => format!(
                "MusicKit authorization: {}. Grant Apple Music access in System Settings.",
                other.label()
            ),
        };
        Ok(LosslessStatus {
            available: ready,
            active: ready,
            restoring: false,
            detail,
        })
    }

    fn drm_sign_in(&self, _apple_id: &str, _password: &str) -> Result<DrmAuthStep> {
        match authorize() {
            AuthStatus::Authorized => {
                let sub = subscription_status().ok();
                if sub.is_some_and(|s| s.can_play_catalog) {
                    Ok(DrmAuthStep::Done)
                } else {
                    Ok(DrmAuthStep::Failed(
                        "Authorized with MusicKit, but no active Apple Music subscription was detected.".into(),
                    ))
                }
            }
            other => Ok(DrmAuthStep::Failed(format!(
                "MusicKit authorization is {} (grant access in System Settings → Privacy & Security → Media & Apple Music).",
                other.label()
            ))),
        }
    }

    fn drm_submit_code(&self, _code: &str) -> Result<DrmAuthStep> {
        Err(Error::Other(
            "MusicKit uses system Apple Music authorization; verification codes are not used.".into(),
        ))
    }

    fn drm_sign_out(&self) -> Result<()> {
        imp::stop();
        Ok(())
    }

    fn drm_account(&self) -> Result<DrmAccount> {
        Err(Error::Other(
            "MusicKit does not expose a Media-User-Token to apps.".into(),
        ))
    }

    fn set_credentials(&self, _creds: &Credentials) -> Result<()> {
        Ok(())
    }

    fn output_devices(&self) -> Result<Vec<AudioOutputDevice>> {
        Ok(Vec::new())
    }

    fn set_output_device(&self, _device_id: &str) -> Result<()> {
        Err(Error::Other(
            "Output device selection is unavailable for ApplicationMusicPlayer (controlled by macOS Sound settings).".into(),
        ))
    }

    fn set_equalizer(&self, _eq: &EqualizerSettings) -> Result<()> {
        Err(Error::Other(
            "10-band EQ is unavailable for MusicKit DRM playback (ApplicationMusicPlayer does not expose raw PCM).".into(),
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn musickit_artwork_url_matching() {
        assert!(is_musickit_artwork_url(
            "musicKit://artwork/transient/600x600/abc"
        ));
        assert!(is_musickit_artwork_url(
            "MUSICKIT://artwork/transient/128x128/abc"
        ));
        assert!(!is_musickit_artwork_url("https://is1-ssl.mzstatic.com/a.jpg"));
        assert!(!is_musickit_artwork_url("musicKit://other/path"));
        assert!(!is_musickit_artwork_url("file:///etc/passwd"));
    }

    #[test]
    fn catalog_dev_token_features_return_explicit_errors() {
        let catalog = MusicKitCatalog::new();
        for res in [
            catalog.home().err(),
            catalog.search("test").err(),
            catalog.browse().err(),
            catalog.lyrics("123").err(),
            catalog.recently_played().err(),
            catalog.made_for_you().err(),
            catalog.radio().err(),
        ] {
            let msg = res.expect("must fail cleanly").to_string();
            assert!(
                msg.contains("developer token"),
                "expected developer-token notice, got: {msg}"
            );
        }
    }

    #[test]
    fn song_and_playlist_json_mapping_works() {
        let song: RawSong = serde_json::from_str(
            r#"{"id":"i.abc","title":"Test","artist":"Artist","album":"Album","duration_ms":180000,"explicit":true,"artwork_url":"https://example.test/art.jpg"}"#,
        )
        .unwrap();
        let mapped = map_song(song);
        assert_eq!(mapped.id, "i.abc");
        assert!(mapped.in_library);
        assert!(mapped.explicit);
        assert_eq!(mapped.duration_ms, 180_000);
        assert_eq!(
            mapped.artwork.unwrap().url_template,
            "https://example.test/art.jpg"
        );

        let pl: RawPlaylist = serde_json::from_str(
            r#"{"id":"p.123","name":"My Playlist","curator":"Me","tracks":[]}"#,
        )
        .unwrap();
        let mapped_pl = map_playlist(pl);
        assert_eq!(mapped_pl.title, "My Playlist");
        assert!(mapped_pl.is_library);
        assert!(mapped_pl.in_library);
        assert!(!mapped_pl.can_edit);

        let catalog = MusicKitCatalog::new();
        assert!(!catalog.can_edit_playlists());
        let create_err = catalog
            .create_library_playlist("Test", None, &[])
            .unwrap_err()
            .to_string();
        assert!(create_err.contains("MusicLibrary"));
        let add_err = catalog
            .add_playlist_tracks("p.123", &[])
            .unwrap_err()
            .to_string();
        assert!(add_err.contains("MusicLibrary"));
    }

    #[test]
    fn map_audio_variants_never_infers_hi_res_or_atmos() {
        // Empty / unknown variants stay completely empty.
        let (t, v) = map_audio_variants(&["future-unknown".into()]);
        assert_eq!(t, AudioTraits::default());
        assert!(v.is_empty());

        // Lossy stereo only -> no lossless / hi-res / atmos flags.
        let (t, v) = map_audio_variants(&["lossy-stereo".into()]);
        assert!(!t.lossless && !t.hi_res_lossless && !t.atmos);
        assert_eq!(v, vec![AudioVariant::LossyStereo]);

        // Standard Lossless MUST NOT set hi_res_lossless.
        let (t, v) = map_audio_variants(&["lossless".into(), "lossless".into()]);
        assert!(t.lossless);
        assert!(!t.hi_res_lossless);
        assert!(!t.atmos);
        assert_eq!(v, vec![AudioVariant::Lossless]);

        // Hi-Res Lossless sets both hi_res_lossless and lossless.
        let (t, v) = map_audio_variants(&["hi-res-lossless".into()]);
        assert!(t.lossless && t.hi_res_lossless);
        assert!(!t.atmos);
        assert_eq!(v, vec![AudioVariant::HiResLossless]);

        // Dolby Audio MUST NOT be mislabeled as Dolby Atmos.
        let (t, v) = map_audio_variants(&["dolby-audio".into(), "spatial-audio".into()]);
        assert!(!t.atmos && !t.lossless && !t.hi_res_lossless);
        assert_eq!(v, vec![AudioVariant::DolbyAudio, AudioVariant::SpatialAudio]);

        // Combined Lossless + Dolby Atmos (exact live probe case).
        let (t, v) = map_audio_variants(&["lossless".into(), "dolby-atmos".into()]);
        assert!(t.lossless && !t.hi_res_lossless && t.atmos);
        assert_eq!(v, vec![AudioVariant::Lossless, AudioVariant::DolbyAtmos]);

        // RawSong JSON decoding round-trips audio_variants cleanly.
        let song: RawSong = serde_json::from_str(
            r#"{"id":"i.1","title":"Song","audio_variants":["lossless","dolby-atmos"]}"#,
        )
        .unwrap();
        let mapped = map_song(song);
        assert!(mapped.traits.lossless && !mapped.traits.hi_res_lossless && mapped.traits.atmos);
        assert_eq!(
            mapped.audio_variants,
            vec![AudioVariant::Lossless, AudioVariant::DolbyAtmos]
        );
    }

    #[test]
    fn musickit_capabilities_match_supported_apis() {
        let caps = MusicKitPlayback::new().capabilities();
        assert!(!caps.per_app_volume);
        assert!(!caps.output_device_selection);
        assert!(!caps.equalizer);
        assert!(!caps.external_eq);
        assert!(caps.audio_variant_metadata);
        assert!(!caps.loudness_norm);
        assert!(!caps.sing_along);
        assert!(!caps.crossfade_automix);
        assert!(caps.custom_queue);
        assert!(caps.seeking);
    }

    #[test]
    fn parse_itunes_song_id_and_status_normalization() {
        assert_eq!(parse_itunes_song_id("itunes:song:157427932"), Some("157427932"));
        assert_eq!(parse_itunes_song_id("itunes:song:"), None);
        assert_eq!(parse_itunes_song_id("itunes:song:abc"), None);
        assert_eq!(parse_itunes_song_id("itunes:album:123"), None);
        assert_eq!(parse_itunes_song_id("i.rXzZrRdHMWeOqxd"), None);

        assert_eq!(
            normalize_status_track_id(Some("itunes:song:157427932"), Some("157427932".into())),
            Some("itunes:song:157427932".into())
        );
        assert_eq!(
            normalize_status_track_id(Some("itunes:song:157427932"), Some("999".into())),
            Some("999".into())
        );
        assert_eq!(
            normalize_status_track_id(Some("i.abc"), Some("i.abc".into())),
            Some("i.abc".into())
        );
    }

    #[test]
    #[ignore = "exercises live macOS MusicKit authorization, subscription, library, and playback"]
    fn live_musickit_bridge_smoke() {
        let status = match auth_status() {
            AuthStatus::NotDetermined => authorize(),
            other => other,
        };
        eprintln!("auth_status = {status:?}");
        assert_eq!(status, AuthStatus::Authorized);

        let sub = subscription_status().expect("subscription_status");
        eprintln!("subscription = {sub:?}");

        let catalog = MusicKitCatalog::new();
        let songs = catalog.library_songs(0).expect("library_songs");
        let albums = catalog.library_albums().expect("library_albums");
        let artists = catalog.library_artists().expect("library_artists");
        let playlists = catalog.library_playlists().expect("library_playlists");
        eprintln!(
            "library counts: songs(page0)={}, albums={}, artists={}, playlists={}",
            songs.len(),
            albums.len(),
            artists.len(),
            playlists.len()
        );

        if let Some(first) = songs.first() {
            let playback = MusicKitPlayback::new();
            let q = playback
                .play(first, PlaybackPref::default(), 0)
                .expect("play");
            assert_eq!(q.codec, "musickit");
            std::thread::sleep(Duration::from_secs(2));
            let st = playback.status().expect("status");
            eprintln!("playback status after 2s: {:?}", st);
            assert_eq!(st.state, PlayerState::Playing);
            playback.pause().expect("pause");
            playback.stop().expect("stop");
        }
    }
}
