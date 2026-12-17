//! Displays the desktop uses now. The id is the monitor device path (D3): `HMONITOR` changes
//! after a restart, the path does not.

use std::mem::size_of;

use bridge_contract::{Device, DeviceKind, VideoMode};
use windows::Win32::Devices::Display::{
    DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME, DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME, DISPLAYCONFIG_MODE_INFO,
    DISPLAYCONFIG_MODE_INFO_TYPE_SOURCE, DISPLAYCONFIG_PATH_INFO, DISPLAYCONFIG_SOURCE_DEVICE_NAME,
    DISPLAYCONFIG_TARGET_DEVICE_NAME, DisplayConfigGetDeviceInfo, GetDisplayConfigBufferSizes, QDC_ONLY_ACTIVE_PATHS,
    QueryDisplayConfig,
};
use windows::Win32::Foundation::{ERROR_INSUFFICIENT_BUFFER, ERROR_SUCCESS, LPARAM, RECT, WIN32_ERROR};
use windows::Win32::Graphics::Gdi::{EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFOEXW};
use windows::core::BOOL;

use super::{device, wide};

fn check(code: WIN32_ERROR) -> windows::core::Result<()> {
    if code == ERROR_SUCCESS {
        Ok(())
    } else {
        Err(windows::core::Error::from(code))
    }
}

/// Reads the active display paths. The configuration can change between the size query and the
/// read, which is `ERROR_INSUFFICIENT_BUFFER`, so it retries a few times.
fn query() -> windows::core::Result<(Vec<DISPLAYCONFIG_PATH_INFO>, Vec<DISPLAYCONFIG_MODE_INFO>)> {
    let mut last = windows::core::Error::empty();
    for _ in 0..4 {
        let (mut paths, mut modes) = (0_u32, 0_u32);
        // SAFETY: both counters are valid for writes.
        check(unsafe { GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &raw mut paths, &raw mut modes) })?;
        let mut path_buffer = vec![DISPLAYCONFIG_PATH_INFO::default(); paths as usize];
        let mut mode_buffer = vec![DISPLAYCONFIG_MODE_INFO::default(); modes as usize];
        // SAFETY: the buffers hold the number of elements passed beside them, and the counters
        // are valid for reads and writes.
        let code = unsafe {
            QueryDisplayConfig(
                QDC_ONLY_ACTIVE_PATHS,
                &raw mut paths,
                path_buffer.as_mut_ptr(),
                &raw mut modes,
                mode_buffer.as_mut_ptr(),
                None,
            )
        };
        if code == ERROR_INSUFFICIENT_BUFFER {
            last = windows::core::Error::from(code);
            continue;
        }
        check(code)?;
        path_buffer.truncate(paths as usize);
        mode_buffer.truncate(modes as usize);
        return Ok((path_buffer, mode_buffer));
    }
    Err(last)
}

pub(super) fn list() -> windows::core::Result<Vec<Device>> {
    let (paths, modes) = query()?;
    let mut devices = Vec::new();
    for path in &paths {
        // SAFETY: a path from `QueryDisplayConfig` has its source mode index in this union member
        // unless the virtual-mode flag is set, which `QDC_ONLY_ACTIVE_PATHS` does not request.
        let source_index = unsafe { path.sourceInfo.Anonymous.modeInfoIdx } as usize;
        let Some(mode) = modes.get(source_index).filter(|mode| {
            mode.infoType == DISPLAYCONFIG_MODE_INFO_TYPE_SOURCE
                && mode.id == path.sourceInfo.id
                && mode.adapterId.LowPart == path.sourceInfo.adapterId.LowPart
                && mode.adapterId.HighPart == path.sourceInfo.adapterId.HighPart
        }) else {
            continue;
        };
        // SAFETY: `infoType` says this union member is the source mode.
        let source = unsafe { mode.Anonymous.sourceMode };
        let mut name = DISPLAYCONFIG_TARGET_DEVICE_NAME::default();
        name.header.r#type = DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME;
        name.header.size = u32::try_from(size_of::<DISPLAYCONFIG_TARGET_DEVICE_NAME>()).unwrap_or(u32::MAX);
        name.header.adapterId = path.targetInfo.adapterId;
        name.header.id = path.targetInfo.id;
        // SAFETY: `name` is a full request packet whose header says its size and kind.
        let code = unsafe { DisplayConfigGetDeviceInfo(&raw mut name.header) };
        if code != 0 {
            continue;
        }
        let device_path = wide(&name.monitorDevicePath);
        if device_path.is_empty() {
            continue;
        }
        let friendly = wide(&name.monitorFriendlyDeviceName);
        let friendly = if friendly.is_empty() {
            format!("Display {}", devices.len() + 1)
        } else {
            friendly
        };
        let rate = path.targetInfo.refreshRate;
        let frame_rate = (rate.Denominator != 0).then(|| f64::from(rate.Numerator) / f64::from(rate.Denominator));
        let mut display = device(
            DeviceKind::Display,
            device_path,
            format!("{friendly} ({}×{})", source.width, source.height),
            // The primary display sits at the origin of the desktop.
            source.position.x == 0 && source.position.y == 0,
        );
        display.video = Some(VideoMode {
            width: source.width,
            height: source.height,
            frame_rate,
        });
        devices.push(display);
    }
    Ok(devices)
}

