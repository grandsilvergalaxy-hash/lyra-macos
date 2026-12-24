//! macOS Now Playing & hardware media key controls via `MediaPlayer.framework`.
//!
//! Uses `MPNowPlayingInfoCenter` and `MPRemoteCommandCenter` (no Accessibility
//! permission required, unlike a global `CGEventTap`). All commands are routed
//! back into Lyra's existing `Command` callback so Lyra's queue stays authoritative.
//!
//! Call [`PlatformMpris::clear`] whenever the optional external `Music.app` backend
//! is active so Lyra yields system Now Playing cleanly to `Music.app`.

use std::ffi::{CString, c_char, c_void};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use lyra_core::{PlayerState, PlayerStatus, Track};

use crate::{Command, MprisError, RepeatMode};

const CMD_PLAY: i32 = 1;
const CMD_PAUSE: i32 = 2;
const CMD_PLAY_PAUSE: i32 = 3;
const CMD_STOP: i32 = 4;
const CMD_NEXT: i32 = 5;
const CMD_PREVIOUS: i32 = 6;
const CMD_SET_POSITION: i32 = 7;

const SEEK_JUMP_THRESHOLD_SECS: f64 = 1.5;

type CommandHandler = Arc<dyn Fn(Command) + Send + Sync + 'static>;

static ACTIVE_HANDLER: Mutex<Option<CommandHandler>> = Mutex::new(None);

unsafe extern "C" {
    fn lyra_mp_start(
        ctx: *mut c_void,
        callback: extern "C" fn(ctx: *mut c_void, cmd: i32, position_ms: u64),
    );
    fn lyra_mp_update(
        title: *const c_char,
        artist: *const c_char,
        album: *const c_char,
        position_secs: f64,
        duration_secs: f64,
        state_code: i32,
        can_next: bool,
        can_prev: bool,
    );
    fn lyra_mp_set_artwork(bytes: *const u8, len: usize);
    fn lyra_mp_clear();
    fn lyra_mp_stop();
}

extern "C" fn command_trampoline(_ctx: *mut c_void, cmd: i32, position_ms: u64) {
    let command = match cmd {
        CMD_PLAY => Command::Play,
        CMD_PAUSE => Command::Pause,
        CMD_PLAY_PAUSE => Command::PlayPause,
        CMD_STOP => Command::Stop,
        CMD_NEXT => Command::Next,
        CMD_PREVIOUS => Command::Previous,
        CMD_SET_POSITION => Command::SetPosition(Duration::from_millis(position_ms)),
        _ => return,
    };
    let handler = ACTIVE_HANDLER
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    if let Some(cb) = handler {
        cb(command);
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
struct LastSent {
    track_id: String,
    title: String,
    artist: String,
    album: String,
    duration_ms: u64,
    state_code: i32,
    can_next: bool,
    can_prev: bool,
    position_secs: f64,
    updated_at: Option<Instant>,
    cleared: bool,
}

impl LastSent {
    fn should_push(
        &self,
        track_id: &str,
        title: &str,
        artist: &str,
        album: &str,
        duration_ms: u64,
        state_code: i32,
        can_next: bool,
        can_prev: bool,
        position_secs: f64,
        now: Instant,
    ) -> bool {
        if self.cleared
            || self.track_id != track_id
            || self.title != title
            || self.artist != artist
            || self.album != album
            || self.duration_ms != duration_ms
            || self.state_code != state_code
            || self.can_next != can_next
            || self.can_prev != can_prev
        {
            return true;
        }
        let expected = match (self.state_code, self.updated_at) {
            (1, Some(prev)) => self.position_secs + now.saturating_duration_since(prev).as_secs_f64(),
            _ => self.position_secs,
        };
        (position_secs - expected).abs() > SEEK_JUMP_THRESHOLD_SECS
    }
}

struct Inner {
    last: Mutex<LastSent>,
}

impl Drop for Inner {
    fn drop(&mut self) {
        if let Ok(mut slot) = ACTIVE_HANDLER.lock() {
            *slot = None;
        }
        // SAFETY: Tears down singleton MPRemoteCommandCenter targets and clears Now Playing.
        unsafe { lyra_mp_stop() };
    }
}

impl std::fmt::Debug for Inner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MacOsNowPlaying").finish()
    }
}

#[derive(Clone, Debug)]
pub(crate) struct PlatformMpris {
    inner: Arc<Inner>,
}

fn state_code(state: PlayerState) -> i32 {
    match state {
        PlayerState::Playing => 1,
        PlayerState::Paused => 2,
        PlayerState::Ended | PlayerState::Idle | PlayerState::Error => 3,
        PlayerState::Loading => 2,
    }
}

impl PlatformMpris {
    pub(crate) fn start(
        on_command: impl Fn(Command) + Send + Sync + 'static,
    ) -> Result<Self, MprisError> {
        *ACTIVE_HANDLER.lock().unwrap_or_else(|e| e.into_inner()) = Some(Arc::new(on_command));
        // SAFETY: Uses a static process-wide callback table with null ctx so there is no
        // dangling pointer risk across DispatchQueue.main.async teardown.
        unsafe { lyra_mp_start(std::ptr::null_mut(), command_trampoline) };
        Ok(Self {
            inner: Arc::new(Inner {
                last: Mutex::new(LastSent {
                    cleared: true,
                    ..Default::default()
                }),
            }),
        })
    }

