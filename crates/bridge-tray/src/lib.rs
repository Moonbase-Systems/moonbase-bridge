//! Tray icon, menu and one-click update of Moonbase Bridge.
//!
//! Everything except [`win`] is platform-neutral and tested on every system: the shared types
//! ([`api`]), the update core ([`version`], [`release`], [`fetch`], [`update`], [`schedule`],
//! [`download`], [`install`]), the menu model ([`lang`], [`menu`], [`text`], [`text_pl`]) and the
//! [`controller`]. The Windows tray, HTTP client and system access live in [`win`], the Linux ones
//! in `linux`.

pub mod api;
pub mod controller;
pub mod download;
pub mod fetch;
pub mod icon;
pub mod install;
pub mod lang;
#[cfg(target_os = "linux")]
pub mod linux;
pub mod menu;
pub mod release;
pub mod schedule;
pub mod text;
pub mod text_pl;
pub mod update;
pub mod version;
#[cfg(windows)]
pub mod win;

#[cfg(test)]
mod controller_tests;
