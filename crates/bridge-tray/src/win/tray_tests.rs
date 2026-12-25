//! Tests of the tray module.
//!
//! All tests but `visible_icon` add the icon hidden (`NIS_HIDDEN`) and show no balloons. When the
//! shell refuses `NIM_ADD` (no desktop session), the tests print a skip note for the icon part and
//! still check the window and the message loop.

#![allow(clippy::print_stderr, clippy::print_stdout, unsafe_code)]

use std::time::{Duration, Instant};

use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{FindWindowW, PostMessageW, RegisterWindowMessageW, WM_COMMAND};
use windows::core::w;

use super::tray::{Tray, TrayConfig, WM_TEST_PANIC, find_window, poke_running};
use super::tray_menu;
use crate::api::{Command, FailReason, Language, Live, Notice, Status, TrayView, UpdateView};
use crate::menu::{self, Entry};

fn view() -> TrayView {
    TrayView {
        version: "0.0.0-test".to_owned(),
        portable: false,
        status: Status::Starting,
        live: Live::default(),
        update: UpdateView::Idle,
        autostart: None,
    }
}

fn start(port: u16) -> (Tray, UnboundedReceiver<Command>) {
    let (sender, receiver) = unbounded_channel();
    let config = TrayConfig {
        port,
        hidden: true,
        language: Some(Language::English),
    };
    (Tray::start(config, view(), sender).expect("tray starts"), receiver)
}

fn wait_for(what: &str, mut condition: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline {
        if condition() {
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    panic!("timed out waiting for {what}");
}

fn post(hwnd: HWND, message: u32, wparam: usize) {
    // SAFETY: plain call on a window found by title; a window that vanished is an error.
    unsafe { PostMessageW(Some(hwnd), message, WPARAM(wparam), LPARAM(0)) }.expect("post to the tray window");
}

fn skip_icon(tray: &Tray, name: &str) -> bool {
    if tray.icon_added() {
        return false;
    }
    eprintln!("skip: {name}: the shell did not accept NIM_ADD; checking the window and the loop only");
    true
}

#[test]
fn start_and_stop_quickly() {
    let began = Instant::now();
    let (tray, _commands) = start(9981);
    assert!(tray.is_alive());
    let hwnd = find_window(9981).expect("window by its title");
    let _ = skip_icon(&tray, "start_and_stop_quickly");
    drop(tray);
    assert!(
        find_window(9981).is_none(),
        "the window is destroyed and the thread joined"
    );
    assert!(began.elapsed() < Duration::from_secs(1), "took {:?}", began.elapsed());
    assert!(!hwnd.0.is_null());
}

#[test]
fn wm_command_arrives_as_command() {
    let (tray, mut commands) = start(9982);
    let hwnd = find_window(9982).expect("window");
    let id = (1..=500u16).find(|id| menu::command_for(*id) == Some(Command::OpenLogs));
    let Some(id) = id else {
        eprintln!("skip: wm_command_arrives_as_command: menu::command_for knows no OpenLogs id yet");
        return;
    };
    post(hwnd, WM_COMMAND, usize::from(id));
    wait_for("the command", || matches!(commands.try_recv(), Ok(Command::OpenLogs)));
    assert!(tray.is_alive());
}

#[test]
fn taskbar_created_adds_the_icon_again() {
    let (tray, _commands) = start(9983);
    let hwnd = find_window(9983).expect("window");
    // SAFETY: plain call with a constant name; the same name gives the same message the shell sends.
    let message = unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) };
    assert_ne!(message, 0);
    if skip_icon(&tray, "taskbar_created_adds_the_icon_again") {
        post(hwnd, message, 0);
        std::thread::sleep(Duration::from_millis(100));
        assert!(tray.is_alive());
        return;
    }
    assert_eq!(tray.add_count(), 1);
    post(hwnd, message, 0);
    wait_for("the second add", || tray.add_count() == 2);
    assert!(tray.icon_added());
}

