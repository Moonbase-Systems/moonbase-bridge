//! Transport behavior against a real listener on `127.0.0.1`.

use std::fmt::Write as _;
use std::future::Future;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use bridge_contract::{
    AudioLevels, CLOSE_CONTRACT_MISMATCH, CONTRACT_VERSION, ChannelLevel, ClientFrame, ClientHello, ClientInfo,
    DevicePlatform, DevicesChanged, Empty, ErrorCode, LevelReading, MAX_FRAME_BYTES, PreviewSetScene, SceneId,
    ServerFrame, SessionState, Version,
};
use bridge_server::{
    Application, AssetStore, BindError, Config, ConnectionId, Connections, DirectorSound, DirectorSoundSource,
    Publisher, SceneChoice, Server, Snapshot, SoundAnswer,
};
use futures_util::{SinkExt, StreamExt};
use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::{Notify, oneshot, watch};
use tokio::task::JoinHandle;
use tokio::time::timeout;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use tokio_tungstenite::tungstenite::{Error as WsError, Message};
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async, connect_async_with_config};

const SINCE: &str = "2026-01-01T00:00:00Z";
const VERSION: &str = "9.9.9";

type Ws = WebSocketStream<MaybeTlsStream<TcpStream>>;

#[derive(Clone)]
struct Probe {
    inner: Arc<ProbeState>,
}

struct ProbeState {
    handles: AtomicUsize,
    snapshots: AtomicUsize,
    block: AtomicBool,
    accept: AtomicBool,
    entered: Notify,
    release: Notify,
    /// Set by a test: `snapshot` publishes an event, as an output report racing a new client would.
    publish_on_snapshot: std::sync::Mutex<Option<Publisher>>,
    /// Set by a test: `preview.setScene` goes here, per connection.
    scene_choice: OnceLock<SceneChoice>,
}

impl Probe {
    fn new() -> Self {
        Self {
            inner: Arc::new(ProbeState {
                handles: AtomicUsize::new(0),
                snapshots: AtomicUsize::new(0),
                block: AtomicBool::new(false),
                accept: AtomicBool::new(false),
                entered: Notify::new(),
                release: Notify::new(),
                publish_on_snapshot: std::sync::Mutex::new(None),
                scene_choice: OnceLock::new(),
            }),
        }
    }

    fn handles(&self) -> usize {
        self.inner.handles.load(Ordering::SeqCst)
    }

    fn snapshots(&self) -> usize {
        self.inner.snapshots.load(Ordering::SeqCst)
    }

    fn set_block(&self, block: bool) {
        self.inner.block.store(block, Ordering::SeqCst);
    }

    fn set_accept(&self, accept: bool) {
        self.inner.accept.store(accept, Ordering::SeqCst);
    }

    async fn wait_entered(&self) {
        timeout(Duration::from_secs(2), self.inner.entered.notified())
            .await
            .expect("handle started");
    }

    fn release(&self) {
        self.inner.release.notify_one();
    }
}

impl Application for Probe {
    fn snapshot(&self) -> impl Future<Output = Snapshot> + Send {
        self.inner.snapshots.fetch_add(1, Ordering::SeqCst);
        let snapshot = fixed_snapshot();
        if let Some(publisher) = self.inner.publish_on_snapshot.lock().expect("probe lock").as_ref() {
            publisher.publish(&ServerFrame::RtmpState {
                payload: bridge_contract::RtmpStatePayload {
                    state: bridge_contract::RtmpState::Live,
                    since: "2026-01-01T00:00:05Z".to_owned(),
                    error: None,
                },
            });
        }
        std::future::ready(snapshot)
    }

    async fn handle_from(
        &self,
        connection: ConnectionId,
        command: ClientFrame,
    ) -> Result<(), bridge_contract::ErrorPayload> {
        if let ClientFrame::PreviewSetScene { payload, .. } = &command
            && let Some(choice) = self.inner.scene_choice.get()
        {
            choice.set(connection, payload.scene_id.clone());
            return Ok(());
        }
        self.handle(command).await
    }

    fn disconnected(&self, connection: ConnectionId) {
        if let Some(choice) = self.inner.scene_choice.get() {
            choice.set(connection, None);
        }
    }

    async fn handle(&self, _command: ClientFrame) -> Result<(), bridge_contract::ErrorPayload> {
        self.inner.handles.fetch_add(1, Ordering::SeqCst);
        if self.inner.block.load(Ordering::SeqCst) {
            self.inner.entered.notify_one();
            self.inner.release.notified().await;
        }
        if self.inner.accept.load(Ordering::SeqCst) {
            return Ok(());
        }
        Err(bridge_contract::ErrorPayload {
            code: ErrorCode::NotSupported,
            message: "not implemented yet".to_owned(),
            details: None,
        })
    }
}

fn fixed_snapshot() -> Snapshot {
    Snapshot {
        session: bridge_contract::SessionStatePayload {
            state: SessionState::Connected,
            revision: None,
            program_scene_id: None,
            project_id: None,
            project_name: None,
            error: None,
        },
        rtmp: bridge_contract::RtmpStatePayload {
            state: bridge_contract::RtmpState::Idle,
            since: SINCE.to_owned(),
            error: None,
        },
        devices: DevicesChanged { devices: Vec::new() },
    }
}

struct Running {
    addr: SocketAddr,
    connections: Connections,
    publisher: Publisher,
    probe: Probe,
    shutdown: Option<oneshot::Sender<()>>,
    task: Option<JoinHandle<std::io::Result<()>>>,
}

impl Running {
    async fn stop(mut self) {
        if let Some(sender) = self.shutdown.take() {
            let _ = sender.send(());
        }
        if let Some(task) = self.task.take() {
            timeout(Duration::from_secs(2), task)
                .await
                .expect("server stopped")
                .expect("server task")
                .expect("server");
        }
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        if let Some(sender) = self.shutdown.take() {
            let _ = sender.send(());
        }
        if let Some(task) = self.task.take() {
            task.abort();
        }
    }
}

fn test_config(port: u16) -> Config {
    Config {
        port,
        origins: vec!["http://localhost:3000".to_owned(), "http://127.0.0.1:3000".to_owned()],
        bridge_version: VERSION.to_owned(),
        assets: None,
        preview: None,
        scene_preview: None,
        source_previews: None,
        director_cameras: None,
        director_sound: None,
        late_features: bridge_server::LateFeatures::default(),
        capabilities: bridge_contract::Capabilities {
            device_platform: DevicePlatform::None,
            encoders: Vec::new(),
            features: Vec::new(),
            project_format_versions: Vec::new(),
            renderer: None,
            effects: Vec::new(),
        },
    }
}

async fn start() -> Running {
    start_with(test_config(0)).await
}

async fn start_with(config: Config) -> Running {
    let (shutdown_tx, shutdown_rx) = oneshot::channel();
    let probe = Probe::new();
    let app = probe.clone();
    let (server, publisher) = Server::bind(config, move |_publisher| app).await.expect("bind");
    let addr = server.local_addr();
    let connections = server.connections();
    let task = tokio::spawn(async move {
        server
            .serve(async move {
                let _ = shutdown_rx.await;
            })
            .await
    });
    Running {
        addr,
        connections,
        publisher,
        probe,
        shutdown: Some(shutdown_tx),
        task: Some(task),
    }
}

async fn connect(addr: SocketAddr, origin: Option<&str>) -> Result<Ws, WsError> {
    let mut request = format!("ws://{addr}/ws").into_client_request().expect("request");
    if let Some(origin) = origin {
        request.headers_mut().insert("Origin", origin.parse().expect("origin"));
    }
    let (socket, _response) = connect_async(request).await?;
    Ok(socket)
}

