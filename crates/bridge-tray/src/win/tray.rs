//! The tray icon: a thread with a hidden window and a message loop.
//!
//! The window is a top-level tool window that is never shown (message-only windows do not get the
//! `TaskbarCreated` broadcast). Every window procedure body runs inside `catch_unwind`: a panic in
//! an `extern "system"` function would abort the whole process and cut a stream, so a panic only
//! removes the icon and ends this thread.

use std::cell::{Cell, RefCell};
use std::ffi::c_void;
use std::io;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio::sync::mpsc::UnboundedSender;
use windows::Win32::Foundation::{ERROR_CLASS_ALREADY_EXISTS, GetLastError, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Globalization::GetUserDefaultUILanguage;
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForWindow, GetSystemMetricsForDpi, SetThreadDpiAwarenessContext,
};
use windows::Win32::UI::Shell::{
    NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_SHOWTIP, NIF_STATE, NIF_TIP, NIIF_ERROR, NIIF_INFO, NIIF_RESPECT_QUIET_TIME,
    NIM_ADD, NIM_DELETE, NIM_MODIFY, NIM_SETVERSION, NIS_HIDDEN, NOTIFY_ICON_DATA_FLAGS, NOTIFYICON_VERSION_4,
    NOTIFYICONDATAW, Shell_NotifyIconW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CREATESTRUCTW, ChangeWindowMessageFilterEx, CreateIconFromResourceEx, CreateWindowExW, DefWindowProcW, DestroyIcon,
    DestroyMenu, DestroyWindow, DispatchMessageW, FindWindowW, GWLP_USERDATA, GetMessageW, GetWindowLongPtrW, HICON,
    IDI_APPLICATION, IDYES, KillTimer, LR_DEFAULTCOLOR, LoadIconW, MB_DEFBUTTON2, MB_ICONWARNING, MB_OK,
    MB_SETFOREGROUND, MB_TOPMOST, MB_YESNO, MESSAGEBOX_STYLE, MSG, MSGFLT_ALLOW, MessageBoxW, PostMessageW,
    PostQuitMessage, RegisterClassExW, RegisterWindowMessageW, SM_CXSMICON, SetForegroundWindow, SetTimer,
    SetWindowLongPtrW, TPM_BOTTOMALIGN, TPM_RIGHTBUTTON, TrackPopupMenuEx, TranslateMessage, WM_APP, WM_CLOSE,
    WM_COMMAND, WM_CONTEXTMENU, WM_DESTROY, WM_DISPLAYCHANGE, WM_ENDSESSION, WM_NCCREATE, WM_NCDESTROY, WM_NULL,
    WM_QUERYENDSESSION, WM_SETTINGCHANGE, WM_TIMER, WNDCLASSEXW, WS_EX_TOOLWINDOW, WS_POPUP,
};
use windows::core::{PCWSTR, w};

use crate::api::{Command, IconState, Language, Notice, TrayView, Ui};
use crate::menu::{self, Click};
use crate::win::tray_menu;
use crate::{icon, lang};

/// Window message: callback of the notification icon.
const WM_ICON: u32 = WM_APP + 1;
/// Window message: a new view or notice waits in the channel.
const WM_WAKE: u32 = WM_APP + 2;
/// Window message: a second start found this Bridge.
const WM_POKE: u32 = WM_APP + 3;
/// Window message, tests only: panic inside the window procedure.
#[cfg(test)]
pub(crate) const WM_TEST_PANIC: u32 = WM_APP + 4;

/// Icon event of version 4: selected with the mouse (`WM_USER`) or with the keyboard (`WM_USER + 1`).
const ICON_SELECT: u32 = 0x400;
const ICON_KEY_SELECT: u32 = 0x401;

/// Timer that retries `NIM_ADD`.
const RETRY_TIMER: usize = 1;
/// Pause between two `NIM_ADD` retries, in milliseconds.
const RETRY_EVERY_MS: u32 = 2000;
/// How long the retries go on.
const RETRY_FOR: Duration = Duration::from_secs(60);
/// Longest wait for the thread to report and to end.
const START_TIMEOUT: Duration = Duration::from_secs(5);
const STOP_TIMEOUT: Duration = Duration::from_secs(2);
/// Window class name.
const CLASS_NAME: PCWSTR = w!("MoonBaseBridgeTray");
/// Title of message boxes.
const BOX_TITLE: PCWSTR = w!("MoonBase Bridge");
/// Fallback icon size when the DPI cannot be read.
const DEFAULT_ICON_SIZE: u32 = 16;

