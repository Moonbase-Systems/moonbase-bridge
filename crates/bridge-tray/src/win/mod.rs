//! Windows: the tray icon (`Shell_NotifyIconW`), the `WinRT` HTTP client and the registry.
//! Every `unsafe` block is a call into the system with the buffers it asks for.

#![allow(unsafe_code)]

pub mod http;
#[cfg(test)]
mod http_tests;
pub mod system;
#[cfg(test)]
mod system_tests;
pub mod tray;
pub mod tray_menu;
#[cfg(test)]
mod tray_tests;
