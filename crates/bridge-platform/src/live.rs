//! A live source as the renderer sees it: the newest frame, a status, and the path.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use bridge_contract::capture_path_reason;
use tokio::sync::watch;

use crate::film::FilmShared;
use crate::frame::VideoFrame;
use crate::preview::{PreviewDemand, PreviewLease, PreviewPicture, PreviewShared};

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

/// Where a capture session takes its frames.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PathChoice {
    /// Keep frames on the GPU.
    Gpu,
    /// Copy through memory, for this reason.
    Cpu(CpuReason),
}

/// Picks the path for a display (D2). `renderer` is the LUID of the card the renderer draws on,
/// `None` when it cannot share textures (not Direct3D 12, or the build or a flag says so), and
/// `no_share` is the reason then. `display` is the LUID of the card the display is wired to.
pub const fn choose_path(renderer: Option<(u32, i32)>, no_share: CpuReason, display: (u32, i32)) -> PathChoice {
    match renderer {
        None => PathChoice::Cpu(no_share),
        Some((low, high)) if low == display.0 && high == display.1 => PathChoice::Gpu,
        Some(_) => PathChoice::Cpu(CpuReason::OtherAdapter),
    }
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
    gpu_failed: Arc<AtomicBool>,
    preview: Arc<PreviewShared>,
    pictures: watch::Receiver<Option<Arc<PreviewPicture>>>,
}

impl LiveSource {
    /// Tells the session the renderer could not use its GPU frames. The session switches to the
    /// memory path with the reason `share_failed`.
    pub fn report_gpu_failure(&self) {
        self.gpu_failed.store(true, Ordering::Relaxed);
    }

    /// Asks the session for downscaled pictures until the lease is dropped.
    pub fn lease_preview(&self, width: u32, fps: u32) -> PreviewLease {
        self.preview.lease(width, fps)
    }

    /// The newest downscaled picture. A later one has already replaced any older picture.
    pub fn latest_preview(&self) -> Option<Arc<PreviewPicture>> {
        self.pictures.borrow().clone()
    }

    /// Readbacks the session skipped because the previous one was still on the GPU.
    pub fn skipped_readbacks(&self) -> u64 {
        self.preview.skipped()
    }
}

/// The producer end of a session. A session publishes frames and status here.
#[derive(Debug, Clone)]
pub struct LiveSink {
    frames: watch::Sender<Option<Arc<VideoFrame>>>,
    status: watch::Sender<LiveStatus>,
    path: watch::Sender<CapturePath>,
    gpu_failed: Arc<AtomicBool>,
    /// The session failed because its GPU device was removed or reset (D12).
    device_reset: Arc<AtomicBool>,
    preview: Arc<PreviewShared>,
    film: Arc<FilmShared>,
}

impl LiveSink {
    /// A sink and the source that reads it.
    pub fn new() -> (Self, LiveSource) {
        let (frames, frames_rx) = watch::channel(None);
        let (status, status_rx) = watch::channel(LiveStatus::Starting);
        let (path, path_rx) = watch::channel(CapturePath::Cpu(CpuReason::GpuPathDisabled));
        let (pictures, pictures_rx) = watch::channel(None);
        let gpu_failed = Arc::new(AtomicBool::new(false));
        let preview = PreviewShared::new(pictures);
        (
            Self {
                frames,
                status,
                path,
                gpu_failed: Arc::clone(&gpu_failed),
                device_reset: Arc::new(AtomicBool::new(false)),
                preview: Arc::clone(&preview),
                film: Arc::default(),
            },
            LiveSource {
                frames: frames_rx,
                status: status_rx,
                path: path_rx,
                gpu_failed,
                preview,
                pictures: pictures_rx,
            },
        )
    }

