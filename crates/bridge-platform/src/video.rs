//! What a video file session plays.
//!
//! The decoder itself runs `ffmpeg` and lives in `bridge-encoder` (ADR-003). The key is here so
//! that video files are shared, kept, and retried by the same [`SourceManager`] as devices.
//!
//! [`SourceManager`]: crate::SourceManager

use bridge_project::Rate;

/// One video file and how it plays. Elements with equal keys share one decoder.
#[expect(clippy::struct_excessive_bools, reason = "independent play settings of one file")]
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct VideoKey {
    /// Lowercase hex SHA-256 of the file, its name in the asset cache.
    pub sha256: String,
    /// Where playing starts in the file, in milliseconds.
    pub start_ms: u64,
    /// Where it ends, `None` for the end of the file.
    pub end_ms: Option<u64>,
    /// Start again at the end.
    pub looping: bool,
    /// Playback speed in thousandths: 1000 is normal.
    pub rate_milli: u32,
    /// Frames per second the decoder delivers, the rate of Program Output.
    pub fps: Rate,
    /// Start again when the file comes back on screen.
    pub restart_on_activate: bool,
    /// Play at once. Otherwise the first frame stays.
    pub autoplay: bool,
    /// A mixer channel lists the source: the decoder also decodes the sound track and hands it to
    /// the mix. Turning sound on or off starts the decoder again; volume and mute never do.
    pub sound: bool,
    /// The copy the scene preview plays: its own decoder, always without sound. It is another film
    /// for the manager and saves no place, so it changes nothing about the film of Program.
    pub preview: bool,
}

impl VideoKey {
    /// The film this key plays: the same key without `sound`. Turning the sound on or off starts
    /// another session of the same film, which keeps the hold, the end and the place.
    #[must_use]
    pub fn film(&self) -> Self {
        Self {
            sound: false,
            ..self.clone()
        }
    }

    /// The key of the scene preview's own copy of this film, which never has sound.
    #[must_use]
    pub fn for_preview(&self) -> Self {
        Self {
            preview: true,
            sound: false,
            ..self.clone()
        }
    }

    /// The key Program plays where the scene preview plays this one.
    #[must_use]
    pub fn program(&self) -> Self {
        Self {
            preview: false,
            ..self.clone()
        }
    }
}
