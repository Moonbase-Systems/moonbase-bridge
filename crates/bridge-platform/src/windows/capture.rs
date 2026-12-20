//! Screen capture with Windows.Graphics.Capture, copied through memory (the CPU path of D2).
//!
//! WGC hands out a Direct3D 11 texture per change of the screen. This session copies it into a
//! staging texture, maps it, and publishes the bytes with the row pitch the driver gave. The GPU
//! path replaces the map with a copy into a texture shared with the renderer.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::Duration;

use windows::Foundation::{TimeSpan, TypedEventHandler};
use windows::Graphics::Capture::{Direct3D11CaptureFramePool, GraphicsCaptureItem, GraphicsCaptureSession};
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Graphics::SizeInt32;
use windows::Win32::Foundation::{GENERIC_ALL, HANDLE, HMODULE, LUID};
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_UNKNOWN};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_SHADER_RESOURCE, D3D11_BOX, D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT,
    D3D11_FENCE_FLAG_SHARED, D3D11_MAP_READ, D3D11_MAPPED_SUBRESOURCE, D3D11_RESOURCE_MISC_SHARED,
    D3D11_RESOURCE_MISC_SHARED_NTHANDLE, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT,
    D3D11_USAGE_STAGING, D3D11CreateDevice, ID3D11Device, ID3D11Device5, ID3D11DeviceContext, ID3D11DeviceContext4,
    ID3D11Fence, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, DXGI_SHARED_RESOURCE_READ, DXGI_SHARED_RESOURCE_WRITE, IDXGIAdapter, IDXGIDevice,
    IDXGIFactory4, IDXGIResource1,
};
use windows::Win32::System::WinRT::Direct3D11::{CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess};
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
use windows::Win32::System::WinRT::{RO_INIT_MULTITHREADED, RoInitialize};
use windows::core::{IInspectable, Interface};

use super::browser::{BrowserHost, Timing};
use super::displays;
use super::preview_gpu::{PreviewGpu, PreviewJob};
use super::qpc_100ns_to_media_ns;
use crate::browser::{BrowserSettings, PAGE_FAILED};
use crate::clock::MediaClock;
use crate::frame::{FramePixels, GpuShare, NtHandle, SLOTS, SharedFrame, SlotGuard, VideoFrame};
use crate::live::{CapturePath, CpuReason, LiveError, LiveSink, LiveStatus, PathChoice, choose_path};
use crate::manager::{Session, SessionFactory, SessionKey};
use crate::preview::{PreviewPace, PreviewPath, PreviewPicture};
use crate::share::GpuShareSlot;

/// Opens WGC sessions.
#[derive(Debug)]
pub(crate) struct WindowsSessions {
    /// What the renderer shares now. It changes when the renderer is rebuilt on a new device.
    slot: GpuShareSlot,
    /// Windows found by program and class after their saved handle went away (D4), by window id.
    /// Only in memory: the document changes when the operator picks again.
    remembered: Mutex<HashMap<String, usize>>,
    /// The browser engine, when this Bridge has one. Its thread starts with the first page.
    browser: Option<BrowserEngine>,
}

/// The settings of the browser engine and the host made from them.
#[derive(Debug)]
struct BrowserEngine {
    settings: BrowserSettings,
    host: OnceLock<Result<BrowserHost, String>>,
}

impl WindowsSessions {
    pub(crate) fn new(slot: GpuShareSlot) -> Self {
        Self {
            slot,
            remembered: Mutex::new(HashMap::new()),
            browser: None,
        }
    }

    /// Pages open with the browser engine, which keeps its files in `settings.data_folder`.
    pub(crate) fn with_browser(mut self, settings: BrowserSettings) -> Self {
        self.browser = Some(BrowserEngine {
            settings,
            host: OnceLock::new(),
        });
        self
    }
}

impl SessionFactory for WindowsSessions {
    fn open(&self, key: &SessionKey, sink: LiveSink) -> Result<Box<dyn Session>, LiveError> {
        init_winrt();
        match key {
            SessionKey::Display { id, cursor } => {
                let (share, reason) = self.slot.current()?;
                let session = DisplayCapture::open(id, *cursor, &sink, share.as_ref(), reason)?;
                Ok(Box::new(session))
            }
            SessionKey::Camera { id, request } => {
                let session = super::camera::CameraCapture::open(id, *request, &sink)?;
                Ok(Box::new(session))
            }
            SessionKey::Window { id, title, cursor } => {
                let (share, reason) = self.slot.current()?;
                let session = super::window_capture::open(
                    id,
                    title.as_deref(),
                    *cursor,
                    &sink,
                    share.as_ref(),
                    reason,
                    &self.remembered,
                )?;
                Ok(Box::new(session))
            }
            // Video files are decoded by `bridge-encoder`, which wraps this factory.
            SessionKey::Video(_) => Err(failure(
                bridge_contract::source_error_code::UNSUPPORTED,
                "video files are not devices",
            )),
            SessionKey::Browser(page) => {
                let Some(engine) = &self.browser else {
                    return Err(failure(
                        bridge_contract::source_error_code::UNSUPPORTED,
                        "this Bridge has no browser engine",
                    ));
                };
                let host = engine.host.get_or_init(|| {
                    BrowserHost::start(engine.settings.clone(), Timing::default()).map_err(|error| error.to_string())
                });
                let host = host
                    .as_ref()
                    .map_err(|error| failure(PAGE_FAILED, format!("the browser thread did not start: {error}")))?;
                let (share, reason) = self.slot.current()?;
                host.open(page, sink, share, reason)
            }
        }
    }
}

