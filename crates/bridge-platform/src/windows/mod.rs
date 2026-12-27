//! Windows: displays from `QueryDisplayConfig`, cameras from Media Foundation, audio endpoints
//! from `MMDevice`. Every `unsafe` block is a call into the system with the buffers it asks for.

#![allow(unsafe_code)]

mod audio;
mod audio_activate;
mod audio_capture;
mod audio_loopback;
mod audio_render;
mod audio_system;
mod audio_volume;
mod browser;
mod browser_guard;
#[cfg(test)]
mod browser_guard_tests;
#[cfg(test)]
mod browser_tests;
mod camera;
mod cameras;
mod capture;
mod displays;
mod hotkeys;
mod mmcss;
mod preview_gpu;
mod wasapi;
mod window_capture;
mod window_list;

use bridge_contract::{Device, DeviceKind};
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};
use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};

use crate::clock::stamp_age_ns;
use crate::{DeviceBackend, DeviceError, MediaClock};

/// Keeps COM initialized on this thread for as long as it lives.
struct Com(bool);

impl Com {
    fn init() -> Self {
        // SAFETY: plain initialization of the calling thread. `S_FALSE` and a thread that is
        // already initialized with another model are fine: only a success is paired with
        // `CoUninitialize`.
        let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        Self(hr.is_ok())
    }
}

impl Drop for Com {
    fn drop(&mut self) {
        if self.0 {
            // SAFETY: pairs the successful `CoInitializeEx` of `Com::init` on this thread.
            unsafe { CoUninitialize() };
        }
    }
}

/// The device lists of a Windows machine.
#[derive(Debug, Default)]
pub(crate) struct WindowsDevices {
    displays: Vec<Device>,
    cameras: Vec<Device>,
    audio: Vec<Device>,
    formats: camera::FormatCache,
}

impl DeviceBackend for WindowsDevices {
    fn list(&mut self) -> Result<Vec<Device>, DeviceError> {
        let _com = Com::init();
        let mut failures = Vec::new();
        keep("displays", displays::list(), &mut self.displays, &mut failures);
        keep("cameras", cameras::list(), &mut self.cameras, &mut failures);
        keep("audio", audio::list(), &mut self.audio, &mut failures);
        self.fill_camera_formats();
        let all: Vec<Device> = [&self.displays, &self.cameras, &self.audio]
            .into_iter()
            .flatten()
            .cloned()
            .collect();
        // Report only when nothing at all could be read; one failing kind keeps its old entries.
        if failures.len() == 3 {
            return Err(DeviceError(failures.join("; ")));
        }
        for failure in &failures {
            tracing::debug!(%failure, "one device kind kept its previous list");
        }
        Ok(all)
    }
}

impl WindowsDevices {
    /// Gives each camera the formats it captures, read once per camera (they open the device).
    fn fill_camera_formats(&mut self) {
        let ids: Vec<String> = self.cameras.iter().map(|camera| camera.id.to_string()).collect();
        self.formats
            .keep_only(&ids.iter().map(String::as_str).collect::<Vec<_>>());
        for camera in &mut self.cameras {
            if let Some(formats) = self.formats.formats(camera.id.as_ref()) {
                camera.video = formats.first().copied();
                camera.formats = Some(formats);
            }
        }
    }
}

fn keep(what: &str, result: windows::core::Result<Vec<Device>>, slot: &mut Vec<Device>, failures: &mut Vec<String>) {
    match result {
        Ok(devices) => *slot = devices,
        Err(error) => failures.push(format!("{what}: {error}")),
    }
}

fn device(kind: DeviceKind, id: String, name: String, is_default: bool) -> Device {
    Device {
        id: id.into(),
        kind,
        name,
        is_default,
        video: None,
        formats: None,
    }
}

/// Text up to the first NUL of a fixed `[u16]` buffer.
fn wide(buffer: &[u16]) -> String {
    let end = buffer.iter().position(|&unit| unit == 0).unwrap_or(buffer.len());
    String::from_utf16_lossy(&buffer[..end])
}

pub(crate) use audio_capture::WasapiSessions;
pub(crate) use audio_loopback::open as open_loopback;
pub(crate) use audio_render::WasapiOutputs;
pub(crate) use audio_volume::read as read_output_volume;
pub(crate) use capture::WindowsSessions;
pub(crate) use hotkeys::HotkeyThread;
pub(crate) use mmcss::Mmcss;
pub(crate) use window_list::list as list_windows;

/// A QPC stamp in 100 ns units on the [`MediaClock`]. WGC frames (`SystemRelativeTime`) and WASAPI
/// packets (`u64QPCPosition`) both carry such stamps, and `Instant` is QPC on Windows, so no
/// drift is added. Without a counter, the stamp is "now".
fn qpc_100ns_to_media_ns(stamp_100ns: i64) -> u64 {
    let (mut frequency, mut counter) = (0_i64, 0_i64);
    // SAFETY: both counters are valid for writes.
    let known = unsafe { QueryPerformanceFrequency(&raw mut frequency) }.is_ok()
        && unsafe { QueryPerformanceCounter(&raw mut counter) }.is_ok()
        && frequency > 0;
    if !known {
        return MediaClock::now_ns();
    }
    let now_ns = i128::from(counter) * 1_000_000_000 / i128::from(frequency);
    MediaClock::before_now(stamp_age_ns(now_ns, i128::from(stamp_100ns) * 100))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn qpc_now_is_media_clock_now() {
        let (mut frequency, mut counter) = (0_i64, 0_i64);
        // SAFETY: both counters are valid for writes.
        unsafe {
            QueryPerformanceFrequency(&raw mut frequency).unwrap();
            QueryPerformanceCounter(&raw mut counter).unwrap();
        }
        let stamp = i64::try_from(i128::from(counter) * 10_000_000 / i128::from(frequency)).unwrap();
        let converted = qpc_100ns_to_media_ns(stamp);
        let now = MediaClock::now_ns();
        assert!(now.abs_diff(converted) < 1_000_000, "{converted} against {now}");
    }
}
