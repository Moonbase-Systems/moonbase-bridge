//! Application surface the transport calls. Command behavior lives outside this crate.

use std::future::Future;

use bridge_contract::{ClientFrame, DevicesChanged, ErrorPayload, RtmpStatePayload, SessionStatePayload};

/// Session, publication, and devices at one moment.
///
/// The transport sends this to the socket that just completed `hello`, as `session.state`,
/// `rtmp.state`, and `devices.changed`, in that order.
#[derive(Debug, Clone, PartialEq)]
pub struct Snapshot {
    /// Current session.
    pub session: SessionStatePayload,
    /// Current RTMP publication.
    pub rtmp: RtmpStatePayload,
    /// Current device list. Replaces whatever the client had.
    pub devices: DevicesChanged,
}

/// Behavior Bridge supplies to the transport.
///
/// `hello` never reaches [`Application::handle`]. The transport answers it and then asks for a
/// [`Snapshot`]. Later commands run one at a time.
pub trait Application: Send + Sync + 'static {
    /// State a client needs after `hello`.
    fn snapshot(&self) -> impl Future<Output = Snapshot> + Send;

    /// Run one command that arrived after a successful `hello`.
    ///
    /// `Ok` becomes `ack`. `Err` becomes `error` with the command's id. The socket stays open
    /// either way.
    fn handle(&self, command: ClientFrame) -> impl Future<Output = Result<(), ErrorPayload>> + Send;
}
