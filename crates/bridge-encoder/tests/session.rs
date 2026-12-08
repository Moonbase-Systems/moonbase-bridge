//! A stream over the real transport, with `FfmpegOutput` running `fake-ffmpeg`.

use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use bridge_contract::{
    CONTRACT_VERSION, Capabilities, ClientFrame, ClientHello, ClientInfo, DevicePlatform, Empty, ErrorCode,
    ProjectBlob, RequestId, RtmpState, ServerFrame, SessionLoad, SessionState,
};
use bridge_encoder::{FfmpegConfig, FfmpegOutput, LIBX264, Telemetry, info, spec};
use bridge_server::{Config, Server};
use bridge_session::{Clock, SessionApp};
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::net::TcpStream;
use tokio::sync::{oneshot, watch};
use tokio::time::timeout;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async};

fn document(scenario: &str) -> Value {
    let path =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../bridge-project/tests/fixtures/studio/transitions.json");
    let mut doc: Value = serde_json::from_str(&fs::read_to_string(path).expect("fixture")).expect("json");
    doc["project"]["settings"]["output"] = json!({
        "destination": { "service": "custom", "url": format!("rtmp://fake/{scenario}"), "streamKey": "secret-key" },
        "video": { "bitrateKbps": 3000, "encoder": "h264_nvenc", "keyframeIntervalSec": 2 },
        "audio": { "bitrateKbps": 128 }
    });
    doc
}

fn clock() -> Clock {
    let tick = Arc::new(AtomicU64::new(0));
    Arc::new(move || format!("2026-12-04T12:00:{:02}Z", tick.fetch_add(1, Ordering::SeqCst) % 60))
}

struct Running {
    addr: std::net::SocketAddr,
    _stop: oneshot::Sender<()>,
}

async fn start() -> Running {
    let encoders = vec![info(spec(LIBX264).expect("x264"))];
    let config = Config {
        port: 0,
        origins: vec!["http://localhost:3000".to_owned()],
        bridge_version: "0.0.0".to_owned(),
        capabilities: Capabilities {
            device_platform: DevicePlatform::None,
            encoders: encoders.clone(),
            features: Vec::new(),
            project_format_versions: vec![4],
            renderer: None,
        },
    };
    let mut ffmpeg = FfmpegConfig::new(Some(PathBuf::from(env!("CARGO_BIN_EXE_fake-ffmpeg"))), encoders);
    ffmpeg.stop_grace = Duration::from_millis(400);
    let (server, _) = Server::bind(config, |publisher| {
        SessionApp::new(publisher, clock(), |reporter| {
            let (telemetry, _) = watch::channel(Telemetry::default());
            FfmpegOutput::new(ffmpeg, reporter, telemetry, None)
        })
    })
    .await
    .expect("bind");
    let addr = server.local_addr();
    let (stop, stopped) = oneshot::channel();
    tokio::spawn(async move {
        let _ = server
            .serve(async move {
                let _ = stopped.await;
            })
            .await;
    });
    Running { addr, _stop: stop }
}

struct Client {
    ws: WebSocketStream<MaybeTlsStream<TcpStream>>,
    next: u32,
}

impl Client {
    async fn open(running: &Running) -> Self {
        let (ws, _) = connect_async(format!("ws://{}/ws", running.addr))
            .await
            .expect("connect");
        let mut client = Self { ws, next: 0 };
        let ServerFrame::BridgeHello { payload } = client.frame().await else {
            panic!("no hello");
        };
        assert_eq!(payload.capabilities.encoders[0].id, LIBX264);
        client
            .command(|id| ClientFrame::Hello {
                id,
                payload: ClientHello {
                    contract: CONTRACT_VERSION,
                    client: ClientInfo {
                        name: "studio".into(),
                        version: "test".into(),
                    },
                },
            })
            .await;
        for _ in 0..3 {
            client.frame().await;
        }
        client
    }

    async fn send(&mut self, frame: impl FnOnce(RequestId) -> ClientFrame) -> String {
        self.next += 1;
        let id = format!("c-{}", self.next);
        let text = serde_json::to_string(&frame(id.as_str().into())).expect("frame");
        self.ws.send(Message::text(text)).await.expect("send");
        id
    }

