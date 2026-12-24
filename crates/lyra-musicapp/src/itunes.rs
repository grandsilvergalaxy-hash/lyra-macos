//! Public iTunes Search and Lookup API client.
//!
//! Uses only Apple's unauthenticated public endpoints (`https://itunes.apple.com/search`
//! and `https://itunes.apple.com/lookup`). No developer token or private credentials
//! are used.
//!
//! All returned catalog IDs are prefixed with `itunes:` so hybrid routing in
//! `lyra-app` never collides with `MusicKit` library IDs:
//! - Songs: `itunes:song:<trackId>`
//! - Albums: `itunes:album:<collectionId>`
//! - Artists: `itunes:artist:<artistId>`

use std::time::Duration;

use lyra_core::{Album, Artist, Artwork, AudioTraits, Error, Item, Result, SearchResults, Track};
use serde::Deserialize;

pub const SONG_PREFIX: &str = "itunes:song:";
pub const ALBUM_PREFIX: &str = "itunes:album:";
pub const ARTIST_PREFIX: &str = "itunes:artist:";
pub const PLAYLIST_PREFIX: &str = "itunes:playlist:";

const DEFAULT_COUNTRY: &str = "us";
const SEARCH_URL: &str = "https://itunes.apple.com/search";
const LOOKUP_URL: &str = "https://itunes.apple.com/lookup";

/// True if `id` belongs to the `lyra-musicapp` public iTunes catalog namespace.
pub fn is_itunes_id(id: &str) -> bool {
    id.starts_with("itunes:")
}

pub fn is_itunes_playlist_id(id: &str) -> bool {
    id.starts_with(PLAYLIST_PREFIX)
}

pub fn format_song_id(raw: u64) -> String {
    format!("{SONG_PREFIX}{raw}")
}

pub fn format_album_id(raw: u64) -> String {
    format!("{ALBUM_PREFIX}{raw}")
}

pub fn format_artist_id(raw: u64) -> String {
    format!("{ARTIST_PREFIX}{raw}")
}

/// Extracts a numeric ID if `id` starts with `prefix` and has only ASCII digits.
pub fn parse_prefixed_id(id: &str, prefix: &str) -> Option<u64> {
    let rest = id.strip_prefix(prefix)?;
    if rest.is_empty() || !rest.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    rest.parse().ok()
}

/// Upgrades an iTunes `artworkUrl100` / `artworkUrl60` URL to a `{w}x{h}bb.jpg`
/// template matching `lyra_core::Artwork` conventions, enforcing HTTPS.
pub fn upgrade_artwork_url(raw: &str) -> Option<Artwork> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let https = if let Some(rest) = trimmed.strip_prefix("http://") {
        format!("https://{rest}")
    } else if trimmed.starts_with("https://") {
        trimmed.to_string()
    } else {
        return None;
    };

    // Replace trailing `/100x100bb.jpg` (or similar) with `/{w}x{h}bb.jpg`.
    let template = if let Some(slash) = https.rfind('/') {
        let tail = &https[slash + 1..];
        if tail.contains("bb.") || tail.contains("x100") || tail.contains("x60") {
            let ext = tail.rsplit('.').next().unwrap_or("jpg");
            let ext = if ext.eq_ignore_ascii_case("png") || ext.eq_ignore_ascii_case("jpg") {
                ext
            } else {
                "jpg"
            };
            format!("{}/{{w}}x{{h}}bb.{ext}", &https[..slash])
        } else {
            https
        }
    } else {
        https
    };

    Some(Artwork {
        url_template: template,
        width: 600,
        height: 600,
        ..Default::default()
    })
}

fn parse_release_year(release_date: Option<&str>) -> Option<u32> {
    release_date
        .and_then(|s| s.get(..4))
        .and_then(|y| y.parse().ok())
}

