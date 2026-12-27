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

/// One WebSocket that finished `hello`, for what Bridge keeps per connection. Never reused while
/// the server runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ConnectionId(pub(crate) u64);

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

    /// [`Application::handle`] with the connection the command came from. The transport calls
    /// this one; override it for a command that belongs to its connection.
    fn handle_from(
        &self,
        _connection: ConnectionId,
        command: ClientFrame,
    ) -> impl Future<Output = Result<(), ErrorPayload>> + Send {
        self.handle(command)
    }

    /// The connection closed, for whatever reason. Called once, after its last command.
    fn disconnected(&self, _connection: ConnectionId) {}
}
