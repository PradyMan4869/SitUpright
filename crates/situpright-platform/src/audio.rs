//! On-demand audio cue playback.
//!
//! Each cue opens a fresh output stream, plays the embedded Ogg Vorbis bytes,
//! blocks until completion (or returns immediately on error), and drops the
//! stream right away so Bluetooth headsets and ALSA/WASAPI devices are never
//! held open while idle.

use thiserror::Error;

/// Logical audio cues bundled with SitUpright.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AudioCue {
    SitStraight,
    StandUp,
    RoomDark,
}

impl AudioCue {
    /// Human-readable file stem under `assets/audio/`.
    pub fn file_name(self) -> &'static str {
        match self {
            AudioCue::SitStraight => "sit_straight.ogg",
            AudioCue::StandUp => "stand_up.ogg",
            AudioCue::RoomDark => "room_dark.ogg",
        }
    }

    /// Return the embedded Ogg Vorbis cue bytes bundled from `assets/audio/`.
    pub fn embedded_bytes(self) -> &'static [u8] {
        match self {
            AudioCue::SitStraight => include_bytes!("../../../assets/audio/sit_straight.ogg"),
            AudioCue::StandUp => include_bytes!("../../../assets/audio/stand_up.ogg"),
            AudioCue::RoomDark => include_bytes!("../../../assets/audio/room_dark.ogg"),
        }
    }
}

/// Errors produced by on-demand audio playback.
#[derive(Debug, Error)]
pub enum AudioError {
    #[error("no audio output device available: {0}")]
    NoDevice(String),
    #[error("audio asset is empty for cue {0}")]
    EmptyAsset(&'static str),
    #[error("failed to decode Ogg Vorbis cue: {0}")]
    Decode(String),
    #[error("audio playback backend error: {0}")]
    Playback(String),
    #[error("audio-rodio feature is disabled at compile time")]
    BackendDisabled,
}

/// Play a bundled [`AudioCue`] on demand and immediately drop the audio device.
///
/// Gracefully returns `Err` without panicking when no audio device exists or
/// when the cue asset is absent.
pub fn play_cue(cue: AudioCue) -> Result<(), AudioError> {
    let bytes = cue.embedded_bytes();
    if bytes.is_empty() {
        return Err(AudioError::EmptyAsset(cue.file_name()));
    }
    play_ogg_bytes(bytes)
}

/// Play raw Ogg Vorbis bytes on a freshly opened output stream, dropping the
/// stream immediately once playback finishes.
pub fn play_ogg_bytes(bytes: &'static [u8]) -> Result<(), AudioError> {
    play_ogg_slice(bytes)
}

/// Play a borrowed slice of Ogg Vorbis bytes on a freshly opened output stream.
///
/// The output stream is scoped to this call so Bluetooth/ALSA/WASAPI devices
/// are released immediately after the cue completes.
pub fn play_ogg_slice(bytes: &[u8]) -> Result<(), AudioError> {
    if bytes.is_empty() {
        return Err(AudioError::EmptyAsset("<slice>"));
    }

    #[cfg(feature = "audio-rodio")]
    {
        play_with_rodio(bytes)
    }

    #[cfg(not(feature = "audio-rodio"))]
    {
        let _ = bytes;
        Err(AudioError::BackendDisabled)
    }
}

/// Play an [`AudioCue`] on a short-lived background thread so callers on the
/// state-machine/UI thread never block. Errors are logged via `tracing`.
pub fn play_cue_async(cue: AudioCue) {
    let _ = std::thread::Builder::new()
        .name("situpright-audio".into())
        .spawn(move || {
            if let Err(err) = play_cue(cue) {
                tracing::debug!(cue = cue.file_name(), error = %err, "audio cue skipped");
            }
        });
}

#[cfg(feature = "audio-rodio")]
fn play_with_rodio(bytes: &[u8]) -> Result<(), AudioError> {
    use rodio::{Decoder, OutputStream, Sink};

    let (stream, stream_handle) =
        OutputStream::try_default().map_err(|e| AudioError::NoDevice(e.to_string()))?;

    let sink = Sink::try_new(&stream_handle).map_err(|e| AudioError::Playback(e.to_string()))?;

    // Copy into an owned Vec because `Decoder` requires `'static` or owned reader.
    let cursor = std::io::Cursor::new(bytes.to_vec());
    let source = Decoder::new_vorbis(cursor).map_err(|e| AudioError::Decode(e.to_string()))?;

    sink.append(source);
    sink.sleep_until_end();

    // Drop explicitly to release the audio device immediately.
    drop(sink);
    drop(stream_handle);
    drop(stream);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_bytes_return_err_without_panicking() {
        assert!(matches!(
            play_ogg_bytes(&[]),
            Err(AudioError::EmptyAsset(_))
        ));
    }

    #[test]
    fn invalid_ogg_bytes_do_not_panic() {
        let res = play_ogg_bytes(b"not-an-ogg-file");
        assert!(res.is_err());
    }
}
