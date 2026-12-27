//! Devices of Moonbase Bridge, per operating system.
//!
//! Everything except device access is platform-neutral. [`order`] and [`DeviceWatcher`] are plain
//! code with tests on every system. The operating system sits behind [`DeviceBackend`]:
//! Windows lists displays (`QueryDisplayConfig`), cameras (Media Foundation), and audio
//! endpoints (`MMDevice`). Linux has its own module, filled area by area; [`capture_support`]
//! says what is built. Other systems get [`NoDevices`].
//!
//! Audio capture (stage 9) follows the same shape: [`AudioManager`] shares one session per
//! [`AudioKey`], and a session writes an SPSC ring the mixer reads ([`AudioLive`]).

#[cfg_attr(
    not(windows),
    allow(dead_code, reason = "used by the WASAPI session; tested on every system")
)]
mod audio_device;
mod audio_fake;
mod audio_live;
mod audio_manager;
mod audio_output;
mod audio_output_fake;
mod audio_thread;
mod browser;
#[cfg(any(windows, target_os = "linux"))]
mod browser_data;
mod browser_life;
mod browser_runtime;
mod camera;
mod capture_pace;
mod clock;
mod film;
mod folder;
mod frame;
mod hotkeys;
#[cfg(target_os = "linux")]
mod linux;
mod list;
mod live;
mod loopback_state;
mod manager;
mod pick;
mod preview;
mod share;
mod simulated_studio;
mod sync_test;
pub mod tone_check;
mod video;
mod video_key;
mod visual_sound;
mod window;
#[cfg(windows)]
mod windows;

use bridge_contract::DevicePlatform;

pub use audio_fake::{
    FakeAudio, FakeAudioSessions, FakeScript, FakeSignal, TEST_TONE_AMPLITUDE, TEST_TONE_ENDPOINT, TEST_TONE_HZ,
    TestToneSessions, test_tone_key, test_tone_script,
};
pub use audio_live::{
    AudioFormat, AudioKey, AudioLive, AudioReader, AudioSink, AudioWriter, FilmClock, FilmRun, RING_MS,
};
pub use audio_manager::{AudioManager, AudioSession, AudioSessionFactory, AudioSubscription, NoAudioSessions};
pub use audio_output::{AudioOutput, AudioOutputFactory, FeedBuilder, NoAudioOutputs, OutputFeed, OutputTarget};
pub use audio_output_fake::{FAKE_DEFAULT_ENDPOINT, FakeOutputScript, FakeOutputs};
pub use audio_thread::{AudioThreadPriority, pro_audio_thread};
pub use browser::{
    AddressError, BROWSER_CRASHED, BrowserKey, BrowserSettings, MAX_ADDRESS_LEN, MAX_PAGE_SIDE, PAGE_FAILED,
    PageAddress, PageSound, check_address, check_frame_address, page_key, page_size, pages_fit, process_failure,
    scene_page_key,
};
pub use browser_runtime::check_browser_engine;
#[cfg(target_os = "linux")]
pub use browser_runtime::try_browser_engine;
pub use camera::{CameraFormat, CameraMode, CameraRequest, nv12_to_bgra, pick_mode, yuy2_to_bgra};
pub use clock::{MediaClock, Tick, TickHint};
pub use film::{FilmAction, FilmHold, FilmShared, FilmState};
pub use folder::{can_open_folders, open_folder};
pub use frame::{
    ColorInfo, ColorMatrix, ColorRange, FramePixels, GpuShare, NtHandle, PixelFormat, Plane, SLOTS, SharedFrame,
    SlotGuard, VideoFrame, xrgb_to_bgra,
};
pub use hotkeys::{
    Chord, Hotkey, Hotkeys, OnChange, OnPress, Registration, begin_hotkeys_probe, can_register_hotkeys,
    is_bare_function_key, virtual_key,
};
#[cfg(target_os = "linux")]
pub use linux::{EngineFolder, EngineVerdict, HelperProgram};
pub use list::{DeviceBackend, DeviceError, DeviceWatcher, NoDevices, POLL_INTERVAL, order};
pub use live::{CapturePath, CpuReason, LiveError, LiveSink, LiveSource, LiveStatus, PathChoice, choose_path};
pub use loopback_state::LoopbackState;
pub use manager::{LINGER, RECOVERY_DELAYS, RETRY, Session, SessionFactory, SessionKey, SourceManager, Subscription};
pub use pick::{CaptureSupport, PORTAL_ID_PREFIX, PickError, PickTarget, PickedScreen, ScreenPicker};
pub use preview::{PreviewDemand, PreviewLease, PreviewPace, PreviewPath, PreviewPicture, preview_size};
pub use share::{GpuShareSlot, is_device_removed};
pub use simulated_studio::{
    PACK_FILE, PACK_SAMPLE_RATE, PackError, SIMULATED_PREFIX, SimulatedCamera, SimulatedDevices, SimulatedMicrophone,
    SimulatedMicrophones, SimulatedStudio, WavInfo, read_wav_header,
};
pub use sync_test::{
    BEEP_AMPLITUDE, BEEP_HZ, FLASH_NS, FLASH_PERIOD_NS, SYNC_TEST_DEVICE, SyncTestAudio, SyncTestSessions, flash_on,
    next_edge, sync_test_key,
};
pub use video::VideoKey;
pub use video_key::{animation_key, element_video_key, film_key, has_sound_channel, is_visual_source, scene_video_key};
pub use visual_sound::{Attachment, SoundTarget, VisualSoundSessions, VisualSounds};
pub use window::{SystemWindow, WINDOW_ID_PREFIX, WindowId, WindowMatch, match_window, picker_list};