/// Settings of the tray.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TrayConfig {
    /// Port of this Bridge; part of the window title.
    pub port: u16,
    /// Add the icon hidden and show no balloons (smoke tests).
    pub hidden: bool,
    /// Forced language; `None` follows the user's UI language.
    pub language: Option<Language>,
}

/// What the app sends to the tray thread.
enum Msg {
    View(Box<TrayView>),
    Notice(Notice),
}

/// State shared between the handle and the thread.
#[derive(Debug, Default)]
struct Shared {
    hwnd: AtomicIsize,
    alive: AtomicBool,
    added: AtomicBool,
    adds: AtomicU32,
    pokes: AtomicU32,
}

/// The running tray.
#[derive(Debug)]
pub struct Tray {
    shared: Arc<Shared>,
    messages: Sender<Msg>,
    done: Mutex<Option<Receiver<()>>>,
    thread: Mutex<Option<std::thread::JoinHandle<()>>>,
}

/// Title of the window of the Bridge on `port`.
pub(crate) fn window_title(port: u16) -> Vec<u16> {
    format!("MoonBase Bridge tray {port}")
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect()
}

/// Finds the tray window of the Bridge on `port`.
pub(crate) fn find_window(port: u16) -> Option<HWND> {
    let title = window_title(port);
    // SAFETY: `title` is a null-terminated string that outlives the call.
    unsafe { FindWindowW(CLASS_NAME, PCWSTR(title.as_ptr())) }.ok()
}

fn hwnd_from(raw: isize) -> HWND {
    HWND(raw as *mut c_void)
}

impl Tray {
    /// Starts the tray thread; fails when it does not report within 5 s.
    pub fn start(config: TrayConfig, initial: TrayView, commands: UnboundedSender<Command>) -> io::Result<Tray> {
        let shared = Arc::new(Shared::default());
        let (messages, inbox) = mpsc::channel();
        let (ready_tx, ready_rx) = mpsc::channel::<io::Result<()>>();
        let (done_tx, done_rx) = mpsc::channel::<()>();
        let thread_shared = Arc::clone(&shared);
        let thread = std::thread::Builder::new().name("tray".to_owned()).spawn(move || {
            // The sender drops when the thread ends, which is the "done" signal.
            let _done = done_tx;
            run(config, initial, commands, inbox, &thread_shared, &ready_tx);
            thread_shared.alive.store(false, Ordering::Release);
        })?;
        match ready_rx.recv_timeout(START_TIMEOUT) {
            Ok(Ok(())) => Ok(Tray {
                shared,
                messages,
                done: Mutex::new(Some(done_rx)),
                thread: Mutex::new(Some(thread)),
            }),
            Ok(Err(error)) => {
                let _ = thread.join();
                Err(error)
            }
            Err(_) => Err(io::Error::other("the tray thread did not report in time")),
        }
    }

    /// Wakes the thread.
    fn wake(&self) {
        let raw = self.shared.hwnd.load(Ordering::Acquire);
        if raw != 0 {
            // SAFETY: plain call. A window that no longer exists is an error that is ignored.
            let _ = unsafe { PostMessageW(Some(hwnd_from(raw)), WM_WAKE, WPARAM(0), LPARAM(0)) };
        }
    }

    /// Shows a new view.
    pub fn set_view(&self, view: TrayView) {
        if self.messages.send(Msg::View(Box::new(view))).is_ok() {
            self.wake();
        }
    }

    /// Shows a balloon.
    pub fn notify(&self, notice: Notice) {
        if self.messages.send(Msg::Notice(notice)).is_ok() {
            self.wake();
        }
    }

    /// True while the tray thread runs.
    pub fn is_alive(&self) -> bool {
        self.shared.alive.load(Ordering::Acquire)
    }

    /// True when the icon is currently in the notification area.
    pub fn icon_added(&self) -> bool {
        self.shared.added.load(Ordering::Acquire)
    }

    /// How many times `NIM_ADD` succeeded.
    pub fn add_count(&self) -> u32 {
        self.shared.adds.load(Ordering::Acquire)
    }

    /// How many pokes of a second start arrived.
    pub fn poke_count(&self) -> u32 {
        self.shared.pokes.load(Ordering::Acquire)
    }
}