async fn connect_large(addr: SocketAddr) -> Ws {
    let request = format!("ws://{addr}/ws").into_client_request().expect("request");
    let config = WebSocketConfig::default()
        .max_message_size(Some(32 * 1024 * 1024))
        .max_frame_size(Some(32 * 1024 * 1024));
    let (socket, _response) = connect_async_with_config(request, Some(config), false)
        .await
        .expect("connect");
    socket
}

async fn open(addr: SocketAddr, origin: Option<&str>) -> Ws {
    let mut socket = connect(addr, origin).await.expect("connect");
    let hello = expect_frame(&mut socket).await;
    assert_bridge_hello(hello);
    socket
}

fn assert_bridge_hello(frame: ServerFrame) {
    match frame {
        ServerFrame::BridgeHello { payload } => {
            assert_eq!(payload.contract, CONTRACT_VERSION);
            assert_eq!(payload.bridge_version, VERSION);
            assert_eq!(payload.os, std::env::consts::OS);
            assert_eq!(payload.arch, std::env::consts::ARCH);
            assert_eq!(payload.capabilities.device_platform, DevicePlatform::None);
            assert!(payload.capabilities.encoders.is_empty());
            assert!(payload.capabilities.features.is_empty());
        }
        other => panic!("expected bridge.hello, got {other:?}"),
    }
}

enum Incoming {
    Frame(Box<ServerFrame>),
    Close(Option<u16>),
}

async fn next_incoming(socket: &mut Ws) -> Incoming {
    loop {
        let message = timeout(Duration::from_secs(2), socket.next())
            .await
            .expect("timed out waiting for a websocket message")
            .expect("websocket ended")
            .expect("websocket error");
        match message {
            Message::Text(text) => {
                let frame = serde_json::from_str(text.as_str()).unwrap_or_else(|error| {
                    panic!("not a server frame ({error}): {text}");
                });
                return Incoming::Frame(Box::new(frame));
            }
            Message::Close(frame) => return Incoming::Close(frame.map(|frame| u16::from(frame.code))),
            Message::Ping(_) | Message::Pong(_) | Message::Frame(_) => {}
            Message::Binary(_) => panic!("unexpected binary message"),
        }
    }
}

async fn expect_frame(socket: &mut Ws) -> ServerFrame {
    match next_incoming(socket).await {
        Incoming::Frame(frame) => *frame,
        Incoming::Close(code) => panic!("expected a frame, socket closed with {code:?}"),
    }
}

async fn expect_close(socket: &mut Ws) -> u16 {
    match next_incoming(socket).await {
        Incoming::Close(Some(code)) => code,
        Incoming::Close(None) => panic!("close without a code"),
        Incoming::Frame(frame) => panic!("expected close, got {frame:?}"),
    }
}

async fn read_frames(socket: &mut Ws, count: usize) -> Vec<ServerFrame> {
    let mut frames = Vec::with_capacity(count);
    for _ in 0..count {
        frames.push(expect_frame(socket).await);
    }
    frames
}

async fn send_text(socket: &mut Ws, text: &str) {
    socket.send(Message::text(text)).await.expect("send");
}

async fn send_client(socket: &mut Ws, frame: &ClientFrame) {
    let json = serde_json::to_string(frame).expect("client frame");
    send_text(socket, &json).await;
}

async fn send_hello(socket: &mut Ws, id: &str, minor: u16) {
    send_client(
        socket,
        &ClientFrame::Hello {
            id: id.into(),
            payload: ClientHello {
                contract: Version {
                    major: CONTRACT_VERSION.major,
                    minor,
                },
                client: ClientInfo {
                    name: "studio".into(),
                    version: "0.0.0".into(),
                },
            },
        },
    )
    .await;
}

async fn send_start(socket: &mut Ws, id: &str) {
    send_client(
        socket,
        &ClientFrame::StreamStart {
            id: id.into(),
            payload: Empty {},
        },
    )
    .await;
}

fn assert_snapshot(frames: &[ServerFrame], id: &str) {
    assert_eq!(frames.len(), 4, "{frames:?}");
    match &frames[0] {
        ServerFrame::Ack { id: got, .. } => assert_eq!(got.0, id),
        other => panic!("ack: {other:?}"),
    }
    match &frames[1] {
        ServerFrame::SessionState { payload } => {
            assert_eq!(payload.state, SessionState::Connected);
            assert!(payload.revision.is_none());
            assert!(payload.error.is_none());
        }
        other => panic!("session: {other:?}"),
    }
    match &frames[2] {
        ServerFrame::RtmpState { payload } => {
            assert_eq!(payload.state, bridge_contract::RtmpState::Idle);
            assert_eq!(payload.since, SINCE);
            assert!(payload.error.is_none());
        }
        other => panic!("rtmp: {other:?}"),
    }
    match &frames[3] {
        ServerFrame::DevicesChanged { payload } => assert!(payload.devices.is_empty()),
        other => panic!("devices: {other:?}"),
    }
}

fn assert_error(frame: ServerFrame, id: Option<&str>, code: ErrorCode) {
    match frame {
        ServerFrame::Error { id: got, payload } => {
            assert_eq!(got.as_ref().map(|value| value.0.as_str()), id);
            assert_eq!(payload.code, code);
        }
        other => panic!("expected error, got {other:?}"),
    }
}

struct HttpResponse {
    status: u16,
    headers: Vec<(String, String)>,
    /// Empty when the body is not text.
    body: String,
    bytes: Vec<u8>,
}

impl HttpResponse {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }
}

async fn http(addr: SocketAddr, method: &str, path: &str, headers: &[(&str, &str)]) -> HttpResponse {
    http_body(addr, method, path, headers, &[]).await
}

async fn http_body(addr: SocketAddr, method: &str, path: &str, headers: &[(&str, &str)], body: &[u8]) -> HttpResponse {
    let mut extra = String::new();
    if !body.is_empty() || method != "GET" {
        let _ = write!(extra, "Content-Length: {}\r\n", body.len());
    }
    for (name, value) in headers {
        extra.push_str(name);
        extra.push_str(": ");
        extra.push_str(value);
        extra.push_str("\r\n");
    }
    let request = format!("{method} {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n{extra}\r\n");
    let mut stream = TcpStream::connect(addr).await.expect("tcp");
    stream.write_all(request.as_bytes()).await.expect("write");
    // The server may answer before reading the whole body (`413`); a refused write is fine.
    let _ = stream.write_all(body).await;
    let mut raw = Vec::new();
    // A still of a closed source takes 2 seconds to give up.
    timeout(Duration::from_secs(5), stream.read_to_end(&mut raw))
        .await
        .expect("http response")
        .expect("read");
    let end = raw
        .windows(4)
        .position(|four| four == b"\r\n\r\n")
        .unwrap_or_else(|| panic!("no header end: {}", String::from_utf8_lossy(&raw)));
    let bytes = raw.split_off(end + 4);
    raw.truncate(end);
    let head = String::from_utf8(raw).expect("utf-8");
    let mut lines = head.lines();
    let status_line = lines.next().expect("status");
    let status = status_line
        .split_whitespace()
        .nth(1)
        .unwrap_or_else(|| panic!("status line: {status_line}"))
        .parse()
        .expect("status code");
    let headers = lines
        .map(|line| {
            let (name, value) = line.split_once(':').unwrap_or_else(|| panic!("header: {line}"));
            (name.trim().to_owned(), value.trim().to_owned())
        })
        .collect();
    HttpResponse {
        status,
        headers,
        body: String::from_utf8(bytes.clone()).unwrap_or_default(),
        bytes,
    }
}