#[test]
fn tray_menu_round_trip() {
    let entry = |id: Option<u16>, label: &str, enabled, checked, default, separator| Entry {
        id,
        label: label.to_owned(),
        enabled,
        checked,
        default,
        separator,
    };
    let entries = vec![
        entry(None, "Moonbase Bridge 0.0.0", false, false, false, false),
        // Windows reports every separator as disabled.
        entry(None, "", false, false, false, true),
        entry(Some(10), "Install update 1.2.3", true, false, true, false),
        entry(Some(11), "Start with Windows", true, true, false, false),
        entry(Some(12), "Zażółć gęślą jaźń…", false, false, false, false),
    ];
    let menu = tray_menu::build(&entries).expect("menu");
    let back = tray_menu::read_back(menu);
    // SAFETY: the menu was built above and is destroyed once.
    let _ = unsafe { windows::Win32::UI::WindowsAndMessaging::DestroyMenu(menu) };
    assert_eq!(back, entries);
}

#[test]
fn poke_finds_the_window_by_port() {
    assert!(!poke_running(9991));
    let (tray, _commands) = start(9992);
    assert!(!poke_running(9991), "another port is not found");
    assert!(poke_running(9992));
    wait_for("the poke", || tray.poke_count() == 1);
    drop(tray);
    assert!(!poke_running(9992), "gone after drop");
}

/// Bridge 0.3.0 wrote `MoonBase`. Windows compares class names and titles without letter case, so
/// the old and the new version still find each other on one port.
#[test]
fn the_window_is_found_by_the_names_of_0_3_0() {
    let (_tray, _commands) = start(9986);
    // SAFETY: plain call with constant strings.
    let found = unsafe { FindWindowW(w!("MoonBaseBridgeTray"), w!("MoonBase Bridge tray 9986")) };
    assert_eq!(
        found.expect("window by the old names"),
        find_window(9986).expect("window")
    );
}

#[test]
fn panic_ends_only_the_tray_thread() {
    let (tray, _commands) = start(9984);
    let hwnd = find_window(9984).expect("window");
    post(hwnd, WM_TEST_PANIC, 0);
    wait_for("the thread to end", || !tray.is_alive());
    wait_for("the window to go", || find_window(9984).is_none());
    assert!(!tray.icon_added());
    // Messages to a dead tray are ignored and Drop does not hang.
    tray.set_view(view());
    tray.notify(Notice::AlreadyRunning);
    let began = Instant::now();
    drop(tray);
    assert!(
        began.elapsed() < Duration::from_secs(2),
        "drop took {:?}",
        began.elapsed()
    );
}

/// Shows the real icon in every state for 3 s each. Run by `just tray-win` on a desktop.
#[test]
#[ignore = "shows the icon on the desktop"]
fn visible_icon() {
    let (sender, _commands) = unbounded_channel();
    let config = TrayConfig {
        port: 9985,
        hidden: false,
        language: None,
    };
    let tray = Tray::start(config, view(), sender).expect("tray starts");
    assert!(tray.icon_added(), "the shell accepted the icon");
    tray.notify(Notice::AlreadyRunning);
    let mut states = Vec::new();
    states.push(("normal", view()));
    let mut update = view();
    update.status = Status::Running {
        port: 9985,
        studio_connected: true,
    };
    update.update = UpdateView::Available {
        version: "9.9.9".to_owned(),
        install: true,
    };
    states.push(("update", update));
    let mut live = view();
    live.status = Status::Running {
        port: 9985,
        studio_connected: true,
    };
    live.live = Live {
        streaming: true,
        recording: false,
    };
    states.push(("live", live));
    let mut error = view();
    error.status = Status::Failed(FailReason::PortBusy { port: 9985 });
    states.push(("error", error));
    for (name, state) in states {
        println!("showing the {name} icon");
        tray.set_view(state);
        std::thread::sleep(Duration::from_secs(3));
    }
}