/// The backend of this operating system.
pub fn system_backend() -> Box<dyn DeviceBackend> {
    #[cfg(windows)]
    {
        Box::new(windows::WindowsDevices::default())
    }
    #[cfg(target_os = "linux")]
    {
        Box::new(linux::LinuxDevices::default())
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    {
        Box::new(NoDevices)
    }
}

/// Windows Studio can pick for capture (D4), front to back. Asked for on demand, not polled: the
/// list changes all the time. Empty where the system picks windows itself (the Linux portal, D11).
pub fn list_windows() -> Vec<bridge_contract::WindowInfo> {
    #[cfg(windows)]
    {
        windows::list_windows()
    }
    #[cfg(not(windows))]
    {
        Vec::new()
    }
}

/// What `capabilities.devicePlatform` says about this build.
pub const fn device_platform() -> DevicePlatform {
    #[cfg(target_os = "linux")]
    if linux::cameras_supported() {
        return DevicePlatform::V4l2;
    }
    if cfg!(windows) {
        DevicePlatform::MediaFoundation
    } else {
        DevicePlatform::None
    }
}

/// What this build captures on this system.
pub fn capture_support() -> CaptureSupport {
    #[cfg(windows)]
    {
        CaptureSupport {
            screen: true,
            window: true,
            pick: false,
            camera: true,
            audio: true,
        }
    }
    #[cfg(target_os = "linux")]
    {
        linux::capture_support()
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    {
        CaptureSupport::default()
    }
}

/// The folder where capture keeps what it needs after a restart: on Linux the permissions of the
/// picked screens. Call it once, before any source opens. Without it they last as long as the
/// process. On Linux it also starts asking for the portal, which [`capture_support`] then waits
/// for: up to 5 s when the portal is still starting. Windows keeps nothing.
#[cfg_attr(
    not(target_os = "linux"),
    allow(clippy::needless_pass_by_value, reason = "Linux keeps the folder")
)]
pub fn configure_state_dir(dir: std::path::PathBuf) {
    #[cfg(target_os = "linux")]
    linux::configure_state_dir(dir);
    #[cfg(not(target_os = "linux"))]
    let _ = dir;
}

/// The system's own dialog that picks a screen or a window, where there is one (the Linux
/// portal). Capture then opens the id it returns.
pub fn screen_picker() -> Option<std::sync::Arc<dyn ScreenPicker>> {
    #[cfg(target_os = "linux")]
    {
        linux::screen_picker()
    }
    #[cfg(not(target_os = "linux"))]
    {
        None
    }
}

/// Opens capture sessions on this operating system.
///
/// `share` is what the renderer gives capture so that frames stay on the GPU. Without it, and
/// `no_share` says why, every frame goes through memory.
pub fn system_sessions(share: Option<std::sync::Arc<GpuShare>>, no_share: CpuReason) -> Box<dyn SessionFactory> {
    system_sessions_with(GpuShareSlot::new(share, no_share))
}