struct Search {
    gdi_name: String,
    found: Option<HMONITOR>,
}
unsafe extern "system" fn visit(monitor: HMONITOR, _: HDC, _: *mut RECT, data: LPARAM) -> BOOL {
    // SAFETY: `data` is the `Search` that `find_monitor` passed to `EnumDisplayMonitors`,
    // alive for the whole enumeration.
    let search = unsafe { &mut *(data.0 as *mut Search) };
    let mut info = MONITORINFOEXW::default();
    info.monitorInfo.cbSize = u32::try_from(size_of::<MONITORINFOEXW>()).unwrap_or(u32::MAX);
    // SAFETY: `info` has the size its `cbSize` says; `MONITORINFOEXW` extends `MONITORINFO`.
    if unsafe { GetMonitorInfoW(monitor, (&raw mut info).cast()) }.as_bool() && wide(&info.szDevice) == search.gdi_name
    {
        search.found = Some(monitor);
        return BOOL(0);
    }
    BOOL(1)
}

/// The `HMONITOR` of the display whose monitor device path is `id` (D3). `None` when that
/// monitor is not connected. The handle is only good until the next display change, so it is
/// looked up whenever a session opens. Also the LUID of the adapter the display is connected to.
pub(super) fn find_monitor(id: &str) -> windows::core::Result<Option<(HMONITOR, (u32, i32))>> {
    let (paths, _) = query()?;
    let mut gdi_name = None;
    let mut luid = (0, 0);
    for path in &paths {
        let mut target = DISPLAYCONFIG_TARGET_DEVICE_NAME::default();
        target.header.r#type = DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME;
        target.header.size = u32::try_from(size_of::<DISPLAYCONFIG_TARGET_DEVICE_NAME>()).unwrap_or(u32::MAX);
        target.header.adapterId = path.targetInfo.adapterId;
        target.header.id = path.targetInfo.id;
        // SAFETY: `target` is a full request packet whose header says its size and kind.
        if unsafe { DisplayConfigGetDeviceInfo(&raw mut target.header) } != 0 || wide(&target.monitorDevicePath) != id {
            continue;
        }
        let mut source = DISPLAYCONFIG_SOURCE_DEVICE_NAME::default();
        source.header.r#type = DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME;
        source.header.size = u32::try_from(size_of::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>()).unwrap_or(u32::MAX);
        source.header.adapterId = path.sourceInfo.adapterId;
        source.header.id = path.sourceInfo.id;
        // SAFETY: as above.
        if unsafe { DisplayConfigGetDeviceInfo(&raw mut source.header) } == 0 {
            gdi_name = Some(wide(&source.viewGdiDeviceName));
            luid = (path.sourceInfo.adapterId.LowPart, path.sourceInfo.adapterId.HighPart);
        }
        break;
    }
    let Some(gdi_name) = gdi_name else {
        return Ok(None);
    };

    let mut search = Search { gdi_name, found: None };
    // SAFETY: the callback only touches `search`, which outlives the call.
    let _ = unsafe { EnumDisplayMonitors(None, None, Some(visit), LPARAM((&raw mut search) as isize)) };
    Ok(search.found.map(|monitor| (monitor, luid)))
}

/// The LUID of the adapter that drives `monitor`, matched by GDI device name. `None` when the
/// monitor is not among the active display paths.
pub(super) fn adapter_of_monitor(monitor: HMONITOR) -> windows::core::Result<Option<(u32, i32)>> {
    let mut info = MONITORINFOEXW::default();
    info.monitorInfo.cbSize = u32::try_from(size_of::<MONITORINFOEXW>()).unwrap_or(u32::MAX);
    // SAFETY: `info` has the size its `cbSize` says; `MONITORINFOEXW` extends `MONITORINFO`.
    if !unsafe { GetMonitorInfoW(monitor, (&raw mut info).cast()) }.as_bool() {
        return Ok(None);
    }
    let gdi_name = wide(&info.szDevice);
    let (paths, _) = query()?;
    for path in &paths {
        let mut source = DISPLAYCONFIG_SOURCE_DEVICE_NAME::default();
        source.header.r#type = DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME;
        source.header.size = u32::try_from(size_of::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>()).unwrap_or(u32::MAX);
        source.header.adapterId = path.sourceInfo.adapterId;
        source.header.id = path.sourceInfo.id;
        // SAFETY: `source` is a full request packet whose header says its size and kind.
        if unsafe { DisplayConfigGetDeviceInfo(&raw mut source.header) } == 0
            && wide(&source.viewGdiDeviceName) == gdi_name
        {
            return Ok(Some((
                path.sourceInfo.adapterId.LowPart,
                path.sourceInfo.adapterId.HighPart,
            )));
        }
    }
    Ok(None)
}