fn init_winrt() {
    thread_local! {
        static INIT: () = {
            // SAFETY: plain initialization of the calling thread for the life of the thread.
            // A thread that is already initialized returns an error that does not matter.
            let _ = unsafe { RoInitialize(RO_INIT_MULTITHREADED) };
        };
    }
    INIT.with(|()| {});
}

pub(super) fn failure(code: &'static str, message: impl Into<String>) -> LiveError {
    LiveError {
        code,
        message: message.into(),
    }
}

pub(super) fn lost(error: &windows::core::Error) -> LiveError {
    failure(
        bridge_contract::source_error_code::DEVICE_LOST,
        format!("screen capture failed: {error}"),
    )
}

/// The Direct3D 11 device capture runs on, and the `WinRT` view of it.
struct Gpu {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    winrt: IDirect3DDevice,
}

impl Gpu {
    /// Why the device is gone (removed, reset, hung), or `None` while it works (D12).
    fn removed(&self) -> Option<String> {
        removed_reason(&self.device)
    }
}

fn removed_reason(device: &ID3D11Device) -> Option<String> {
    // SAFETY: plain call on a live device; the device methods are free-threaded.
    unsafe { device.GetDeviceRemovedReason() }
        .err()
        .map(|error| error.to_string())
}

/// Asks the capture device whether it was removed, from the watchdog threads.
pub(super) struct DeviceProbe(ID3D11Device);

// SAFETY: `ID3D11Device` methods may be called from any thread; the probe calls only
// `GetDeviceRemovedReason`, never the immediate context.
unsafe impl Send for DeviceProbe {}

impl DeviceProbe {
    /// Why the device is gone, or `None` while it works.
    pub(super) fn removed(&self) -> Option<String> {
        removed_reason(&self.0)
    }
}

fn create_gpu(luid: Option<(u32, i32)>) -> windows::core::Result<Gpu> {
    let mut device = None;
    let mut context = None;
    let adapter: Option<IDXGIAdapter> = match luid {
        Some((low, high)) => {
            // SAFETY: plain factory calls.
            let factory: IDXGIFactory4 = unsafe { CreateDXGIFactory1() }?;
            // SAFETY: as above, with a LUID the renderer reported.
            Some(unsafe {
                factory.EnumAdapterByLuid(LUID {
                    LowPart: low,
                    HighPart: high,
                })
            }?)
        }
        None => None,
    };
    // SAFETY: both out parameters are valid for writes. The GPU path needs the device on the
    // renderer's adapter; the memory path takes the default one.
    unsafe {
        D3D11CreateDevice(
            adapter.as_ref(),
            if adapter.is_some() {
                D3D_DRIVER_TYPE_UNKNOWN
            } else {
                D3D_DRIVER_TYPE_HARDWARE
            },
            HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            None,
            D3D11_SDK_VERSION,
            Some(&raw mut device),
            None,
            Some(&raw mut context),
        )
    }?;
    let (device, context) = (
        device.ok_or_else(windows::core::Error::empty)?,
        context.ok_or_else(windows::core::Error::empty)?,
    );
    let dxgi: IDXGIDevice = device.cast()?;
    // SAFETY: `dxgi` is a live DXGI device.
    let winrt: IInspectable = unsafe { CreateDirect3D11DeviceFromDXGIDevice(&dxgi) }?;
    Ok(Gpu {
        device,
        context,
        winrt: winrt.cast()?,
    })
}

/// A running WGC capture of a display or a window. Dropping it stops the capture and the threads
/// that serve it.
pub(super) struct Running {
    session: GraphicsCaptureSession,
    pool: Direct3D11CaptureFramePool,
    frame_arrived: i64,
    closed: i64,
    item: GraphicsCaptureItem,
    /// Tells the helper threads to stop.
    pub(super) stop: Arc<AtomicBool>,
    /// Set once the captured thing is gone. Frames still in flight are dropped then.
    pub(super) gone: Arc<AtomicBool>,
    /// The capture device, for the watchdog: a reset GPU stops delivering frames without an error.
    probe: Option<DeviceProbe>,
    /// The frame handler's state. Its lock is held while a frame is copied.
    copier: Arc<Mutex<Copier>>,
    /// Set when a frame was dropped because the renderer held every slot. A still page sends no
    /// other, so the owner of the page has to ask for one.
    pub(super) redraw: Arc<AtomicBool>,
    /// The capture was closed, by [`Running::shut`] or by the drop.
    closed_down: AtomicBool,
}

impl Running {
    /// Ends the capture for good, and returns when no frame is in flight any more: frames are
    /// blocked (`gone`), the pool stops calling, and the copier's lock is taken once, so a frame
    /// that was being copied has been published before this returns. Frames that arrive later find
    /// `gone` set and are dropped.
    pub(super) fn shut(&self) {
        self.gone.store(true, Ordering::Release);
        self.close_capture();
        drop(self.copier.lock().unwrap_or_else(PoisonError::into_inner));
    }

    /// A handle that waits for the frame in flight, from any thread.
    pub(super) fn quiescer(&self) -> Quiescer {
        Quiescer(Arc::clone(&self.copier))
    }

