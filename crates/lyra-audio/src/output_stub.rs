//! Non-Linux stub for `lyra-audio`'s PipeWire output module.

use crate::{Controls, Decoder, Error, Output, Result};

pub(super) fn play(_decoder: Decoder, _output: Output, _controls: &Controls) -> Result<()> {
    Err(Error::Output(
        "direct PCM output (PipeWire) is only implemented on Linux; on macOS, playback uses MusicKit ApplicationMusicPlayer".into(),
    ))
}