#[tokio::test]
async fn health_reports_identity_and_does_not_open_a_socket() {
    let running = start().await;
    assert!(running.addr.ip().is_loopback());
    let response = http(running.addr, "GET", "/health", &[]).await;
    assert_eq!(response.status, 200);
    let body: Value = serde_json::from_str(&response.body).expect("json");
    assert_eq!(body["bridgeVersion"], VERSION);
    assert!(body.get("bridge_version").is_none());
    assert!(body.get("state").is_none());
    assert_eq!(body["contract"]["major"], CONTRACT_VERSION.major);
    assert_eq!(body["contract"]["minor"], CONTRACT_VERSION.minor);
    assert_eq!(body["os"], std::env::consts::OS);
    assert_eq!(body["arch"], std::env::consts::ARCH);
    assert_eq!(running.connections.open(), 0);
    assert_eq!(running.probe.snapshots(), 0);
}

#[tokio::test]
async fn health_reflects_only_an_allowed_origin() {
    let running = start().await;
    let allowed = http(running.addr, "GET", "/health", &[("Origin", "http://localhost:3000")]).await;
    assert_eq!(allowed.status, 200);
    assert_eq!(
        allowed.header("access-control-allow-origin"),
        Some("http://localhost:3000")
    );
    let exposed = allowed.header("access-control-expose-headers").unwrap_or("");
    assert!(exposed.contains("retry-after"), "{exposed}");

    let foreign = http(running.addr, "GET", "/health", &[("Origin", "http://evil.example")]).await;
    assert_eq!(foreign.status, 200);
    assert!(foreign.header("access-control-allow-origin").is_none());
    assert!(foreign.header("access-control-allow-private-network").is_none());
    assert!(serde_json::from_str::<Value>(&foreign.body).is_ok());
}

#[tokio::test]
async fn preflight_allows_private_network_only_for_a_listed_origin() {
    for path in ["/health", "/ws"] {
        let running = start().await;
        let allowed = http(
            running.addr,
            "OPTIONS",
            path,
            &[
                ("Origin", "http://127.0.0.1:3000"),
                ("Access-Control-Request-Method", "GET"),
                ("Access-Control-Request-Private-Network", "true"),
            ],
        )
        .await;
        assert_eq!(allowed.status, 200, "{path}");
        assert_eq!(
            allowed.header("access-control-allow-origin"),
            Some("http://127.0.0.1:3000"),
            "{path}"
        );
        assert_eq!(
            allowed.header("access-control-allow-private-network"),
            Some("true"),
            "{path}"
        );
        let methods = allowed.header("access-control-allow-methods").unwrap_or("");
        assert!(methods.contains("GET"), "{path}: {methods}");

        let foreign = http(
            running.addr,
            "OPTIONS",
            path,
            &[
                ("Origin", "https://evil.example"),
                ("Access-Control-Request-Method", "GET"),
                ("Access-Control-Request-Private-Network", "true"),
            ],
        )
        .await;
        assert!(foreign.header("access-control-allow-origin").is_none(), "{path}");
        assert!(
            foreign.header("access-control-allow-private-network").is_none(),
            "{path}"
        );
    }
}

/// A microphone `mic` that has nothing new at index 7 and two samples before it.
struct Microphone;

impl DirectorSound for Microphone {
    fn sound(&self, microphone_id: &str, from: Option<u64>) -> SoundAnswer {
        match (microphone_id, from) {
            ("mic", Some(7)) => SoundAnswer::NotYet { next: 7 },
            ("mic", _) => SoundAnswer::Samples {
                rate: 16_000,
                first: 5,
                next: 7,
                pcm: vec![b'a', 0, b'b', 0],
            },
            _ => SoundAnswer::Unknown,
        }
    }
}

#[tokio::test]
async fn the_microphone_sound_has_the_statuses_and_the_origin_rules_of_the_camera_pictures() {
    let running = start_with(Config {
        director_sound: Some(DirectorSoundSource(Arc::new(Microphone))),
        ..test_config(0)
    })
    .await;
    let get = async |path: &str, headers: &[(&str, &str)]| http(running.addr, "GET", path, headers).await;

    let sound = get("/director/microphones/mic.pcm", &[]).await;
    assert_eq!(sound.status, 200);
    assert_eq!(sound.bytes, [b'a', 0, b'b', 0]);
    assert_eq!(sound.header("x-moonbase-sample-rate"), Some("16000"));
    assert_eq!(sound.header("x-moonbase-first-sample"), Some("5"));
    assert_eq!(sound.header("x-moonbase-next-sample"), Some("7"));
    assert_eq!(sound.header("cache-control"), Some("no-store"));

    let waiting = get("/director/microphones/mic.pcm?from=7", &[]).await;
    assert_eq!(waiting.status, 204);
    assert_eq!(waiting.header("x-moonbase-next-sample"), Some("7"));

    for path in ["/director/microphones/other.pcm", "/director/microphones/mic.wav"] {
        assert_eq!(get(path, &[]).await.status, 404, "{path}");
    }
    let foreign = get("/director/microphones/mic.pcm", &[("Origin", "http://evil.example")]).await;
    assert_eq!(foreign.status, 403);
    // Another `Host` is refused before anything.
    let mut stream = TcpStream::connect(running.addr).await.expect("tcp");
    stream
        .write_all(b"GET /director/microphones/mic.pcm HTTP/1.1\r\nHost: evil.example\r\nConnection: close\r\n\r\n")
        .await
        .expect("write");
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).await.expect("read");
    assert!(raw.starts_with(b"HTTP/1.1 403"));

    let without = start().await;
    let response = http(without.addr, "GET", "/director/microphones/mic.pcm", &[]).await;
    assert_eq!(response.status, 404);
}

#[tokio::test]
async fn unknown_path_is_not_found() {
    let running = start().await;
    let response = http(running.addr, "GET", "/nope", &[]).await;
    assert_eq!(response.status, 404);
}

#[tokio::test]
async fn websocket_rejects_a_foreign_origin() {
    let running = start().await;
    let error = connect(running.addr, Some("http://evil.example"))
        .await
        .expect_err("forbidden");
    match error {
        WsError::Http(response) => assert_eq!(response.status(), 403),
        other => panic!("expected HTTP 403, got {other}"),
    }
    assert_eq!(running.connections.open(), 0);
}

#[tokio::test]
async fn websocket_allows_a_missing_origin_and_the_dev_origin() {
    let running = start().await;
    let _plain = open(running.addr, None).await;
    let _dev = open(running.addr, Some("http://localhost:3000")).await;
    assert_eq!(running.connections.open(), 2);
    assert_eq!(running.probe.snapshots(), 0);
}

#[tokio::test]
async fn command_before_hello_is_rejected_and_hello_still_works() {
    let running = start().await;
    let mut socket = open(running.addr, None).await;
    send_start(&mut socket, "c-3").await;
    assert_error(
        expect_frame(&mut socket).await,
        Some("c-3"),
        ErrorCode::HandshakeRequired,
    );
    send_hello(&mut socket, "c-hello", CONTRACT_VERSION.minor + 1).await;
    let frames = read_frames(&mut socket, 4).await;
    assert_snapshot(&frames, "c-hello");
    assert_eq!(running.probe.handles(), 0);
    assert_eq!(running.probe.snapshots(), 1);
}

#[tokio::test]
async fn different_major_closes_with_4001() {
    let running = start().await;
    let mut socket = open(running.addr, None).await;
    send_client(
        &mut socket,
        &ClientFrame::Hello {
            id: "c-major".into(),
            payload: ClientHello {
                contract: Version {
                    major: CONTRACT_VERSION.major + 1,
                    minor: 0,
                },
                client: ClientInfo {
                    name: "studio".into(),
                    version: "0.0.0".into(),
                },
            },
        },
    )
    .await;
    assert_error(
        expect_frame(&mut socket).await,
        Some("c-major"),
        ErrorCode::ContractMismatch,
    );
    assert_eq!(expect_close(&mut socket).await, CLOSE_CONTRACT_MISMATCH);
    assert_eq!(running.probe.snapshots(), 0);
}