    /// Stops the pool, the session and the helper threads. Only the first call does anything.
    fn close_capture(&self) {
        if self.closed_down.swap(true, Ordering::AcqRel) {
            return;
        }
        self.stop.store(true, Ordering::Relaxed);
        let _ = self.pool.RemoveFrameArrived(self.frame_arrived);
        let _ = self.item.RemoveClosed(self.closed);
        let _ = self.session.Close();
        let _ = self.pool.Close();
    }

    /// The device check for the watchdog thread. `None` after the first call.
    pub(super) fn take_probe(&mut self) -> Option<DeviceProbe> {
        self.probe.take()
    }
}

/// Blocks the frames of a capture for a while. A frame is let through only when the gate is open and it
/// was captured after the gate opened: a frame can sit in the pool, or wait for a busy thread, and
/// be the old picture although the block is over.
#[derive(Debug, Default)]
pub(super) struct FrameGate {
    blocked: AtomicBool,
    /// Frames captured before this time (the media clock) are dropped.
    not_before_ns: AtomicU64,
}

impl FrameGate {
    pub(super) fn block(&self) {
        self.blocked.store(true, Ordering::Release);
    }

    /// Opens the gate for frames captured from now on.
    pub(super) fn lift(&self) {
        self.not_before_ns.store(MediaClock::now_ns(), Ordering::Release);
        self.blocked.store(false, Ordering::Release);
    }

    pub(super) fn is_blocked(&self) -> bool {
        self.blocked.load(Ordering::Acquire)
    }

    fn allows(&self, captured_ns: u64) -> bool {
        !self.is_blocked() && captured_ns >= self.not_before_ns.load(Ordering::Acquire)
    }
}

/// Waits until no frame is being copied: the copier's lock is taken once. After a flag that blocks
/// frames was set, no frame that was in flight can publish later.
pub(super) struct Quiescer(Arc<Mutex<Copier>>);

impl Quiescer {
    pub(super) fn wait(&self) {
        drop(self.0.lock().unwrap_or_else(PoisonError::into_inner));
    }
}

/// A display captured through WGC.
pub(crate) struct DisplayCapture {
    _running: Running,
}

/// How often a finished preview resize is looked for between frames.
const PREVIEW_FLUSH_INTERVAL: Duration = Duration::from_millis(4);

/// Collects preview resizes that finished after the last frame. Ends with the session.
fn flush_previews(state: std::sync::Weak<Mutex<Copier>>, stop: Arc<AtomicBool>) {
    let spawned = std::thread::Builder::new()
        .name("preview-flush".to_owned())
        .spawn(move || {
            while !stop.load(Ordering::Relaxed) {
                std::thread::sleep(PREVIEW_FLUSH_INTERVAL);
                let Some(state) = state.upgrade() else {
                    return;
                };
                // A frame being copied holds the lock; it collects the picture itself.
                if let Ok(mut copier) = state.try_lock() {
                    copier.flush_preview();
                }
            }
        });
    if let Err(error) = spawned {
        tracing::warn!(%error, "preview flush thread did not start; pictures wait for the next frame");
    }
}

/// How often the watchdog looks whether the captured display or window is still there.
pub(super) const WATCH_INTERVAL: Duration = Duration::from_secs(1);

/// Marks the session lost because its GPU device was removed or reset (D12). The manager opens it
/// again at once, on a new device, and then with the recovery delays.
pub(super) fn mark_reset(lost: &AtomicBool, sink: &LiveSink, reason: &str) {
    tracing::warn!(reason, "the capture GPU device was removed");
    sink.mark_device_reset();
    mark_lost(lost, sink, &format!("the capture GPU was reset ({reason})"));
}

/// Marks the session lost: later frames are dropped and the source fails with `device_lost`, so
/// the manager closes the session and opens it again.
pub(super) fn mark_lost(lost: &AtomicBool, sink: &LiveSink, why: &str) {
    lost.store(true, Ordering::Release);
    sink.clear_frame();
    sink.set_status(LiveStatus::Failed(failure(
        bridge_contract::source_error_code::DEVICE_LOST,
        why,
    )));
}

/// `GraphicsCaptureItem::Closed` does not always fire when a monitor goes away, and a still screen
/// delivers no frames either way. So the display itself is checked: when it is gone, or came back
/// as another monitor handle, the session fails with `device_lost` and the manager reopens it.
fn watch_display(
    id: String,
    monitor: isize,
    sink: LiveSink,
    stop: Arc<AtomicBool>,
    gone: Arc<AtomicBool>,
    probe: Option<DeviceProbe>,
) {
    let spawned = std::thread::Builder::new()
        .name("display-watch".to_owned())
        .spawn(move || {
            while !stop.load(Ordering::Relaxed) {
                std::thread::sleep(WATCH_INTERVAL);
                if stop.load(Ordering::Relaxed) {
                    break;
                }
                // After a driver reset WGC may stop calling back at all: look at the device too.
                if let Some(reason) = probe.as_ref().and_then(DeviceProbe::removed) {
                    mark_reset(&gone, &sink, &reason);
                    break;
                }
                let found = displays::find_monitor(&id);
                tracing::trace!(
                    captured = monitor,
                    found = ?found.as_ref().map(|found| found.map(|(handle, _)| handle.0 as isize)),
                    "display check"
                );
                let same = match found {
                    Ok(found) => found.is_some_and(|(handle, _)| handle.0 as isize == monitor),
                    // Cannot tell: leave the session alone.
                    Err(_) => true,
                };
                if !same {
                    tracing::info!(display = %id, "the captured display is gone or changed");
                    mark_lost(&gone, &sink, "the display was disconnected");
                    break;
                }
            }
        });
    if let Err(error) = spawned {
        tracing::warn!(%error, "cannot watch the display for disconnects");
    }
}

