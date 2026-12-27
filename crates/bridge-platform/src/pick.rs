//! What a platform can capture, the ids of the screens its own dialog picks (the Linux portal),
//! and the port that shows that dialog. Plain code, the same on every system.

use crate::live::LiveError;

/// Every id of a screen or window picked in the system's dialog starts with this.
pub const PORTAL_ID_PREFIX: &str = "portal:";

/// What the system's dialog offers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PickTarget {
    /// A whole screen.
    Display,
    /// One window.
    Window,
}

/// What the operator picked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PickedScreen {
    /// `portal:` and 32 hex digits. The same after a restart of Bridge.
    pub id: String,
    /// What the id stands for.
    pub target: PickTarget,
    /// Width, when the system says it.
    pub width: Option<u32>,
    /// Height, when the system says it.
    pub height: Option<u32>,
}

/// Why nothing was picked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PickError {
    /// The operator closed the dialog.
    Cancelled,
    /// Another pick is waiting for its answer.
    Busy,
    /// The system could not do it.
    Failed(LiveError),
}

/// Shows the system's dialog that picks a screen or a window.
pub trait ScreenPicker: Send + Sync {
    /// Blocks until the operator answers, so it must not run on a thread others wait for.
    fn pick(&self, target: PickTarget) -> Result<PickedScreen, PickError>;
}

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
