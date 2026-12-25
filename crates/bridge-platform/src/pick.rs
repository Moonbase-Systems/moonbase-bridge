//! What a platform can capture, and the ids of the screens its own dialog picks (the Linux
//! portal). Plain code, the same on every system.

/// Every id of a screen or window picked in the system's dialog starts with this.
pub const PORTAL_ID_PREFIX: &str = "portal:";

/// What this build of Bridge can capture on this system, as [`crate::capture_support`] says.
/// Features are advertised from it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[expect(clippy::struct_excessive_bools, reason = "independent answers, one per feature")]
pub struct CaptureSupport {
    /// Displays can be captured.
    pub screen: bool,
    /// Windows can be captured.
    pub window: bool,
    /// The system has its own dialog that picks a screen or a window.
    pub pick: bool,
    /// Cameras can be captured.
    pub camera: bool,
    /// Audio devices open: microphones, system audio and outputs.
    pub audio: bool,
}
