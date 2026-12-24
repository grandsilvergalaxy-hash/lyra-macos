//! Non-Linux stub for audio output device discovery.

use crate::Result;
use std::time::Duration;

/// Cached output device discovery (no-op on non-Linux; CoreAudio backend not yet wired).
pub fn output_devices_cached(_max_age: Duration) -> Result<Vec<OutputDevice>> {
    output_devices()
}

/// What a sink plays through, for its icon.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum DeviceKind {
    #[default]
    Speaker,
    Headphones,
    /// HDMI or DisplayPort: a monitor or TV.
    Display,
    Usb,
    Bluetooth,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OutputDevice {
    pub node_name: String,
    pub description: String,
    pub is_default: bool,
    pub kind: DeviceKind,
    pub available: bool,
    pub channels: u8,
    pub surround_rear_51: bool,
}

pub fn output_devices() -> Result<Vec<OutputDevice>> {
    Ok(Vec::new())
}
