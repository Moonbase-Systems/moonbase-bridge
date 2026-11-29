//! HTTP and WebSocket transport for MoonBase Bridge.
//!
//! The process listens on `127.0.0.1`. `GET /health` identifies it. `GET /ws` carries
//! [`bridge_contract`] frames. This crate checks the browser `Origin`, the frame size, and the
//! handshake. It does not run the session, devices, or RTMP. That behavior is an [`Application`]
//! supplied by the executable.

mod app;
mod linger;
mod publisher;
mod server;
mod socket;

pub use app::{Application, Snapshot};
pub use publisher::Publisher;
pub use server::{BindError, Config, Connections, Server};
