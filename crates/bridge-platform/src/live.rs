//! A live source as the renderer sees it: the newest frame, a status, and the path.

use std::sync::Arc;

use bridge_contract::capture_path_reason;
use tokio::sync::watch;

use crate::frame::VideoFrame;

/// Why a frame goes through memory instead of staying on the GPU.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CpuReason {
    /// The display is connected to another card than the one that renders.
    OtherAdapter,
    /// The renderer does not run on Direct3D 12.
    NotDx12,
    /// Sharing the texture with the renderer failed on this driver.
    ShareFailed,
    /// This build or a diagnostic flag does not use the GPU path.
    GpuPathDisabled,
    /// The device delivers through memory anyway, as USB cameras do.
    DeviceMemory,
}

impl CpuReason {
    /// The string `runtime.stats.sources[].reason` carries.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::OtherAdapter => capture_path_reason::OTHER_ADAPTER,
            Self::NotDx12 => capture_path_reason::NOT_DX12,
            Self::ShareFailed => capture_path_reason::SHARE_FAILED,
            Self::GpuPathDisabled => capture_path_reason::GPU_PATH_DISABLED,
            Self::DeviceMemory => capture_path_reason::DEVICE_MEMORY,
        }
    }
}

/// How the frames of a source reach the renderer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CapturePath {
    /// A texture shared with the renderer.
    Gpu,
    /// Copied through memory.
    Cpu(CpuReason),
}

/// Why a source does not deliver.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveError {
    /// A `source.error` code, see `bridge_contract::source_error_code`.
    pub code: &'static str,
    /// For the operator and the log.
    pub message: String,
}

/// What a session is doing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LiveStatus {
    /// Opening. No frame yet.
    Starting,
    /// Delivering.
    Live,
    /// Not delivering. The manager tries again.
    Failed(LiveError),
}

/// The consumer end of a session. Clones see the same frames.
#[derive(Debug, Clone)]
pub struct LiveSource {
    /// Newest frame. `None` until the first one.
    pub frames: watch::Receiver<Option<Arc<VideoFrame>>>,
    /// Session status.
    pub status: watch::Receiver<LiveStatus>,
    /// Path of the frames.
    pub path: watch::Receiver<CapturePath>,
}

/// The producer end of a session. A session publishes frames and status here.
#[derive(Debug, Clone)]
pub struct LiveSink {
    frames: watch::Sender<Option<Arc<VideoFrame>>>,
    status: watch::Sender<LiveStatus>,
    path: watch::Sender<CapturePath>,
}

impl LiveSink {
    /// A sink and the source that reads it.
    pub fn new() -> (Self, LiveSource) {
        let (frames, frames_rx) = watch::channel(None);
        let (status, status_rx) = watch::channel(LiveStatus::Starting);
        let (path, path_rx) = watch::channel(CapturePath::Cpu(CpuReason::GpuPathDisabled));
        (
            Self { frames, status, path },
            LiveSource {
                frames: frames_rx,
                status: status_rx,
                path: path_rx,
            },
        )
    }

    /// Publishes the newest frame and marks the source live.
    pub fn publish(&self, frame: VideoFrame) {
        self.frames.send_replace(Some(Arc::new(frame)));
        self.status.send_if_modified(|status| {
            let changed = *status != LiveStatus::Live;
            *status = LiveStatus::Live;
            changed
        });
    }

    /// Sets the status.
    pub fn set_status(&self, status: LiveStatus) {
        self.status.send_if_modified(|current| {
            let changed = *current != status;
            *current = status;
            changed
        });
    }

    /// Sets the path.
    pub fn set_path(&self, path: CapturePath) {
        self.path.send_if_modified(|current| {
            let changed = *current != path;
            *current = path;
            changed
        });
    }

    /// Forgets the last frame, so a source that lost its device draws nothing.
    pub fn clear_frame(&self) {
        self.frames.send_replace(None);
    }

    /// The status now.
    pub fn status(&self) -> LiveStatus {
        self.status.borrow().clone()
    }
}
