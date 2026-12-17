//! Top-level windows of the desktop, for the window picker and for finding a saved window (D4).

use std::collections::HashMap;
use std::mem::size_of;

use bridge_contract::WindowInfo;
use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM, RECT};
use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute};
use windows::Win32::System::Threading::{
    GetCurrentProcessId, OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GA_ROOT, GWL_EXSTYLE, GWL_STYLE, GetAncestor, GetClassNameW, GetWindowLongPtrW, GetWindowRect,
    GetWindowTextW, GetWindowThreadProcessId, IsIconic, IsWindow, IsWindowVisible, WS_CHILD, WS_EX_TOOLWINDOW,
};
use windows::core::{BOOL, PWSTR};

use crate::window::{SystemWindow, picker_list};

/// Classes of the desktop and the taskbar: visible, titled, and never something to capture.
const SHELL_CLASSES: [&str; 4] = ["Progman", "WorkerW", "Shell_TrayWnd", "Shell_SecondaryTrayWnd"];

unsafe extern "system" fn collect(hwnd: HWND, data: LPARAM) -> BOOL {
    // SAFETY: `data` is the `Vec` that `handles` passed to `EnumWindows`, alive for the whole call.
    let handles = unsafe { &mut *(data.0 as *mut Vec<HWND>) };
    handles.push(hwnd);
    BOOL(1)
}

/// Every top-level window, front to back.
fn handles() -> windows::core::Result<Vec<HWND>> {
    let mut handles: Vec<HWND> = Vec::new();
    // SAFETY: the callback only pushes into `handles`, which outlives the call.
    unsafe { EnumWindows(Some(collect), LPARAM((&raw mut handles) as isize)) }?;
    Ok(handles)
}

fn class_of(hwnd: HWND) -> String {
    let mut buffer = [0_u16; 256];
    // SAFETY: the buffer is valid for writes of its length.
    let length = unsafe { GetClassNameW(hwnd, &mut buffer) };
    String::from_utf16_lossy(&buffer[..usize::try_from(length).unwrap_or(0)])
}

fn title_of(hwnd: HWND) -> String {
    let mut buffer = [0_u16; 512];
    // SAFETY: as above. For a window of another process this reads the stored text and does not
    // send `WM_GETTEXT`, so a hung program cannot block the list.
    let length = unsafe { GetWindowTextW(hwnd, &mut buffer) };
    String::from_utf16_lossy(&buffer[..usize::try_from(length).unwrap_or(0)])
}

fn pid_of(hwnd: HWND) -> u32 {
    let mut pid = 0_u32;
    // SAFETY: `pid` is valid for writes.
    unsafe { GetWindowThreadProcessId(hwnd, Some(&raw mut pid)) };
    pid
}

/// Lowercase file name of the program `pid` runs, `None` when the process cannot be opened
/// (a protected or elevated process, or one that just ended).
fn exe_of(pid: u32) -> Option<String> {
    // SAFETY: plain call; the handle is closed below.
    let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?;
    let mut buffer = [0_u16; 1024];
    let mut length = u32::try_from(buffer.len()).unwrap_or(u32::MAX);
    // SAFETY: the buffer holds `length` units and `length` is valid for reads and writes.
    let read =
        unsafe { QueryFullProcessImageNameW(process, PROCESS_NAME_WIN32, PWSTR(buffer.as_mut_ptr()), &raw mut length) };
    // SAFETY: pairs the `OpenProcess` above.
    let _ = unsafe { CloseHandle(process) };
    read.ok()?;
    let path = String::from_utf16_lossy(&buffer[..length as usize]);
    let name = path.rsplit(['\\', '/']).next().unwrap_or(&path).to_lowercase();
    (!name.is_empty()).then_some(name)
}

fn cloaked(hwnd: HWND) -> bool {
    let mut value = 0_u32;
    // SAFETY: `value` is valid for writes of the size passed.
    let read = unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED,
            (&raw mut value).cast(),
            u32::try_from(size_of::<u32>()).unwrap_or(u32::MAX),
        )
    };
    read.is_ok() && value != 0
}