/// The browser engine of Linux may arrive while Bridge runs.
#[tokio::test]
async fn a_late_feature_is_in_the_hello_of_later_connections() {
    let config = test_config(0);
    let late = config.late_features.clone();
    let running = start_with(config).await;
    let mut before = open(running.addr, None).await;
    late.add("browser_source");
    late.add("browser_source");
    let mut after = connect(running.addr, None).await.expect("connect");
    let ServerFrame::BridgeHello { payload } = expect_frame(&mut after).await else {
        panic!("expected bridge.hello");
    };
    assert_eq!(payload.capabilities.features, ["browser_source"]);
    // The connection that was there goes on.
    send_text(&mut before, "not-json").await;
    assert_error(expect_frame(&mut before).await, None, ErrorCode::InvalidFrame);
}

#[tokio::test]
async fn malformed_frames_do_not_drop_the_socket() {
    let running = start().await;
    let mut socket = open(running.addr, None).await;

    send_text(&mut socket, "not-json").await;
    assert_error(expect_frame(&mut socket).await, None, ErrorCode::InvalidFrame);

    send_text(&mut socket, r#"{"type":"nope","id":"c-9","payload":{}}"#).await;
    assert_error(expect_frame(&mut socket).await, Some("c-9"), ErrorCode::UnknownCommand);

    send_text(&mut socket, r#"{"type":"stream.start","id":"c-7","payload":1}"#).await;
    assert_error(expect_frame(&mut socket).await, Some("c-7"), ErrorCode::InvalidPayload);

    socket.send(Message::binary(vec![1, 2, 3])).await.expect("binary");
    assert_error(expect_frame(&mut socket).await, None, ErrorCode::InvalidFrame);

    send_hello(&mut socket, "c-after", CONTRACT_VERSION.minor).await;
    assert_snapshot(&read_frames(&mut socket, 4).await, "c-after");
    assert_eq!(running.probe.handles(), 0);
}

#[tokio::test]
async fn stream_start_is_not_supported_and_the_socket_stays_open() {
    let running = start().await;
    let mut socket = open(running.addr, None).await;
    send_hello(&mut socket, "c-1", CONTRACT_VERSION.minor).await;
    assert_snapshot(&read_frames(&mut socket, 4).await, "c-1");

    send_start(&mut socket, "c-4").await;
    assert_error(expect_frame(&mut socket).await, Some("c-4"), ErrorCode::NotSupported);
    send_start(&mut socket, "c-5").await;
    assert_error(expect_frame(&mut socket).await, Some("c-5"), ErrorCode::NotSupported);
    assert_eq!(running.probe.handles(), 2);
}

/// An event published while a new client reads its snapshot must still reach that client.
#[tokio::test]
async fn an_event_during_the_first_snapshot_is_not_lost() {
    let running = start().await;
    *running.probe.inner.publish_on_snapshot.lock().expect("probe lock") = Some(running.publisher.clone());
    let mut socket = open(running.addr, None).await;
    send_hello(&mut socket, "c-1", CONTRACT_VERSION.minor).await;
    assert_snapshot(&read_frames(&mut socket, 4).await, "c-1");
    match expect_frame(&mut socket).await {
        ServerFrame::RtmpState { payload } => assert_eq!(payload.state, bridge_contract::RtmpState::Live),
        other => panic!("expected the racing rtmp.state, got {other:?}"),
    }
}

#[tokio::test]
async fn accepted_command_is_acked() {
    let running = start().await;
    running.probe.set_accept(true);
    let mut socket = open(running.addr, None).await;
    send_hello(&mut socket, "c-1", CONTRACT_VERSION.minor).await;
    let _ = read_frames(&mut socket, 4).await;
    send_start(&mut socket, "c-ok").await;
    match expect_frame(&mut socket).await {
        ServerFrame::Ack { id, .. } => assert_eq!(id.0, "c-ok"),
        other => panic!("expected ack, got {other:?}"),
    }
    assert_eq!(running.probe.handles(), 1);
}

#[tokio::test]
async fn one_client_disconnect_does_not_call_handle_or_change_the_snapshot() {
    let running = start().await;
    let mut left = open(running.addr, None).await;
    let mut right = open(running.addr, Some("http://127.0.0.1:3000")).await;
    send_hello(&mut left, "c-left", CONTRACT_VERSION.minor).await;
    send_hello(&mut right, "c-right", CONTRACT_VERSION.minor + 1).await;
    assert_snapshot(&read_frames(&mut left, 4).await, "c-left");
    assert_snapshot(&read_frames(&mut right, 4).await, "c-right");
    assert_eq!(running.connections.open(), 2);
    assert_eq!(running.probe.handles(), 0);
    assert_eq!(running.probe.snapshots(), 2);

    left.send(Message::Close(None)).await.expect("close");
    drop(left);
    timeout(Duration::from_secs(2), async {
        while running.connections.open() != 1 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("remaining client");

    assert_eq!(running.probe.handles(), 0);
    assert_eq!(running.probe.snapshots(), 2);
    send_hello(&mut right, "c-again", CONTRACT_VERSION.minor).await;
    assert_snapshot(&read_frames(&mut right, 4).await, "c-again");
    assert_eq!(running.probe.snapshots(), 3);
    assert_eq!(running.probe.handles(), 0);

    let health = http(running.addr, "GET", "/health", &[]).await;
    assert_eq!(health.status, 200);
}

#[tokio::test]
async fn the_preview_scene_is_kept_per_connection_and_leaves_with_it() {
    async fn choose(socket: &mut Ws, scene: Option<&str>) {
        send_client(
            socket,
            &ClientFrame::PreviewSetScene {
                id: "c-preview".into(),
                payload: PreviewSetScene {
                    scene_id: scene.map(SceneId::from),
                },
            },
        )
        .await;
        match expect_frame(socket).await {
            ServerFrame::Ack { id, .. } => assert_eq!(id.0, "c-preview"),
            other => panic!("expected ack, got {other:?}"),
        }
    }

    let running = start().await;
    let (drawn, mut seen) = watch::channel(None);
    assert!(running.probe.inner.scene_choice.set(SceneChoice::new(drawn)).is_ok());
    let mut first = open(running.addr, None).await;
    let mut second = open(running.addr, None).await;
    send_hello(&mut first, "c-first", CONTRACT_VERSION.minor).await;
    send_hello(&mut second, "c-second", CONTRACT_VERSION.minor).await;
    let _ = read_frames(&mut first, 4).await;
    let _ = read_frames(&mut second, 4).await;

    choose(&mut first, Some("a")).await;
    choose(&mut second, None).await;
    assert_eq!(*seen.borrow(), Some(SceneId::from("a")));
    choose(&mut second, Some("b")).await;
    assert_eq!(*seen.borrow_and_update(), Some(SceneId::from("b")));

    second.send(Message::Close(None)).await.expect("close");
    drop(second);
    timeout(
        Duration::from_secs(2),
        seen.wait_for(|scene| *scene == Some(SceneId::from("a"))),
    )
    .await
    .expect("the wish of the closed socket is gone")
    .expect("open");

    // A socket that vanishes without a close frame counts too.
    drop(first);
    timeout(Duration::from_secs(2), seen.wait_for(Option::is_none))
        .await
        .expect("no wishes left")
        .expect("open");
    assert_eq!(running.probe.handles(), 0);
}

#[tokio::test]
async fn a_lagging_client_is_closed_with_1008() {
    let running = start().await;
    running.probe.set_block(true);
    let mut socket = open(running.addr, None).await;
    send_hello(&mut socket, "c-1", CONTRACT_VERSION.minor).await;
    let _ = read_frames(&mut socket, 4).await;
    send_start(&mut socket, "c-block").await;
    running.probe.wait_entered().await;

    let event = ServerFrame::DevicesChanged {
        payload: DevicesChanged { devices: Vec::new() },
    };
    for _ in 0..80 {
        running.publisher.publish(&event);
    }
    running.probe.release();
    assert_eq!(expect_close(&mut socket).await, 1008);
    assert_eq!(running.probe.handles(), 1);
}

#[tokio::test]
async fn oversized_message_closes_with_1009() {
    let running = start().await;
    let mut socket = connect_large(running.addr).await;
    assert_bridge_hello(expect_frame(&mut socket).await);
    let payload = "x".repeat(MAX_FRAME_BYTES + 1);
    let send_result = timeout(Duration::from_secs(5), socket.send(Message::text(payload))).await;
    if let Ok(Err(error)) = &send_result {
        let text = error.to_string();
        if text.contains("1009") {
            return;
        }
    }
    assert_eq!(expect_close(&mut socket).await, 1009, "send result: {send_result:?}");
}

#[tokio::test]
async fn shutdown_closes_the_socket_with_1001() {
    let running = start().await;
    let mut socket = open(running.addr, None).await;
    let reader = tokio::spawn(async move { expect_close(&mut socket).await });
    running.stop().await;
    assert_eq!(reader.await.expect("close"), 1001);
}

#[tokio::test]
async fn an_occupied_port_is_an_error() {
    let (server, _publisher) = Server::bind(test_config(0), |_| Probe::new()).await.expect("bind");
    let port = server.local_addr().port();
    let error = Server::bind(test_config(port), |_| Probe::new())
        .await
        .expect_err("port in use");
    let message = error.to_string();
    assert!(
        matches!(error, BindError::Listen { port: reported, .. } if reported == port),
        "{message}"
    );
    assert!(message.contains("127.0.0.1"), "{message}");
    assert!(message.contains(&port.to_string()), "{message}");
}
#[tokio::test]
async fn an_empty_origin_is_rejected() {
    let mut config = test_config(0);
    config.origins = vec![String::new()];
    let error = Server::bind(config, |_| Probe::new()).await.expect_err("empty origin");
    assert!(matches!(error, BindError::InvalidOrigin { .. }));
}

#[tokio::test]
async fn second_hello_on_the_same_socket_sends_a_fresh_snapshot() {
    let running = start().await;
    let mut socket = open(running.addr, None).await;
    send_hello(&mut socket, "c-1", CONTRACT_VERSION.minor + 1).await;
    assert_snapshot(&read_frames(&mut socket, 4).await, "c-1");
    send_hello(&mut socket, "c-2", CONTRACT_VERSION.minor).await;
    assert_snapshot(&read_frames(&mut socket, 4).await, "c-2");
    assert_eq!(running.probe.snapshots(), 2);
    assert_eq!(running.probe.handles(), 0);
}

const STUDIO: (&str, &str) = ("Origin", "http://localhost:3000");
/// SHA-256 of `hello world`.
const HELLO_SHA: &str = "b94d27b9934d3e08a52e52d7da7dabfac484efe37a5380ee9088f7ace2efcde9";

async fn start_with_assets(dir: &std::path::Path) -> Running {
    let mut config = test_config(0);
    config.assets = Some(Arc::new(AssetStore::open(dir).expect("store").with_limit(64)));
    start_with(config).await
}

#[tokio::test]
async fn assets_upload_and_missing_round_trip() {
    let dir = tempfile::tempdir().expect("dir");
    let running = start_with_assets(dir.path()).await;
    let other = "0".repeat(64);
    let list = format!(r#"{{"sha256":["{HELLO_SHA}","{other}"]}}"#);
    let json = ("Content-Type", "application/json");

    let missing = http_body(
        running.addr,
        "POST",
        "/assets/missing",
        &[STUDIO, json],
        list.as_bytes(),
    )
    .await;
    assert_eq!(missing.status, 200, "{}", missing.body);
    let body: Value = serde_json::from_str(&missing.body).expect("json");
    assert_eq!(body["sha256"], serde_json::json!([HELLO_SHA, other]));

    let path = format!("/assets/{HELLO_SHA}");
    let put = http_body(running.addr, "PUT", &path, &[STUDIO], b"hello world").await;
    assert_eq!(put.status, 204, "{}", put.body);
    assert_eq!(
        std::fs::read(dir.path().join(HELLO_SHA)).expect("stored"),
        b"hello world"
    );

    let missing = http_body(
        running.addr,
        "POST",
        "/assets/missing",
        &[STUDIO, json],
        list.as_bytes(),
    )
    .await;
    let body: Value = serde_json::from_str(&missing.body).expect("json");
    assert_eq!(body["sha256"], serde_json::json!([other]));
}

#[tokio::test]
async fn assets_refuse_a_wrong_digest_a_large_body_and_a_foreign_origin() {
    let dir = tempfile::tempdir().expect("dir");
    let running = start_with_assets(dir.path()).await;
    let path = format!("/assets/{HELLO_SHA}");

    let wrong = http_body(running.addr, "PUT", &path, &[STUDIO], b"goodbye world").await;
    assert_eq!(wrong.status, 400);
    let error: Value = serde_json::from_str(&wrong.body).expect("error json");
    assert_eq!(error["code"], "invalid_payload");

    let large = http_body(running.addr, "PUT", &path, &[STUDIO], &[b'x'; 100]).await;
    assert_eq!(large.status, 413);

    let foreign = http_body(
        running.addr,
        "PUT",
        &path,
        &[("Origin", "http://evil.example")],
        b"hello world",
    )
    .await;
    assert_eq!(foreign.status, 403);
    assert!(!dir.path().join(HELLO_SHA).exists());

    let bad_name = http_body(running.addr, "PUT", "/assets/..%2Fescape", &[STUDIO], b"x").await;
    assert_eq!(bad_name.status, 400);
}

#[tokio::test]
async fn assets_are_not_found_without_a_store() {
    let running = start().await;
    let response = http_body(running.addr, "POST", "/assets/missing", &[STUDIO], b"{}").await;
    assert_eq!(response.status, 404);
}

#[tokio::test]
async fn assets_preflight_allows_put_from_studio() {
    let dir = tempfile::tempdir().expect("dir");
    let running = start_with_assets(dir.path()).await;
    let response = http(
        running.addr,
        "OPTIONS",
        &format!("/assets/{HELLO_SHA}"),
        &[STUDIO, ("Access-Control-Request-Method", "PUT")],
    )
    .await;
    assert_eq!(response.status, 200);
    assert_eq!(
        response.header("access-control-allow-origin"),
        Some("http://localhost:3000")
    );
    assert!(
        response
            .header("access-control-allow-methods")
            .is_some_and(|methods| methods.contains("PUT"))
    );
}

struct CountingPreview {
    frame: Arc<bridge_server::PreviewPixels>,
    open: Arc<AtomicUsize>,
}

struct CountingWatch {
    frame: Arc<bridge_server::PreviewPixels>,
    open: Arc<AtomicUsize>,
}

impl Drop for CountingWatch {
    fn drop(&mut self) {
        self.open.fetch_sub(1, Ordering::SeqCst);
    }
}

impl bridge_server::PreviewWatch for CountingWatch {
    fn latest(&self) -> Option<Arc<bridge_server::PreviewPixels>> {
        Some(Arc::clone(&self.frame))
    }
}

impl bridge_server::ProgramPreview for CountingPreview {
    fn watch(&self, _width: u32) -> Box<dyn bridge_server::PreviewWatch> {
        self.open.fetch_add(1, Ordering::SeqCst);
        Box::new(CountingWatch {
            frame: Arc::clone(&self.frame),
            open: Arc::clone(&self.open),
        })
    }
}

#[tokio::test]
async fn program_preview_sends_two_jpegs_and_releases_the_renderer() {
    let open = Arc::new(AtomicUsize::new(0));
    let preview = Arc::new(CountingPreview {
        frame: Arc::new(bridge_server::PreviewPixels::memory(
            64,
            32,
            [255, 0, 0, 255].repeat(64 * 32),
        )),
        open: Arc::clone(&open),
    });
    let mut config = test_config(0);
    config.preview = Some(bridge_server::PreviewSource(preview));
    let running = start_with(config).await;

    let mut stream = TcpStream::connect(running.addr).await.expect("tcp");
    let request = format!(
        "GET /program.mjpeg?fps=15&width=5000 HTTP/1.1\r\nHost: {}\r\nConnection: close\r\n\r\n",
        running.addr
    );
    stream.write_all(request.as_bytes()).await.expect("write");
    let mut raw = Vec::new();
    let mut buf = [0; 8192];
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while tokio::time::Instant::now() < deadline && raw.windows(2).filter(|pair| pair == b"\xff\xd8").count() < 2 {
        let n = timeout(Duration::from_secs(1), stream.read(&mut buf))
            .await
            .expect("read")
            .expect("read");
        if n == 0 {
            break;
        }
        raw.extend_from_slice(&buf[..n]);
    }
    drop(stream);
    assert!(raw.windows(7).any(|window| window == b"--frame"), "multipart boundary");
    assert!(
        raw.windows(2).filter(|pair| pair == b"\xff\xd8").count() >= 2,
        "two jpeg frames"
    );
    let jpeg = jpeg_after_boundary(&raw);
    let image = image::load_from_memory(jpeg).expect("jpeg").to_rgb8();
    assert_eq!((image.width(), image.height()), (1280, 640));
    let pixel = image.get_pixel(10, 10);
    assert!(pixel[0] > 200 && pixel[1] < 40 && pixel[2] < 40, "{pixel:?}");
    timeout(Duration::from_secs(1), async {
        while open.load(Ordering::SeqCst) > 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("preview client released");
}

fn jpeg_after_boundary(raw: &[u8]) -> &[u8] {
    let start = raw.windows(2).position(|pair| pair == b"\xff\xd8").expect("soi");
    let end = raw[start + 2..]
        .windows(2)
        .position(|pair| pair == b"\xff\xd9")
        .map_or(raw.len(), |index| start + 2 + index + 2);
    &raw[start..end]
}

#[tokio::test]
async fn program_preview_is_missing_without_a_renderer() {
    let running = start().await;
    assert_eq!(http(running.addr, "GET", "/program.mjpeg", &[]).await.status, 404);
}

/// Records the width each client asked the renderer for.
struct RecordingPreview {
    frame: Arc<bridge_server::PreviewPixels>,
    widths: Arc<std::sync::Mutex<Vec<u32>>>,
}

impl bridge_server::ProgramPreview for RecordingPreview {
    fn watch(&self, width: u32) -> Box<dyn bridge_server::PreviewWatch> {
        self.widths.lock().expect("widths").push(width);
        Box::new(CountingWatch {
            frame: Arc::clone(&self.frame),
            open: Arc::new(AtomicUsize::new(1)),
        })
    }
}

#[tokio::test]
async fn the_scene_preview_clamps_what_a_client_asks_for() {
    let widths = Arc::<std::sync::Mutex<Vec<u32>>>::default();
    let preview = Arc::new(RecordingPreview {
        frame: Arc::new(bridge_server::PreviewPixels::memory(
            64,
            32,
            [0, 0, 255, 255].repeat(64 * 32),
        )),
        widths: Arc::clone(&widths),
    });
    let mut config = test_config(0);
    config.scene_preview = Some(bridge_server::PreviewSource(preview));
    let running = start_with(config).await;

    let mut stream = TcpStream::connect(running.addr).await.expect("tcp");
    let request = format!(
        "GET /preview.mjpeg?fps=15&width=5000 HTTP/1.1\r\nHost: {}\r\nConnection: close\r\n\r\n",
        running.addr
    );
    let began = tokio::time::Instant::now();
    stream.write_all(request.as_bytes()).await.expect("write");
    let mut raw = Vec::new();
    let mut buf = [0; 8192];
    while raw.windows(2).filter(|pair| pair == b"\xff\xd8").count() < 4 {
        let n = timeout(Duration::from_secs(3), stream.read(&mut buf))
            .await
            .expect("read")
            .expect("read");
        assert_ne!(n, 0, "the stream ended");
        raw.extend_from_slice(&buf[..n]);
    }
    // Four pictures at 10 a second take 0.4 s; at the 15 asked for they would take 0.27 s.
    assert!(began.elapsed() >= Duration::from_millis(350), "{:?}", began.elapsed());
    assert_eq!(*widths.lock().expect("widths"), [640]);
    let image = image::load_from_memory(jpeg_after_boundary(&raw))
        .expect("jpeg")
        .to_rgb8();
    assert_eq!((image.width(), image.height()), (640, 320));
}

#[tokio::test]
async fn the_scene_preview_is_missing_without_the_feature() {
    let running = start().await;
    assert_eq!(http(running.addr, "GET", "/preview.mjpeg", &[]).await.status, 404);
}

#[tokio::test]
async fn the_scene_preview_refuses_a_foreign_origin() {
    let running = start().await;
    let response = http(
        running.addr,
        "GET",
        "/preview.mjpeg",
        &[("Origin", "https://evil.example")],
    )
    .await;
    assert_eq!(response.status, 403);
}

/// Source previews with a limit of `limit` clients and frames that count up.
struct CountingSources {
    open: Arc<AtomicUsize>,
    limit: usize,
    /// How many times a client asked for a frame.
    asked: Arc<AtomicUsize>,
}

struct CountingSourceWatch {
    open: Arc<AtomicUsize>,
    asked: Arc<AtomicUsize>,
}

impl Drop for CountingSourceWatch {
    fn drop(&mut self) {
        self.open.fetch_sub(1, Ordering::SeqCst);
    }
}

impl bridge_server::SourceWatch for CountingSourceWatch {
    fn newest(&self) -> Option<u64> {
        // Every look finds a new frame, like a screen that always changes.
        Some(self.asked.load(Ordering::SeqCst) as u64 + 1)
    }

    fn latest(&self, width: u32) -> Option<(u64, bridge_server::PreviewPixels)> {
        let n = self.asked.fetch_add(1, Ordering::SeqCst) as u64;
        let width = width.min(1280);
        let height = width * 9 / 16;
        // Noise does not compress, so every JPEG is large and the socket buffers fill quickly.
        let mut state = 0x1234_5678_u32;
        let mut rgba = Vec::with_capacity((width * height * 4) as usize);
        for _ in 0..width * height {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let [_, a, b, c] = state.to_le_bytes();
            rgba.extend_from_slice(&[a, b, c, 255]);
        }
        Some((n + 1, bridge_server::PreviewPixels::memory(width, height, rgba)))
    }
}

impl bridge_server::SourcePreviews for CountingSources {
    fn open(&self, source_id: &str) -> Result<Box<dyn bridge_server::SourceWatch>, bridge_server::SourcePreviewError> {
        if source_id != "known" {
            return Err(bridge_server::SourcePreviewError::NotFound);
        }
        if self.open.load(Ordering::SeqCst) >= self.limit {
            return Err(bridge_server::SourcePreviewError::Busy);
        }
        self.open.fetch_add(1, Ordering::SeqCst);
        Ok(Box::new(CountingSourceWatch {
            open: Arc::clone(&self.open),
            asked: Arc::clone(&self.asked),
        }))
    }

    fn still(&self, source_id: &str, _width: u32) -> Option<Box<dyn bridge_server::SourceWatch>> {
        match source_id {
            "known" => Some(Box::new(StillWatch(Some(7)))),
            "closed" => Some(Box::new(StillWatch(None))),
            _ => None,
        }
    }
}

/// A source that does not change: a wide picture, red in its middle square and blue beside it.
/// `None` is a source that never gives a frame.
struct StillWatch(Option<u64>);

impl bridge_server::SourceWatch for StillWatch {
    fn newest(&self) -> Option<u64> {
        self.0
    }

    fn latest(&self, width: u32) -> Option<(u64, bridge_server::PreviewPixels)> {
        let height = width * 9 / 16;
        let margin = (width - height) / 2;
        let rgba = (0..height)
            .flat_map(|_| 0..width)
            .flat_map(|x| {
                if (margin..width - margin).contains(&x) {
                    [255, 0, 0, 255]
                } else {
                    [0, 0, 255, 255]
                }
            })
            .collect();
        Some((self.0?, bridge_server::PreviewPixels::memory(width, height, rgba)))
    }
}

fn source_config(
    limit: usize,
) -> (
    Config,
    Arc<AtomicUsize>,
    Arc<AtomicUsize>,
    Arc<bridge_server::PreviewMeter>,
) {
    let open = Arc::new(AtomicUsize::new(0));
    let asked = Arc::new(AtomicUsize::new(0));
    let meter = Arc::new(bridge_server::PreviewMeter::default());
    let mut config = test_config(0);
    config.source_previews = Some(bridge_server::SourcePreviewSource {
        source: Arc::new(CountingSources {
            open: Arc::clone(&open),
            limit,
            asked: Arc::clone(&asked),
        }),
        meter: Arc::clone(&meter),
    });
    (config, open, asked, meter)
}

async fn open_source_stream(addr: SocketAddr, path: &str) -> TcpStream {
    let mut stream = TcpStream::connect(addr).await.expect("tcp");
    let request = format!("GET {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n");
    stream.write_all(request.as_bytes()).await.expect("write");
    stream
}

#[tokio::test]
async fn a_source_preview_streams_jpegs_and_counts_them() {
    let (config, open, _, meter) = source_config(8);
    let running = start_with(config).await;
    let mut stream = open_source_stream(running.addr, "/sources/known.mjpeg?fps=30&width=160").await;
    let mut raw = Vec::new();
    let mut buf = [0; 8192];
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while tokio::time::Instant::now() < deadline && raw.windows(2).filter(|pair| pair == b"\xff\xd8").count() < 2 {
        let n = timeout(Duration::from_secs(1), stream.read(&mut buf))
            .await
            .expect("read")
            .expect("read");
        if n == 0 {
            break;
        }
        raw.extend_from_slice(&buf[..n]);
    }
    assert!(
        raw.windows(2).filter(|pair| pair == b"\xff\xd8").count() >= 2,
        "two jpeg frames"
    );
    assert_eq!(meter.open(), 1);
    assert!(meter.encode_totals().1 >= 2);
    drop(stream);
    timeout(Duration::from_secs(2), async {
        while open.load(Ordering::SeqCst) > 0 || meter.open() > 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the source is released after the client leaves");
}

#[tokio::test]
async fn a_source_preview_streams_raw_rgba_without_encoding() {
    let (config, _open, _, meter) = source_config(8);
    let running = start_with(config).await;
    let mut stream = open_source_stream(running.addr, "/sources/known.rgba?fps=30&width=160").await;
    let mut raw = Vec::new();
    let mut buf = [0; 8192];
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    let marker = b"Content-Type: application/x-moonbase-rgba";
    let parts = |raw: &[u8]| raw.windows(marker.len()).filter(|window| *window == marker).count();
    while tokio::time::Instant::now() < deadline && parts(&raw) < 2 {
        let n = timeout(Duration::from_secs(1), stream.read(&mut buf))
            .await
            .expect("read")
            .expect("read");
        if n == 0 {
            break;
        }
        raw.extend_from_slice(&buf[..n]);
    }
    assert!(parts(&raw) >= 2, "two raw parts");
    let text = String::from_utf8_lossy(&raw);
    // 160 x 90 RGBA.
    assert!(text.contains("Content-Length: 57600\r\n"), "tight rgba body");
    assert!(text.contains("X-Moonbase-Width: 160\r\n"));
    assert!(text.contains("X-Moonbase-Height: 90\r\n"));
    assert_eq!(meter.encode_totals().1, 0, "raw parts are not encoded");
    assert!(meter.raw_totals() >= 2);
}

#[tokio::test]
async fn an_unknown_source_is_404_and_a_ninth_preview_is_503_with_retry_after() {
    let (config, _open, _, _) = source_config(1);
    let running = start_with(config).await;
    assert_eq!(http(running.addr, "GET", "/sources/other.mjpeg", &[]).await.status, 404);
    assert_eq!(http(running.addr, "GET", "/sources/known", &[]).await.status, 404);
    let first = open_source_stream(running.addr, "/sources/known.mjpeg").await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    let busy = http(running.addr, "GET", "/sources/known.mjpeg", &[]).await;
    assert_eq!(busy.status, 503);
    assert_eq!(busy.header("retry-after"), Some("1"));
    drop(first);
}

#[tokio::test]
async fn a_still_is_the_middle_square_and_takes_no_preview_place() {
    let (config, open, _, _) = source_config(1);
    let running = start_with(config).await;
    let _stream = open_source_stream(running.addr, "/sources/known.mjpeg").await;
    while open.load(Ordering::SeqCst) == 0 {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    for (path, side) in [
        ("/sources/known.jpg", 128),
        ("/sources/known.jpg?size=96", 96),
        ("/sources/known.jpg?size=1", 64),
        ("/sources/known.jpg?size=9999", 512),
    ] {
        let response = http(running.addr, "GET", path, &[]).await;
        assert_eq!(response.status, 200, "{path}");
        assert_eq!(response.header("content-type"), Some("image/jpeg"));
        assert_eq!(response.header("cache-control"), Some("no-store"));
        let picture = image::load_from_memory(&response.bytes).expect("jpeg").into_rgb8();
        assert_eq!(picture.dimensions(), (side, side), "{path}");
        for (x, y) in [(2, 2), (side / 2, side / 2), (side - 3, side - 3)] {
            let [red, _, blue] = picture.get_pixel(x, y).0;
            assert!(red > 200 && blue < 60, "{path}: {red} {blue} at {x}, {y}");
        }
    }
    assert_eq!(http(running.addr, "GET", "/sources/other.jpg", &[]).await.status, 404);
}

#[tokio::test]
async fn a_still_of_a_source_without_a_picture_is_503() {
    let (config, _, _, _) = source_config(1);
    let running = start_with(config).await;
    let response = http(running.addr, "GET", "/sources/closed.jpg", &[]).await;
    assert_eq!(response.status, 503);
    assert_eq!(response.header("retry-after"), Some("1"));
}

#[tokio::test]
async fn a_source_preview_from_a_foreign_origin_is_refused() {
    let (config, _, _, _) = source_config(8);
    let running = start_with(config).await;
    let response = http(
        running.addr,
        "GET",
        "/sources/known.mjpeg",
        &[("Origin", "https://evil.example")],
    )
    .await;
    assert_eq!(response.status, 403);
}

#[tokio::test]
async fn a_client_that_does_not_read_stops_the_stream_asking_for_frames() {
    let (config, open, asked, _) = source_config(8);
    let running = start_with(config).await;
    // Connects, asks for 30 frames a second, and never reads: the socket fills and the stream
    // stops pulling frames. The renderer is not involved at all, only this one source.
    let _silent = open_source_stream(running.addr, "/sources/known.mjpeg?fps=30&width=1280").await;
    tokio::time::sleep(Duration::from_secs(3)).await;
    let early = asked.load(Ordering::SeqCst);
    tokio::time::sleep(Duration::from_secs(1)).await;
    let late = asked.load(Ordering::SeqCst);
    // A reading client would make Bridge ask 30 times a second without end. Here the socket
    // buffers fill and the count levels off.
    assert!(late - early <= 3, "asked {early} then {late}");
    assert_eq!(open.load(Ordering::SeqCst), 1);
}

fn levels_frame(channels: usize) -> ServerFrame {
    ServerFrame::AudioLevels {
        payload: AudioLevels {
            channels: (0..channels)
                .map(|index| ChannelLevel {
                    channel_id: format!("00000000-0000-4000-8000-{index:012}"),
                    peak_db: -12.345_678_9,
                    rms_db: -18.765_432_1,
                    live: false,
                    position_ms: None,
                })
                .collect(),
            master: LevelReading {
                peak_db: -6.0,
                rms_db: -12.0,
            },
            overlay: LevelReading {
                peak_db: -60.0,
                rms_db: -60.0,
            },
            reductions: Vec::new(),
        },
    }
}

#[tokio::test]
async fn meters_never_close_a_slow_client() {
    let running = start().await;
    let mut socket = open(running.addr, None).await;
    send_hello(&mut socket, "c-1", CONTRACT_VERSION.minor).await;
    let _ = read_frames(&mut socket, 4).await;

    // The client reads nothing while 5000 readings of 40 channels go by.
    let levels = levels_frame(40);
    for _ in 0..5000 {
        running.publisher.publish_lossy(&levels);
        tokio::task::yield_now().await;
    }
    running.publisher.publish(&ServerFrame::RtmpState {
        payload: bridge_contract::RtmpStatePayload {
            state: bridge_contract::RtmpState::Live,
            since: "2026-01-01T00:00:05Z".to_owned(),
            error: None,
        },
    });

    let mut level_frames = 0;
    timeout(Duration::from_secs(10), async {
        loop {
            match next_incoming(&mut socket).await {
                Incoming::Frame(frame) => match *frame {
                    ServerFrame::AudioLevels { .. } => level_frames += 1,
                    ServerFrame::RtmpState { payload } => {
                        assert_eq!(payload.state, bridge_contract::RtmpState::Live);
                        return;
                    }
                    other => panic!("unexpected frame {other:?}"),
                },
                Incoming::Close(code) => panic!("a slow client was closed with {code:?}"),
            }
        }
    })
    .await
    .expect("rtmp.state arrives");
    assert!(level_frames < 5000, "{level_frames} readings were queued, none skipped");
}

#[tokio::test]
async fn meters_wait_for_hello() {
    let running = start().await;
    let mut socket = open(running.addr, None).await;
    let levels = levels_frame(2);
    running.publisher.publish_lossy(&levels);
    send_hello(&mut socket, "c-1", CONTRACT_VERSION.minor).await;
    assert_snapshot(&read_frames(&mut socket, 4).await, "c-1");
    running.publisher.publish_lossy(&levels);
    assert_eq!(expect_frame(&mut socket).await, levels);
}

/// Sends a request head exactly as given (no `Host` is added) and returns the status code.
async fn raw_status(addr: SocketAddr, head: &str) -> u16 {
    let mut stream = TcpStream::connect(addr).await.expect("tcp");
    stream.write_all(head.as_bytes()).await.expect("write");
    let mut raw = Vec::new();
    let _ = timeout(Duration::from_secs(2), async {
        // A websocket upgrade keeps the socket open, so stop at the end of the head.
        let mut chunk = [0u8; 512];
        loop {
            let read = stream.read(&mut chunk).await.expect("read");
            if read == 0 {
                break;
            }
            raw.extend_from_slice(&chunk[..read]);
            if raw.windows(4).any(|window| window == b"\r\n\r\n") {
                break;
            }
        }
    })
    .await;
    let text = String::from_utf8_lossy(&raw);
    text.split_whitespace()
        .nth(1)
        .unwrap_or_else(|| panic!("no status line: {text}"))
        .parse()
        .expect("status code")
}

fn request_head(method: &str, target: &str, hosts: &[&str]) -> String {
    let mut head = format!("{method} {target} HTTP/1.1\r\n");
    if target != "/ws" {
        head.push_str("Connection: close\r\n");
    }
    for host in hosts {
        head.push_str("Host: ");
        head.push_str(host);
        head.push_str("\r\n");
    }
    if method == "POST" {
        head.push_str("Content-Type: application/json\r\nContent-Length: 2\r\n");
    }
    if target == "/ws" {
        head.push_str("Upgrade: websocket\r\nSec-WebSocket-Version: 13\r\n");
        head.push_str("Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nConnection: Upgrade\r\n");
    }
    head.push_str("\r\n");
    if method == "POST" {
        head.push_str("{}");
    }
    head
}

#[tokio::test]
async fn a_foreign_host_name_is_refused() {
    let running = start().await;
    let requests = [
        ("GET", "/health"),
        ("GET", "/ws"),
        ("POST", "/assets/missing"),
        ("GET", "/assets/missing"),
        ("GET", "/program.mjpeg"),
        ("GET", "/preview.mjpeg"),
        ("GET", "/sources/x.mjpeg"),
        ("OPTIONS", "/health"),
    ];
    let hosts = [
        "bridge.example",
        "bridge.example:9473",
        "app.localhost",
        "127.0.0.1.example",
        "localhost.example",
        "notlocalhost",
        "localhost.",
        "127.1",
        "::1",
        "0x7f.0.0.1",
        "127.0.0.1@bridge.example",
        "",
    ];
    for host in hosts {
        for (method, path) in requests {
            let status = raw_status(running.addr, &request_head(method, path, &[host])).await;
            assert_eq!(status, 403, "{method} {path} with Host `{host}`");
        }
    }
    assert_eq!(running.connections.open(), 0);
}

#[tokio::test]
async fn a_foreign_host_is_refused_when_any_value_or_the_request_address_is_foreign() {
    let running = start().await;
    let two = request_head("GET", "/health", &["127.0.0.1", "bridge.example"]);
    assert_eq!(raw_status(running.addr, &two).await, 403, "second Host value");
    let two = request_head("GET", "/health", &["bridge.example", "127.0.0.1"]);
    assert_eq!(raw_status(running.addr, &two).await, 403, "first Host value");
    let absolute = "GET http://bridge.example/health HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n";
    assert_eq!(raw_status(running.addr, absolute).await, 403, "request address");
    let absolute = "GET http://127.0.0.1:1/health HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n";
    assert_eq!(raw_status(running.addr, absolute).await, 200, "local request address");
}

#[tokio::test]
async fn local_hosts_are_served() {
    let running = start().await;
    for host in [
        "127.0.0.1",
        "127.0.0.1:9473",
        "localhost",
        "localhost:9473",
        "LOCALHOST",
        "LocalHost:3000",
        "[::1]",
        "[::1]:9473",
        "172.20.0.1",
        "172.20.0.1:9473",
        "192.168.1.5:1",
        "127.0.0.1:1",
    ] {
        let status = raw_status(running.addr, &request_head("GET", "/health", &[host])).await;
        assert_eq!(status, 200, "GET /health with Host `{host}`");
        let status = raw_status(running.addr, &request_head("GET", "/ws", &[host])).await;
        assert_eq!(status, 101, "GET /ws with Host `{host}`");
    }
}

#[tokio::test]
async fn a_request_without_a_host_is_served() {
    let running = start().await;
    // HTTP/1.0 does not need a `Host`, and the check must not turn that into a refusal.
    let head = "GET /health HTTP/1.0\r\n\r\n";
    assert_eq!(raw_status(running.addr, head).await, 200);
}
