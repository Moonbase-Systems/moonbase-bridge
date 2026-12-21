//! Icons of the tray.

use crate::api::IconState;

/// The `.ico` file of a state.
pub fn ico(state: IconState) -> &'static [u8] {
    let _ = state;
    &[]
}

/// Picks the entry of an `.ico` file: the smallest at least `size` pixels, else the largest.
pub fn pick(ico: &[u8], size: u32) -> Option<&[u8]> {
    let _ = (ico, size);
    None
}