    async fn frame(&mut self) -> ServerFrame {
        loop {
            let message = timeout(Duration::from_secs(5), self.ws.next())
                .await
                .expect("a frame in time")
                .expect("socket open")
                .expect("message");
            if let Message::Text(text) = message {
                return serde_json::from_str(&text).expect("server frame");
            }
        }
    }

    async fn command(&mut self, frame: impl FnOnce(RequestId) -> ClientFrame) {
        let id = self.send(frame).await;
        match self.frame().await {
            ServerFrame::Ack { id: got, .. } => assert_eq!(got.as_ref(), id),
            other => panic!("expected ack {id}, got {other:?}"),
        }
    }

    async fn session(&mut self) -> SessionState {
        match self.frame().await {
            ServerFrame::SessionState { payload } => payload.state,
            other => panic!("expected session.state, got {other:?}"),
        }
    }

    async fn rtmp(&mut self) -> bridge_contract::RtmpStatePayload {
        match self.frame().await {
            ServerFrame::RtmpState { payload } => payload,
            other => panic!("expected rtmp.state, got {other:?}"),
        }
    }

    async fn load(&mut self, scenario: &str) {
        let project = match document(scenario) {
            Value::Object(map) => ProjectBlob(map),
            _ => unreachable!(),
        };
        self.command(|id| ClientFrame::SessionLoad {
            id,
            payload: SessionLoad { revision: 1, project },
        })
        .await;
        assert_eq!(self.session().await, SessionState::Ready);
    }
}

fn stream(kind: &'static str) -> impl FnOnce(RequestId) -> ClientFrame {
    move |id| {
        let payload = Empty {};
        match kind {
            "start" => ClientFrame::StreamStart { id, payload },
            "stop" => ClientFrame::StreamStop { id, payload },
            "pause" => ClientFrame::StreamPause { id, payload },
            "resume" => ClientFrame::StreamResume { id, payload },
            other => panic!("no stream command {other}"),
        }
    }
}

#[tokio::test]
async fn a_full_cycle_with_ffmpeg() {
    let running = start().await;
    let mut studio = Client::open(&running).await;
    studio.load("live").await;

    studio.command(stream("start")).await;
    assert_eq!(studio.session().await, SessionState::Running);
    assert_eq!(studio.rtmp().await.state, RtmpState::Connecting);
    assert_eq!(studio.rtmp().await.state, RtmpState::Live);

    studio.command(stream("pause")).await;
    assert_eq!(studio.rtmp().await.state, RtmpState::Paused);
    studio.command(stream("resume")).await;
    assert_eq!(studio.rtmp().await.state, RtmpState::Connecting);
    assert_eq!(studio.rtmp().await.state, RtmpState::Live);

    studio.command(stream("stop")).await;
    assert_eq!(studio.session().await, SessionState::Stopping);
    assert_eq!(studio.rtmp().await.state, RtmpState::Idle);
    assert_eq!(studio.session().await, SessionState::Ready);
}

#[tokio::test]
async fn a_refused_connection_is_an_rtmp_error_and_bridge_keeps_working() {
    let running = start().await;
    let mut studio = Client::open(&running).await;
    studio.load("refuse").await;

    studio.command(stream("start")).await;
    assert_eq!(studio.session().await, SessionState::Running);
    assert_eq!(studio.rtmp().await.state, RtmpState::Connecting);
    let failed = studio.rtmp().await;
    assert_eq!(failed.state, RtmpState::Error);
    let error = failed.error.expect("error");
    assert_eq!(error.code, ErrorCode::OutputFailed);
    let details = error.details.expect("details");
    assert_eq!(details["reason"], "connection_refused");
    assert_eq!(details["encoder"], LIBX264, "nvenc is not here, so x264 publishes");
    assert!(!Value::Object(details.clone()).to_string().contains("secret-key"));

    studio.command(stream("stop")).await;
    assert_eq!(studio.session().await, SessionState::Stopping);
    assert_eq!(studio.rtmp().await.state, RtmpState::Idle);
    assert_eq!(studio.session().await, SessionState::Ready);
}