impl Session for DisplayCapture {}

impl DisplayCapture {
    fn open(
        id: &str,
        cursor: bool,
        sink: &LiveSink,
        share: Option<&Arc<GpuShare>>,
        no_share: CpuReason,
    ) -> Result<Self, LiveError> {
        let (monitor, display_luid) = displays::find_monitor(id)
            .map_err(|error| lost(&error))?
            .ok_or_else(|| {
                failure(
                    bridge_contract::source_error_code::DEVICE_LOST,
                    "the display is not connected",
                )
            })?;
        let interop = windows::core::factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()
            .map_err(|error| lost(&error))?;
        // SAFETY: `monitor` is a handle the enumeration just returned.
        let item: GraphicsCaptureItem = unsafe { interop.CreateForMonitor(monitor) }.map_err(|error| lost(&error))?;
        let mut running = start(
            &item,
            display_luid,
            cursor,
            sink,
            share,
            no_share,
            "the display was disconnected",
        )?;
        tracing::info!(display = id, cursor, "screen capture started");
        watch_display(
            id.to_owned(),
            monitor.0 as isize,
            sink.clone(),
            Arc::clone(&running.stop),
            Arc::clone(&running.gone),
            running.take_probe(),
        );
        Ok(Self { _running: running })
    }
}

/// Starts capturing `item` (D2): picks the path for the card `luid` is wired to, opens the
/// Direct3D 11 device, the frame pool and the session, and starts the preview flush thread.
/// `closed_why` is the `device_lost` message when the system closes the item.
pub(super) fn start(
    item: &GraphicsCaptureItem,
    luid: (u32, i32),
    cursor: bool,
    sink: &LiveSink,
    share: Option<&Arc<GpuShare>>,
    no_share: CpuReason,
    closed_why: &'static str,
) -> Result<Running, LiveError> {
    start_gated(
        item,
        luid,
        cursor,
        sink,
        share,
        no_share,
        closed_why,
        Arc::new(AtomicBool::new(false)),
        Arc::new(FrameGate::default()),
    )
}

/// [`start`], where the caller owns two flags. Setting `gone` blocks every later frame for good, also
/// before the capture exists; a page sets it from the thread that drops its session. Setting
/// `hold` drops the frames that arrive until it is cleared again: a page that reloads must not show
/// the old picture or the empty new one.
#[allow(clippy::too_many_arguments, reason = "start's arguments and the flag")]
pub(super) fn start_gated(
    item: &GraphicsCaptureItem,
    luid: (u32, i32),
    cursor: bool,
    sink: &LiveSink,
    share: Option<&Arc<GpuShare>>,
    no_share: CpuReason,
    closed_why: &'static str,
    gone: Arc<AtomicBool>,
    hold: Arc<FrameGate>,
) -> Result<Running, LiveError> {
    // The GPU path needs the renderer on Direct3D 12 and the source on the renderer's card.
    let (mut share, mut reason) =
        match choose_path(share.map(|share| (share.luid_low, share.luid_high)), no_share, luid) {
            PathChoice::Gpu => (share.cloned(), CpuReason::ShareFailed),
            PathChoice::Cpu(reason) => (None, reason),
        };
    let mut gpu = None;
    if let Some(shared) = &share {
        match create_gpu(Some((shared.luid_low, shared.luid_high))) {
            Ok(device) => gpu = Some(device),
            Err(error) => {
                tracing::warn!(%error, "no Direct3D 11 device on the renderer's adapter; using the memory path");
                share = None;
                reason = CpuReason::ShareFailed;
            }
        }
    }
    let gpu = match gpu {
        Some(gpu) => gpu,
        None => create_gpu(None).map_err(|error| lost(&error))?,
    };
    let winrt = gpu.winrt.clone();
    let size = item.Size().map_err(|error| lost(&error))?;
    let pool =
        Direct3D11CaptureFramePool::CreateFreeThreaded(&winrt, DirectXPixelFormat::B8G8R8A8UIntNormalized, 2, size)
            .map_err(|error| lost(&error))?;
    let session = pool.CreateCaptureSession(item).map_err(|error| lost(&error))?;
    let _ = session.SetIsCursorCaptureEnabled(cursor);
    // The default minimum interval caps the capture at 50 fps on a 200 Hz monitor.
    if let Err(error) = session.SetMinUpdateInterval(TimeSpan {
        Duration: crate::capture_pace::min_update_interval_100ns(),
    }) {
        static LOGGED: AtomicBool = AtomicBool::new(false);
        if !LOGGED.swap(true, Ordering::Relaxed) {
            tracing::debug!(%error, "this Windows keeps the default minimum update interval of a capture");
        }
    }
    // Windows 11 can drop the yellow frame. Windows 10 cannot, and keeps drawing it.
    if session.SetIsBorderRequired(false).is_err() {
        tracing::info!("this Windows draws a border around the captured source");
    }

    let probe = DeviceProbe(gpu.device.clone());
    let mut copier = Copier::new(gpu, sink.clone(), Arc::clone(&gone));
    copier.hold = hold;
    let redraw = Arc::clone(&copier.redraw);
    let path = if share.is_some() {
        CapturePath::Gpu
    } else {
        CapturePath::Cpu(reason)
    };
    copier.share = share;
    sink.set_path(path);
    let state = Arc::new(Mutex::new(copier));
    let handler_state = Arc::clone(&state);
    let copier_state = Arc::clone(&state);
    let frame_arrived = pool
        .FrameArrived(&TypedEventHandler::new(
            move |pool: windows::core::Ref<'_, Direct3D11CaptureFramePool>, _| {
                if let Some(pool) = pool.as_ref() {
                    handler_state
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .on_frame(pool);
                }
                Ok(())
            },
        ))
        .map_err(|error| lost(&error))?;
    let closed_sink = sink.clone();
    let closed_gone = Arc::clone(&gone);
    let closed = item
        .Closed(&TypedEventHandler::new(move |_, _| {
            mark_lost(&closed_gone, &closed_sink, closed_why);
            Ok(())
        }))
        .map_err(|error| lost(&error))?;
    session.StartCapture().map_err(|error| lost(&error))?;
    tracing::debug!(?path, "capture path");
    let stop = Arc::new(AtomicBool::new(false));
    flush_previews(Arc::downgrade(&state), Arc::clone(&stop));
    Ok(Running {
        session,
        pool,
        frame_arrived,
        closed,
        item: item.clone(),
        stop,
        gone,
        probe: Some(probe),
        copier: copier_state,
        redraw,
        closed_down: AtomicBool::new(false),
    })
}

