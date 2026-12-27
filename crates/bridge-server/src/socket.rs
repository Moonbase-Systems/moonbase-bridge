//! One WebSocket: handshake, command replies, and event forwarding.
//!
//! Losing the socket does not call [`Application::handle`](crate::Application::handle) and does not
//! change the snapshot. It calls [`Application::disconnected`](crate::Application::disconnected),
//! which drops what belonged to the connection. A socket that falls behind its event queue is closed with `1008`.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use axum::Error;
use axum::extract::ws::{CloseFrame, Message, WebSocket};
use bridge_contract::{
    CLOSE_CONTRACT_MISMATCH, CONTRACT_VERSION, ClientFrame, ClientFrameError, ClientHello, Empty, ErrorCode,
    ErrorPayload, RequestId, ServerFrame, parse_client_frame,
};
use tokio::sync::watch;

use crate::app::{Application, ConnectionId};
use crate::publisher::Subscription;
use crate::server::AppState;

const CLOSE_GOING_AWAY: u16 = 1001;
const CLOSE_POLICY: u16 = 1008;
const CLOSE_TOO_BIG: u16 = 1009;

pub(crate) async fn run<A: Application>(mut socket: WebSocket, state: AppState<A>, origin: String) {
    let _open = OpenSocket::enter(&state.connections);
    tracing::info!(origin, "websocket opened");
    let mut shutdown = state.shutdown.clone();

    let mut payload = (*state.hello).clone();
    state.late_features.extend(&mut payload.capabilities.features);
    let hello = ServerFrame::BridgeHello { payload };
    if let Err(failure) = write_frames(&mut socket, &mut shutdown, None, &[hello]).await {
        explain(&mut socket, &origin, failure).await;
        return;
    }

    let Some(subscription) = until_subscribed(&mut socket, &state, &mut shutdown, &origin).await else {
        return;
    };
    let _connected = Connected {
        app: Arc::clone(&state.app),
        id: ConnectionId(subscription.id()),
    };
    forward(&mut socket, &state, &mut shutdown, subscription, &origin).await;
}

async fn until_subscribed<A: Application>(
    socket: &mut WebSocket,
    state: &AppState<A>,
    shutdown: &mut watch::Receiver<bool>,
    origin: &str,
) -> Option<Subscription> {
    loop {
        let message = tokio::select! {
            biased;
            _ = shutdown.changed() => {
                write_close(socket, CLOSE_GOING_AWAY, "shutdown").await;
                closed(origin, "shutdown");
                return None;
            }
            message = socket.recv() => message,
        };
        match handle_message(socket, state, shutdown, None, origin, message).await {
            Action::Continue => {}
            Action::Stop => return None,
            Action::Ready(subscription) => return Some(subscription),
        }
    }
}

async fn forward<A: Application>(
    socket: &mut WebSocket,
    state: &AppState<A>,
    shutdown: &mut watch::Receiver<bool>,
    mut subscription: Subscription,
    origin: &str,
) {
    let wake = subscription.wake_handle();
    loop {
        if subscription.is_lagged() {
            write_close(socket, CLOSE_POLICY, "client lagged").await;
            closed(origin, "client lagged");
            return;
        }

        let wake_up = tokio::select! {
            biased;
            _ = shutdown.changed() => Wake::Shutdown,
            () = wake.notified() => Wake::Lagged,
            event = subscription.rx.recv() => Wake::Event(event),
            message = socket.recv() => Wake::Socket(message),
        };

        match wake_up {
            Wake::Shutdown => {
                write_close(socket, CLOSE_GOING_AWAY, "shutdown").await;
                closed(origin, "shutdown");
                return;
            }
            Wake::Lagged => {
                write_close(socket, CLOSE_POLICY, "client lagged").await;
                closed(origin, "client lagged");
                return;
            }
            Wake::Event(None) => {
                if subscription.is_lagged() {
                    write_close(socket, CLOSE_POLICY, "client lagged").await;
                    closed(origin, "client lagged");
                } else {
                    closed(origin, "peer closed");
                }
                return;
            }
            Wake::Event(Some(frame)) => {
                if let Err(failure) = write_frames(socket, shutdown, Some(&subscription), &[frame]).await {
                    explain(socket, origin, failure).await;
                    return;
                }
            }
            Wake::Socket(message) => {
                match handle_message(socket, state, shutdown, Some(&mut subscription), origin, message).await {
                    Action::Continue => {}
                    Action::Stop => return,
                    Action::Ready(_) => {
                        tracing::error!(origin, "handshake produced a second subscription");
                        closed(origin, "internal");
                        return;
                    }
                }
            }
        }
    }
}

