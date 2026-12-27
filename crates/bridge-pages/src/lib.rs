//! What Bridge and its browser helper share.
//!
//! [`address`] says which addresses a page may open, on every system. On Linux the pages run in a
//! program of their own, `moonbase-bridge-browser` (ADR-022): [`wire`] holds the messages between
//! the two and their socket, and [`frames`] the shared memory the pictures travel in.

pub mod address;
#[cfg(target_os = "linux")]
pub mod frames;
#[cfg(target_os = "linux")]
pub mod wire;

pub use address::{
    AddressError, MAX_ADDRESS_LEN, PageAddress, check_address, check_frame_address, is_page_address, points_at_bridge,
};
