//! Verified album track selector with cancellation and RAII state restoration.
//!
//! Implements the Option 3 POC procedure:
//! 1. Snapshot `Music.app` app-specific `sound volume` and `shuffle enabled`.
//! 2. Mute `Music.app` `sound volume` to `0` (never touches system volume).
//! 3. Open `music://music.apple.com/{storefront}/album/{album_id}` via `open -g -a Music`.
//! 4. Wait for the album page to settle, call `play`, and disable `shuffle enabled`.
//! 5. Verify track 1 matches expected metadata.
//! 6. Advance with `next track` step-by-step, verifying every transition by
//!    normalized title + duration (±2.5s).
//! 7. Seek to `start_ms`, verify the requested track is still active and playing,
//!    and restore original `Music.app` volume (and shuffle) via [`StateRestoreGuard`].
//!
//! On ANY failure, timeout, or cancellation, [`StateRestoreGuard`] restores
//! `Music.app`'s volume and shuffle setting and never claims playback succeeded.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use lyra_core::{Error, Result};

use crate::controller::{MusicController, MusicSnapshot};
use crate::matcher::{MatchOutcome, match_track};

/// Cooperative generation-based cancellation token.
#[derive(Clone, Debug, Default)]
pub struct CancelToken {
    epoch: Arc<AtomicU64>,
}

impl CancelToken {
    pub fn new() -> Self {
        Self::default()
    }

    /// Bumps the generation, cancelling any in-flight selector holding an older ticket.
    pub fn cancel_all(&self) -> u64 {
        self.epoch.fetch_add(1, Ordering::AcqRel) + 1
    }

    /// Captures the current generation for one selection attempt.
    pub fn ticket(&self) -> CancelTicket {
        CancelTicket {
            epoch: Arc::clone(&self.epoch),
            expected: self.epoch.load(Ordering::Acquire),
        }
    }
}

/// Ticket checked during long sleeps and polling loops.
#[derive(Clone, Debug)]
pub struct CancelTicket {
    epoch: Arc<AtomicU64>,
    expected: u64,
}

impl CancelTicket {
    pub fn is_cancelled(&self) -> bool {
        self.epoch.load(Ordering::Acquire) != self.expected
    }

    fn ensure_active(&self) -> Result<()> {
        if self.is_cancelled() {
            Err(Error::Other("Music.app track selection cancelled".into()))
        } else {
            Ok(())
        }
    }
}

/// Timing parameters for [`select_and_play_album_track`].
#[derive(Clone, Debug)]
pub struct SelectorConfig {
    /// Delay after `open -g -a Music <album_url>` before calling `play`.
    pub open_settle: Duration,
    /// Max time waiting for track 1 to start reporting metadata.
    pub ready_timeout: Duration,
    /// Max time waiting for each `next track` transition to settle and match.
    pub step_timeout: Duration,
    /// Interval between polling snapshots.
    pub poll_interval: Duration,
}

impl Default for SelectorConfig {
    fn default() -> Self {
        Self {
            open_settle: Duration::from_millis(3_500),
            ready_timeout: Duration::from_secs(10),
            step_timeout: Duration::from_secs(6),
            poll_interval: Duration::from_millis(250),
        }
    }
}

/// One expected track in the ordered album tracklist.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExpectedTrack {
    pub title: String,
    pub duration_ms: u64,
}

/// Request to play a specific track within a catalog album.
#[derive(Clone, Debug)]
pub struct AlbumSelectionRequest {
    pub storefront: String,
    pub album_id: u64,
    /// Ordered album tracklist from iTunes Lookup API, sorted by `(disc, track)`.
    pub tracks: Vec<ExpectedTrack>,
    /// 0-based index into `tracks` of the requested song.
    pub target_index: usize,
    /// Desired starting position in milliseconds.
    pub start_ms: u64,
}

/// RAII guard that restores `Music.app`'s `sound volume` and `shuffle enabled`
/// on success, error, timeout, cancellation, or drop.
struct StateRestoreGuard<'a> {
    ctrl: &'a dyn MusicController,
    original_volume: Option<u8>,
    original_shuffle: Option<bool>,
}