#[allow(
    clippy::large_enum_variant,
    reason = "a runtime stats frame carries the preview measurements"
)]
enum Wake {
    Shutdown,
    Lagged,
    Event(Option<ServerFrame>),
    Socket(Option<Result<Message, Error>>),
}

enum Action {
    Continue,
    Stop,
    Ready(Subscription),
}

async fn handle_message<A: Application>(
    socket: &mut WebSocket,
    state: &AppState<A>,
    shutdown: &mut watch::Receiver<bool>,
    mut subscription: Option<&mut Subscription>,
    origin: &str,
    message: Option<Result<Message, Error>>,
) -> Action {
    let message = match message {
        None => {
            closed(origin, "peer closed");
            return Action::Stop;
        }
        Some(Err(error)) => {
            if is_too_large(&error) {
                write_close(socket, CLOSE_TOO_BIG, "message too large").await;
                closed(origin, "message too large");
            } else {
                tracing::debug!(%error, origin, "websocket read failed");
                closed(origin, "peer closed");
            }
            return Action::Stop;
        }
        Some(Ok(message)) => message,
    };

    match message {
        Message::Ping(_) | Message::Pong(_) => Action::Continue,
        Message::Close(_) => {
            closed(origin, "peer closed");
            Action::Stop
        }
        Message::Binary(_) => {
            let frame = error_frame(
                None,
                ErrorPayload {
                    code: ErrorCode::InvalidFrame,
                    message: "frame must be a text message".to_owned(),
                    details: None,
                },
            );
            perform(
                socket,
                shutdown,
                origin,
                subscription.as_deref(),
                Step::Reply(vec![frame]),
            )
            .await
        }
        Message::Text(text) => {
            let step = match subscription.as_deref_mut() {
                Some(subscription) => on_text_after(state, subscription, origin, &text).await,
                None => on_text_before(state, origin, &text).await,
            };
            perform(socket, shutdown, origin, subscription.as_deref(), step).await
        }
    }
}

enum Step {
    Reply(Vec<ServerFrame>),
    Close {
        frames: Vec<ServerFrame>,
        code: u16,
        reason: &'static str,
    },
    Ready(Subscription, Vec<ServerFrame>),
}

async fn perform(
    socket: &mut WebSocket,
    shutdown: &mut watch::Receiver<bool>,
    origin: &str,
    subscription: Option<&Subscription>,
    step: Step,
) -> Action {
    match step {
        Step::Reply(frames) => match write_frames(socket, shutdown, subscription, &frames).await {
            Ok(()) => Action::Continue,
            Err(failure) => {
                explain(socket, origin, failure).await;
                Action::Stop
            }
        },
        Step::Close { frames, code, reason } => {
            if let Err(failure) = write_frames(socket, shutdown, subscription, &frames).await {
                explain(socket, origin, failure).await;
                return Action::Stop;
            }
            write_close(socket, code, reason).await;
            closed(origin, reason);
            Action::Stop
        }
        Step::Ready(ready, frames) => match write_frames(socket, shutdown, Some(&ready), &frames).await {
            Ok(()) => Action::Ready(ready),
            Err(failure) => {
                explain(socket, origin, failure).await;
                Action::Stop
            }
        },
    }
}

