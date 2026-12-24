//! Abstraction over macOS `Music.app` control (LaunchServices + AppleScript).
//!
//! Uses `/usr/bin/open -g -a Music <url>` instead of AppleScript `open location`
//! (the latter adds a bogus `"Internet audio stream"` item to the user's library).
//! Volume commands target `Music.app`'s app-specific `sound volume` ONLY and
//! never touch macOS system volume.

use lyra_core::{Error, ExternalEqState, Result};

/// Preset name allowed for safe custom band/preamp writes in `Music.app` so built-in presets
/// are never silently overwritten.
pub const MANUAL_EQ_PRESET: &str = "Manual";

/// Escapes a string literal for safe embedding inside AppleScript double quotes.
pub fn escape_applescript_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            _ => out.push(ch),
        }
    }
    out
}

/// Rejects empty or control-character preset names before sending to `osascript`.
pub fn validate_preset_name(name: &str) -> Result<()> {
    if name.trim().is_empty() {
        return Err(Error::Other("EQ preset name must not be empty".into()));
    }
    if name.chars().any(char::is_control) {
        return Err(Error::Other(
            "EQ preset name contains invalid control characters".into(),
        ));
    }
    Ok(())
}

/// Clamps an EQ gain value in dB to `Music.app`'s documented `-12.0..=12.0` range.
pub fn clamp_eq_db(db: f32) -> f32 {
    if !db.is_finite() {
        return 0.0;
    }
    (db.clamp(-12.0, 12.0) * 2.0).round() / 2.0
}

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
    /// Reads `Music.app`'s native EQ state without launching `Music.app`.
    fn eq_state(&self) -> Result<ExternalEqState> {
        Err(Error::Other("Music.app equalizer control unavailable".into()))
    }
    fn set_eq_enabled(&self, _enabled: bool) -> Result<()> {
        Err(Error::Other("Music.app equalizer control unavailable".into()))
    }
    fn set_eq_preset(&self, _name: &str) -> Result<()> {
        Err(Error::Other("Music.app equalizer control unavailable".into()))
    }
    fn set_eq_preamp(&self, _preset: &str, _db: f32) -> Result<()> {
        Err(Error::Other("Music.app equalizer band editing unavailable".into()))
    }
    fn set_eq_band(&self, _preset: &str, _band: usize, _db: f32) -> Result<()> {
        Err(Error::Other("Music.app equalizer band editing unavailable".into()))
    }
}

/// Translates common macOS AppleScript / Apple Events errors into clear user-facing messages.
pub fn format_osascript_error(stderr: &str) -> String {
    let trimmed = stderr.trim();
    let lower = trimmed.to_ascii_lowercase();
    if lower.contains("-1743") || lower.contains("not authorized to send apple events") {
        return "macOS Automation permission denied for Music.app. Grant access in System Settings → Privacy & Security → Automation → Lyra.".into();
    }
    if lower.contains("-600") || lower.contains("music.app is not running") || lower.contains("application isn’t running") || lower.contains("application isn't running") {
        return "Music.app is not running. Open Music.app and try again.".into();
    }
    if lower.contains("-1728") {
        return format!("Music.app could not find the requested item or preset ({trimmed}).");
    }
    if trimmed.is_empty() {
        "Music.app AppleScript command failed.".into()
    } else {
        format!("Music.app AppleScript error: {trimmed}")
    }
}

/// Real macOS `Music.app` controller backed by `/usr/bin/open` and `/usr/bin/osascript`.
#[cfg(target_os = "macos")]
#[derive(Clone, Default)]
pub struct OsascriptController;

#[cfg(target_os = "macos")]
const MUSIC_RUNNING_GUARD: &str = r#"if not (application "Music" is running) then
    error "Music.app is not running" number -600