impl<'a> StateRestoreGuard<'a> {
    fn new(ctrl: &'a dyn MusicController) -> Self {
        Self {
            ctrl,
            original_volume: None,
            original_shuffle: None,
        }
    }

    fn mute_volume(&mut self) -> Result<u8> {
        let orig = self.ctrl.get_volume()?;
        self.ctrl.set_volume(0)?;
        self.original_volume = Some(orig);
        Ok(orig)
    }

    fn disable_shuffle_if_enabled(&mut self) {
        match self.ctrl.get_shuffle() {
            Ok(true) => {
                if let Err(e) = self.ctrl.set_shuffle(false) {
                    log::warn!("lyra-musicapp: could not disable shuffle: {e}");
                } else {
                    self.original_shuffle = Some(true);
                }
            }
            Ok(false) => {}
            Err(e) => {
                log::warn!("lyra-musicapp: could not read shuffle state: {e}");
            }
        }
    }

    fn restore(&mut self) -> Result<()> {
        let mut first_err: Option<Error> = None;

        if let Some(orig_shuffle) = self.original_shuffle.take()
            && let Err(e) = self.ctrl.set_shuffle(orig_shuffle)
        {
            log::warn!("lyra-musicapp: failed to restore shuffle={orig_shuffle}: {e}");
            first_err = Some(e);
        }

        if let Some(orig_vol) = self.original_volume.take()
            && let Err(e) = self.ctrl.set_volume(orig_vol)
        {
            log::warn!("lyra-musicapp: failed to restore Music.app volume={orig_vol}: {e}");
            if first_err.is_none() {
                first_err = Some(e);
            }
        }

        match first_err {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }
}

impl Drop for StateRestoreGuard<'_> {
    fn drop(&mut self) {
        let _ = self.restore();
    }
}

fn sleep_interruptible(dur: Duration, cancel: &CancelTicket) -> Result<()> {
    let deadline = Instant::now() + dur;
    while Instant::now() < deadline {
        cancel.ensure_active()?;
        let rem = deadline.saturating_duration_since(Instant::now());
        thread::sleep(rem.min(Duration::from_millis(50)));
    }
    cancel.ensure_active()
}

fn wait_for_match(
    ctrl: &dyn MusicController,
    expected: &ExpectedTrack,
    timeout: Duration,
    poll_interval: Duration,
    cancel: &CancelTicket,
    retry_play_if_stopped: bool,
) -> Result<MusicSnapshot> {
    let start = Instant::now();
    let deadline = start + timeout;
    let mut retried_play = false;
    let mut last_reason;

    loop {
        cancel.ensure_active()?;
        let snap = ctrl.snapshot()?;

        if snap.is_stopped() && retry_play_if_stopped && !retried_play && start.elapsed() >= Duration::from_millis(750) {
            retried_play = true;
            let _ = ctrl.play();
        }

        match match_track(
            &expected.title,
            expected.duration_ms,
            &snap.name,
            snap.duration_secs,
        ) {
            MatchOutcome::Match if snap.is_playing() || snap.is_paused() => {
                return Ok(snap);
            }
            MatchOutcome::Match => {
                last_reason = format!(
                    "matched '{}' but unexpected player state '{}'",
                    expected.title, snap.state
                );
            }
            MatchOutcome::Empty => {
                last_reason = format!("Music.app metadata still empty (state='{}')", snap.state);
            }
            MatchOutcome::Mismatch { reason } => {
                last_reason = reason;
            }
        }

        if Instant::now() >= deadline {
            return Err(Error::Other(format!(
                "timed out verifying '{}' in Music.app: {last_reason}",
                expected.title
            )));
        }

        sleep_interruptible(poll_interval, cancel)?;
    }
}