async fn on_text_before<A: Application>(state: &AppState<A>, origin: &str, text: &str) -> Step {
    let frame = match parse_client_frame(text.as_bytes()) {
        Ok(frame) => frame,
        Err(error) => return Step::Reply(vec![frame_error(error)]),
    };
    match frame {
        ClientFrame::Hello { id, payload } => greet_first(state, origin, id, payload).await,
        other => {
            let id = request_id(&other).clone();
            tracing::debug!(command = command_name(&other), %id, "command before hello");
            Step::Reply(vec![error_frame(Some(id), handshake_required())])
        }
    }
}

async fn on_text_after<A: Application>(
    state: &AppState<A>,
    subscription: &mut Subscription,
    origin: &str,
    text: &str,
) -> Step {
    if subscription.is_lagged() {
        return Step::Close {
            frames: Vec::new(),
            code: CLOSE_POLICY,
            reason: "client lagged",
        };
    }
    let frame = match parse_client_frame(text.as_bytes()) {
        Ok(frame) => frame,
        Err(error) => return Step::Reply(vec![frame_error(error)]),
    };
    match frame {
        ClientFrame::Hello { id, payload } => greet_again(state, subscription, origin, id, payload).await,
        other => dispatch(state, ConnectionId(subscription.id()), other).await,
    }
}

async fn greet_first<A: Application>(state: &AppState<A>, origin: &str, id: RequestId, payload: ClientHello) -> Step {
    if let Some(step) = reject_contract(&id, &payload) {
        return step;
    }
    tracing::info!(origin, client = %payload.client.name, version = %payload.client.version, "client hello");
    // Subscribe before reading the snapshot. An event published in between (an output report
    // does not take this lock) then arrives after the snapshot. The client may see a state twice,
    // never miss one.
    let (snapshot, subscription) = {
        let _guard = state.lock.lock().await;
        let subscription = state.publisher.register();
        let snapshot = state.app.snapshot().await;
        (snapshot, subscription)
    };
    Step::Ready(subscription, snapshot_frames(id, snapshot))
}

async fn greet_again<A: Application>(
    state: &AppState<A>,
    subscription: &mut Subscription,
    origin: &str,
    id: RequestId,
    payload: ClientHello,
) -> Step {
    if let Some(step) = reject_contract(&id, &payload) {
        return step;
    }
    tracing::info!(origin, client = %payload.client.name, version = %payload.client.version, "client hello");
    let snapshot = {
        let _guard = state.lock.lock().await;
        subscription.drain();
        state.app.snapshot().await
    };
    Step::Reply(snapshot_frames(id, snapshot))
}

fn reject_contract(id: &RequestId, payload: &ClientHello) -> Option<Step> {
    if CONTRACT_VERSION.is_compatible_with(payload.contract) {
        return None;
    }
    tracing::warn!(
        client_major = payload.contract.major,
        server_major = CONTRACT_VERSION.major,
        "contract mismatch"
    );
    Some(Step::Close {
        frames: vec![error_frame(
            Some(id.clone()),
            ErrorPayload {
                code: ErrorCode::ContractMismatch,
                message: format!(
                    "contract major {} is not compatible with {}",
                    payload.contract.major, CONTRACT_VERSION.major
                ),
                details: None,
            },
        )],
        code: CLOSE_CONTRACT_MISMATCH,
        reason: "contract mismatch",
    })
}

async fn dispatch<A: Application>(state: &AppState<A>, connection: ConnectionId, frame: ClientFrame) -> Step {
    let id = request_id(&frame).clone();
    tracing::debug!(command = command_name(&frame), %id, "command");
    let result = {
        let _guard = state.lock.lock().await;
        state.app.handle_from(connection, frame).await
    };
    match result {
        Ok(()) => Step::Reply(vec![ServerFrame::Ack { id, payload: Empty {} }]),
        Err(payload) => Step::Reply(vec![error_frame(Some(id), payload)]),
    }
}

fn snapshot_frames(id: RequestId, snapshot: crate::Snapshot) -> Vec<ServerFrame> {
    vec![
        ServerFrame::Ack { id, payload: Empty {} },
        ServerFrame::SessionState {
            payload: snapshot.session,
        },
        ServerFrame::RtmpState { payload: snapshot.rtmp },
        ServerFrame::DevicesChanged {
            payload: snapshot.devices,
        },
    ]
}

