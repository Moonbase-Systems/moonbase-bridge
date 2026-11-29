//! Session stand-in until `bridge-session` exists.
//!
//! Every command after `hello` is `not_supported`. The snapshot is a connected session, an idle
//! publication, and no devices.

use std::future::Future;

use bridge_contract::{
    ClientFrame, DevicesChanged, ErrorCode, ErrorPayload, RtmpState, RtmpStatePayload, SessionState,
    SessionStatePayload,
};
use bridge_server::{Application, Snapshot};

pub(crate) struct StubApp {
    since: String,
}

impl StubApp {
    pub(crate) fn new(since: String) -> Self {
        Self { since }
    }
}

impl Application for StubApp {
    fn snapshot(&self) -> impl Future<Output = Snapshot> + Send {
        let since = self.since.clone();
        std::future::ready(Snapshot {
            session: SessionStatePayload {
                state: SessionState::Connected,
                revision: None,
                program_scene_id: None,
                error: None,
            },
            rtmp: RtmpStatePayload {
                state: RtmpState::Idle,
                since,
                error: None,
            },
            devices: DevicesChanged { devices: Vec::new() },
        })
    }

    fn handle(&self, command: ClientFrame) -> impl Future<Output = Result<(), ErrorPayload>> + Send {
        std::future::ready(Err(ErrorPayload {
            code: ErrorCode::NotSupported,
            message: format!("{} is not implemented yet", command_name(&command)),
            details: None,
        }))
    }
}

fn command_name(command: &ClientFrame) -> &'static str {
    match command {
        ClientFrame::Hello { .. } => "hello",
        ClientFrame::SessionLoad { .. } => "session.load",
        ClientFrame::ProjectUpdate { .. } => "project.update",
        ClientFrame::ProgramSetScene { .. } => "program.setScene",
        ClientFrame::StreamStart { .. } => "stream.start",
        ClientFrame::StreamStop { .. } => "stream.stop",
        ClientFrame::StreamPause { .. } => "stream.pause",
        ClientFrame::StreamResume { .. } => "stream.resume",
        ClientFrame::DevicesList { .. } => "devices.list",
    }
}

#[cfg(test)]
mod tests {
    use bridge_contract::{ClientFrame, Empty, ErrorCode, RtmpState, SessionState};

    use super::*;

    #[tokio::test]
    async fn snapshot_is_connected_and_idle() {
        let app = StubApp::new("2026-01-01T00:00:00Z".to_owned());
        let snapshot = app.snapshot().await;
        assert_eq!(snapshot.session.state, SessionState::Connected);
        assert!(snapshot.session.revision.is_none());
        assert!(snapshot.session.error.is_none());
        assert_eq!(snapshot.rtmp.state, RtmpState::Idle);
        assert_eq!(snapshot.rtmp.since, "2026-01-01T00:00:00Z");
        assert!(snapshot.rtmp.error.is_none());
        assert!(snapshot.devices.devices.is_empty());
    }

    #[tokio::test]
    async fn commands_are_not_supported_yet() {
        let app = StubApp::new("2026-01-01T00:00:00Z".to_owned());
        let error = app
            .handle(ClientFrame::StreamStart {
                id: "c-1".into(),
                payload: Empty {},
            })
            .await
            .expect_err("not supported");
        assert_eq!(error.code, ErrorCode::NotSupported);
        assert!(error.message.contains("stream.start"));
    }
}
