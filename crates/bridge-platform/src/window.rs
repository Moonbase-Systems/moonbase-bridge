//! Windows as capture sources (D4): the id Studio stores, the list it picks from, and how a saved
//! window is found again.
//!
//! A window handle does not survive a restart of its program, so the id also names the program
//! and the window class. Finding the window again never guesses: when several windows could be
//! the one, nothing is captured and the source fails with `window_ambiguous`. An empty element is
//! better on air than another window, such as another browser tab with private mail.
//!
//! Everything here is plain code with tests on every system. The Windows backend enumerates the
//! windows and hands them in as [`SystemWindow`].

use std::fmt;

use bridge_contract::{WindowInfo, source_error_code};

use crate::live::LiveError;

/// Every window id starts with this.
pub const WINDOW_ID_PREFIX: &str = "window:";

/// The parts of `window:{exe}:{class}:{hwnd}`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowId {
    /// File name of the program, lowercase, for example `chrome.exe`.
    pub exe: String,
    /// Window class, for example `Chrome_WidgetWin_1`.
    pub class: String,
    /// The window handle when the operator picked it.
    pub hwnd: usize,
}

impl WindowId {
    /// Reads an id. `exe` runs to the first `:`, `hwnd` follows the last one, and the class is
    /// everything between, because a class name may contain `:`.
    pub fn parse(id: &str) -> Option<Self> {
        let rest = id.strip_prefix(WINDOW_ID_PREFIX)?;
        let (exe, rest) = rest.split_once(':')?;
        let (class, hwnd) = rest.rsplit_once(':')?;
        let digits = hwnd.strip_prefix("0x").or_else(|| hwnd.strip_prefix("0X"))?;
        let hwnd = usize::from_str_radix(digits, 16).ok()?;
        if exe.is_empty() || class.is_empty() {
            return None;
        }
        Some(Self {
            exe: exe.to_owned(),
            class: class.to_owned(),
            hwnd,
        })
    }
}

impl fmt::Display for WindowId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "{WINDOW_ID_PREFIX}{}:{}:0x{:X}",
            self.exe, self.class, self.hwnd
        )
    }
}

/// One top-level window as the system reports it now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SystemWindow {
    /// The window handle.
    pub hwnd: usize,
    /// The process that owns it.
    pub pid: u32,
    /// File name of the program, lowercase.
    pub exe: String,
    /// Window class.
    pub class: String,
    /// Title now.
    pub title: String,
    /// Visible, not cloaked, not a tool window, with a title. Minimized windows count.
    pub capturable: bool,
    /// Minimized: it delivers no frames and Studio does not list it.
    pub minimized: bool,
    /// Size of the whole window in physical pixels, as captured.
    pub width: u32,
    /// See `width`.
    pub height: u32,
}

impl SystemWindow {
    fn same_program(&self, saved: &WindowId) -> bool {
        self.exe.eq_ignore_ascii_case(&saved.exe) && self.class.eq_ignore_ascii_case(&saved.class)
    }

    /// The id Studio stores for this window.
    pub fn id(&self) -> WindowId {
        WindowId {
            exe: self.exe.to_lowercase(),
            class: self.class.clone(),
            hwnd: self.hwnd,
        }
    }
}

/// Which window a saved id names now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowMatch {
    /// This handle.
    Found(usize),
    /// This many windows could be the one, and the title does not decide.
    Ambiguous(usize),
    /// No window of that program and class.
    Missing,
}

/// Finds the saved window among `windows` (D4), never by guessing.
///
/// 1. The saved handle, then the one Bridge `remembered` from an earlier match, when it still
///    belongs to the same program and class. The title may have changed: a browser changes it with
///    every tab.
/// 2. Otherwise the capturable windows of the same program and class. One is the window. Of
///    several, the ones whose title equals `title`; exactly one is the window.
/// 3. Otherwise nothing: [`WindowMatch::Ambiguous`] with the number of candidates, or
///    [`WindowMatch::Missing`].
pub fn match_window(
    saved: &WindowId,
    title: Option<&str>,
    remembered: Option<usize>,
    windows: &[SystemWindow],
) -> WindowMatch {
    for handle in std::iter::once(saved.hwnd).chain(remembered) {
        if windows
            .iter()
            .any(|window| window.hwnd == handle && window.same_program(saved))
        {
            return WindowMatch::Found(handle);
        }
    }
    let candidates: Vec<&SystemWindow> = windows
        .iter()
        .filter(|window| window.capturable && window.same_program(saved))
        .collect();
    match candidates.as_slice() {
        [] => WindowMatch::Missing,
        [only] => WindowMatch::Found(only.hwnd),
        several => {
            let titled: Vec<&&SystemWindow> = several
                .iter()
                .filter(|window| title.is_some_and(|title| window.title == title))
                .collect();
            match titled.as_slice() {
                [only] => WindowMatch::Found(only.hwnd),
                _ => WindowMatch::Ambiguous(several.len()),
            }
        }
    }
}