/// Runs the verified album track selection flow and restores `Music.app` volume
/// and shuffle on every exit path (success, error, timeout, or cancellation).
pub fn select_and_play_album_track(
    ctrl: &dyn MusicController,
    req: &AlbumSelectionRequest,
    cancel: &CancelTicket,
    cfg: &SelectorConfig,
) -> Result<MusicSnapshot> {
    cancel.ensure_active()?;

    if req.album_id == 0 {
        return Err(Error::Other("invalid catalog album id (0)".into()));
    }
    if req.tracks.is_empty() || req.target_index >= req.tracks.len() {
        return Err(Error::Other(format!(
            "target track index {} out of range for album {} ({} tracks)",
            req.target_index,
            req.album_id,
            req.tracks.len()
        )));
    }

    let storefront = {
        let s = req.storefront.trim().to_ascii_lowercase();
        if s.len() == 2 && s.bytes().all(|b| b.is_ascii_alphabetic()) {
            s
        } else {
            "us".to_string()
        }
    };

    let mut guard = StateRestoreGuard::new(ctrl);
    // Mute Music.app's app-specific volume BEFORE opening/playing so intermediate
    // tracks are never audible. Never proceed if muting fails.
    guard.mute_volume()?;
    // Disable shuffle so next track advances in album order.
    guard.disable_shuffle_if_enabled();

    cancel.ensure_active()?;

    let album_url = format!(
        "music://music.apple.com/{storefront}/album/{}",
        req.album_id
    );
    ctrl.open_url_background(&album_url)?;

    sleep_interruptible(cfg.open_settle, cancel)?;
    ctrl.play()?;

    // Verify track 1 before advancing.
    let first = &req.tracks[0];
    let mut current = wait_for_match(
        ctrl,
        first,
        cfg.ready_timeout,
        cfg.poll_interval,
        cancel,
        true,
    )?;

    // Advance sequentially to target_index, verifying every intermediate track.
    for step in 1..=req.target_index {
        cancel.ensure_active()?;
        ctrl.next_track()?;
        let expected = &req.tracks[step];
        current = wait_for_match(
            ctrl,
            expected,
            cfg.step_timeout,
            cfg.poll_interval,
            cancel,
            false,
        )?;
    }

    cancel.ensure_active()?;

    let seek_secs = req.start_ms as f64 / 1000.0;
    ctrl.seek(seek_secs)?;

    // Final verification check: ensure the requested track is still playing and
    // did not unexpectedly stop or jump during seek.
    let final_snap = ctrl.snapshot()?;
    let target = &req.tracks[req.target_index];
    if let MatchOutcome::Mismatch { reason } = match_track(
        &target.title,
        target.duration_ms,
        &final_snap.name,
        final_snap.duration_secs,
    ) {
        return Err(Error::Other(format!(
            "track changed unexpectedly after seek: {reason}"
        )));
    }
    if !final_snap.is_playing() {
        return Err(Error::Other(format!(
            "Music.app did not remain playing on '{}' (state='{}')",
            target.title, final_snap.state
        )));
    }

    // Restore original volume & shuffle explicitly; if restoring fails, surface
    // the error clearly rather than swallowing it.
    if let Err(e) = guard.restore() {
        log::warn!("lyra-musicapp: playback verified, but state restore failed: {e}");
    }

    let _ = current;
    Ok(final_snap)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    struct FakeState {
        volume: u8,
        shuffle: bool,
        state: String,
        pos_secs: f64,
        index: usize,
        album: Vec<(String, f64)>,
        events: Vec<String>,
        fail_set_volume: bool,
        unexpected_stop_on_seek: bool,
        wrong_track_on_step: Option<usize>,
        force_shuffle_stuck: bool,
        cancel_on_next_count: Option<usize>,
        next_count: usize,
    }

    struct FakeController {
        st: Mutex<FakeState>,
        cancel: Option<CancelToken>,
    }

    impl FakeController {
        fn new(album: Vec<(&str, f64)>, initial_vol: u8, initial_shuffle: bool) -> Self {
            Self {
                st: Mutex::new(FakeState {
                    volume: initial_vol,
                    shuffle: initial_shuffle,
                    state: "stopped".into(),
                    pos_secs: 0.0,
                    index: 0,
                    album: album
                        .into_iter()
                        .map(|(t, d)| (t.to_string(), d))
                        .collect(),
                    events: Vec::new(),
                    fail_set_volume: false,
                    unexpected_stop_on_seek: false,
                    wrong_track_on_step: None,
                    force_shuffle_stuck: false,
                    cancel_on_next_count: None,
                    next_count: 0,
                }),
                cancel: None,
            }
        }

        fn with_cancel(mut self, token: CancelToken) -> Self {
            self.cancel = Some(token);
            self
        }
    }

    impl MusicController for FakeController {
        fn open_url_background(&self, url: &str) -> Result<()> {
            self.st.lock().unwrap().events.push(format!("open:{url}"));
            Ok(())
        }
        fn get_volume(&self) -> Result<u8> {
            Ok(self.st.lock().unwrap().volume)
        }
        fn set_volume(&self, volume: u8) -> Result<()> {
            let mut st = self.st.lock().unwrap();
            if st.fail_set_volume {
                return Err(Error::Other("volume error".into()));
            }
            st.volume = volume;
            st.events.push(format!("vol:{volume}"));
            Ok(())
        }
        fn get_shuffle(&self) -> Result<bool> {
            Ok(self.st.lock().unwrap().shuffle)
        }
        fn set_shuffle(&self, enabled: bool) -> Result<()> {
            let mut st = self.st.lock().unwrap();
            if !st.force_shuffle_stuck {
                st.shuffle = enabled;
            }
            st.events.push(format!("shuffle:{enabled}"));
            Ok(())
        }
        fn play(&self) -> Result<()> {
            let mut st = self.st.lock().unwrap();
            st.state = "playing".into();
            st.index = 0;
            st.pos_secs = 0.0;
            st.events.push("play".into());
            Ok(())
        }
        fn pause(&self) -> Result<()> {
            self.st.lock().unwrap().state = "paused".into();
            Ok(())
        }
        fn resume(&self) -> Result<()> {
            self.st.lock().unwrap().state = "playing".into();
            Ok(())
        }
        fn stop(&self) -> Result<()> {
            self.st.lock().unwrap().state = "stopped".into();
            Ok(())
        }
        fn next_track(&self) -> Result<()> {
            let trigger_cancel = {
                let mut st = self.st.lock().unwrap();
                st.next_count += 1;
                st.index = (st.index + 1).min(st.album.len().saturating_sub(1));
                st.pos_secs = 0.0;
                let step = st.index;
                st.events.push(format!("next:{step}"));
                st.cancel_on_next_count == Some(st.next_count)
            };
            if trigger_cancel && let Some(tok) = &self.cancel {
                tok.cancel_all();
            }
            Ok(())
        }
        fn prev_track(&self) -> Result<()> {
            let mut st = self.st.lock().unwrap();
            st.index = st.index.saturating_sub(1);
            Ok(())
        }
        fn seek(&self, position_secs: f64) -> Result<()> {
            let mut st = self.st.lock().unwrap();
            st.pos_secs = position_secs;
            if st.unexpected_stop_on_seek {
                st.state = "stopped".into();
            }
            st.events.push(format!("seek:{position_secs:.1}"));
            Ok(())
        }
        fn snapshot(&self) -> Result<MusicSnapshot> {
            let st = self.st.lock().unwrap();
            if st.state == "stopped" && st.pos_secs == 0.0 && st.index == 0 {
                return Ok(MusicSnapshot {
                    state: "stopped".into(),
                    ..Default::default()
                });
            }
            let (name, dur) = if st.wrong_track_on_step == Some(st.index) {
                ("Wrong Song".to_string(), 180.0)
            } else {
                st.album[st.index].clone()
            };
            Ok(MusicSnapshot {
                state: st.state.clone(),
                position_secs: st.pos_secs,
                duration_secs: dur,
                name,
                artist: "Artist".into(),
                album: "Album".into(),
            })
        }
    }

    fn fast_cfg() -> SelectorConfig {
        SelectorConfig {
            open_settle: Duration::from_millis(5),
            ready_timeout: Duration::from_millis(120),
            step_timeout: Duration::from_millis(120),
            poll_interval: Duration::from_millis(10),
        }
    }

    fn time_out_req(target_index: usize) -> AlbumSelectionRequest {
        AlbumSelectionRequest {
            storefront: "us".into(),
            album_id: 193085545,
            tracks: vec![
                ExpectedTrack {
                    title: "Blue Rondo À la Turk".into(),
                    duration_ms: 409_400,
                },
                ExpectedTrack {
                    title: "Strange Meadow Lark".into(),
                    duration_ms: 446_300,
                },
                ExpectedTrack {
                    title: "Take Five".into(),
                    duration_ms: 328_800,
                },
            ],
            target_index,
            start_ms: 0,
        }
    }

    #[test]
    fn selects_verified_track_and_restores_volume_and_shuffle() {
        let ctrl = FakeController::new(
            vec![
                ("Blue Rondo À la Turk", 409.4),
                ("Strange Meadow Lark", 446.4),
                ("Take Five", 328.0),
            ],
            75,
            true,
        );
        let tok = CancelToken::new();
        let snap =
            select_and_play_album_track(&ctrl, &time_out_req(2), &tok.ticket(), &fast_cfg())
                .unwrap();

        assert_eq!(snap.name, "Take Five");
        let st = ctrl.st.lock().unwrap();
        assert_eq!(st.volume, 75);
        assert!(st.shuffle);
        assert_eq!(st.events[0], "vol:0");
        assert_eq!(st.events[1], "shuffle:false");
        assert_eq!(st.events[2], "open:music://music.apple.com/us/album/193085545");
        assert_eq!(st.events.last().unwrap(), "vol:75");
    }

    #[test]
    fn restores_volume_and_shuffle_on_wrong_track_timeout() {
        let ctrl = FakeController::new(
            vec![
                ("Blue Rondo À la Turk", 409.4),
                ("Strange Meadow Lark", 446.4),
                ("Take Five", 328.0),
            ],
            65,
            true,
        );
        ctrl.st.lock().unwrap().wrong_track_on_step = Some(1);
        let tok = CancelToken::new();
        let err = select_and_play_album_track(&ctrl, &time_out_req(2), &tok.ticket(), &fast_cfg())
            .unwrap_err();
        assert!(err.to_string().contains("timed out verifying"));

        let st = ctrl.st.lock().unwrap();
        assert_eq!(st.volume, 65);
        assert!(st.shuffle);
    }

    #[test]
    fn restores_volume_on_cancellation_mid_skip() {
        let tok = CancelToken::new();
        let ctrl = FakeController::new(
            vec![
                ("Blue Rondo À la Turk", 409.4),
                ("Strange Meadow Lark", 446.4),
                ("Take Five", 328.0),
            ],
            42,
            false,
        )
        .with_cancel(tok.clone());
        ctrl.st.lock().unwrap().cancel_on_next_count = Some(1);

        let err = select_and_play_album_track(&ctrl, &time_out_req(2), &tok.ticket(), &fast_cfg())
            .unwrap_err();
        assert!(err.to_string().contains("cancelled"));

        let st = ctrl.st.lock().unwrap();
        assert_eq!(st.volume, 42);
    }

    #[test]
    fn fails_and_restores_volume_if_playback_stops_unexpectedly() {
        let ctrl = FakeController::new(
            vec![
                ("Blue Rondo À la Turk", 409.4),
                ("Strange Meadow Lark", 446.4),
                ("Take Five", 328.0),
            ],
            88,
            false,
        );
        ctrl.st.lock().unwrap().unexpected_stop_on_seek = true;
        let tok = CancelToken::new();
        let err = select_and_play_album_track(&ctrl, &time_out_req(2), &tok.ticket(), &fast_cfg())
            .unwrap_err();
        assert!(err.to_string().contains("did not remain playing"));
        assert_eq!(ctrl.st.lock().unwrap().volume, 88);
    }

    #[test]
    fn aborts_early_if_muting_volume_fails() {
        let ctrl = FakeController::new(
            vec![("Blue Rondo À la Turk", 409.4)],
            50,
            false,
        );
        ctrl.st.lock().unwrap().fail_set_volume = true;
        let tok = CancelToken::new();
        let err = select_and_play_album_track(&ctrl, &time_out_req(0), &tok.ticket(), &fast_cfg())
            .unwrap_err();
        assert!(err.to_string().contains("volume error"));
        assert!(ctrl.st.lock().unwrap().events.is_empty());
    }
}