impl Drop for Tray {
    fn drop(&mut self) {
        let raw = self.shared.hwnd.load(Ordering::Acquire);
        if raw != 0 {
            // SAFETY: plain call. A window that is already gone (the thread ended) is an error that
            // is ignored.
            let _ = unsafe { PostMessageW(Some(hwnd_from(raw)), WM_CLOSE, WPARAM(0), LPARAM(0)) };
        }
        let done = self.done.get_mut().ok().and_then(Option::take);
        let finished = done.is_none_or(|done| {
            matches!(
                done.recv_timeout(STOP_TIMEOUT),
                Err(mpsc::RecvTimeoutError::Disconnected)
            )
        });
        let thread = self.thread.get_mut().ok().and_then(Option::take);
        if finished {
            if let Some(thread) = thread {
                let _ = thread.join();
            }
        } else {
            tracing::warn!("the tray thread did not stop within 2 s; leaving it");
        }
    }
}

impl Ui for Tray {
    fn set_view(&self, view: TrayView) {
        Tray::set_view(self, view);
    }

    fn notify(&self, notice: Notice) {
        Tray::notify(self, notice);
    }
}

/// Tells a running Bridge on `port` to show its "already running" balloon; true when found.
pub fn poke_running(port: u16) -> bool {
    let Some(hwnd) = find_window(port) else {
        return false;
    };
    // SAFETY: plain call; a window that vanished meanwhile is an error, reported as false.
    unsafe { PostMessageW(Some(hwnd), WM_POKE, WPARAM(0), LPARAM(0)) }.is_ok()
}

/// Everything the window procedure needs; only touched on the tray thread.
struct State {
    hwnd: Cell<HWND>,
    config: TrayConfig,
    language: Language,
    commands: UnboundedSender<Command>,
    inbox: Receiver<Msg>,
    view: RefCell<TrayView>,
    shared: Arc<Shared>,
    taskbar_created: u32,
    icon: Cell<HICON>,
    icon_owned: Cell<bool>,
    shown: Cell<IconState>,
    icon_size: Cell<u32>,
    added: Cell<bool>,
    retry_since: Cell<Option<Instant>>,
    in_menu: Cell<bool>,
}

/// Body of the tray thread.
fn run(
    config: TrayConfig,
    initial: TrayView,
    commands: UnboundedSender<Command>,
    inbox: Receiver<Msg>,
    shared: &Arc<Shared>,
    ready: &Sender<io::Result<()>>,
) {
    // SAFETY: plain calls on this new thread: DPI awareness for this thread only (the capture code
    // reports sizes, so the process stays unaware) and a single-threaded COM apartment for
    // `ShellExecuteW`.
    let com = unsafe {
        let _ = SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok()
    };
    // SAFETY: plain call with a constant name.
    let taskbar_created = unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) };
    let language = config.language.unwrap_or_else(|| {
        // SAFETY: plain call.
        lang::from_langid(unsafe { GetUserDefaultUILanguage() })
    });
    let state = Box::new(State {
        hwnd: Cell::new(HWND::default()),
        config,
        language,
        commands,
        inbox,
        view: RefCell::new(initial),
        shared: Arc::clone(shared),
        taskbar_created,
        icon: Cell::new(HICON::default()),
        icon_owned: Cell::new(false),
        shown: Cell::new(IconState::Normal),
        icon_size: Cell::new(DEFAULT_ICON_SIZE),
        added: Cell::new(false),
        retry_since: Cell::new(None),
        in_menu: Cell::new(false),
    });
    let hwnd = match create_window(config.port, &state) {
        Ok(hwnd) => hwnd,
        Err(error) => {
            let _ = ready.send(Err(error));
            if com {
                // SAFETY: balances the successful `CoInitializeEx` above.
                unsafe { CoUninitialize() };
            }
            return;
        }
    };
    state.hwnd.set(hwnd);
    shared.hwnd.store(hwnd.0 as isize, Ordering::Release);
    shared.alive.store(true, Ordering::Release);
    // A tray started by a process that is elevated or in a different integrity level than the
    // shell still gets the broadcast once the filter lets it through.
    // SAFETY: plain call on a window of this thread.
    let _ = unsafe { ChangeWindowMessageFilterEx(hwnd, taskbar_created, MSGFLT_ALLOW, None) };
    state.refresh_icon();
    state.add_icon();
    let _ = ready.send(Ok(()));

    let mut message = MSG::default();
    // SAFETY: `message` is valid for writes; messages of this thread are dispatched on it.
    while unsafe { GetMessageW(&raw mut message, None, 0, 0) }.0 > 0 {
        // SAFETY: the message came from the queue of this thread.
        unsafe {
            let _ = TranslateMessage(&raw const message);
            DispatchMessageW(&raw const message);
        }
    }
    shared.alive.store(false, Ordering::Release);
    shared.hwnd.store(0, Ordering::Release);
    // The loop also ends when the window procedure panicked: the window is still there.
    // SAFETY: the window belongs to this thread; an error means it is already destroyed.
    let _ = unsafe { DestroyWindow(hwnd) };
    state.remove_icon();
    state.free_icon();
    if com {
        // SAFETY: balances the successful `CoInitializeEx` above.
        unsafe { CoUninitialize() };
    }
}