#[derive(Debug, Deserialize)]
struct ApiResponse {
    #[serde(default)]
    results: Vec<ApiItem>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ApiItem {
    #[serde(default)]
    wrapper_type: Option<String>,
    #[serde(default)]
    kind: Option<String>,
    #[serde(default)]
    artist_id: Option<u64>,
    #[serde(default)]
    collection_id: Option<u64>,
    #[serde(default)]
    track_id: Option<u64>,
    #[serde(default)]
    artist_name: Option<String>,
    #[serde(default)]
    collection_name: Option<String>,
    #[serde(default)]
    track_name: Option<String>,
    #[serde(default)]
    artwork_url100: Option<String>,
    #[serde(default)]
    artwork_url60: Option<String>,
    #[serde(default)]
    primary_genre_name: Option<String>,
    #[serde(default)]
    release_date: Option<String>,
    #[serde(default)]
    track_time_millis: Option<u64>,
    #[serde(default)]
    track_number: Option<u32>,
    #[serde(default)]
    disc_number: Option<u32>,
    #[serde(default)]
    track_explicitness: Option<String>,
    #[serde(default)]
    collection_explicitness: Option<String>,
    #[serde(default)]
    is_streamable: Option<bool>,
}

impl ApiItem {
    fn artwork(&self) -> Option<Artwork> {
        self.artwork_url100
            .as_deref()
            .or(self.artwork_url60.as_deref())
            .and_then(upgrade_artwork_url)
    }

    fn into_track(self) -> Option<Track> {
        if self.kind.as_deref() != Some("song") && self.wrapper_type.as_deref() != Some("track") {
            return None;
        }
        let artwork = self.artwork();
        let track_id = self.track_id?;
        let title = self.track_name?;
        let album_id = self.collection_id.map(format_album_id);
        let artist_id = self.artist_id.map(format_artist_id);
        let explicit = matches!(
            self.track_explicitness.as_deref(),
            Some("explicit") | Some("cleaned")
        ) && self.track_explicitness.as_deref() == Some("explicit");
        let availability = if self.is_streamable == Some(false) {
            lyra_core::Availability::Unavailable
        } else {
            lyra_core::Availability::Available
        };

        Some(Track {
            availability,
            id: format_song_id(track_id),
            title,
            artist: self.artist_name.unwrap_or_default(),
            album: self.collection_name.unwrap_or_default(),
            album_id,
            artist_id,
            duration_ms: self.track_time_millis.unwrap_or(0),
            track_number: self.track_number,
            disc_number: self.disc_number,
            explicit,
            artwork,
            traits: AudioTraits::default(),
            is_music_video: false,
            in_library: false,
            release_date: self.release_date,
            ..Track::default()
        })
    }

    fn into_album(self) -> Option<Album> {
        let artwork = self.artwork();
        let collection_id = self.collection_id?;
        let title = self.collection_name?;
        let explicit = self.collection_explicitness.as_deref() == Some("explicit");
        let release_year = parse_release_year(self.release_date.as_deref());
        Some(Album {
            id: format_album_id(collection_id),
            title,
            artist: self.artist_name.unwrap_or_default(),
            artist_id: self.artist_id.map(format_artist_id),
            release_year,
            release_date: self.release_date,
            genre: self.primary_genre_name,
            explicit,
            artwork,
            traits: AudioTraits::default(),
            in_library: false,
            ..Album::default()
        })
    }

    fn into_artist(self) -> Option<Artist> {
        let artist_id = self.artist_id?;
        let name = self.artist_name?;
        Some(Artist {
            id: format_artist_id(artist_id),
            catalog_id: Some(artist_id.to_string()),
            name,
            genre: self.primary_genre_name,
            ..Artist::default()
        })
    }
}

/// Public iTunes Search / Lookup HTTP client.
#[derive(Clone)]
pub struct ItunesClient {
    http: ureq::Agent,
    country: String,
}

impl Default for ItunesClient {
    fn default() -> Self {
        Self::new(DEFAULT_COUNTRY)
    }
}

impl ItunesClient {
    pub fn new(country: &str) -> Self {
        let http = ureq::Agent::config_builder()
            .https_only(true)
            .timeout_connect(Some(Duration::from_secs(10)))
            .timeout_recv_response(Some(Duration::from_secs(20)))
            .build()
            .into();
        let country = sanitize_country(country);
        Self { http, country }
    }

    pub fn country(&self) -> &str {
        &self.country
    }

    fn get_json(&self, full_url: &str) -> Result<ApiResponse> {
        let mut resp = self
            .http
            .get(full_url)
            .header("User-Agent", "Lyra-macOS/0.6.4")
            .call()
            .map_err(|e| Error::Other(format!("iTunes API request failed: {e}")))?;
        let bytes = resp
            .body_mut()
            .with_config()
            .limit(4 * 1024 * 1024)
            .read_to_vec()
            .map_err(|e| Error::Other(format!("iTunes API read failed: {e}")))?;
        serde_json::from_slice(&bytes)
            .map_err(|e| Error::Other(format!("iTunes API decode failed: {e}")))
    }

