//! The menu as data: entries, clicks, icon state and tooltip.

use crate::api::{Command, IconState, Language, TrayView};

/// One line of the menu.
#[allow(clippy::struct_excessive_bools, reason = "flags map one to one to menu item flags")]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    /// Menu id; `None` for separators and disabled info lines.
    pub id: Option<u16>,
    /// Text.
    pub label: String,
    /// Clickable.
    pub enabled: bool,
    /// Shows a check mark.
    pub checked: bool,
    /// Bold default item.
    pub default: bool,
    /// A separator line, label ignored.
    pub separator: bool,
}

/// What the tray does with a click.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Click {
    /// Send the command.
    Send(Command),
    /// Ask Yes/No first, then send.
    Confirm {
        /// Question.
        text: String,
        /// Sent on Yes.
        then: Command,
    },
    /// Show an OK-only message and send nothing.
    Refuse {
        /// Message.
        text: String,
    },
}

/// The menu for a view.
pub fn entries(view: &TrayView, language: Language) -> Vec<Entry> {
    let _ = (view, language);
    Vec::new()
}

/// The command behind a menu id.
pub fn command_for(id: u16) -> Option<Command> {
    let _ = id;
    None
}

/// What a click on `command` does in `view`.
pub fn click(command: Command, view: &TrayView, language: Language) -> Click {
    let _ = (view, language);
    Click::Send(command)
}

/// Icon for a view: error, then live, then update, then normal.
pub fn icon_state(view: &TrayView) -> IconState {
    let _ = view;
    IconState::Normal
}

/// Tooltip: version line and status line, cut to 127 UTF-16 units.
pub fn tooltip(view: &TrayView, language: Language) -> String {
    let _ = (view, language);
    String::new()
}