impl Drop for Running {
    fn drop(&mut self) {
        self.close_capture();
    }
}

/// Copies the top-left `width` × `height` of `source` into `target`. A window's pool texture keeps
/// its old size for one frame after a resize, so only the part that holds the window is copied.
fn copy_visible(
    context: &ID3D11DeviceContext,
    target: &ID3D11Texture2D,
    source: &ID3D11Texture2D,
    width: u32,
    height: u32,
) {
    let region = D3D11_BOX {
        left: 0,
        top: 0,
        front: 0,
        right: width,
        bottom: height,
        back: 1,
    };
    // SAFETY: both textures are on this device, `target` is at least `width` × `height`, and the
    // box lies inside `source`. The context is used under the capture lock only.
    unsafe { context.CopySubresourceRegion(target, 0, 0, 0, 0, source, 0, Some(&raw const region)) };
}

/// Copies arriving frames into memory.
struct Copier {
    gpu: Gpu,
    sink: LiveSink,
    staging: Option<(ID3D11Texture2D, u32, u32)>,
    seq: u64,
    pool_size: SizeInt32,
    /// What the renderer shares. Cleared when the GPU path fails.
    share: Option<Arc<GpuShare>>,
    shared: Option<SharedState>,
    /// Scales a preview on the GPU. `None` until a client asks, or after the resizer fails.
    preview: Option<PreviewGpu>,
    /// The GPU resizer failed. Preview then reads a full frame at its own rate, and Program stays
    /// on the shared texture.
    preview_broken: bool,
    /// Pace of the full-frame fallback, when the GPU resizer cannot run.
    cpu_pace: PreviewPace,
    /// Set once the display is gone. Frames still in flight must not mark the source live again.
    lost: Arc<AtomicBool>,
    /// While blocked, arriving frames are dropped; after a lift, so are the ones captured before it.
    hold: Arc<FrameGate>,
    /// See [`Running::redraw`].
    redraw: Arc<AtomicBool>,
}

// SAFETY: a Direct3D 11 device may be used from any thread. The immediate context may not be used
// from two threads at once, and every use of it goes through the `Mutex` that owns the `Copier`.
unsafe impl Send for Copier {}

impl Copier {
    fn new(gpu: Gpu, sink: LiveSink, lost: Arc<AtomicBool>) -> Self {
        Self {
            lost,
            hold: Arc::new(FrameGate::default()),
            redraw: Arc::new(AtomicBool::new(false)),
            gpu,
            sink,
            staging: None,
            seq: 0,
            pool_size: SizeInt32::default(),
            share: None,
            shared: None,
            preview: None,
            preview_broken: false,
            cpu_pace: PreviewPace::new(),
        }
    }