/// Registers the class (once per process) and creates the hidden window.
fn create_window(port: u16, state: &State) -> io::Result<HWND> {
    // SAFETY: plain call; no module name means the executable.
    let instance = unsafe { GetModuleHandleW(None) }.map_err(io::Error::other)?;
    let class = WNDCLASSEXW {
        cbSize: u32::try_from(size_of::<WNDCLASSEXW>()).unwrap_or(0),
        lpfnWndProc: Some(window_proc),
        hInstance: instance.into(),
        lpszClassName: CLASS_NAME,
        ..Default::default()
    };
    // SAFETY: `class` is fully initialised and its name is a static string.
    if unsafe { RegisterClassExW(&raw const class) } == 0 {
        // SAFETY: plain call right after the failed one.
        if unsafe { GetLastError() } != ERROR_CLASS_ALREADY_EXISTS {
            return Err(io::Error::last_os_error());
        }
    }
    let title = window_title(port);
    // SAFETY: `title` outlives the call; `state` outlives the window (the thread destroys the window
    // before it drops the state) and is passed through `lpCreateParams`.
    let hwnd = unsafe {
        CreateWindowExW(
            WS_EX_TOOLWINDOW,
            CLASS_NAME,
            PCWSTR(title.as_ptr()),
            WS_POPUP,
            0,
            0,
            0,
            0,
            None,
            None,
            Some(instance.into()),
            Some(std::ptr::from_ref(state).cast::<c_void>()),
        )
    }
    .map_err(io::Error::other)?;
    Ok(hwnd)
}

/// Window procedure: never unwinds.
unsafe extern "system" fn window_proc(hwnd: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if message == WM_NCCREATE {
        // SAFETY: for this message `lparam` points at the `CREATESTRUCTW` of the window being created.
        let create = unsafe { &*(lparam.0 as *const CREATESTRUCTW) };
        // SAFETY: plain call on the new window; the pointer is the `State` given to `CreateWindowExW`.
        unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, create.lpCreateParams as isize) };
    }
    // SAFETY: plain call on this window.
    let raw = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const State;
    // SAFETY: the pointer is null or the `State` of this thread, which outlives the window.
    let Some(state) = (unsafe { raw.as_ref() }) else {
        // SAFETY: default handling of a message of this window.
        return unsafe { DefWindowProcW(hwnd, message, wparam, lparam) };
    };
    if let Ok(result) = catch_unwind(AssertUnwindSafe(|| state.handle(hwnd, message, wparam, lparam))) {
        result
    } else {
        tracing::error!("the tray window procedure panicked; removing the icon and ending the tray");
        let _ = catch_unwind(AssertUnwindSafe(|| state.panicked()));
        LRESULT(0)
    }
}

/// Low 16 bits.
fn loword(value: usize) -> u32 {
    u32::from(u16::try_from(value & 0xFFFF).unwrap_or(0))
}

/// Signed coordinate from the low or high 16 bits.
fn coordinate(value: usize, high: bool) -> i32 {
    let part = if high { (value >> 16) & 0xFFFF } else { value & 0xFFFF };
    i32::from(u16::try_from(part).unwrap_or(0).cast_signed())
}