/// Size of the window as WGC captures it: the frame without the shadow, in physical pixels
/// whatever the DPI awareness of Bridge. Falls back to the window rectangle.
fn size_of_window(hwnd: HWND) -> (u32, u32) {
    let mut rect = RECT::default();
    // SAFETY: `rect` is valid for writes of the size passed.
    let framed = unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            (&raw mut rect).cast(),
            u32::try_from(size_of::<RECT>()).unwrap_or(u32::MAX),
        )
    };
    if framed.is_err() {
        // SAFETY: `rect` is valid for writes.
        let _ = unsafe { GetWindowRect(hwnd, &raw mut rect) };
    }
    (
        u32::try_from(rect.right - rect.left).unwrap_or(0),
        u32::try_from(rect.bottom - rect.top).unwrap_or(0),
    )
}

/// Whether the window long `bits` has `flag` set.
fn has(bits: isize, flag: u32) -> bool {
    bits & isize::try_from(flag).unwrap_or(0) != 0
}

fn style(hwnd: HWND) -> (isize, isize) {
    // SAFETY: plain reads of window longs.
    unsafe { (GetWindowLongPtrW(hwnd, GWL_STYLE), GetWindowLongPtrW(hwnd, GWL_EXSTYLE)) }
}

/// The top-level windows of the desktop, front to back. Windows of a process that cannot be
/// opened are left out: without the program name the window could not be found again.
pub(super) fn system_windows() -> windows::core::Result<Vec<SystemWindow>> {
    let mut programs: HashMap<u32, Option<String>> = HashMap::new();
    let mut windows = Vec::new();
    for hwnd in handles()? {
        // SAFETY: plain call with a handle the enumeration just returned.
        if unsafe { GetAncestor(hwnd, GA_ROOT) } != hwnd {
            continue;
        }
        let (style, ex_style) = style(hwnd);
        if has(style, WS_CHILD.0) {
            continue;
        }
        let pid = pid_of(hwnd);
        let Some(exe) = programs.entry(pid).or_insert_with(|| exe_of(pid)).clone() else {
            continue;
        };
        let class = class_of(hwnd);
        let title = title_of(hwnd);
        // SAFETY: plain calls with a handle the enumeration just returned.
        let (visible, minimized) = unsafe { (IsWindowVisible(hwnd).as_bool(), IsIconic(hwnd).as_bool()) };
        let capturable = visible
            && !title.trim().is_empty()
            && !has(ex_style, WS_EX_TOOLWINDOW.0)
            && !SHELL_CLASSES.contains(&class.as_str())
            && !cloaked(hwnd);
        let (width, height) = size_of_window(hwnd);
        windows.push(SystemWindow {
            hwnd: hwnd.0 as usize,
            pid,
            exe,
            class,
            title,
            capturable,
            minimized,
            width,
            height,
        });
    }
    Ok(windows)
}

/// Whether `hwnd` is still a window of process `pid`. A closed window, or its handle reused by
/// another program, is `false`.
pub(super) fn still_owned(hwnd: usize, pid: u32) -> bool {
    let hwnd = HWND(hwnd as *mut _);
    // SAFETY: plain calls; `IsWindow` accepts any value.
    unsafe { IsWindow(Some(hwnd)) }.as_bool() && pid_of(hwnd) == pid
}

/// The process that owns `hwnd` now.
pub(super) fn owner(hwnd: usize) -> u32 {
    pid_of(HWND(hwnd as *mut _))
}

/// What `windows.listed` carries.
pub(crate) fn list() -> Vec<WindowInfo> {
    match system_windows() {
        // SAFETY: plain call.
        Ok(windows) => picker_list(&windows, unsafe { GetCurrentProcessId() }),
        Err(error) => {
            tracing::warn!(%error, "cannot list windows");
            Vec::new()
        }
    }
}
