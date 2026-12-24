//! Abstraction over macOS `Music.app` control (LaunchServices + AppleScript).
//!
//! Uses `/usr/bin/open -g -a Music <url>` instead of AppleScript `open location`
//! (the latter adds a bogus `"Internet audio stream"` item to the user's library).
//! Volume commands target `Music.app`'s app-specific `sound volume` ONLY and
//! never touch macOS system volume.

use lyra_core::{Error, Result};

/// Snapshot of `Music.app`'s current player state and track metadata.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MusicSnapshot {
    /// Raw state string (`"playing"`, `"paused"`, `"stopped"`, or other).
    pub state: String,
    pub position_secs: f64,
    pub duration_secs: f64,
    pub name: String,
    pub artist: String,
    pub album: String,
}

impl MusicSnapshot {
    pub fn is_playing(&self) -> bool {
        self.state == "playing"
    }

    pub fn is_paused(&self) -> bool {
        self.state == "paused"
    }

    pub fn is_stopped(&self) -> bool {
        self.state == "stopped"
    }

    pub fn has_track(&self) -> bool {
        !self.name.trim().is_empty()
    }
}

/// Validates that `url` is a safe `music://music.apple.com/...` catalog URL.
pub fn validate_music_url(url: &str) -> Result<()> {
    if !url.starts_with("music://music.apple.com/") {
        return Err(Error::Other(format!(
            "refusing non-Apple-Music URL scheme: {url}"
        )));
    }
    if url.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err(Error::Other("refusing Music URL containing control/whitespace characters".into()));
    }
    Ok(())
}

/// Control interface for `Music.app`, abstracted so selector/recovery logic is
/// unit-testable without touching the real app.
pub trait MusicController: Send + Sync {
    /// Opens a validated `music://music.apple.com/...` URL in the background (`-g`).
    fn open_url_background(&self, url: &str) -> Result<()>;
    /// Reads `Music.app`'s app-specific `sound volume` (`0..=100`).
    fn get_volume(&self) -> Result<u8>;
    /// Sets `Music.app`'s app-specific `sound volume` (`0..=100`). Never system volume.
    fn set_volume(&self, volume: u8) -> Result<()>;
    /// Reads `Music.app`'s `shuffle enabled` setting.
    fn get_shuffle(&self) -> Result<bool>;
    /// Sets `Music.app`'s `shuffle enabled` setting.
    fn set_shuffle(&self, enabled: bool) -> Result<()>;
    fn play(&self) -> Result<()>;
    fn pause(&self) -> Result<()>;
    fn resume(&self) -> Result<()>;
    fn stop(&self) -> Result<()>;
    fn next_track(&self) -> Result<()>;
    fn prev_track(&self) -> Result<()>;
    fn seek(&self, position_secs: f64) -> Result<()>;
    fn snapshot(&self) -> Result<MusicSnapshot>;
}

/// Real macOS `Music.app` controller backed by `/usr/bin/open` and `/usr/bin/osascript`.
#[cfg(target_os = "macos")]
#[derive(Clone, Default)]
pub struct OsascriptController;

#[cfg(target_os = "macos")]
impl OsascriptController {
    pub fn new() -> Self {
        Self
    }

    fn run_script(script: &str) -> Result<String> {
        let output = std::process::Command::new("/usr/bin/osascript")
            .args(["-e", script])
            .output()
            .map_err(|e| Error::Other(format!("failed to invoke osascript: {e}")))?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
            return Err(Error::Other(if stderr.is_empty() {
                format!("osascript failed ({})", output.status)
            } else {
                format!("Music.app AppleScript error: {stderr}")
            }));
        }
        Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
    }
}