    fn on_frame(&mut self, pool: &Direct3D11CaptureFramePool) {
        if self.lost.load(Ordering::Acquire) {
            // Take the frame so the pool does not hold it, and drop it.
            let _ = pool.TryGetNextFrame();
            return;
        }
        if self.hold.is_blocked() {
            while pool.TryGetNextFrame().is_ok() {}
            return;
        }
        // Take every queued frame and keep the newest: the renderer wants one picture per tick.
        let mut newest = None;
        while let Ok(frame) = pool.TryGetNextFrame() {
            newest = Some(frame);
        }
        let Some(frame) = newest else {
            return;
        };
        // Set again below when this frame finds no free slot.
        self.redraw.store(false, Ordering::Release);
        let result = (|| -> windows::core::Result<()> {
            let content = frame.ContentSize()?;
            if content != self.pool_size {
                // The display changed its mode: the pool needs buffers of the new size.
                if self.pool_size != SizeInt32::default() {
                    pool.Recreate(&self.gpu.winrt, DirectXPixelFormat::B8G8R8A8UIntNormalized, 2, content)?;
                }
                self.pool_size = content;
            }
            let captured_ns = qpc_100ns_to_media_ns(frame.SystemRelativeTime()?.Duration);
            // Captured before the block ended: it can show what the block was there to hide, and
            // only reached this thread late.
            if !self.hold.allows(captured_ns) {
                return Ok(());
            }
            let access: IDirect3DDxgiInterfaceAccess = frame.Surface()?.cast()?;
            // SAFETY: the surface of a WGC frame is a Direct3D 11 texture.
            let texture: ID3D11Texture2D = unsafe { access.GetInterface() }?;
            let mut pooled = D3D11_TEXTURE2D_DESC::default();
            // SAFETY: `pooled` is valid for writes.
            unsafe { texture.GetDesc(&raw mut pooled) };
            // Right after a window resize the pool texture still has the old size: only the part
            // that holds the window is a picture. A display always fills its texture.
            let desc = D3D11_TEXTURE2D_DESC {
                Width: pooled.Width.min(u32::try_from(content.Width).unwrap_or(0)),
                Height: pooled.Height.min(u32::try_from(content.Height).unwrap_or(0)),
                ..pooled
            };
            if desc.Width == 0 || desc.Height == 0 {
                return Ok(());
            }
            if self.try_gpu(&texture, &desc, captured_ns) {
                return Ok(());
            }
            let staging = self.staging_for(&desc)?;
            copy_visible(&self.gpu.context, &staging, &texture, desc.Width, desc.Height);
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            // SAFETY: `staging` has CPU read access; `mapped` is valid for writes.
            unsafe {
                self.gpu
                    .context
                    .Map(&staging, 0, D3D11_MAP_READ, 0, Some(&raw mut mapped))
            }?;
            let stride = mapped.RowPitch as usize;
            let height = desc.Height as usize;
            // SAFETY: a mapped staging texture has `RowPitch * Height` readable bytes.
            let data = unsafe { std::slice::from_raw_parts(mapped.pData.cast::<u8>(), stride * height) }.to_vec();
            // SAFETY: pairs the `Map` above.
            unsafe { self.gpu.context.Unmap(&staging, 0) };
            self.seq += 1;
            // Memory frames are scaled for Preview by the HTTP side on a blocking thread, not here:
            // scaling a 4K frame on the capture thread would hold up Program.
            self.sink.publish(VideoFrame::bgra(
                self.seq,
                captured_ns,
                desc.Width,
                desc.Height,
                stride,
                data,
            ));
            Ok(())
        })();
        if let Err(error) = result {
            if let Some(reason) = self.gpu.removed() {
                mark_reset(&self.lost, &self.sink, &reason);
            } else {
                tracing::warn!(%error, "a captured frame could not be read");
                self.sink.set_status(LiveStatus::Failed(lost(&error)));
            }
        }
    }

    /// Copies the frame into a texture shared with the renderer. `false` sends the frame down the
    /// memory path, either for good (the share failed) or for this frame (every slot is in use).
    fn try_gpu(&mut self, texture: &ID3D11Texture2D, desc: &D3D11_TEXTURE2D_DESC, captured_ns: u64) -> bool {
        let Some(share) = self.share.clone() else {
            return false;
        };
        if self.sink.gpu_failed() {
            self.fall_back("the renderer could not use the shared texture");
            return false;
        }
        match self.share_frame(&share, texture, desc, captured_ns) {
            Ok(()) => true,
            // A removed device is not a share failure: the session reopens on a new device and
            // tries the GPU path again (D12).
            Err(_) if let Some(reason) = self.gpu.removed() => {
                mark_reset(&self.lost, &self.sink, &reason);
                true
            }
            Err(error) => {
                self.fall_back(&error.to_string());
                false
            }
        }
    }

    fn fall_back(&mut self, why: &str) {
        tracing::warn!(why, "screen capture leaves the GPU path");
        self.share = None;
        self.shared = None;
        self.sink.set_path(CapturePath::Cpu(CpuReason::ShareFailed));
    }