    pub(crate) fn update(
        &self,
        track: Option<&Track>,
        status: &PlayerStatus,
        _volume: f64,
        can_next: bool,
        can_prev: bool,
    ) {
        let Some(track) = track else {
            self.clear();
            return;
        };
        let code = state_code(status.state);
        if matches!(status.state, PlayerState::Idle | PlayerState::Ended) {
            self.clear();
            return;
        }
        let duration_ms = if !status.duration.is_zero() {
            status.duration.as_millis() as u64
        } else {
            track.duration_ms
        };
        let position_secs = status.position.as_secs_f64();
        let duration_secs = duration_ms as f64 / 1000.0;
        let now = Instant::now();

        let should_push = {
            let mut last = self.inner.last.lock().unwrap_or_else(|e| e.into_inner());
            if !last.should_push(
                &track.id,
                &track.title,
                &track.artist,
                &track.album,
                duration_ms,
                code,
                can_next,
                can_prev,
                position_secs,
                now,
            ) {
                false
            } else {
                last.track_id = track.id.clone();
                last.title = track.title.clone();
                last.artist = track.artist.clone();
                last.album = track.album.clone();
                last.duration_ms = duration_ms;
                last.state_code = code;
                last.can_next = can_next;
                last.can_prev = can_prev;
                last.position_secs = position_secs;
                last.updated_at = Some(now);
                last.cleared = false;
                true
            }
        };

        if !should_push {
            return;
        }

        let title = CString::new(track.title.replace('\0', "")).unwrap_or_default();
        let artist = CString::new(track.artist.replace('\0', "")).unwrap_or_default();
        let album = CString::new(track.album.replace('\0', "")).unwrap_or_default();
        // SAFETY: Valid NUL-terminated strings copied synchronously inside Swift before dispatch.
        unsafe {
            lyra_mp_update(
                title.as_ptr(),
                artist.as_ptr(),
                album.as_ptr(),
                position_secs,
                duration_secs,
                code,
                can_next,
                can_prev,
            );
        }
    }

    pub(crate) fn update_control(
        &self,
        _shuffle: bool,
        _repeat: RepeatMode,
        _current: Option<&Track>,
        _upcoming: &[&Track],
    ) {
    }

    pub(crate) fn set_artwork_bytes(&self, expected_track_id: Option<&str>, bytes: Option<&[u8]>) {
        if let Some(expected) = expected_track_id {
            let last = self.inner.last.lock().unwrap_or_else(|e| e.into_inner());
            if last.cleared || last.track_id != expected {
                return;
            }
        }
        match bytes {
            Some(data) if !data.is_empty() => {
                // SAFETY: Swift copies bytes into Foundation.Data synchronously before async dispatch.
                unsafe { lyra_mp_set_artwork(data.as_ptr(), data.len()) };
            }
            _ => {
                // SAFETY: Passing null clears artwork safely.
                unsafe { lyra_mp_set_artwork(std::ptr::null(), 0) };
            }
        }
    }

    pub(crate) fn clear(&self) {
        let needs_clear = {
            let mut last = self.inner.last.lock().unwrap_or_else(|e| e.into_inner());
            if last.cleared {
                false
            } else {
                *last = LastSent {
                    cleared: true,
                    ..Default::default()
                };
                true
            }
        };
        if needs_clear {
            // SAFETY: Clears MPNowPlayingInfoCenter and disables remote commands.
            unsafe { lyra_mp_clear() };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn suppresses_redundant_updates_and_detects_seek_jumps() {
        let t0 = Instant::now();
        let last = LastSent {
            track_id: "1".into(),
            title: "So What".into(),
            artist: "Miles Davis".into(),
            album: "Kind of Blue".into(),
            duration_ms: 548_000,
            state_code: 1,
            can_next: true,
            can_prev: false,
            position_secs: 10.0,
            updated_at: Some(t0),
            cleared: false,
        };
        // Normal 1s clock advance should NOT republish nowPlayingInfo.
        assert!(!last.should_push(
            "1",
            "So What",
            "Miles Davis",
            "Kind of Blue",
            548_000,
            1,
            true,
            false,
            11.1,
            t0 + Duration::from_secs(1),
        ));
        // >1.5s seek jump SHOULD republish.
        assert!(last.should_push(
            "1",
            "So What",
            "Miles Davis",
            "Kind of Blue",
            548_000,
            1,
            true,
            false,
            30.0,
            t0 + Duration::from_secs(1),
        ));
        // Pause state change SHOULD republish.
        assert!(last.should_push(
            "1",
            "So What",
            "Miles Davis",
            "Kind of Blue",
            548_000,
            2,
            true,
            false,
            11.0,
            t0 + Duration::from_secs(1),
        ));
        // Track change SHOULD republish.
        assert!(last.should_push(
            "2",
            "Freddie Freeloader",
            "Miles Davis",
            "Kind of Blue",
            588_000,
            1,
            true,
            true,
            0.0,
            t0 + Duration::from_secs(1),
        ));
    }
}