fn frame_error(error: ClientFrameError) -> ServerFrame {
    match error {
        ClientFrameError::Unreadable { message } => error_frame(
            None,
            ErrorPayload {
                code: ErrorCode::InvalidFrame,
                message,
                details: None,
            },
        ),
        ClientFrameError::Rejected { id, payload } => error_frame(id, payload),
    }
}

fn handshake_required() -> ErrorPayload {
    ErrorPayload {
        code: ErrorCode::HandshakeRequired,
        message: "hello is required before other commands".to_owned(),
        details: None,
    }
}

fn error_frame(id: Option<RequestId>, payload: ErrorPayload) -> ServerFrame {
    ServerFrame::Error { id, payload }
}

fn request_id(frame: &ClientFrame) -> &RequestId {
    match frame {
        ClientFrame::Hello { id, .. }
        | ClientFrame::SessionLoad { id, .. }
        | ClientFrame::ProjectUpdate { id, .. }
        | ClientFrame::ProgramSetScene { id, .. }
        | ClientFrame::StreamStart { id, .. }
        | ClientFrame::StreamStop { id, .. }
        | ClientFrame::StreamPause { id, .. }
        | ClientFrame::StreamResume { id, .. }
        | ClientFrame::DevicesList { id, .. }
        | ClientFrame::WindowsList { id, .. }
        | ClientFrame::OverlayVoiceStart { id, .. }
        | ClientFrame::OverlayVoiceStop { id, .. }
        | ClientFrame::OverlayVoiceGain { id, .. }
        | ClientFrame::RecordingStart { id, .. }
        | ClientFrame::RecordingStop { id, .. }
        | ClientFrame::RecordingOpenFolder { id, .. }
        | ClientFrame::BenchmarkStart { id, .. }
        | ClientFrame::BenchmarkCancel { id, .. }
        | ClientFrame::MediaControl { id, .. }
        | ClientFrame::DirectorSetMode { id, .. }
        | ClientFrame::DirectorPause { id, .. }
        | ClientFrame::DirectorPluginsRescan { id, .. }
        | ClientFrame::DirectorPluginsRestart { id, .. }
        | ClientFrame::DirectorPluginsOpenFolder { id, .. }
        | ClientFrame::DirectorCancelNext { id, .. }
        | ClientFrame::DirectorModulesInstall { id, .. }
        | ClientFrame::DirectorModulesChoose { id, .. }
        | ClientFrame::HotkeysSet { id, .. }
        | ClientFrame::PreviewSetScene { id, .. }
        | ClientFrame::MixerSet { id, .. }
        | ClientFrame::ScreenPick { id, .. } => id,
    }
}

fn command_name(frame: &ClientFrame) -> &'static str {
    match frame {
        ClientFrame::Hello { .. } => "hello",
        ClientFrame::SessionLoad { .. } => "session.load",
        ClientFrame::ProjectUpdate { .. } => "project.update",
        ClientFrame::ProgramSetScene { .. } => "program.setScene",
        ClientFrame::StreamStart { .. } => "stream.start",
        ClientFrame::StreamStop { .. } => "stream.stop",
        ClientFrame::StreamPause { .. } => "stream.pause",
        ClientFrame::StreamResume { .. } => "stream.resume",
        ClientFrame::DevicesList { .. } => "devices.list",
        ClientFrame::WindowsList { .. } => "windows.list",
        ClientFrame::OverlayVoiceStart { .. } => "overlay.voice.start",
        ClientFrame::OverlayVoiceStop { .. } => "overlay.voice.stop",
        ClientFrame::OverlayVoiceGain { .. } => "overlay.voice.gain",
        ClientFrame::RecordingStart { .. } => "recording.start",
        ClientFrame::RecordingStop { .. } => "recording.stop",
        ClientFrame::RecordingOpenFolder { .. } => "recording.openFolder",
        ClientFrame::BenchmarkStart { .. } => "benchmark.start",
        ClientFrame::BenchmarkCancel { .. } => "benchmark.cancel",
        ClientFrame::MediaControl { .. } => "media.control",
        ClientFrame::DirectorSetMode { .. } => "director.setMode",
        ClientFrame::DirectorPause { .. } => "director.pause",
        ClientFrame::DirectorPluginsRescan { .. } => "director.plugins.rescan",
        ClientFrame::DirectorPluginsRestart { .. } => "director.plugins.restart",
        ClientFrame::DirectorPluginsOpenFolder { .. } => "director.plugins.openFolder",
        ClientFrame::DirectorCancelNext { .. } => "director.cancelNext",
        ClientFrame::DirectorModulesInstall { .. } => "director.modules.install",
        ClientFrame::DirectorModulesChoose { .. } => "director.modules.choose",
        ClientFrame::HotkeysSet { .. } => "hotkeys.set",
        ClientFrame::PreviewSetScene { .. } => "preview.setScene",
        ClientFrame::MixerSet { .. } => "mixer.set",
        ClientFrame::ScreenPick { .. } => "screen.pick",
    }
}