/// Like [`system_sessions`], reading the renderer's share from `slot` at every open, so display
/// and window sessions follow a renderer rebuilt on a new GPU device (D12).
#[cfg_attr(
    not(windows),
    allow(clippy::needless_pass_by_value, reason = "Windows keeps the slot")
)]
pub fn system_sessions_with(slot: GpuShareSlot) -> Box<dyn SessionFactory> {
    #[cfg(windows)]
    {
        Box::new(windows::WindowsSessions::new(slot))
    }
    #[cfg(target_os = "linux")]
    {
        let _ = slot;
        Box::new(linux::LinuxSessions::default())
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    {
        let _ = slot;
        Box::new(NoSessions)
    }
}

/// Like [`system_sessions_with`], with a browser engine that keeps its files where `browser` says.
/// Without one, a browser source fails as unsupported.
#[cfg_attr(
    not(windows),
    allow(clippy::needless_pass_by_value, reason = "Windows keeps the slot")
)]
pub fn system_sessions_with_browser(slot: GpuShareSlot, browser: BrowserSettings) -> Box<dyn SessionFactory> {
    #[cfg(windows)]
    {
        Box::new(windows::WindowsSessions::new(slot).with_browser(browser))
    }
    #[cfg(target_os = "linux")]
    {
        let _ = slot;
        Box::new(linux::LinuxSessions::default().with_browser(browser))
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    {
        let _ = (slot, browser);
        Box::new(NoSessions)
    }
}

/// A system without capture: every session fails as unsupported.
#[cfg(not(any(windows, target_os = "linux")))]
#[derive(Debug, Default, Clone, Copy)]
struct NoSessions;

#[cfg(not(any(windows, target_os = "linux")))]
impl SessionFactory for NoSessions {
    fn open(&self, _: &SessionKey, _: LiveSink) -> Result<Box<dyn Session>, LiveError> {
        Err(LiveError {
            code: bridge_contract::source_error_code::UNSUPPORTED,
            message: "this system cannot capture screens yet".to_owned(),
        })
    }
}

/// Opens audio capture sessions on this operating system: microphones through WASAPI on Windows
/// (system audio through process loopback, files in step J), `linux/audio_capture.rs` on Linux.
/// Elsewhere every session is unsupported.
pub fn system_audio_sessions() -> Box<dyn AudioSessionFactory> {
    system_audio_sessions_with(LoopbackState::default())
}

/// [`system_audio_sessions`] with a `state` the system audio session reports its fallback in.
#[cfg_attr(not(windows), allow(clippy::needless_pass_by_value, reason = "Windows keeps it"))]
pub fn system_audio_sessions_with(state: LoopbackState) -> Box<dyn AudioSessionFactory> {
    #[cfg(windows)]
    {
        Box::new(windows::WasapiSessions::new(state))
    }
    #[cfg(target_os = "linux")]
    {
        Box::new(linux::LinuxAudioSessions::new(state))
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    {
        let _ = state;
        Box::new(NoAudioSessions)
    }
}

/// Opens audio outputs on this operating system: WASAPI on Windows, `linux/audio_render.rs` on
/// Linux. Elsewhere every open is unsupported.
pub fn system_audio_outputs() -> Box<dyn AudioOutputFactory> {
    #[cfg(windows)]
    {
        Box::new(windows::WasapiOutputs)
    }
    #[cfg(target_os = "linux")]
    {
        Box::new(linux::LinuxAudioOutputs)
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    {
        Box::new(NoAudioOutputs)
    }
}

/// What a loopback captures.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoopbackSource {
    /// Everything one render endpoint plays, by its `MMDevice` id.
    Endpoint(String),
    /// What process `pid` and its children play (`exclude: false`), or everything except them
    /// (`exclude: true`). Windows 10 build 20348 and later; earlier
    /// Windows answers `unsupported`.
    ProcessTree { pid: u32, exclude: bool },
}

/// Captures what an output plays, into `sink`. Windows sends nothing while the output is silent,
/// which is not a failure. Off Windows the answer is unsupported.
#[cfg_attr(not(windows), allow(clippy::needless_pass_by_value, reason = "Windows keeps both"))]
pub fn open_loopback(source: LoopbackSource, sink: AudioSink) -> Result<Box<dyn AudioSession>, LiveError> {
    #[cfg(windows)]
    {
        windows::open_loopback(source, sink)
    }
    #[cfg(target_os = "linux")]
    {
        linux::open_loopback(source, sink)
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    {
        let _ = (source, sink);
        Err(LiveError {
            code: bridge_contract::source_error_code::UNSUPPORTED,
            message: "this system cannot capture what an output plays yet".to_owned(),
        })
    }
}

/// Reads, and never sets, the volume and mute of the output `endpoint` and of the session of
/// process `pid` on it. The hardware checks need them: a loopback sits after both. Off Windows the
/// answer is unsupported.
pub fn output_volume(endpoint: &str, pid: u32) -> Result<tone_check::OutputVolume, LiveError> {
    #[cfg(windows)]
    {
        windows::read_output_volume(endpoint, pid)
    }
    #[cfg(target_os = "linux")]
    {
        linux::output_volume(endpoint, pid)
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    {
        let _ = (endpoint, pid);
        Err(LiveError {
            code: bridge_contract::source_error_code::UNSUPPORTED,
            message: "this system cannot read the volume of an output yet".to_owned(),
        })
    }
}
