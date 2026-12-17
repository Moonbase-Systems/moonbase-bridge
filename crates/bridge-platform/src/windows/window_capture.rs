//! Window capture with Windows.Graphics.Capture (D4). The window is found again by its id and
//! title without guessing, and then captured like a display, with the same two paths (D2).

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use bridge_contract::source_error_code;
use windows::Graphics::Capture::GraphicsCaptureItem;
use windows::Win32::Foundation::{E_ACCESSDENIED, HWND};
use windows::Win32::Graphics::Gdi::{MONITOR_DEFAULTTONEAREST, MonitorFromWindow};
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;

use super::capture::{DeviceProbe, Running, WATCH_INTERVAL, failure, lost, mark_lost, mark_reset, start};
use super::{displays, window_list};
use crate::frame::GpuShare;
use crate::live::{CpuReason, LiveError, LiveSink};
use crate::manager::Session;
use crate::window::{WindowId, match_window};

/// A window captured through WGC. Dropping it stops the capture.
pub(crate) struct WindowCapture {
    _running: Running,
}

impl Session for WindowCapture {}

/// Finds the window `id` names (D4) and starts capturing it.
///
/// A missing window is `device_lost` and several candidates are `window_ambiguous`; the manager
/// tries again after its retry delay either way. A window found by program, class and title gets
/// its handle remembered in `remembered`, in memory only.
pub(super) fn open(
    id: &str,
    title: Option<&str>,
    cursor: bool,
    sink: &LiveSink,
    share: Option<&Arc<GpuShare>>,
    no_share: CpuReason,
    remembered: &Mutex<HashMap<String, usize>>,
) -> Result<WindowCapture, LiveError> {
    let saved =
        WindowId::parse(id).ok_or_else(|| failure(source_error_code::DEVICE_LOST, format!("not a window id: {id}")))?;
    let windows = window_list::system_windows().map_err(|error| lost(&error))?;
    let known = remembered
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get(id)
        .copied();
    let hwnd = match_window(&saved, title, known, &windows).into_result(&saved)?;
    if hwnd != saved.hwnd {
        remembered
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(id.to_owned(), hwnd);
        tracing::info!(
            window = id,
            found = format!("0x{hwnd:X}"),
            "the window has a new handle"
        );
    }
    let pid = window_list::owner(hwnd);
    let handle = HWND(hwnd as *mut _);

    // The path follows the card of the monitor the window is on now. Moving the window later
    // keeps the session: WGC copies between cards itself.
    // SAFETY: plain call; any handle is accepted.
    let monitor = unsafe { MonitorFromWindow(handle, MONITOR_DEFAULTTONEAREST) };
    let luid = displays::adapter_of_monitor(monitor)
        .ok()
        .flatten()
        .or_else(|| share.map(|share| (share.luid_low, share.luid_high)))
        .unwrap_or_default();

    let interop =
        windows::core::factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>().map_err(|error| lost(&error))?;
    // SAFETY: `handle` named a live window a moment ago. A window closed since then is an error.
    let item: GraphicsCaptureItem = unsafe { interop.CreateForWindow(handle) }.map_err(|error| {
        if error.code() == E_ACCESSDENIED {
            failure(
                source_error_code::PERMISSION_DENIED,
                format!("Windows does not let Bridge capture this window: {error}"),
            )
        } else {
            lost(&error)
        }
    })?;
    let mut running = start(&item, luid, cursor, sink, share, no_share, "the window was closed")?;
    tracing::info!(window = id, cursor, "window capture started");
    watch_window(
        id.to_owned(),
        hwnd,
        pid,
        sink.clone(),
        Arc::clone(&running.stop),
        Arc::clone(&running.gone),
        running.take_probe(),
    );
    Ok(WindowCapture { _running: running })
}

/// A still window delivers no frames, and a closed one may not fire `Closed` before its handle is
/// reused. So the handle is checked every second: when it is gone or belongs to another process,
/// the session fails with `device_lost` and the manager looks for the window again.
fn watch_window(
    id: String,
    hwnd: usize,
    pid: u32,
    sink: LiveSink,
    stop: Arc<AtomicBool>,
    gone: Arc<AtomicBool>,
    probe: Option<DeviceProbe>,
) {
    let spawned = std::thread::Builder::new()
        .name("window-watch".to_owned())
        .spawn(move || {
            while !stop.load(Ordering::Relaxed) {
                std::thread::sleep(WATCH_INTERVAL);
                if stop.load(Ordering::Relaxed) || gone.load(Ordering::Acquire) {
                    break;
                }
                // After a driver reset WGC may stop calling back at all: look at the device too.
                if let Some(reason) = probe.as_ref().and_then(DeviceProbe::removed) {
                    mark_reset(&gone, &sink, &reason);
                    break;
                }
                if !window_list::still_owned(hwnd, pid) {
                    tracing::info!(window = %id, "the captured window is gone");
                    mark_lost(&gone, &sink, "the window was closed");
                    break;
                }
            }
        });
    if let Err(error) = spawned {
        tracing::warn!(%error, "cannot watch the window for closing");
    }
}