/// Copies `text` into `target`, cut to leave room for the terminator, never inside a surrogate pair.
fn fill<const N: usize>(target: &mut [u16; N], text: &str) {
    let mut units: Vec<u16> = text.encode_utf16().collect();
    if units.len() > N - 1 {
        units.truncate(N - 1);
        if units.last().is_some_and(|unit| (0xD800..0xDC00).contains(unit)) {
            units.pop();
        }
    }
    target.fill(0);
    target[..units.len()].copy_from_slice(&units);
}

/// Title and text of a balloon.
///
/// TODO(lead, merge): switch to the Notice texts of `menu.rs`/`text.rs` once that function exists;
/// this placeholder only prints the notice.
fn notice_text(notice: &Notice, language: Language) -> (String, String) {
    let _ = language;
    ("MoonBase Bridge".to_owned(), format!("{notice:?}"))
}

/// Balloon icon flag by notice.
fn notice_flags(notice: &Notice) -> windows::Win32::UI::Shell::NOTIFY_ICON_INFOTIP_FLAGS {
    match notice {
        Notice::DownloadFailed { .. }
        | Notice::VerifyFailed { .. }
        | Notice::InstallFailed
        | Notice::StartFailed(_) => NIIF_ERROR | NIIF_RESPECT_QUIET_TIME,
        _ => NIIF_INFO | NIIF_RESPECT_QUIET_TIME,
    }
}

impl State {
    fn data(&self, flags: NOTIFY_ICON_DATA_FLAGS) -> NOTIFYICONDATAW {
        NOTIFYICONDATAW {
            cbSize: u32::try_from(size_of::<NOTIFYICONDATAW>()).unwrap_or(0),
            hWnd: self.hwnd.get(),
            uID: 1,
            uFlags: flags,
            ..Default::default()
        }
    }

    fn tooltip(&self) -> String {
        menu::tooltip(&self.view.borrow(), self.language)
    }

    /// Adds the icon (or tries; failure is never fatal) and starts the retry timer on failure.
    fn add_icon(&self) {
        let ok = self.try_add();
        if ok {
            self.retry_since.set(None);
            // SAFETY: plain call; no timer is an error that is ignored.
            let _ = unsafe { KillTimer(Some(self.hwnd.get()), RETRY_TIMER) };
        } else {
            tracing::warn!("the tray icon could not be added; retrying");
            if self.retry_since.get().is_none() {
                self.retry_since.set(Some(Instant::now()));
            }
            // SAFETY: plain call on a window of this thread.
            let _ = unsafe { SetTimer(Some(self.hwnd.get()), RETRY_TIMER, RETRY_EVERY_MS, None) };
        }
    }

    fn try_add(&self) -> bool {
        // A leftover icon of a dead explorer would make `NIM_ADD` fail, so delete first.
        let _ = self.delete_icon_call();
        let mut data = self.data(NIF_MESSAGE | NIF_ICON | NIF_TIP | NIF_SHOWTIP | NIF_STATE);
        data.uCallbackMessage = WM_ICON;
        data.hIcon = self.icon.get();
        data.dwStateMask = NIS_HIDDEN;
        if self.config.hidden {
            data.dwState = NIS_HIDDEN;
        }
        fill(&mut data.szTip, &self.tooltip());
        // SAFETY: `data` is fully initialised for this call and outlives it.
        let added = unsafe { Shell_NotifyIconW(NIM_ADD, &raw const data) }.as_bool();
        if added {
            data.Anonymous.uVersion = NOTIFYICON_VERSION_4;
            // SAFETY: as above.
            let _ = unsafe { Shell_NotifyIconW(NIM_SETVERSION, &raw const data) };
            self.shared.adds.fetch_add(1, Ordering::AcqRel);
        }
        self.added.set(added);
        self.shared.added.store(added, Ordering::Release);
        added
    }

    fn delete_icon_call(&self) -> bool {
        let data = self.data(NOTIFY_ICON_DATA_FLAGS(0));
        // SAFETY: `data` is initialised for this call and outlives it.
        unsafe { Shell_NotifyIconW(NIM_DELETE, &raw const data) }.as_bool()
    }

    fn remove_icon(&self) {
        if self.added.replace(false) {
            self.delete_icon_call();
        }
        self.shared.added.store(false, Ordering::Release);
    }

    /// Icon size for the DPI of the window.
    fn wanted_size(&self) -> u32 {
        // SAFETY: plain calls on a window of this thread.
        let size = unsafe {
            let dpi = GetDpiForWindow(self.hwnd.get());
            if dpi == 0 {
                0
            } else {
                GetSystemMetricsForDpi(SM_CXSMICON, dpi)
            }
        };
        u32::try_from(size)
            .ok()
            .filter(|size| *size > 0)
            .unwrap_or(DEFAULT_ICON_SIZE)
    }

