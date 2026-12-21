//! `HMENU` from menu entries, and back for tests.

use std::io;

use windows::Win32::UI::WindowsAndMessaging::HMENU;

use crate::menu::Entry;

/// Builds a popup menu; the caller destroys it.
pub fn build(entries: &[Entry]) -> io::Result<HMENU> {
    let _ = entries;
    Err(io::Error::other("not implemented"))
}

/// Reads a menu back into entries.
pub fn read_back(menu: HMENU) -> Vec<Entry> {
    let _ = menu;
    Vec::new()
}