    /// What the operator did to the film of this session, and where the session reports its end.
    /// Only a video file reads it.
    pub fn film(&self) -> &Arc<FilmShared> {
        &self.film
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

    /// The path now.
    pub fn path(&self) -> CapturePath {
        *self.path.borrow()
    }

    /// Sets the path.
    pub fn set_path(&self, path: CapturePath) {
        self.path.send_if_modified(|current| {
            let changed = *current != path;
            *current = path;
            changed
        });
    }

    /// Shows `frame` before the session has a picture of its own, for a session that takes over a
    /// film from another one. The status stays as it is: the frame is not this session's.
    pub fn seed_frame(&self, frame: Arc<VideoFrame>) {
        self.frames.send_replace(Some(frame));
    }

    /// The newest frame, if there is one.
    pub fn frame(&self) -> Option<Arc<VideoFrame>> {
        self.frames.borrow().clone()
    }

    /// Whether a frame is on the source.
    pub fn has_frame(&self) -> bool {
        self.frames.borrow().is_some()
    }

    /// Forgets the last frame, so a source that lost its device draws nothing.
    pub fn clear_frame(&self) {
        self.frames.send_replace(None);
    }

    /// Whether the renderer reported that it cannot use GPU frames.
    pub fn gpu_failed(&self) -> bool {
        self.gpu_failed.load(Ordering::Relaxed)
    }

    /// Forgets that the renderer could not use GPU frames. A rebuilt renderer may manage (D12).
    pub fn clear_gpu_failure(&self) {
        self.gpu_failed.store(false, Ordering::Relaxed);
    }

    /// The session's GPU device was removed or reset. The manager reopens it at once, then with
    /// the recovery delays (D12), instead of the plain retry delay.
    pub fn mark_device_reset(&self) {
        self.device_reset.store(true, Ordering::Release);
    }

    /// Whether [`mark_device_reset`](Self::mark_device_reset) was called since the last take.
    pub fn take_device_reset(&self) -> bool {
        self.device_reset.swap(false, Ordering::AcqRel)
    }

    /// The status now.
    pub fn status(&self) -> LiveStatus {
        self.status.borrow().clone()
    }

    /// What preview clients want now. `None` when none is watching, so the session skips the resize.
    pub fn preview_demand(&self) -> Option<PreviewDemand> {
        self.preview.demand()
    }

    /// Publishes the small preview picture. The previous one is dropped.
    pub fn publish_preview(&self, picture: PreviewPicture) {
        self.preview.publish(picture);
    }

    /// A preview readback was skipped so capture would not wait.
    pub fn note_skipped_readback(&self) {
        self.preview.note_skipped();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CARD_A: (u32, i32) = (0x1234, 0);
    const CARD_B: (u32, i32) = (0x5678, 0);

    #[test]
    fn the_same_card_with_sharing_keeps_frames_on_the_gpu() {
        assert_eq!(choose_path(Some(CARD_A), CpuReason::NotDx12, CARD_A), PathChoice::Gpu);
    }

    #[test]
    fn a_display_on_another_card_goes_through_memory() {
        assert_eq!(
            choose_path(Some(CARD_A), CpuReason::NotDx12, CARD_B),
            PathChoice::Cpu(CpuReason::OtherAdapter)
        );
        // The high part of the LUID counts too.
        assert_eq!(
            choose_path(Some((0x1234, 1)), CpuReason::NotDx12, CARD_A),
            PathChoice::Cpu(CpuReason::OtherAdapter)
        );
    }

    #[test]
    fn a_renderer_that_cannot_share_says_why() {
        // Vulkan, or a software adapter.
        assert_eq!(
            choose_path(None, CpuReason::NotDx12, CARD_A),
            PathChoice::Cpu(CpuReason::NotDx12)
        );
        // `--capture-path cpu`.
        assert_eq!(
            choose_path(None, CpuReason::GpuPathDisabled, CARD_A),
            PathChoice::Cpu(CpuReason::GpuPathDisabled)
        );
    }

    #[test]
    fn reasons_have_the_contract_strings() {
        assert_eq!(CpuReason::OtherAdapter.as_str(), "other_adapter");
        assert_eq!(CpuReason::NotDx12.as_str(), "not_dx12");
        assert_eq!(CpuReason::ShareFailed.as_str(), "share_failed");
        assert_eq!(CpuReason::GpuPathDisabled.as_str(), "gpu_path_disabled");
        assert_eq!(CpuReason::DeviceMemory.as_str(), "device_memory");
    }
}