    fn share_frame(
        &mut self,
        share: &GpuShare,
        texture: &ID3D11Texture2D,
        desc: &D3D11_TEXTURE2D_DESC,
        captured_ns: u64,
    ) -> windows::core::Result<()> {
        if self
            .shared
            .as_ref()
            .is_none_or(|shared| shared.width != desc.Width || shared.height != desc.Height)
        {
            // A new size is a new set of textures. The old ones live on while the renderer or
            // its queue still holds them.
            self.shared = Some(SharedState::new(&self.gpu, share, desc)?);
        }
        let (preview_texture, release, slot) = {
            let Some(shared) = self.shared.as_mut() else {
                return Err(windows::core::Error::empty());
            };
            let Some(slot) = shared.free_slot() else {
                // The renderer holds every slot: skip this frame rather than overwrite a picture it reads.
                // A page that stands still sends no other one, so it is asked for another.
                self.redraw.store(true, Ordering::Release);
                return Ok(());
            };
            (
                shared.textures[slot].0.clone(),
                shared.guard.release[slot].load(Ordering::Acquire),
                slot,
            )
        };
        // SAFETY: the fence context is used only under the lock around this `Copier`, and the
        // fence is on this device.
        unsafe {
            if release > 0 {
                let Some(shared) = self.shared.as_ref() else {
                    return Err(windows::core::Error::empty());
                };
                // The renderer's last read of this slot must finish before capture writes it.
                shared.context.Wait(&shared.read_done, release)?;
            }
        }
        copy_visible(&self.gpu.context, &preview_texture, texture, desc.Width, desc.Height);
        // Resize for Preview before the program fence, so the renderer cannot sample this
        // slot until the resize has been recorded. The readback of the small picture does
        // not wait here: a busy slot skips the frame.
        let preview_seq = self.seq + 1;
        if let Err(error) = self.scale_preview(&preview_texture, desc, captured_ns, preview_seq) {
            tracing::warn!(%error, "preview left the GPU resizer and reads through memory");
            self.preview = None;
            self.preview_broken = true;
        }
        let Some(shared) = self.shared.as_mut() else {
            return Err(windows::core::Error::empty());
        };
        // SAFETY: as above. The signal is recorded after the preview draw.
        unsafe {
            shared.value += 1;
            shared.context.Signal(&shared.write_fence, shared.value)?;
            // Without it the commands may sit in the driver and the fence would never signal.
            self.gpu.context.Flush();
        }
        self.seq += 1;
        let frame = SharedFrame {
            texture_id: shared.textures[slot].2,
            texture: Arc::clone(&shared.textures[slot].1),
            fence_id: shared.fence_id,
            fence: Arc::clone(&shared.write_fence_handle),
            fence_value: shared.value,
            slot,
            guard: Arc::clone(&shared.guard),
        };
        self.sink.publish(VideoFrame {
            seq: self.seq,
            captured_ns,
            width: desc.Width,
            height: desc.Height,
            color: crate::frame::ColorInfo::RGB,
            pixels: FramePixels::Gpu(frame),
        });
        Ok(())
    }

    /// Records a GPU resize when a preview client is watching. Failures are the caller's to handle.
    fn scale_preview(
        &mut self,
        texture: &ID3D11Texture2D,
        desc: &D3D11_TEXTURE2D_DESC,
        captured_ns: u64,
        seq: u64,
    ) -> windows::core::Result<()> {
        let demand = self.sink.preview_demand();
        if self.preview.is_none() && !self.preview_broken && demand.is_some() {
            match PreviewGpu::new(&self.gpu.device, &self.gpu.context) {
                Ok(preview) => self.preview = Some(preview),
                Err(error) => {
                    tracing::warn!(%error, "preview cannot scale on the GPU");
                    self.preview_broken = true;
                }
            }
        }
        if self.preview_broken {
            return self.cpu_preview_from_texture(texture, desc, captured_ns, seq);
        }
        let Some(preview) = self.preview.as_mut() else {
            return Ok(());
        };
        let Some(demand) = demand else {
            // A client left while a readback was in flight. Finish it so the slot is free.
            let _ = preview.take_ready()?;
            return Ok(());
        };
        let outcome = preview.pump(&PreviewJob {
            source: texture,
            source_width: desc.Width,
            source_height: desc.Height,
            max_width: demand.width,
            fps: demand.fps,
            seq,
            captured_ns,
            now: std::time::Instant::now(),
        })?;
        if let Some(picture) = outcome.picture {
            self.sink.publish_preview(picture);
        }
        if outcome.skipped {
            self.sink.note_skipped_readback();
        }
        Ok(())
    }

    /// Full-frame readback used only when the GPU resizer cannot run. It is limited to the
    /// preview rate, and it does not change the path Program Output uses.
    fn cpu_preview_from_texture(
        &mut self,
        texture: &ID3D11Texture2D,
        desc: &D3D11_TEXTURE2D_DESC,
        captured_ns: u64,
        seq: u64,
    ) -> windows::core::Result<()> {
        let Some(demand) = self.sink.preview_demand() else {
            return Ok(());
        };
        if !self.cpu_pace.take(std::time::Instant::now(), demand.fps) {
            return Ok(());
        }
        let staging = self.staging_for(desc)?;
        copy_visible(&self.gpu.context, &staging, texture, desc.Width, desc.Height);
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        // SAFETY: `staging` has CPU read access; `mapped` is valid for writes.
        unsafe {
            self.gpu
                .context
                .Map(&staging, 0, D3D11_MAP_READ, 0, Some(&raw mut mapped))
        }?;
        let stride = mapped.RowPitch as usize;
        let height = desc.Height as usize;
        // SAFETY: a mapped staging texture has `RowPitch * Height` readable bytes.
        let data = unsafe { std::slice::from_raw_parts(mapped.pData.cast::<u8>(), stride * height) }.to_vec();
        // SAFETY: pairs the `Map` above.
        unsafe { self.gpu.context.Unmap(&staging, 0) };
        let frame = VideoFrame::bgra(seq, captured_ns, desc.Width, desc.Height, stride, data);
        let Some((width, height, rgba)) = frame.downscaled_rgba(demand.width) else {
            return Ok(());
        };
        self.sink.publish_preview(PreviewPicture {
            seq: frame.seq,
            captured_ns: frame.captured_ns,
            ready_ns: MediaClock::now_ns(),
            width,
            height,
            rgba,
            gpu_resize_ns: 0,
            readback_ns: 0,
            path: PreviewPath::Cpu,
        });
        Ok(())
    }