impl WindowMatch {
    /// The handle, or the `source.error` the source fails with.
    pub fn into_result(self, saved: &WindowId) -> Result<usize, LiveError> {
        match self {
            Self::Found(hwnd) => Ok(hwnd),
            Self::Missing => Err(LiveError {
                code: source_error_code::DEVICE_LOST,
                message: format!("no window of {} ({})", saved.exe, saved.class),
            }),
            Self::Ambiguous(count) => Err(LiveError {
                code: source_error_code::WINDOW_AMBIGUOUS,
                message: format!("{count} windows of {} match and none has the saved title", saved.exe),
            }),
        }
    }
}

/// What `windows.listed` shows Studio: capturable windows that are not minimized and not
/// Bridge's own, in the order the system gave them (front to back).
pub fn picker_list(windows: &[SystemWindow], own_pid: u32) -> Vec<WindowInfo> {
    windows
        .iter()
        .filter(|window| window.capturable && !window.minimized && window.pid != own_pid && !window.exe.is_empty())
        .map(|window| WindowInfo {
            id: window.id().to_string(),
            title: window.title.clone(),
            app: window.exe.to_lowercase(),
            width: window.width,
            height: window.height,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    fn window(hwnd: usize, exe: &str, class: &str, title: &str) -> SystemWindow {
        SystemWindow {
            hwnd,
            pid: 100,
            exe: exe.to_owned(),
            class: class.to_owned(),
            title: title.to_owned(),
            capturable: true,
            minimized: false,
            width: 1280,
            height: 720,
        }
    }

    fn chrome(hwnd: usize, title: &str) -> SystemWindow {
        window(hwnd, "chrome.exe", "Chrome_WidgetWin_1", title)
    }

    fn saved(hwnd: usize) -> WindowId {
        WindowId {
            exe: "chrome.exe".to_owned(),
            class: "Chrome_WidgetWin_1".to_owned(),
            hwnd,
        }
    }

    #[test]
    fn the_same_handle_is_the_window_even_with_another_title() {
        let windows = [chrome(0x10, "Inbox"), chrome(0x20, "News")];
        assert_eq!(
            match_window(&saved(0x10), Some("Docs"), None, &windows),
            WindowMatch::Found(0x10)
        );
    }

    #[test]
    fn a_new_handle_with_one_candidate_is_the_window() {
        let windows = [
            chrome(0x30, "Docs"),
            window(0x40, "code.exe", "Chrome_WidgetWin_1", "Docs"),
        ];
        assert_eq!(
            match_window(&saved(0x10), Some("Something else"), None, &windows),
            WindowMatch::Found(0x30)
        );
    }

    #[test]
    fn of_three_chrome_windows_the_one_with_the_saved_title_is_the_window() {
        let windows = [chrome(0x31, "Inbox"), chrome(0x32, "Docs"), chrome(0x33, "News")];
        assert_eq!(
            match_window(&saved(0x10), Some("Docs"), None, &windows),
            WindowMatch::Found(0x32)
        );
    }

    #[test]
    fn three_chrome_windows_without_the_saved_title_are_ambiguous() {
        let windows = [chrome(0x31, "Inbox"), chrome(0x32, "Mail"), chrome(0x33, "News")];
        assert_eq!(
            match_window(&saved(0x10), Some("Docs"), None, &windows),
            WindowMatch::Ambiguous(3)
        );
    }

    #[test]
    fn no_window_of_the_program_is_missing() {
        let windows = [window(0x50, "notepad.exe", "Notepad", "Untitled")];
        assert_eq!(
            match_window(&saved(0x10), Some("Docs"), None, &windows),
            WindowMatch::Missing
        );
    }

    #[test]
    fn a_handle_reused_by_another_program_is_not_the_window() {
        let windows = [window(0x10, "notepad.exe", "Notepad", "Docs")];
        assert_eq!(
            match_window(&saved(0x10), Some("Docs"), None, &windows),
            WindowMatch::Missing
        );
    }

    #[test]
    fn a_remembered_handle_wins_over_searching() {
        let windows = [chrome(0x31, "Inbox"), chrome(0x32, "Mail")];
        assert_eq!(
            match_window(&saved(0x10), Some("Docs"), Some(0x32), &windows),
            WindowMatch::Found(0x32)
        );
    }

    #[test]
    fn hidden_windows_of_the_same_class_are_not_candidates() {
        let mut hidden = chrome(0x60, "");
        hidden.capturable = false;
        let windows = [hidden.clone(), hidden, chrome(0x31, "Inbox")];
        assert_eq!(
            match_window(&saved(0x10), Some("Docs"), None, &windows),
            WindowMatch::Found(0x31)
        );
    }

    #[test]
    fn two_candidates_with_the_saved_title_are_ambiguous() {
        let windows = [chrome(0x31, "Docs"), chrome(0x32, "Docs")];
        assert_eq!(
            match_window(&saved(0x10), Some("Docs"), None, &windows),
            WindowMatch::Ambiguous(2)
        );
    }

    #[test]
    fn without_a_saved_title_two_candidates_are_ambiguous() {
        let windows = [chrome(0x31, "Docs"), chrome(0x32, "Mail")];
        assert_eq!(
            match_window(&saved(0x10), None, None, &windows),
            WindowMatch::Ambiguous(2)
        );
    }

    #[test]
    fn program_and_class_ignore_case() {
        let windows = [window(0x31, "Chrome.EXE", "chrome_widgetwin_1", "Docs")];
        assert_eq!(
            match_window(&saved(0x10), Some("Docs"), None, &windows),
            WindowMatch::Found(0x31)
        );
    }

    #[test]
    fn a_minimized_window_is_still_found() {
        let mut minimized = chrome(0x31, "Docs");
        minimized.minimized = true;
        assert_eq!(
            match_window(&saved(0x10), Some("Docs"), None, &[minimized]),
            WindowMatch::Found(0x31)
        );
    }

    #[test]
    fn ids_round_trip() {
        let id = saved(0x1A_2B3C);
        let text = id.to_string();
        assert_eq!(text, "window:chrome.exe:Chrome_WidgetWin_1:0x1A2B3C");
        assert_eq!(WindowId::parse(&text), Some(id));
    }

    #[test]
    fn a_class_may_contain_colons() {
        assert_eq!(
            WindowId::parse("window:app.exe:Qt:Window:Class:0xFF"),
            Some(WindowId {
                exe: "app.exe".to_owned(),
                class: "Qt:Window:Class".to_owned(),
                hwnd: 0xFF,
            })
        );
    }

    #[test]
    fn malformed_ids_are_rejected() {
        for id in [
            "chrome.exe:Chrome_WidgetWin_1:0x10",
            "window:chrome.exe:Chrome_WidgetWin_1:0xZZ",
            "window:chrome.exe:Chrome_WidgetWin_1:16",
            "window:chrome.exe:0x10",
            "window::Class:0x10",
            "",
        ] {
            assert_eq!(WindowId::parse(id), None, "{id}");
        }
    }

    #[test]
    fn the_picker_lists_only_visible_windows_of_other_programs() {
        let mut minimized = chrome(0x2, "Minimized");
        minimized.minimized = true;
        let mut untitled = chrome(0x3, "");
        untitled.capturable = false;
        let mut own = window(0x4, "moonbase-bridge.exe", "ConsoleWindowClass", "Bridge");
        own.pid = 7;
        let list = picker_list(&[chrome(0x1, "Docs"), minimized, untitled, own], 7);
        assert_eq!(
            list,
            vec![WindowInfo {
                id: "window:chrome.exe:Chrome_WidgetWin_1:0x1".to_owned(),
                title: "Docs".to_owned(),
                app: "chrome.exe".to_owned(),
                width: 1280,
                height: 720,
            }]
        );
    }

    #[test]
    fn missing_and_ambiguous_become_source_errors() {
        let id = saved(0x10);
        assert_eq!(WindowMatch::Found(0x10).into_result(&id), Ok(0x10));
        assert_eq!(
            WindowMatch::Missing.into_result(&id).map_err(|error| error.code),
            Err(source_error_code::DEVICE_LOST)
        );
        let ambiguous = WindowMatch::Ambiguous(3).into_result(&id).expect_err("ambiguous");
        assert_eq!(ambiguous.code, source_error_code::WINDOW_AMBIGUOUS);
        assert!(ambiguous.message.contains('3'), "{}", ambiguous.message);
    }
}
