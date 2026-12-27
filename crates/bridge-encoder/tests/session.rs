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
use bridge_contract::{ProgramSetScene, SceneId};
use bridge_encoder::{FfmpegConfig, FfmpegOutput, LIBX264, Telemetry, info, spec};
use bridge_render::{Compositor, FrameBus, Gpu, ProgramRenderer, Size};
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
    telemetry: watch::Receiver<Telemetry>,
    _renderer: Option<ProgramRenderer>,
    _stop: oneshot::Sender<()>,
}

async fn start() -> Running {
    Box::pin(start_with(None)).await
}

/// Bridge with Program Output, or `None` without a GPU adapter.
async fn start_rendering() -> Option<Running> {
    let gpu = match Gpu::new() {
        Ok(gpu) => gpu,
        Err(error) if std::env::var_os("BRIDGE_REQUIRE_GPU").is_none() => {
            #[expect(clippy::print_stderr, reason = "tells why the test did nothing")]
            {
                eprintln!("skipping: {error}");
            }
            return None;
        }
        Err(error) => panic!("BRIDGE_REQUIRE_GPU is set: {error}"),
    };
    Some(Box::pin(start_with(Some(Compositor::new(gpu, Size::new(320.0, 180.0))))).await)
}

async fn start_with(compositor: Option<Compositor>) -> Running {
    let encoders = vec![info(spec(LIBX264).expect("x264"))];
    let config = Config {
        port: 0,
        origins: vec!["http://localhost:3000".to_owned()],
        bridge_version: "0.0.0".to_owned(),
        assets: None,
        preview: None,
        scene_preview: None,
        source_previews: None,
        director_cameras: None,
        director_sound: None,
        late_features: bridge_server::LateFeatures::default(),
        capabilities: Capabilities {
            device_platform: DevicePlatform::None,
            encoders: encoders.clone(),
            features: Vec::new(),
            project_format_versions: vec![4],
            renderer: None,
            effects: Vec::new(),
        },
    };
    let mut ffmpeg = FfmpegConfig::new(Some(PathBuf::from(env!("CARGO_BIN_EXE_fake-ffmpeg"))), encoders);
    ffmpeg.stop_grace = Duration::from_millis(400);
    let bus = FrameBus::new();
    if compositor.is_some() {
        ffmpeg = ffmpeg.with_program(bus.clone());
    }
    let (telemetry_tx, telemetry) = watch::channel(Telemetry::default());
    let mut renderer = None;
    let (server, _) = Server::bind(config, |publisher| {
        let app = SessionApp::new(publisher, clock(), |reporter| {
            FfmpegOutput::new(ffmpeg, reporter, telemetry_tx, None)
        });
        renderer = compositor.map(|compositor| ProgramRenderer::spawn(compositor, app.program(), bus).expect("thread"));
        app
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
    Running {
        addr,
        telemetry,
        _renderer: renderer,
        _stop: stop,
    }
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

    /// Sends a command and waits for its ack, skipping the state frames before it.
    async fn command_and_skip(&mut self, frame: impl FnOnce(RequestId) -> ClientFrame) {
        let id = self.send(frame).await;
        loop {
            match self.frame().await {
                ServerFrame::Ack { id: got, .. } if got.as_ref() == id => return,
                ServerFrame::Error { .. } => panic!("{id} failed"),
                _ => {}
            }
        }
    }

    async fn load(&mut self, scenario: &str) {
        self.load_document(document(scenario)).await;
    }

    async fn load_document(&mut self, document: Value) {
        let project = match document {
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
    let running = Box::pin(start()).await;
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
    let running = Box::pin(start()).await;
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

#[tokio::test]
async fn program_output_flows_through_scene_changes_without_a_restart() {
    let Some(running) = Box::pin(start_rendering()).await else {
        return;
    };
    let mut studio = Client::open(&running).await;
    let mut document = document("live");
    document["project"]["settings"]["outputProfile"]["width"] = json!(320);
    document["project"]["settings"]["outputProfile"]["height"] = json!(180);
    let scenes: Vec<String> = document["project"]["scenes"]
        .as_array()
        .expect("scenes")
        .iter()
        .map(|scene| scene["id"].as_str().expect("id").to_owned())
        .collect();
    studio.load_document(document).await;

    studio.command(stream("start")).await;
    assert_eq!(studio.session().await, SessionState::Running);
    assert_eq!(studio.rtmp().await.state, RtmpState::Connecting);
    assert_eq!(studio.rtmp().await.state, RtmpState::Live);

    let telemetry = running.telemetry.clone();
    let pid = telemetry.borrow().pid.expect("ffmpeg runs");
    let frames = || telemetry.borrow().progress.as_ref().and_then(|p| p.frame).unwrap_or(0);
    let before = frames();
    let started = std::time::Instant::now();
    for round in 0..5 {
        let scene = SceneId::from(scenes[(round + 1) % scenes.len()].as_str());
        studio
            .command_and_skip(|id| ClientFrame::ProgramSetScene {
                id,
                payload: ProgramSetScene {
                    scene_id: scene,
                    keep_auto: false,
                },
            })
            .await;
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "about 30")]
    let expected = (started.elapsed().as_secs_f64() * 30.0) as u64;
    let got = frames() - before;
    assert!(got * 10 >= expected * 8, "{got} frames, the clock asked for {expected}");
    assert_eq!(telemetry.borrow().pid, Some(pid), "a scene change restarted ffmpeg");

    studio.command_and_skip(stream("stop")).await;
    timeout(Duration::from_secs(5), async {
        while telemetry.borrow().pid.is_some() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("ffmpeg stopped");
}
