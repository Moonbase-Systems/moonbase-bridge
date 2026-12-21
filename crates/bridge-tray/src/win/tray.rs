//! The tray icon: a thread with a hidden window and a message loop.

use std::io;

use tokio::sync::mpsc::UnboundedSender;

use crate::api::{Command, Language, Notice, TrayView, Ui};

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

/// The running tray.
#[derive(Debug)]
pub struct Tray {
    alive: bool,
}

impl Tray {
    /// Starts the tray thread; fails when it does not report within 5 s.
    pub fn start(config: TrayConfig, initial: TrayView, commands: UnboundedSender<Command>) -> io::Result<Tray> {
        let _ = (config, initial, commands);
        Err(io::Error::other("not implemented"))
    }

    /// Shows a new view.
    pub fn set_view(&self, view: TrayView) {
        drop(view);
    }

    /// Shows a balloon.
    pub fn notify(&self, notice: Notice) {
        drop(notice);
    }

    /// True while the tray thread runs.
    pub fn is_alive(&self) -> bool {
        self.alive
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
    let _ = port;
    false
}
