//! Linux: the tray icon (`StatusNotifierItem` through `ksni`), notifications over D-Bus, the XDG
//! autostart entry, the HTTP client of the update check and the claim of a port by one Bridge.
//!
//! No tray host is normal (GNOME without the `AppIndicator` extension, a service without a
//! desktop, no session bus). Bridge then runs without an icon.

pub mod autostart;
pub mod http;
pub mod icon;
pub mod instance;
pub mod language;
pub mod system;
pub mod tray;