#[cfg(target_os = "macos")]
impl MusicController for OsascriptController {
    fn open_url_background(&self, url: &str) -> Result<()> {
        validate_music_url(url)?;
        let output = std::process::Command::new("/usr/bin/open")
            .args(["-g", "-a", "Music", url])
            .output()
            .map_err(|e| Error::Other(format!("failed to launch Music.app URL: {e}")))?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
            return Err(Error::Other(format!(
                "open -g -a Music failed: {stderr}"
            )));
        }
        Ok(())
    }

    fn get_volume(&self) -> Result<u8> {
        let out = Self::run_script(r#"tell application "Music" to return sound volume"#)?;
        let v: i32 = out
            .parse()
            .map_err(|_| Error::Other(format!("unexpected Music.app volume value: '{out}'")))?;
        Ok(v.clamp(0, 100) as u8)
    }

    fn set_volume(&self, volume: u8) -> Result<()> {
        let v = volume.min(100);
        Self::run_script(&format!(
            r#"tell application "Music" to set sound volume to {v}"#
        ))?;
        Ok(())
    }

    fn get_shuffle(&self) -> Result<bool> {
        let out = Self::run_script(r#"tell application "Music" to return shuffle enabled"#)?;
        match out.as_str() {
            "true" => Ok(true),
            "false" => Ok(false),
            other => Err(Error::Other(format!(
                "unexpected Music.app shuffle value: '{other}'"
            ))),
        }
    }

    fn set_shuffle(&self, enabled: bool) -> Result<()> {
        let b = if enabled { "true" } else { "false" };
        Self::run_script(&format!(
            r#"tell application "Music" to set shuffle enabled to {b}"#
        ))?;
        Ok(())
    }

    fn play(&self) -> Result<()> {
        Self::run_script(r#"tell application "Music" to play"#)?;
        Ok(())
    }

    fn pause(&self) -> Result<()> {
        Self::run_script(r#"tell application "Music" to pause"#)?;
        Ok(())
    }

    fn resume(&self) -> Result<()> {
        Self::run_script(r#"tell application "Music" to resume"#)?;
        Ok(())
    }

    fn stop(&self) -> Result<()> {
        Self::run_script(r#"tell application "Music" to stop"#)?;
        Ok(())
    }

    fn next_track(&self) -> Result<()> {
        Self::run_script(r#"tell application "Music" to next track"#)?;
        Ok(())
    }

    fn prev_track(&self) -> Result<()> {
        Self::run_script(r#"tell application "Music" to previous track"#)?;
        Ok(())
    }

    fn seek(&self, position_secs: f64) -> Result<()> {
        let pos = if position_secs.is_finite() {
            position_secs.max(0.0)
        } else {
            0.0
        };
        Self::run_script(&format!(
            r#"tell application "Music" to set player position to {pos:.3}"#
        ))?;
        Ok(())
    }

    fn snapshot(&self) -> Result<MusicSnapshot> {
        // Record-separator delimited so commas/pipes in track titles never corrupt fields.
        let script = r#"
tell application "Music"
    set pstate to player state as string
    set ppos to 0
    set tname to ""
    set tart to ""
    set talb to ""
    set tdur to -1
    try
        set ppos to player position
    end try
    try
        set t to current track
        set tname to name of t
        set tart to artist of t
        set talb to album of t
        set tdur to duration of t
    end try
    set sep to (ASCII character 31)
    return pstate & sep & (ppos as string) & sep & (tdur as string) & sep & tname & sep & tart & sep & talb
end tell
"#;
        let out = Self::run_script(script)?;
        Ok(parse_snapshot(&out))
    }
}

/// Parses the ASCII-31 (`\x1f`) delimited output from the AppleScript snapshot query.
pub fn parse_snapshot(raw: &str) -> MusicSnapshot {
    let mut parts = raw.split('\x1f');
    let state = parts.next().unwrap_or("stopped").trim().to_ascii_lowercase();
    let position_secs = parts
        .next()
        .and_then(|s| s.trim().replace(',', ".").parse::<f64>().ok())
        .filter(|v| v.is_finite() && *v >= 0.0)
        .unwrap_or(0.0);
    let duration_secs = parts
        .next()
        .and_then(|s| s.trim().replace(',', ".").parse::<f64>().ok())
        .filter(|v| v.is_finite())
        .unwrap_or(-1.0);
    let name = parts.next().unwrap_or("").to_string();
    let artist = parts.next().unwrap_or("").to_string();
    let album = parts.next().unwrap_or("").to_string();
    MusicSnapshot {
        state,
        position_secs,
        duration_secs,
        name,
        artist,
        album,
    }
}

/// Stub controller for non-macOS builds (keeps workspace & tests portable).
#[cfg(not(target_os = "macos"))]
#[derive(Clone, Default)]
pub struct OsascriptController;

#[cfg(not(target_os = "macos"))]
impl OsascriptController {
    pub fn new() -> Self {
        Self
    }
}

#[cfg(not(target_os = "macos"))]
impl MusicController for OsascriptController {
    fn open_url_background(&self, _url: &str) -> Result<()> {
        Err(Error::Other("Music.app control is only available on macOS".into()))
    }
    fn get_volume(&self) -> Result<u8> {
        Err(Error::Other("Music.app control is only available on macOS".into()))
    }
    fn set_volume(&self, _volume: u8) -> Result<()> {
        Err(Error::Other("Music.app control is only available on macOS".into()))
    }
    fn get_shuffle(&self) -> Result<bool> {
        Err(Error::Other("Music.app control is only available on macOS".into()))
    }
    fn set_shuffle(&self, _enabled: bool) -> Result<()> {
        Err(Error::Other("Music.app control is only available on macOS".into()))
    }
    fn play(&self) -> Result<()> {
        Err(Error::Other("Music.app control is only available on macOS".into()))
    }
    fn pause(&self) -> Result<()> {
        Err(Error::Other("Music.app control is only available on macOS".into()))
    }
    fn resume(&self) -> Result<()> {
        Err(Error::Other("Music.app control is only available on macOS".into()))
    }
    fn stop(&self) -> Result<()> {
        Err(Error::Other("Music.app control is only available on macOS".into()))
    }
    fn next_track(&self) -> Result<()> {
        Err(Error::Other("Music.app control is only available on macOS".into()))
    }
    fn prev_track(&self) -> Result<()> {
        Err(Error::Other("Music.app control is only available on macOS".into()))
    }
    fn seek(&self, _position_secs: f64) -> Result<()> {
        Err(Error::Other("Music.app control is only available on macOS".into()))
    }
    fn snapshot(&self) -> Result<MusicSnapshot> {
        Err(Error::Other("Music.app control is only available on macOS".into()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_music_urls_strictly() {
        assert!(validate_music_url("music://music.apple.com/us/album/193085545").is_ok());
        assert!(validate_music_url("https://music.apple.com/us/album/193085545").is_err());
        assert!(validate_music_url("music://music.apple.com/us/album/193\nfoo").is_err());
        assert!(validate_music_url("file:///etc/passwd").is_err());
    }

    #[test]
    fn parses_ascii31_delimited_snapshot() {
        let raw = "playing\x1f12.5\x1f328.0\x1fTake Five\x1fThe Dave Brubeck Quartet\x1fTime Out";
        let snap = parse_snapshot(raw);
        assert!(snap.is_playing());
        assert_eq!(snap.position_secs, 12.5);
        assert_eq!(snap.duration_secs, 328.0);
        assert_eq!(snap.name, "Take Five");
        assert_eq!(snap.artist, "The Dave Brubeck Quartet");
        assert_eq!(snap.album, "Time Out");
    }

    #[test]
    fn handles_decimal_comma_locale_in_snapshot() {
        let raw = "playing\x1f9,25\x1f328,5\x1fTake Five\x1fDave Brubeck\x1fTime Out";
        let snap = parse_snapshot(raw);
        assert!((snap.position_secs - 9.25).abs() < 0.001);
        assert!((snap.duration_secs - 328.5).abs() < 0.001);
    }
}
