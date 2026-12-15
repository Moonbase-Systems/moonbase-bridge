//! The port of the overlay sounds: what the session asks of the mixer.
//!
//! The trait lives here because `bridge-audio`, which implements it, depends on this crate.

/// What `overlay.voice.start` asks for, after the session checked it against the document.
#[derive(Debug, Clone, PartialEq)]
pub struct VoiceRequest {
    /// Studio's id for the voice.
    pub instance_id: String,
    /// The digest of the asset's file, `None` when the document has none.
    pub sha256: Option<String>,
    /// Gain in dB. The mixer limits it to -24 to 12.
    pub volume_db: f64,
    /// The voice plays silently.
    pub muted: bool,
    /// Play again from `start_time_sec` when the end is reached.
    pub looping: bool,
    /// Playback speed. The mixer limits it to 0.25 to 4.
    pub playback_rate: f64,
    /// Where in the file the voice starts, in seconds.
    pub start_time_sec: f64,
    /// Where it ends, in seconds. `None` plays to the end of the file.
    pub end_time_sec: Option<f64>,
}

/// Plays overlay sounds. A voice that ends reports itself through the implementation, as
/// `overlay.voice.ended`.
///
/// None of the methods blocks on a decode or a device.
pub trait OverlayVoices: Send + Sync {
    /// Starts a voice. A voice with the same instance id ends as `stopped` first.
    fn start(&self, voice: VoiceRequest);

    /// Stops a voice. An unknown id changes nothing.
    fn stop(&self, instance_id: &str);

    /// Changes the gain of a voice. An unknown id changes nothing.
    fn gain(&self, instance_id: &str, volume_db: f64, muted: bool);
}