end if
"#;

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
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(Error::Other(if stderr.trim().is_empty() {
                format!("osascript failed ({})", output.status)
            } else {
                format_osascript_error(&stderr)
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
        let out = Self::run_script(&format!(
            "{MUSIC_RUNNING_GUARD}tell application \"Music\" to return sound volume"
        ))?;
        let v: i32 = out
            .parse()
            .map_err(|_| Error::Other(format!("unexpected Music.app volume value: '{out}'")))?;
        Ok(v.clamp(0, 100) as u8)
    }

    fn set_volume(&self, volume: u8) -> Result<()> {
        let v = volume.min(100);
        Self::run_script(&format!(
            "{MUSIC_RUNNING_GUARD}tell application \"Music\" to set sound volume to {v}"
        ))?;
        Ok(())
    }

    fn get_shuffle(&self) -> Result<bool> {
        let out = Self::run_script(&format!(
            "{MUSIC_RUNNING_GUARD}tell application \"Music\" to return shuffle enabled"
        ))?;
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
            "{MUSIC_RUNNING_GUARD}tell application \"Music\" to set shuffle enabled to {b}"
        ))?;
        Ok(())
    }

    fn play(&self) -> Result<()> {
        Self::run_script(&format!(
            "{MUSIC_RUNNING_GUARD}tell application \"Music\" to play"
        ))?;
        Ok(())
    }

    fn pause(&self) -> Result<()> {
        Self::run_script(&format!(
            "{MUSIC_RUNNING_GUARD}tell application \"Music\" to pause"
        ))?;
        Ok(())
    }

    fn resume(&self) -> Result<()> {
        Self::run_script(&format!(
            "{MUSIC_RUNNING_GUARD}tell application \"Music\" to resume"
        ))?;
        Ok(())
    }

    fn stop(&self) -> Result<()> {
        Self::run_script(&format!(
            "{MUSIC_RUNNING_GUARD}tell application \"Music\" to stop"
        ))?;
        Ok(())
    }

    fn next_track(&self) -> Result<()> {
        Self::run_script(&format!(
            "{MUSIC_RUNNING_GUARD}tell application \"Music\" to next track"
        ))?;
        Ok(())
    }

    fn prev_track(&self) -> Result<()> {
        Self::run_script(&format!(
            "{MUSIC_RUNNING_GUARD}tell application \"Music\" to previous track"
        ))?;
        Ok(())
    }

    fn seek(&self, position_secs: f64) -> Result<()> {
        let pos = if position_secs.is_finite() {
            position_secs.max(0.0)
        } else {
            0.0
        };
        Self::run_script(&format!(
            "{MUSIC_RUNNING_GUARD}tell application \"Music\" to set player position to {pos:.3}"
        ))?;
        Ok(())
    }

    fn snapshot(&self) -> Result<MusicSnapshot> {
        // Record-separator delimited so commas/pipes in track titles never corrupt fields.
        let script = r#"
if not (application "Music" is running) then
    error "Music.app is not running" number -600
end if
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

    fn eq_state(&self) -> Result<ExternalEqState> {
        let script = r#"
if not (application "Music" is running) then
    error "Music.app is not running" number -600
end if
tell application "Music"
    set en to EQ enabled as string
    set p to current EQ preset
    set pname to name of p
    set sep to (ASCII character 31)
    set lsep to (ASCII character 30)
    set pnames to ""
    repeat with itemP in EQ presets
        if pnames is not "" then
            set pnames to pnames & lsep
        end if
        set pnames to pnames & (name of itemP)
    end repeat
    return en & sep & pname & sep & (preamp of p as string) & sep & (band 1 of p as string) & sep & (band 2 of p as string) & sep & (band 3 of p as string) & sep & (band 4 of p as string) & sep & (band 5 of p as string) & sep & (band 6 of p as string) & sep & (band 7 of p as string) & sep & (band 8 of p as string) & sep & (band 9 of p as string) & sep & (band 10 of p as string) & sep & pnames
end tell
"#;
        let out = Self::run_script(script)?;
        parse_eq_state(&out)
    }

    fn set_eq_enabled(&self, enabled: bool) -> Result<()> {
        let b = if enabled { "true" } else { "false" };
        Self::run_script(&format!(
            r#"
if not (application "Music" is running) then
    error "Music.app is not running" number -600
end if
tell application "Music" to set EQ enabled to {b}
"#
        ))?;
        Ok(())
    }

    fn set_eq_preset(&self, name: &str) -> Result<()> {
        validate_preset_name(name)?;
        let escaped = escape_applescript_string(name);
        Self::run_script(&format!(
            r#"
if not (application "Music" is running) then
    error "Music.app is not running" number -600
end if
tell application "Music" to set current EQ preset to EQ preset "{escaped}"
"#
        ))?;
        Ok(())
    }

    fn set_eq_preamp(&self, preset: &str, db: f32) -> Result<()> {
        if preset != MANUAL_EQ_PRESET {
            return Err(Error::Other(
                "Select the Manual preset in Music.app EQ before adjusting preamp.".into(),
            ));
        }
        let val = clamp_eq_db(db);
        Self::run_script(&format!(
            r#"
if not (application "Music" is running) then
    error "Music.app is not running" number -600
end if
tell application "Music" to set preamp of EQ preset "Manual" to {val:.1}
"#
        ))?;
        Ok(())
    }

    fn set_eq_band(&self, preset: &str, band: usize, db: f32) -> Result<()> {
        if preset != MANUAL_EQ_PRESET {
            return Err(Error::Other(
                "Select the Manual preset in Music.app EQ before adjusting bands.".into(),
            ));
        }
        if band >= 10 {
            return Err(Error::Other(format!("invalid EQ band index: {band}")));
        }
        let band_num = band + 1;
        let val = clamp_eq_db(db);
        Self::run_script(&format!(
            r#"
if not (application "Music" is running) then
    error "Music.app is not running" number -600
end if
tell application "Music" to set band {band_num} of EQ preset "Manual" to {val:.1}
"#
        ))?;
        Ok(())
    }
}