    /// Creates the icon of the current state and size; the stock icon when there are no bytes.
    fn refresh_icon(&self) {
        let state = menu::icon_state(&self.view.borrow());
        let size = self.wanted_size();
        let old = (self.icon.get(), self.icon_owned.get());
        let bytes = icon::pick(icon::ico(state), size);
        let created = bytes.and_then(|bytes| {
            let length = u32::try_from(bytes.len()).ok()?;
            let pixels = i32::try_from(size).ok()?;
            // SAFETY: `bytes` is valid for `length` bytes; the system copies it into the icon.
            unsafe { CreateIconFromResourceEx(bytes, true, 0x0003_0000, pixels, pixels, LR_DEFAULTCOLOR) }
                .ok()
                .filter(|_| length > 0)
        });
        if let Some(icon) = created {
            self.icon.set(icon);
            self.icon_owned.set(true);
        } else {
            // SAFETY: plain call; the stock icon is shared and never destroyed.
            let stock = unsafe { LoadIconW(None, IDI_APPLICATION) }.unwrap_or_default();
            self.icon.set(stock);
            self.icon_owned.set(false);
        }
        self.shown.set(state);
        self.icon_size.set(size);
        if old.1 {
            // The old icon is replaced in the area by the caller first; destroying it afterwards is
            // fine because the shell keeps its own copy.
            // SAFETY: the icon was created here and is destroyed once.
            let _ = unsafe { DestroyIcon(old.0) };
        }
    }

    fn free_icon(&self) {
        if self.icon_owned.replace(false) {
            // SAFETY: the icon was created here and is destroyed once.
            let _ = unsafe { DestroyIcon(self.icon.get()) };
        }
    }

    /// Pushes icon and tooltip to the shell.
    fn modify(&self) {
        if !self.added.get() {
            return;
        }
        let mut data = self.data(NIF_ICON | NIF_TIP | NIF_SHOWTIP);
        data.hIcon = self.icon.get();
        fill(&mut data.szTip, &self.tooltip());
        // SAFETY: `data` is initialised for this call and outlives it.
        let _ = unsafe { Shell_NotifyIconW(NIM_MODIFY, &raw const data) };
    }

    fn balloon(&self, notice: &Notice) {
        if self.config.hidden || !self.added.get() {
            return;
        }
        let (title, text) = notice_text(notice, self.language);
        let mut data = self.data(NIF_INFO);
        data.dwInfoFlags = notice_flags(notice);
        fill(&mut data.szInfoTitle, &title);
        fill(&mut data.szInfo, &text);
        // SAFETY: `data` is initialised for this call and outlives it.
        let _ = unsafe { Shell_NotifyIconW(NIM_MODIFY, &raw const data) };
    }

    /// Takes everything the app has sent.
    fn drain(&self) {
        let mut changed = false;
        while let Ok(message) = self.inbox.try_recv() {
            match message {
                Msg::View(view) => {
                    *self.view.borrow_mut() = *view;
                    changed = true;
                }
                Msg::Notice(notice) => self.balloon(&notice),
            }
        }
        if changed {
            self.refresh_icon();
            self.modify();
        }
    }