    /// Searches songs, albums, and artists via the public iTunes Search API.
    pub fn search(&self, query: &str) -> Result<SearchResults> {
        let trimmed = query.trim();
        if trimmed.is_empty() {
            return Ok(SearchResults::default());
        }

        let songs_url = build_search_url(trimmed, "song", &self.country, 25)?;
        let albums_url = build_search_url(trimmed, "album", &self.country, 12)?;
        let artists_url = build_search_url(trimmed, "musicArtist", &self.country, 8)?;

        let songs = self
            .get_json(&songs_url)?
            .results
            .into_iter()
            .filter_map(ApiItem::into_track)
            .collect::<Vec<_>>();

        let albums = self
            .get_json(&albums_url)
            .map(|r| {
                r.results
                    .into_iter()
                    .filter(|i| i.wrapper_type.as_deref() == Some("collection"))
                    .filter_map(ApiItem::into_album)
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();

        let artists = self
            .get_json(&artists_url)
            .map(|r| {
                r.results
                    .into_iter()
                    .filter(|i| i.wrapper_type.as_deref() == Some("artist"))
                    .filter_map(ApiItem::into_artist)
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();

        let mut top = Vec::new();
        if let Some(s) = songs.first() {
            top.push(Item::Track(s.clone()));
        }
        if let Some(a) = albums.first() {
            top.push(Item::Album(a.clone()));
        }
        if let Some(ar) = artists.first() {
            top.push(Item::Artist(ar.clone()));
        }

        Ok(SearchResults {
            top,
            songs,
            albums,
            artists,
            playlists: Vec::new(),
            stations: Vec::new(),
        })
    }

    /// Looks up a catalog album and its ordered tracklist.
    pub fn lookup_album(&self, album_id: u64) -> Result<Album> {
        let url = build_lookup_url(album_id, Some("song"), &self.country)?;
        let resp = self.get_json(&url)?;
        parse_album_lookup(resp)
    }

    /// Looks up a catalog artist with their top albums.
    pub fn lookup_artist(&self, artist_id: u64) -> Result<Artist> {
        let url = build_lookup_url(artist_id, Some("album"), &self.country)?;
        let resp = self.get_json(&url)?;
        parse_artist_lookup(resp)
    }

    /// Fetches HTTPS artwork bytes (`is1-ssl.mzstatic.com`, etc.).
    pub fn fetch_image(&self, url: &str) -> Result<Vec<u8>> {
        if !url.starts_with("https://") {
            return Err(Error::Other("refusing non-HTTPS artwork URL".into()));
        }
        let mut resp = self
            .http
            .get(url)
            .call()
            .map_err(|e| Error::Other(format!("artwork fetch failed: {e}")))?;
        resp.body_mut()
            .with_config()
            .limit(8 * 1024 * 1024)
            .read_to_vec()
            .map_err(|e| Error::Other(format!("artwork read failed: {e}")))
    }
}

fn sanitize_country(raw: &str) -> String {
    let trimmed = raw.trim().to_ascii_lowercase();
    if trimmed.len() == 2 && trimmed.bytes().all(|b| b.is_ascii_alphabetic()) {
        trimmed
    } else {
        DEFAULT_COUNTRY.to_string()
    }
}

fn build_search_url(term: &str, entity: &str, country: &str, limit: usize) -> Result<String> {
    let mut u = url::Url::parse(SEARCH_URL).map_err(|e| Error::Other(e.to_string()))?;
    u.query_pairs_mut()
        .append_pair("term", term)
        .append_pair("entity", entity)
        .append_pair("country", country)
        .append_pair("limit", &limit.to_string());
    Ok(u.to_string())
}

fn build_lookup_url(id: u64, entity: Option<&str>, country: &str) -> Result<String> {
    let mut u = url::Url::parse(LOOKUP_URL).map_err(|e| Error::Other(e.to_string()))?;
    {
        let mut q = u.query_pairs_mut();
        q.append_pair("id", &id.to_string());
        q.append_pair("country", country);
        if let Some(ent) = entity {
            q.append_pair("entity", ent);
            q.append_pair("limit", "200");
        }
    }
    Ok(u.to_string())
}

fn parse_album_lookup(resp: ApiResponse) -> Result<Album> {
    let mut album: Option<Album> = None;
    let mut tracks = Vec::new();
    for item in resp.results {
        match item.wrapper_type.as_deref() {
            Some("collection") => {
                if album.is_none() {
                    album = item.into_album();
                }
            }
            Some("track") => {
                if let Some(tr) = item.into_track() {
                    tracks.push(tr);
                }
            }
            _ => {}
        }
    }
    let mut album = album.ok_or(Error::NotFound)?;
    // Sort by (disc, track_number) so index matches Music.app album sequence.
    tracks.sort_by_key(|t| (t.disc_number.unwrap_or(1), t.track_number.unwrap_or(0)));
    album.tracks = tracks;
    Ok(album)
}

fn parse_artist_lookup(resp: ApiResponse) -> Result<Artist> {
    let mut artist: Option<Artist> = None;
    let mut albums = Vec::new();
    for item in resp.results {
        match item.wrapper_type.as_deref() {
            Some("artist") => {
                if artist.is_none() {
                    artist = item.into_artist();
                }
            }
            Some("collection") => {
                if let Some(a) = item.into_album() {
                    albums.push(a);
                }
            }
            _ => {}
        }
    }
    let mut artist = artist.ok_or(Error::NotFound)?;
    if artist.artwork.is_none() {
        artist.artwork = albums.iter().find_map(|a| a.artwork.clone());
    }
    artist.albums = albums;
    Ok(artist)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_prefixed_ids_strictly() {
        assert_eq!(parse_prefixed_id("itunes:album:193085545", ALBUM_PREFIX), Some(193085545));
        assert_eq!(parse_prefixed_id("itunes:song:193085790", SONG_PREFIX), Some(193085790));
        assert_eq!(parse_prefixed_id("itunes:album:abc", ALBUM_PREFIX), None);
        assert_eq!(parse_prefixed_id("itunes:album:193;rm", ALBUM_PREFIX), None);
        assert_eq!(parse_prefixed_id("193085545", ALBUM_PREFIX), None);
        assert!(is_itunes_id("itunes:song:1"));
        assert!(!is_itunes_id("i.abc123"));
    }

    #[test]
    fn upgrades_artwork_url_to_https_template() {
        let art = upgrade_artwork_url(
            "http://is1-ssl.mzstatic.com/image/thumb/Music/v4/aa/bb/cc/100x100bb.jpg",
        )
        .unwrap();
        assert_eq!(
            art.url_template,
            "https://is1-ssl.mzstatic.com/image/thumb/Music/v4/aa/bb/cc/{w}x{h}bb.jpg"
        );
        assert_eq!(
            art.url(600),
            "https://is1-ssl.mzstatic.com/image/thumb/Music/v4/aa/bb/cc/600x600bb.jpg"
        );
    }

    #[test]
    fn parses_album_lookup_sorted_by_disc_and_track() {
        let json = r#"{
            "results": [
                {
                    "wrapperType": "collection",
                    "collectionId": 193085545,
                    "artistId": 1234,
                    "artistName": "The Dave Brubeck Quartet",
                    "collectionName": "Time Out",
                    "artworkUrl100": "https://is1-ssl.mzstatic.com/image/thumb/foo/100x100bb.jpg",
                    "releaseDate": "1959-12-14T08:00:00Z"
                },
                {
                    "wrapperType": "track",
                    "kind": "song",
                    "trackId": 193085790,
                    "collectionId": 193085545,
                    "artistId": 1234,
                    "artistName": "The Dave Brubeck Quartet",
                    "collectionName": "Time Out",
                    "trackName": "Take Five",
                    "trackTimeMillis": 328800,
                    "discNumber": 1,
                    "trackNumber": 3,
                    "isStreamable": true
                },
                {
                    "wrapperType": "track",
                    "kind": "song",
                    "trackId": 193085546,
                    "collectionId": 193085545,
                    "artistId": 1234,
                    "artistName": "The Dave Brubeck Quartet",
                    "collectionName": "Time Out",
                    "trackName": "Blue Rondo À la Turk",
                    "trackTimeMillis": 409400,
                    "discNumber": 1,
                    "trackNumber": 1,
                    "isStreamable": true
                }
            ]
        }"#;
        let resp: ApiResponse = serde_json::from_str(json).unwrap();
        let album = parse_album_lookup(resp).unwrap();
        assert_eq!(album.id, "itunes:album:193085545");
        assert_eq!(album.release_year, Some(1959));
        assert!(!album.in_library);
        assert_eq!(album.tracks.len(), 2);
        assert_eq!(album.tracks[0].title, "Blue Rondo À la Turk");
        assert_eq!(album.tracks[1].title, "Take Five");
        assert!(!album.tracks[1].in_library);
    }
}