    /// Publishes a GPU resize that finished after its frame was handled. A still screen delivers
    /// no further frames, and without this its last picture would wait for the next change.
    fn flush_preview(&mut self) {
        if self.lost.load(Ordering::Acquire) {
            return;
        }
        let Some(preview) = self.preview.as_mut() else {
            return;
        };
        match preview.take_ready() {
            Ok(Some(picture)) => self.sink.publish_preview(picture),
            Ok(None) => {}
            Err(error) => {
                tracing::warn!(%error, "preview left the GPU resizer and reads through memory");
                self.preview = None;
                self.preview_broken = true;
            }
        }
    }

    fn staging_for(&mut self, desc: &D3D11_TEXTURE2D_DESC) -> windows::core::Result<ID3D11Texture2D> {
        if let Some((texture, width, height)) = &self.staging
            && *width == desc.Width
            && *height == desc.Height
        {
            return Ok(texture.clone());
        }
        let wanted = D3D11_TEXTURE2D_DESC {
            Usage: D3D11_USAGE_STAGING,
            BindFlags: 0,
            CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
            MiscFlags: 0,
            ..*desc
        };
        let mut texture = None;
        // SAFETY: `wanted` is a full description and `texture` is valid for writes.
        unsafe {
            self.gpu
                .device
                .CreateTexture2D(&raw const wanted, None, Some(&raw mut texture))
        }?;
        let texture = texture.ok_or_else(windows::core::Error::empty)?;
        self.staging = Some((texture.clone(), desc.Width, desc.Height));
        Ok(texture)
    }
}

/// Ids for shared textures and fences. Unique in the process, so the renderer can tell a new
/// texture from one it already imported.
static NEXT_ID: AtomicU64 = AtomicU64::new(1);

/// The shared textures and fences of one session at one frame size.
struct SharedState {
    width: u32,
    height: u32,
    textures: Vec<(ID3D11Texture2D, Arc<NtHandle>, u64)>,
    write_fence: ID3D11Fence,
    write_fence_handle: Arc<NtHandle>,
    fence_id: u64,
    value: u64,
    /// The renderer's fence, opened on this device.
    read_done: ID3D11Fence,
    context: ID3D11DeviceContext4,
    guard: Arc<SlotGuard>,
    next_slot: usize,
}

impl SharedState {
    fn new(gpu: &Gpu, share: &GpuShare, desc: &D3D11_TEXTURE2D_DESC) -> windows::core::Result<Self> {
        let device: ID3D11Device5 = gpu.device.cast()?;
        let context: ID3D11DeviceContext4 = gpu.context.cast()?;
        let wanted = D3D11_TEXTURE2D_DESC {
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
            CPUAccessFlags: 0,
            MiscFlags: (D3D11_RESOURCE_MISC_SHARED.0 | D3D11_RESOURCE_MISC_SHARED_NTHANDLE.0) as u32,
            ..*desc
        };
        let mut textures = Vec::with_capacity(SLOTS);
        for _ in 0..SLOTS {
            let mut texture = None;
            // SAFETY: `wanted` is a full description and `texture` is valid for writes.
            unsafe { device.CreateTexture2D(&raw const wanted, None, Some(&raw mut texture)) }?;
            let texture: ID3D11Texture2D = texture.ok_or_else(windows::core::Error::empty)?;
            let resource: IDXGIResource1 = texture.cast()?;
            // SAFETY: plain call on a shared texture.
            let handle = unsafe {
                resource.CreateSharedHandle(None, DXGI_SHARED_RESOURCE_READ.0 | DXGI_SHARED_RESOURCE_WRITE.0, None)
            }?;
            textures.push((
                texture,
                Arc::new(NtHandle(handle.0 as isize)),
                NEXT_ID.fetch_add(1, Ordering::Relaxed),
            ));
        }
        let mut fence: Option<ID3D11Fence> = None;
        // SAFETY: `fence` is valid for writes.
        unsafe { device.CreateFence(0, D3D11_FENCE_FLAG_SHARED, &raw mut fence) }?;
        let write_fence = fence.ok_or_else(windows::core::Error::empty)?;
        // SAFETY: plain call on a shared fence.
        let handle = unsafe { write_fence.CreateSharedHandle(None, GENERIC_ALL.0, None) }?;
        // SAFETY: `read_done` is the NT handle of the renderer's shared fence, alive as long as
        // the `GpuShare`.
        let mut opened: Option<ID3D11Fence> = None;
        // SAFETY: the handle is the NT handle of the renderer's shared fence, alive with the `GpuShare`.
        unsafe { device.OpenSharedFence(HANDLE(share.read_done.0 as *mut _), &raw mut opened) }?;
        let read_done = opened.ok_or_else(windows::core::Error::empty)?;
        Ok(Self {
            width: desc.Width,
            height: desc.Height,
            textures,
            write_fence,
            write_fence_handle: Arc::new(NtHandle(handle.0 as isize)),
            fence_id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
            value: 0,
            read_done,
            context,
            guard: Arc::new(SlotGuard::default()),
            next_slot: 0,
        })
    }

    /// The next slot the renderer is not reading, round robin.
    fn free_slot(&mut self) -> Option<usize> {
        for offset in 0..SLOTS {
            let slot = (self.next_slot + offset) % SLOTS;
            if !self.guard.in_use[slot].load(Ordering::Acquire) {
                self.next_slot = (slot + 1) % SLOTS;
                return Some(slot);
            }
        }
        None
    }
}