    fn handle(&self, hwnd: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        match message {
            WM_ICON => {
                match loword(lparam.0.cast_unsigned()) {
                    ICON_SELECT | ICON_KEY_SELECT | WM_CONTEXTMENU => {
                        self.show_menu(coordinate(wparam.0, false), coordinate(wparam.0, true));
                    }
                    _ => {}
                }
                LRESULT(0)
            }
            WM_WAKE => {
                self.drain();
                LRESULT(0)
            }
            WM_POKE => {
                self.shared.pokes.fetch_add(1, Ordering::AcqRel);
                self.balloon(&Notice::AlreadyRunning);
                LRESULT(0)
            }
            WM_COMMAND => {
                if let Some(command) = u16::try_from(loword(wparam.0)).ok().and_then(menu::command_for) {
                    self.run_command(command);
                }
                LRESULT(0)
            }
            WM_TIMER if wparam.0 == RETRY_TIMER => {
                let expired = self.retry_since.get().is_none_or(|since| since.elapsed() > RETRY_FOR);
                if expired {
                    // SAFETY: plain call on a window of this thread.
                    let _ = unsafe { KillTimer(Some(hwnd), RETRY_TIMER) };
                } else if !self.added.get() {
                    self.refresh_icon();
                    self.add_icon();
                }
                LRESULT(0)
            }
            WM_SETTINGCHANGE | WM_DISPLAYCHANGE => {
                if self.wanted_size() != self.icon_size.get() {
                    self.refresh_icon();
                    self.modify();
                }
                // SAFETY: default handling of a message of this window.
                unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
            }
            WM_QUERYENDSESSION => LRESULT(1),
            WM_ENDSESSION => {
                if wparam.0 != 0 {
                    let _ = self.commands.send(Command::SessionEnding);
                }
                LRESULT(0)
            }
            WM_CLOSE => {
                self.remove_icon();
                // SAFETY: the window belongs to this thread.
                let _ = unsafe { DestroyWindow(hwnd) };
                LRESULT(0)
            }
            WM_DESTROY => {
                self.remove_icon();
                // SAFETY: plain call; ends the message loop of this thread.
                unsafe { PostQuitMessage(0) };
                LRESULT(0)
            }
            WM_NCDESTROY => {
                // SAFETY: plain call; nothing may reach the state after this.
                unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0) };
                // SAFETY: default handling of a message of this window.
                unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
            }
            m if m == self.taskbar_created && m != 0 => {
                // The shell restarted: its icons are gone, so add ours again and size it anew.
                self.added.set(false);
                self.refresh_icon();
                self.add_icon();
                LRESULT(0)
            }
            #[cfg(test)]
            WM_TEST_PANIC => panic!("injected panic in the tray window procedure"),
            // SAFETY: default handling of a message of this window.
            _ => unsafe { DefWindowProcW(hwnd, message, wparam, lparam) },
        }
    }

    /// After a panic: the icon goes, the loop ends, the thread ends. Bridge keeps serving.
    fn panicked(&self) {
        self.shared.alive.store(false, Ordering::Release);
        self.delete_icon_call();
        self.added.set(false);
        self.shared.added.store(false, Ordering::Release);
        // SAFETY: plain call; ends the message loop of this thread.
        unsafe { PostQuitMessage(0) };
    }

    /// Opens the menu at the anchor of the icon.
    fn show_menu(&self, x: i32, y: i32) {
        if self.in_menu.replace(true) {
            return;
        }
        let entries = menu::entries(&self.view.borrow().clone(), self.language);
        if let Ok(popup) = tray_menu::build(&entries) {
            let hwnd = self.hwnd.get();
            // SAFETY: plain calls on this thread's window and the menu built above. The window must
            // be in the foreground or the menu would not close on a click elsewhere; the `WM_NULL`
            // afterwards is the documented workaround for the menu staying open. The chosen item
            // arrives as `WM_COMMAND`.
            unsafe {
                let _ = SetForegroundWindow(hwnd);
                let _ = TrackPopupMenuEx(popup, (TPM_RIGHTBUTTON | TPM_BOTTOMALIGN).0, x, y, hwnd, None);
                let _ = PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0));
                let _ = DestroyMenu(popup);
            }
        }
        self.in_menu.set(false);
    }

    /// Confirms with the user where the menu says so, then sends the command.
    fn run_command(&self, command: Command) {
        let click = menu::click(command, &self.view.borrow().clone(), self.language);
        match click {
            Click::Send(command) => {
                let _ = self.commands.send(command);
            }
            Click::Confirm { text, then } => {
                let style = MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2 | MB_SETFOREGROUND | MB_TOPMOST;
                if self.message_box(&text, style) == IDYES.0 {
                    let _ = self.commands.send(then);
                }
            }
            Click::Refuse { text } => {
                self.message_box(&text, MB_OK | MB_ICONWARNING | MB_SETFOREGROUND | MB_TOPMOST);
            }
        }
    }

    fn message_box(&self, text: &str, style: MESSAGEBOX_STYLE) -> i32 {
        let text: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
        // SAFETY: `text` is null-terminated and outlives the call; the box runs its own loop, during
        // which this window procedure may be entered again (all state is in `Cell`s).
        unsafe { MessageBoxW(Some(self.hwnd.get()), PCWSTR(text.as_ptr()), BOX_TITLE, style) }.0
    }
}
