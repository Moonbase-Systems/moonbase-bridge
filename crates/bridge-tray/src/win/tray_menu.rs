//! `HMENU` from menu entries, and back for tests.

use std::io;

use windows::Win32::UI::WindowsAndMessaging::{
    CreatePopupMenu, DestroyMenu, GetMenuItemCount, GetMenuItemInfoW, HMENU, InsertMenuItemW, MENU_ITEM_STATE,
    MENUITEMINFOW, MFS_CHECKED, MFS_DEFAULT, MFS_DISABLED, MFT_SEPARATOR, MFT_STRING, MIIM_FTYPE, MIIM_ID, MIIM_STATE,
    MIIM_STRING,
};

use crate::menu::Entry;

/// Builds a popup menu; the caller destroys it.
pub fn build(entries: &[Entry]) -> io::Result<HMENU> {
    // SAFETY: plain call; the menu is destroyed below on failure or by the caller.
    let menu = unsafe { CreatePopupMenu() }.map_err(io::Error::other)?;
    for (position, entry) in entries.iter().enumerate() {
        if let Err(error) = insert(menu, position, entry) {
            // SAFETY: the menu was created above and is not used again.
            let _ = unsafe { DestroyMenu(menu) };
            return Err(error);
        }
    }
    Ok(menu)
}

/// Inserts one entry at `position`.
fn insert(menu: HMENU, position: usize, entry: &Entry) -> io::Result<()> {
    let mut state = MENU_ITEM_STATE(0);
    if !entry.enabled {
        state |= MFS_DISABLED;
    }
    if entry.checked {
        state |= MFS_CHECKED;
    }
    if entry.default {
        state |= MFS_DEFAULT;
    }
    let mut label: Vec<u16> = entry.label.encode_utf16().chain(std::iter::once(0)).collect();
    let mut item = MENUITEMINFOW {
        cbSize: u32::try_from(size_of::<MENUITEMINFOW>()).unwrap_or(0),
        fMask: MIIM_FTYPE | MIIM_STATE | MIIM_ID | MIIM_STRING,
        fType: if entry.separator { MFT_SEPARATOR } else { MFT_STRING },
        fState: state,
        wID: u32::from(entry.id.unwrap_or(0)),
        ..Default::default()
    };
    if !entry.separator {
        item.dwTypeData = windows::core::PWSTR(label.as_mut_ptr());
    }
    let index = u32::try_from(position).map_err(io::Error::other)?;
    // SAFETY: `item` is fully initialised and `label` outlives the call; the system copies the text.
    unsafe { InsertMenuItemW(menu, index, true, &raw const item) }.map_err(io::Error::other)
}

/// Reads a menu back into entries (Windows reports separators as disabled).
pub fn read_back(menu: HMENU) -> Vec<Entry> {
    // SAFETY: plain call on a menu handle.
    let count = unsafe { GetMenuItemCount(Some(menu)) };
    let mut out = Vec::new();
    for position in 0..u32::try_from(count).unwrap_or(0) {
        let mut buffer = [0u16; 512];
        let mut item = MENUITEMINFOW {
            cbSize: u32::try_from(size_of::<MENUITEMINFOW>()).unwrap_or(0),
            fMask: MIIM_FTYPE | MIIM_STATE | MIIM_ID | MIIM_STRING,
            dwTypeData: windows::core::PWSTR(buffer.as_mut_ptr()),
            cch: 511,
            ..Default::default()
        };
        // SAFETY: `item` points at `buffer`, which holds `cch` + 1 units and outlives the call.
        if unsafe { GetMenuItemInfoW(menu, position, true, &raw mut item) }.is_err() {
            continue;
        }
        let length = (item.cch as usize).min(511);
        let separator = item.fType.0 & MFT_SEPARATOR.0 != 0;
        out.push(Entry {
            id: if item.wID == 0 {
                None
            } else {
                u16::try_from(item.wID).ok()
            },
            label: if separator {
                String::new()
            } else {
                String::from_utf16_lossy(&buffer[..length])
            },
            enabled: item.fState.0 & MFS_DISABLED.0 == 0,
            checked: item.fState.0 & MFS_CHECKED.0 != 0,
            default: item.fState.0 & MFS_DEFAULT.0 != 0,
            separator,
        });
    }
    out
}