enum WriteStop {
    Shutdown,
    Lagged,
    Failed,
}

async fn write_frames(
    socket: &mut WebSocket,
    shutdown: &mut watch::Receiver<bool>,
    subscription: Option<&Subscription>,
    frames: &[ServerFrame],
) -> Result<(), WriteStop> {
    for frame in frames {
        write_frame(socket, shutdown, subscription, frame).await?;
    }
    Ok(())
}

async fn write_frame(
    socket: &mut WebSocket,
    shutdown: &mut watch::Receiver<bool>,
    subscription: Option<&Subscription>,
    frame: &ServerFrame,
) -> Result<(), WriteStop> {
    if subscription.is_some_and(Subscription::is_lagged) {
        return Err(WriteStop::Lagged);
    }
    let message = encode(frame)?;
    let wake = subscription.map(Subscription::wake_handle);
    tokio::select! {
        biased;
        _ = shutdown.changed() => Err(WriteStop::Shutdown),
        () = async {
            match &wake {
                Some(wake) => wake.notified().await,
                None => std::future::pending().await,
            }
        } => Err(WriteStop::Lagged),
        result = socket.send(message) => result.map_err(|_| WriteStop::Failed),
    }
}

fn encode(frame: &ServerFrame) -> Result<Message, WriteStop> {
    serde_json::to_string(frame)
        .map(|json| Message::Text(json.into()))
        .map_err(|error| {
            tracing::error!(%error, "cannot encode a server frame");
            WriteStop::Failed
        })
}

async fn explain(socket: &mut WebSocket, origin: &str, stop: WriteStop) {
    match stop {
        WriteStop::Shutdown => {
            write_close(socket, CLOSE_GOING_AWAY, "shutdown").await;
            closed(origin, "shutdown");
        }
        WriteStop::Lagged => {
            write_close(socket, CLOSE_POLICY, "client lagged").await;
            closed(origin, "client lagged");
        }
        WriteStop::Failed => closed(origin, "peer closed"),
    }
}

async fn write_close(socket: &mut WebSocket, code: u16, reason: &'static str) {
    let _ = socket
        .send(Message::Close(Some(CloseFrame {
            code,
            reason: reason.into(),
        })))
        .await;
}

fn closed(origin: &str, reason: &str) {
    tracing::info!(origin, reason, "websocket closed");
}

fn is_too_large(error: &Error) -> bool {
    let text = error.to_string().to_ascii_lowercase();
    text.contains("too long") || text.contains("too large")
}

/// Tells the application when a socket that could send commands is gone, however its task ends.
struct Connected<A: Application> {
    app: Arc<A>,
    id: ConnectionId,
}

impl<A: Application> Drop for Connected<A> {
    fn drop(&mut self) {
        self.app.disconnected(self.id);
    }
}

struct OpenSocket(Arc<AtomicUsize>);

impl OpenSocket {
    fn enter(connections: &Arc<AtomicUsize>) -> Self {
        connections.fetch_add(1, Ordering::SeqCst);
        Self(Arc::clone(connections))
    }
}

impl Drop for OpenSocket {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}