/// Parses the ASCII-31 (`\x1f`) / ASCII-30 (`\x1e`) delimited output from the EQ query.
pub fn parse_eq_state(raw: &str) -> Result<ExternalEqState> {
    let parse_db = |s: Option<&str>| -> f32 {
        s.and_then(|v| v.trim().replace(',', ".").parse::<f32>().ok())
            .map(clamp_eq_db)
            .unwrap_or(0.0)
    };
    let mut parts = raw.split('\x1f');
    let enabled_raw = parts
        .next()
        .ok_or_else(|| Error::Other("missing EQ enabled field".into()))?
        .trim();
    let enabled = match enabled_raw {
        "true" => true,
        "false" => false,
        other => {
            return Err(Error::Other(format!(
                "unexpected Music.app EQ enabled value: '{other}'"
            )));
        }
    };
    let current_preset = parts
        .next()
        .ok_or_else(|| Error::Other("missing EQ preset field".into()))?
        .trim()
        .to_string();
    let preamp = parse_db(parts.next());
    let mut bands = [0.0_f32; 10];
    for slot in &mut bands {
        *slot = parse_db(parts.next());
    }
    let presets_raw = parts.next().unwrap_or("");
    let presets: Vec<String> = presets_raw
        .split('\x1e')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect();
    let editable_bands = current_preset == MANUAL_EQ_PRESET;
    Ok(ExternalEqState {
        enabled,
        current_preset,
        presets,
        preamp,
        bands,
        editable_bands,
    })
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

    #[test]
    fn escapes_and_validates_eq_preset_names() {
        assert_eq!(escape_applescript_string(r#"My "Rock" \ Mix"#), r#"My \"Rock\" \\ Mix"#);
        assert!(validate_preset_name("Rock").is_ok());
        assert!(validate_preset_name("   ").is_err());
        assert!(validate_preset_name("Rock\nquit").is_err());
    }

    #[test]
    fn parses_eq_state_including_decimal_commas_and_manual_editability() {
        let raw = "true\x1fManual\x1f1,5\x1f4.0\x1f3,0\x1f0\x1f-2.0\x1f-1,5\x1f0\x1f1.0\x1f2.5\x1f3.5\x1f4.5\x1fManual\x1eFlat\x1eRock";
        let eq = parse_eq_state(raw).unwrap();
        assert!(eq.enabled);
        assert_eq!(eq.current_preset, "Manual");
        assert!(eq.editable_bands);
        assert_eq!(eq.preamp, 1.5);
        assert_eq!(eq.bands, [4.0, 3.0, 0.0, -2.0, -1.5, 0.0, 1.0, 2.5, 3.5, 4.5]);
        assert_eq!(eq.presets, vec!["Manual", "Flat", "Rock"]);

        let builtin = "false\x1fRock\x1f0.0\x1f5.0\x1f4.0\x1f3.0\x1f1.5\x1f-0.5\x1f-1.5\x1f0.5\x1f2.5\x1f3.5\x1f4.5\x1fManual\x1eFlat\x1eRock";
        let eq2 = parse_eq_state(builtin).unwrap();
        assert!(!eq2.enabled);
        assert_eq!(eq2.current_preset, "Rock");
        assert!(!eq2.editable_bands);
    }

    #[test]
    fn formats_osascript_permission_and_closed_app_errors() {
        let perm = format_osascript_error("execution error: Not authorized to send Apple events to Music. (-1743)");
        assert!(perm.contains("Automation permission denied"));
        assert!(perm.contains("System Settings"));

        let closed = format_osascript_error("execution error: Music.app is not running (-600)");
        assert_eq!(closed, "Music.app is not running. Open Music.app and try again.");

        let missing = format_osascript_error("execution error: Can’t get EQ preset \"Nope\". (-1728)");
        assert!(missing.contains("could not find the requested item or preset"));
    }
}
