//! Devices of MoonBase Bridge, per operating system.
//!
//! Everything except device access is platform-neutral. [`order`] and [`DeviceWatcher`] are plain
//! code with tests on every system. The operating system sits behind [`DeviceBackend`]:
//! Windows lists displays (`QueryDisplayConfig`), cameras (Media Foundation), and audio
//! endpoints (`MMDevice`). Other systems get [`NoDevices`] until their backend lands.

mod clock;
mod frame;
mod list;
mod live;
mod manager;
#[cfg(windows)]
mod windows;

use bridge_contract::DevicePlatform;

pub use clock::MediaClock;
pub use frame::{ColorInfo, ColorMatrix, ColorRange, FramePixels, PixelFormat, Plane, VideoFrame};
pub use list::{DeviceBackend, DeviceError, DeviceWatcher, NoDevices, POLL_INTERVAL, order};
pub use live::{CapturePath, CpuReason, LiveError, LiveSink, LiveSource, LiveStatus};
pub use manager::{LINGER, RETRY, Session, SessionFactory, SessionKey, SourceManager, Subscription};

/// The backend of this operating system.
pub fn system_backend() -> Box<dyn DeviceBackend> {
    #[cfg(windows)]
    {
        Box::new(windows::WindowsDevices::default())
    }
    #[cfg(not(windows))]
    {
        Box::new(NoDevices)
    }
}

/// What `capabilities.devicePlatform` says about this build.
pub const fn device_platform() -> DevicePlatform {
    if cfg!(windows) {
        DevicePlatform::MediaFoundation
    } else {
        DevicePlatform::None
    }
}

/// Opens capture sessions on this operating system.
pub fn system_sessions() -> Box<dyn SessionFactory> {
    #[cfg(windows)]
    {
        Box::new(windows::WindowsSessions)
    }
    #[cfg(not(windows))]
    {
        Box::new(NoSessions)
    }
}

/// A system without capture: every session fails as unsupported.
#[cfg(not(windows))]
#[derive(Debug, Default, Clone, Copy)]
struct NoSessions;

#[cfg(not(windows))]
impl SessionFactory for NoSessions {
    fn open(&self, _: &SessionKey, _: LiveSink) -> Result<Box<dyn Session>, LiveError> {
        Err(LiveError {
            code: bridge_contract::source_error_code::UNSUPPORTED,
            message: "this system cannot capture screens yet".to_owned(),
        })
    }
}
