//! `SessionApp` behind the real transport, over a WebSocket on `127.0.0.1`.

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bridge_contract::{
    CONTRACT_VERSION, Capabilities, ClientFrame, ClientHello, ClientInfo, DevicePlatform, DevicesList, Empty,
    ErrorCode, MediaAction, MediaControl, MediaFilm, MediaFilmState, OverlayVoiceGain, OverlayVoiceStart,
    OverlayVoiceStop, ProgramSetScene, ProjectBlob, ProjectUpdate, RecordingState, RtmpState, SceneId, ScreenPick,
    ScreenPickOutcome, ScreenPickTarget, ServerFrame, SessionLoad, SessionState, WindowInfo, source_error_code,
};
use bridge_platform::{LiveError, PickError, PickTarget, PickedScreen, ScreenPicker};
use bridge_server::{Config, Server};
use bridge_session::{
    Clock, Films, LiveMix, NoOutput, OverlayVoices, ProgramView, RecorderCommand, RecorderEvent, RecorderReporter,
    SessionApp, SimulatedOutput, VoiceRequest,
};
use futures_util::{SinkExt, StreamExt};
use serde_json::Value;
use tokio::net::TcpStream;
use tokio::sync::{oneshot, watch};
use tokio::time::timeout;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async};

type Ws = WebSocketStream<MaybeTlsStream<TcpStream>>;

fn document() -> Value {
    let path =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../bridge-project/tests/fixtures/studio/transitions.json");
    let mut doc: Value = serde_json::from_str(&fs::read_to_string(path).expect("fixture")).expect("json");
    doc["project"]["settings"]["output"]["destination"] =
        serde_json::json!({ "service": "custom", "url": "rtmp://127.0.0.1:1935/live", "streamKey": "moonbase" });
    doc
}

fn blob(value: Value) -> ProjectBlob {
    match value {
        Value::Object(map) => ProjectBlob(map),
        other => panic!("not an object: {other}"),
    }
}

/// A clock that moves one second per call, so every `since` differs.
fn test_clock() -> Clock {
    let tick = Arc::new(AtomicU64::new(0));
    Arc::new(move || format!("2026-01-01T00:00:{:02}Z", tick.fetch_add(1, Ordering::SeqCst) % 60))
}

struct Running {
    addr: std::net::SocketAddr,
    stop: Option<oneshot::Sender<()>>,
    program: Option<watch::Receiver<ProgramView>>,
    /// What the mixer would read.
    live_mix: Option<watch::Receiver<LiveMix>>,
}

impl Drop for Running {
    fn drop(&mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
    }
}

fn config() -> Config {
    Config {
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
            encoders: Vec::new(),
            features: Vec::new(),
            project_format_versions: vec![4],
            renderer: None,
            effects: Vec::new(),
        },
    }
}

async fn start(simulate: bool) -> Running {
    start_with(simulate, None).await
}

/// What the overlay port was asked.
#[derive(Debug, Clone, PartialEq)]
enum Call {
    Start(VoiceRequest),
    Stop(String),
    Gain(String, f64, bool),
}

#[derive(Default)]
struct Recorder(Mutex<Vec<Call>>);

impl Recorder {
    fn calls(&self) -> Vec<Call> {
        self.0.lock().expect("calls").clone()
    }
}

impl OverlayVoices for Recorder {
    fn start(&self, voice: VoiceRequest) {
        self.0.lock().expect("calls").push(Call::Start(voice));
    }

    fn stop(&self, instance_id: &str) {
        self.0.lock().expect("calls").push(Call::Stop(instance_id.to_owned()));
    }

    fn gain(&self, instance_id: &str, volume_db: f64, muted: bool) {
        self.0
            .lock()
            .expect("calls")
            .push(Call::Gain(instance_id.to_owned(), volume_db, muted));
    }
}

async fn start_with(simulate: bool, overlay: Option<Arc<Recorder>>) -> Running {
    start_all(simulate, overlay, None).await
}

async fn start_all(simulate: bool, overlay: Option<Arc<Recorder>>, films: Option<Arc<FakeFilms>>) -> Running {
    start_mixing(simulate, overlay, films, false).await
}

async fn start_mixing(
    simulate: bool,
    overlay: Option<Arc<Recorder>>,
    films: Option<Arc<FakeFilms>>,
    mixing: bool,
) -> Running {
    let mut program = None;
    let mut live_mix = None;
    let (server, _) = if simulate {
        let (server, publisher) = Server::bind(config(), |publisher| {
            let app = SessionApp::new(publisher, test_clock(), |reporter| {
                SimulatedOutput::new(reporter, Duration::from_millis(30))
            });
            if let Some(overlay) = overlay {
                app.set_overlay(overlay);
            }
            if let Some(films) = films {
                app.set_films(films);
            }
            program = Some(app.program());
            live_mix = mixing.then(|| app.live_mix());
            app
        })
        .await
        .expect("bind");
        (server, publisher)
    } else {
        Server::bind(config(), |publisher| {
            SessionApp::new(publisher, test_clock(), |_| NoOutput)
        })
        .await
        .expect("bind")
    };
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
        stop: Some(stop),
        program,
        live_mix,
    }
}

struct Client {
    ws: Ws,
    next: u32,
}

impl Client {
    /// Connects, runs the handshake, and returns the snapshot.
    async fn open(running: &Running) -> (Self, Vec<ServerFrame>) {
        let (ws, _) = connect_async(format!("ws://{}/ws", running.addr))
            .await
            .expect("connect");
        let mut client = Self { ws, next: 0 };
        assert!(matches!(client.frame().await, ServerFrame::BridgeHello { .. }));
        let id = client.send(|id| ClientFrame::Hello {
            id,
            payload: ClientHello {
                contract: CONTRACT_VERSION,
                client: ClientInfo {
                    name: "studio".into(),
                    version: "test".into(),
                },
            },
        });
        let id = id.await;
        client.expect_ack(&id).await;
        let snapshot = vec![client.frame().await, client.frame().await, client.frame().await];
        (client, snapshot)
    }

    async fn send(&mut self, frame: impl FnOnce(bridge_contract::RequestId) -> ClientFrame) -> String {
        self.next += 1;
        let id = format!("c-{}", self.next);
        let text = serde_json::to_string(&frame(id.as_str().into())).expect("frame");
        self.ws.send(Message::text(text)).await.expect("send");
        id
    }

    async fn frame(&mut self) -> ServerFrame {
        loop {
            let message = timeout(Duration::from_secs(2), self.ws.next())
                .await
                .expect("a frame in time")
                .expect("socket open")
                .expect("message");
            if let Message::Text(text) = message {
                return serde_json::from_str(&text).expect("server frame");
            }
        }
    }

    async fn expect_ack(&mut self, id: &str) {
        match self.frame().await {
            ServerFrame::Ack { id: got, .. } => assert_eq!(got.as_ref(), id),
            other => panic!("expected ack {id}, got {other:?}"),
        }
    }

    async fn expect_error(&mut self, id: &str, code: ErrorCode) -> bridge_contract::ErrorPayload {
        match self.frame().await {
            ServerFrame::Error { id: got, payload } => {
                assert_eq!(got.as_ref().map(AsRef::as_ref), Some(id));
                assert_eq!(payload.code, code, "{payload:?}");
                payload
            }
            other => panic!("expected error {code:?}, got {other:?}"),
        }
    }

    async fn session(&mut self) -> bridge_contract::SessionStatePayload {
        match self.frame().await {
            ServerFrame::SessionState { payload } => payload,
            other => panic!("expected session.state, got {other:?}"),
        }
    }

    async fn rtmp(&mut self) -> RtmpState {
        match self.frame().await {
            ServerFrame::RtmpState { payload } => payload.state,
            other => panic!("expected rtmp.state, got {other:?}"),
        }
    }

    async fn command(&mut self, frame: impl FnOnce(bridge_contract::RequestId) -> ClientFrame) {
        let id = self.send(frame).await;
        self.expect_ack(&id).await;
    }
}

fn load(revision: u64, project: Value) -> impl FnOnce(bridge_contract::RequestId) -> ClientFrame {
    move |id| ClientFrame::SessionLoad {
        id,
        payload: SessionLoad {
            revision,
            project: blob(project),
        },
    }
}

fn update(base_revision: u64, revision: u64, project: Value) -> impl FnOnce(bridge_contract::RequestId) -> ClientFrame {
    move |id| ClientFrame::ProjectUpdate {
        id,
        payload: ProjectUpdate {
            revision,
            base_revision,
            project: blob(project),
        },
    }
}

fn stream(kind: &'static str) -> impl FnOnce(bridge_contract::RequestId) -> ClientFrame {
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
async fn load_update_and_reject_over_the_socket() {
    let running = start(true).await;
    let (mut studio, snapshot) = Client::open(&running).await;
    match &snapshot[0] {
        ServerFrame::SessionState { payload } => {
            assert_eq!(payload.state, SessionState::Connected);
            assert_eq!(payload.revision, None);
        }
        other => panic!("{other:?}"),
    }

    studio.command(load(100, document())).await;
    let state = studio.session().await;
    assert_eq!(state.state, SessionState::Ready);
    assert_eq!(state.revision, Some(100));
    let first = state.program_scene_id.clone().expect("program scene");

    studio.command(update(100, 101, document())).await;
    assert_eq!(studio.session().await.revision, Some(101));

    let id = studio.send(update(100, 102, document())).await;
    studio.expect_error(&id, ErrorCode::RevisionConflict).await;

    let mut broken = document();
    broken["project"]["scenes"][0]["elements"] = Value::from("nope");
    let id = studio.send(update(101, 102, broken)).await;
    let error = studio.expect_error(&id, ErrorCode::InvalidProject).await;
    assert_eq!(error.details.expect("details")["path"], "project.scenes[0].elements");

    let second = SceneId::from(document()["project"]["scenes"][1]["id"].as_str().expect("id"));
    studio
        .command(|id| ClientFrame::ProgramSetScene {
            id,
            payload: ProgramSetScene {
                scene_id: second.clone(),
                keep_auto: false,
            },
        })
        .await;
    let state = studio.session().await;
    assert_eq!(state.program_scene_id, Some(second));
    assert_ne!(state.program_scene_id, Some(first));
    assert_eq!(state.revision, Some(101));

    let id = studio
        .send(|id| ClientFrame::DevicesList {
            id,
            payload: DevicesList { kinds: None },
        })
        .await;
    studio.expect_ack(&id).await;
    assert!(matches!(studio.frame().await, ServerFrame::DevicesChanged { .. }));

    let id = studio
        .send(|id| ClientFrame::WindowsList { id, payload: Empty {} })
        .await;
    studio.expect_ack(&id).await;
    match studio.frame().await {
        ServerFrame::WindowsListed { payload } => assert!(payload.windows.is_empty()),
        other => panic!("expected windows.listed, got {other:?}"),
    }
}

fn voice_start(instance: &str, asset: &str) -> impl FnOnce(bridge_contract::RequestId) -> ClientFrame {
    let payload = OverlayVoiceStart {
        instance_id: instance.to_owned(),
        asset_id: asset.to_owned(),
        volume_db: -6.0,
        muted: false,
        looping: true,
        playback_rate: 1.25,
        start_time_sec: 0.5,
        end_time_sec: Some(2.0),
    };
    move |id| ClientFrame::OverlayVoiceStart { id, payload }
}

fn voice_gain(instance: &str) -> impl FnOnce(bridge_contract::RequestId) -> ClientFrame {
    let payload = OverlayVoiceGain {
        instance_id: instance.to_owned(),
        volume_db: -12.0,
        muted: true,
    };
    move |id| ClientFrame::OverlayVoiceGain { id, payload }
}

fn voice_stop(instance: &str) -> impl FnOnce(bridge_contract::RequestId) -> ClientFrame {
    let payload = OverlayVoiceStop {
        instance_id: instance.to_owned(),
    };
    move |id| ClientFrame::OverlayVoiceStop { id, payload }
}

const STING: &str = "00000000-0000-4000-8000-000000000016";
const STING_SHA: &str = "7374696e672e6d70330000000000000000000000000000000000000000000000";

/// The mixer fixture with two more assets: a picture, and a sound without a digest.
fn sound_document() -> Value {
    let path =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../bridge-project/tests/fixtures/studio/audio-mixer.json");
    let mut doc: Value = serde_json::from_str(&fs::read_to_string(path).expect("fixture")).expect("json");
    let assets = doc["project"]["assets"].as_array_mut().expect("assets");
    assets.push(serde_json::json!({
        "id": "picture", "name": "p.png", "type": "image",
        "location": { "kind": "storageKey", "key": "assets/p.png" },
        "availability": "available",
        "metadata": { "sha256": STING_SHA }
    }));
    assets.push(serde_json::json!({
        "id": "no-digest", "name": "n.mp3", "type": "audio",
        "location": { "kind": "storageKey", "key": "assets/n.mp3" },
        "availability": "available"
    }));
    doc
}

#[tokio::test]
async fn without_a_mixer_overlay_voices_are_not_supported() {
    let running = start(true).await;
    let (mut studio, _) = Client::open(&running).await;
    studio.command(load(1, document())).await;
    studio.session().await;

    let id = studio.send(voice_start("voice-1", "asset-sting")).await;
    studio.expect_error(&id, ErrorCode::NotSupported).await;
    let id = studio.send(voice_gain("voice-1")).await;
    studio.expect_error(&id, ErrorCode::NotSupported).await;
    let id = studio.send(voice_stop("voice-1")).await;
    studio.expect_error(&id, ErrorCode::NotSupported).await;

    // The socket stays open.
    let id = studio
        .send(|id| ClientFrame::DevicesList {
            id,
            payload: DevicesList { kinds: None },
        })
        .await;
    studio.expect_ack(&id).await;
}

#[tokio::test]
async fn overlay_voices_need_a_loaded_document() {
    let recorder = Arc::new(Recorder::default());
    let running = start_with(true, Some(Arc::clone(&recorder))).await;
    let (mut studio, _) = Client::open(&running).await;
    for frame in [
        Box::new(voice_start("voice-1", STING)) as Box<dyn FnOnce(_) -> ClientFrame + Send>,
        Box::new(voice_gain("voice-1")),
        Box::new(voice_stop("voice-1")),
    ] {
        let id = studio.send(frame).await;
        studio.expect_error(&id, ErrorCode::InvalidState).await;
    }
    assert!(recorder.calls().is_empty());
}

#[tokio::test]
async fn a_voice_must_name_an_audio_asset_of_the_document() {
    let recorder = Arc::new(Recorder::default());
    let running = start_with(true, Some(Arc::clone(&recorder))).await;
    let (mut studio, _) = Client::open(&running).await;
    studio.command(load(1, sound_document())).await;
    studio.session().await;

    for asset in ["not-in-the-document", "picture"] {
        let id = studio.send(voice_start("voice-1", asset)).await;
        studio.expect_error(&id, ErrorCode::InvalidPayload).await;
    }
    assert!(recorder.calls().is_empty(), "nothing reached the mixer");
}

#[tokio::test]
async fn overlay_commands_reach_the_mixer_with_the_digest_of_the_asset() {
    let recorder = Arc::new(Recorder::default());
    let running = start_with(true, Some(Arc::clone(&recorder))).await;
    let (mut studio, _) = Client::open(&running).await;
    studio.command(load(1, sound_document())).await;
    studio.session().await;

    studio.command(voice_start("voice-1", STING)).await;
    // An audio asset without a digest is acked: the voice ends as failed, from the mixer.
    studio.command(voice_start("voice-2", "no-digest")).await;
    // Unknown instances are acked and passed on, and the mixer ignores them.
    studio.command(voice_gain("nobody")).await;
    studio.command(voice_stop("nobody")).await;

    assert_eq!(
        recorder.calls(),
        vec![
            Call::Start(VoiceRequest {
                instance_id: "voice-1".to_owned(),
                sha256: Some(STING_SHA.to_owned()),
                volume_db: -6.0,
                muted: false,
                looping: true,
                playback_rate: 1.25,
                start_time_sec: 0.5,
                end_time_sec: Some(2.0),
            }),
            Call::Start(VoiceRequest {
                instance_id: "voice-2".to_owned(),
                sha256: None,
                volume_db: -6.0,
                muted: false,
                looping: true,
                playback_rate: 1.25,
                start_time_sec: 0.5,
                end_time_sec: Some(2.0),
            }),
            Call::Gain("nobody".to_owned(), -12.0, true),
            Call::Stop("nobody".to_owned()),
        ]
    );
}

#[tokio::test]
async fn overlay_voices_work_while_the_stream_runs() {
    let recorder = Arc::new(Recorder::default());
    let running = start_with(true, Some(Arc::clone(&recorder))).await;
    let (mut studio, _) = Client::open(&running).await;
    let mut doc = sound_document();
    doc["project"]["settings"]["output"]["destination"] =
        serde_json::json!({ "service": "custom", "url": "rtmp://127.0.0.1:1935/live", "streamKey": "moonbase" });
    studio.command(load(1, doc)).await;
    studio.session().await;
    studio.command(stream("start")).await;
    assert_eq!(studio.session().await.state, SessionState::Running);
    assert_eq!(studio.rtmp().await, RtmpState::Connecting);
    assert_eq!(studio.rtmp().await, RtmpState::Live);
    studio.command(voice_start("voice-1", STING)).await;
    assert_eq!(recorder.calls().len(), 1);
}

#[tokio::test]
async fn a_simulated_stream_cycle_reaches_every_tab() {
    let running = start(true).await;
    let (mut studio, _) = Client::open(&running).await;
    studio.command(load(1, document())).await;
    studio.session().await;
    let (mut watcher, snapshot) = Client::open(&running).await;
    match &snapshot[0] {
        ServerFrame::SessionState { payload } => assert_eq!(payload.revision, Some(1)),
        other => panic!("{other:?}"),
    }

    studio.command(stream("start")).await;
    for tab in [&mut studio, &mut watcher] {
        assert_eq!(tab.session().await.state, SessionState::Running);
        assert_eq!(tab.rtmp().await, RtmpState::Connecting);
        assert_eq!(tab.rtmp().await, RtmpState::Live);
    }

    studio.command(stream("pause")).await;
    assert_eq!(studio.rtmp().await, RtmpState::Paused);
    studio.command(stream("resume")).await;
    assert_eq!(studio.rtmp().await, RtmpState::Connecting);
    assert_eq!(studio.rtmp().await, RtmpState::Live);

    studio.command(stream("stop")).await;
    assert_eq!(studio.session().await.state, SessionState::Stopping);
    assert_eq!(studio.rtmp().await, RtmpState::Idle);
    assert_eq!(studio.session().await.state, SessionState::Ready);
}

#[tokio::test]
async fn a_dropped_tab_leaves_the_stream_running() {
    let running = start(true).await;
    let (mut studio, _) = Client::open(&running).await;
    studio.command(load(5, document())).await;
    studio.session().await;
    studio.command(stream("start")).await;
    studio.session().await;
    studio.rtmp().await;
    assert_eq!(studio.rtmp().await, RtmpState::Live);
    drop(studio);

    let (_reloaded, snapshot) = Client::open(&running).await;
    match (&snapshot[0], &snapshot[1]) {
        (ServerFrame::SessionState { payload: session }, ServerFrame::RtmpState { payload: rtmp }) => {
            assert_eq!(session.state, SessionState::Running);
            assert_eq!(session.revision, Some(5));
            assert_eq!(rtmp.state, RtmpState::Live);
        }
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn without_an_output_start_is_not_supported_and_load_still_works() {
    let running = start(false).await;
    let (mut studio, _) = Client::open(&running).await;
    studio.command(load(1, document())).await;
    assert_eq!(studio.session().await.state, SessionState::Ready);
    let id = studio.send(stream("start")).await;
    studio.expect_error(&id, ErrorCode::NotSupported).await;
}

/// Program Output reads the document and the Program scene from one channel, so it never
/// draws a new document with the scene of the old one.
#[tokio::test]
async fn program_view_follows_load_update_and_set_scene() {
    let running = start(true).await;
    let mut program = running.program.clone().expect("program receiver");
    assert!(program.borrow().project.is_none());
    let (mut studio, _) = Client::open(&running).await;

    studio.command(load(100, document())).await;
    let state = studio.session().await;
    program.changed().await.expect("view after load");
    {
        let view = program.borrow_and_update();
        assert_eq!(view.project.as_ref().map(|loaded| loaded.revision), Some(100));
        assert_eq!(view.scene_id, state.program_scene_id);
        assert!(view.scene().is_some());
    }

    let second = SceneId::from(document()["project"]["scenes"][1]["id"].as_str().expect("id"));
    studio
        .command(|id| ClientFrame::ProgramSetScene {
            id,
            payload: ProgramSetScene {
                scene_id: second.clone(),
                keep_auto: false,
            },
        })
        .await;
    studio.session().await;
    program.changed().await.expect("view after setScene");
    {
        let view = program.borrow_and_update();
        assert_eq!(view.scene_id.as_ref(), Some(&second));
        assert_eq!(view.project.as_ref().map(|loaded| loaded.revision), Some(100));
    }

    // The update drops the Program scene: the document and the fallback scene arrive together.
    let mut without_second = document();
    without_second["project"]["scenes"]
        .as_array_mut()
        .expect("scenes")
        .remove(1);
    studio.command(update(100, 101, without_second)).await;
    studio.session().await;
    program.changed().await.expect("view after update");
    let view = program.borrow_and_update().clone();
    assert_eq!(view.project.as_ref().map(|loaded| loaded.revision), Some(101));
    assert_ne!(view.scene_id.as_ref(), Some(&second));
    assert!(view.scene().is_some(), "the fallback scene is in the new document");
}

fn camera(id: &str, name: &str) -> bridge_contract::Device {
    bridge_contract::Device {
        id: id.into(),
        kind: bridge_contract::DeviceKind::Camera,
        name: name.to_owned(),
        is_default: false,
        video: None,
        formats: None,
    }
}

#[tokio::test]
async fn the_device_list_reaches_the_snapshot_the_answer_and_the_events() {
    let (sender, receiver) = watch::channel(vec![camera("c1", "First")]);
    let (server, _) = Server::bind(config(), |publisher| {
        SessionApp::new(publisher, test_clock(), |_| NoOutput).with_devices(receiver)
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
    let running = Running {
        addr,
        stop: Some(stop),
        program: None,
        live_mix: None,
    };

    let (mut studio, snapshot) = Client::open(&running).await;
    match &snapshot[2] {
        ServerFrame::DevicesChanged { payload } => {
            assert_eq!(payload.devices.len(), 1);
            assert_eq!(payload.devices[0].name, "First");
        }
        other => panic!("expected devices.changed in the snapshot, got {other:?}"),
    }

    // A filter that matches nothing answers with an empty list.
    let id = studio
        .send(|id| ClientFrame::DevicesList {
            id,
            payload: DevicesList {
                kinds: Some(vec![bridge_contract::DeviceKind::Display]),
            },
        })
        .await;
    studio.expect_ack(&id).await;
    match studio.frame().await {
        ServerFrame::DevicesChanged { payload } => assert!(payload.devices.is_empty()),
        other => panic!("expected devices.changed, got {other:?}"),
    }

    // A change on the platform side becomes an event for every tab.
    sender
        .send(vec![camera("c1", "First"), camera("c2", "Second")])
        .expect("receiver alive");
    match studio.frame().await {
        ServerFrame::DevicesChanged { payload } => assert_eq!(payload.devices.len(), 2),
        other => panic!("expected devices.changed after the change, got {other:?}"),
    }
}

#[tokio::test]
async fn windows_list_answers_with_what_the_lister_finds() {
    let chrome = WindowInfo {
        id: "window:chrome.exe:Chrome_WidgetWin_1:0x10".to_owned(),
        title: "Docs".to_owned(),
        app: "chrome.exe".to_owned(),
        width: 1280,
        height: 720,
    };
    let listed = vec![chrome.clone()];
    let (server, _) = Server::bind(config(), move |publisher| {
        SessionApp::new(publisher, test_clock(), |_| NoOutput).with_windows(Arc::new(move || listed.clone()))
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
    let running = Running {
        addr,
        stop: Some(stop),
        program: None,
        live_mix: None,
    };
    let (mut studio, _) = Client::open(&running).await;
    let id = studio
        .send(|id| ClientFrame::WindowsList { id, payload: Empty {} })
        .await;
    studio.expect_ack(&id).await;
    match studio.frame().await {
        ServerFrame::WindowsListed { payload } => assert_eq!(payload.windows, vec![chrome]),
        other => panic!("expected windows.listed, got {other:?}"),
    }
}

/// A dialog that answers with what the test queued, in order.
struct FakePicker(Mutex<Vec<Result<PickedScreen, PickError>>>);

impl ScreenPicker for FakePicker {
    fn pick(&self, target: PickTarget) -> Result<PickedScreen, PickError> {
        let answer = self.0.lock().expect("answers").remove(0);
        if let Ok(picked) = &answer {
            assert_eq!(picked.target, target);
        }
        answer
    }
}

#[tokio::test]
async fn a_screen_pick_is_acked_and_then_answered_with_screen_picked() {
    let picked = PickedScreen {
        id: "portal:0123456789abcdef0123456789abcdef".to_owned(),
        target: PickTarget::Window,
        width: Some(1280),
        height: Some(720),
    };
    let failed = LiveError {
        code: source_error_code::UNSUPPORTED,
        message: "no portal".to_owned(),
    };
    let dialog = Arc::new(FakePicker(Mutex::new(vec![
        Ok(picked.clone()),
        Err(PickError::Busy),
        Err(PickError::Cancelled),
        Err(PickError::Failed(failed)),
    ])));
    let (server, _) = Server::bind(config(), move |publisher| {
        SessionApp::new(publisher, test_clock(), |_| NoOutput).with_screen_picker(dialog)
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
    let running = Running {
        addr,
        stop: Some(stop),
        program: None,
        live_mix: None,
    };
    // No document is loaded: the command is valid in every state of the session.
    let (mut studio, _) = Client::open(&running).await;
    let mut answers = Vec::new();
    for _ in 0..4 {
        let id = studio
            .send(|id| ClientFrame::ScreenPick {
                id,
                payload: ScreenPick {
                    target: ScreenPickTarget::Window,
                },
            })
            .await;
        studio.expect_ack(&id).await;
        match studio.frame().await {
            ServerFrame::ScreenPicked { payload } => {
                assert_eq!(payload.command_id.as_ref(), id);
                answers.push(payload);
            }
            other => panic!("expected screen.picked, got {other:?}"),
        }
    }
    assert_eq!(answers[0].outcome, ScreenPickOutcome::Picked);
    assert_eq!(answers[0].display_id.as_deref(), Some(picked.id.as_str()));
    assert_eq!(answers[0].capture_target, Some(ScreenPickTarget::Window));
    assert_eq!((answers[0].width, answers[0].height), (Some(1280), Some(720)));
    assert_eq!(answers[1].outcome, ScreenPickOutcome::Busy);
    assert_eq!(answers[2].outcome, ScreenPickOutcome::Cancelled);
    assert_eq!(answers[2].display_id, None);
    assert_eq!(answers[3].outcome, ScreenPickOutcome::Failed);
    assert_eq!(answers[3].code.as_deref(), Some(source_error_code::UNSUPPORTED));
    assert_eq!(answers[3].message.as_deref(), Some("no portal"));
}

#[tokio::test]
async fn without_a_picker_screen_pick_is_not_supported() {
    let running = start(false).await;
    let (mut studio, _) = Client::open(&running).await;
    let id = studio
        .send(|id| ClientFrame::ScreenPick {
            id,
            payload: ScreenPick {
                target: ScreenPickTarget::Display,
            },
        })
        .await;
    studio.expect_error(&id, ErrorCode::NotSupported).await;
}

// --- The recorder behind the socket ----------------------------------------------------------

/// A recorder that writes down what it is told, and lets the test report back.
#[derive(Default)]
struct FakeRecorder {
    commands: Mutex<Vec<RecorderCommand>>,
}

impl bridge_session::Recorder for FakeRecorder {
    fn command(&self, command: RecorderCommand) {
        self.commands.lock().expect("commands").push(command);
    }
}

struct Recording {
    running: Running,
    recorder: Arc<FakeRecorder>,
    reporter: RecorderReporter,
}

async fn start_recording(with_recorder: bool) -> Recording {
    let recorder = Arc::new(FakeRecorder::default());
    let reporter = Arc::new(Mutex::new(None));
    let (server, _) = Server::bind(config(), {
        let recorder = Arc::clone(&recorder);
        let reporter = Arc::clone(&reporter);
        move |publisher| {
            let app = SessionApp::new(publisher, test_clock(), |reporter| {
                SimulatedOutput::new(reporter, Duration::from_millis(30))
            });
            if with_recorder {
                app.set_recorder(|made| {
                    *reporter.lock().expect("reporter") = Some(made);
                    recorder
                });
            }
            app
        }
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
    let reporter = reporter
        .lock()
        .expect("reporter")
        .take()
        .unwrap_or_else(|| RecorderReporter::channel().0);
    Recording {
        running: Running {
            addr,
            stop: Some(stop),
            program: None,
            live_mix: None,
        },
        recorder,
        reporter,
    }
}

fn recording_command(kind: &'static str) -> impl FnOnce(bridge_contract::RequestId) -> ClientFrame {
    move |id| match kind {
        "start" => ClientFrame::RecordingStart { id, payload: Empty {} },
        _ => ClientFrame::RecordingStop { id, payload: Empty {} },
    }
}

impl Client {
    async fn recording(&mut self) -> bridge_contract::RecordingStatePayload {
        match self.frame().await {
            ServerFrame::RecordingState { payload } => payload,
            other => panic!("expected recording.state, got {other:?}"),
        }
    }
}

#[tokio::test]
async fn a_recording_cycle_reaches_every_tab_and_leaves_the_session_alone() {
    let rec = start_recording(true).await;
    let (mut studio, _) = Client::open(&rec.running).await;
    assert_eq!(
        studio.recording().await.state,
        RecordingState::Idle,
        "repeated after the snapshot"
    );
    studio.command(load(1, document())).await;
    assert_eq!(studio.session().await.state, SessionState::Ready);
    let (mut watcher, _) = Client::open(&rec.running).await;
    assert_eq!(watcher.recording().await.state, RecordingState::Idle);
    // The repeat goes to every socket, as `monitor.state` does: it is the same state again.
    assert_eq!(studio.recording().await.state, RecordingState::Idle);

    studio.command(recording_command("start")).await;
    for tab in [&mut studio, &mut watcher] {
        assert_eq!(tab.recording().await.state, RecordingState::Starting);
    }
    assert!(matches!(
        rec.recorder.commands.lock().expect("commands").as_slice(),
        [RecorderCommand::Start(settings)] if settings.width == 1920
    ));
    rec.reporter.report(RecorderEvent::Opening {
        folder: "/v".to_owned(),
        file: "a.mkv".to_owned(),
    });
    rec.reporter.report(RecorderEvent::Started);
    for tab in [&mut studio, &mut watcher] {
        assert_eq!(tab.recording().await.file.as_deref(), Some("a.mkv"));
        assert_eq!(tab.recording().await.state, RecordingState::Recording);
    }

    // A tab that comes while it records gets the state after the snapshot, and the snapshot says
    // `ready`.
    let (mut late, snapshot) = Client::open(&rec.running).await;
    assert!(matches!(&snapshot[0], ServerFrame::SessionState { payload } if payload.state == SessionState::Ready));
    assert_eq!(late.recording().await.state, RecordingState::Recording);
    for tab in [&mut studio, &mut watcher] {
        assert_eq!(tab.recording().await.state, RecordingState::Recording, "the repeat");
    }

    studio.command(recording_command("stop")).await;
    assert_eq!(studio.recording().await.state, RecordingState::Stopping);
    rec.reporter.report(RecorderEvent::Stopped);
    assert_eq!(studio.recording().await.state, RecordingState::Idle);
    assert_eq!(
        studio.session().await.state,
        SessionState::Ready,
        "session.state is sent again"
    );
    let id = studio.send(recording_command("stop")).await;
    studio.expect_error(&id, ErrorCode::InvalidState).await;
}

#[tokio::test]
async fn without_a_recorder_there_is_no_extra_frame_and_start_is_not_supported() {
    let rec = start_recording(false).await;
    let (mut studio, _) = Client::open(&rec.running).await;
    studio.command(load(1, document())).await;
    studio.session().await;
    // The next frame is the answer: no `recording.state` came after the snapshot.
    let id = studio.send(recording_command("start")).await;
    studio.expect_error(&id, ErrorCode::NotSupported).await;
}

#[tokio::test]
async fn the_session_alone_has_no_benchmark() {
    let rec = start_recording(false).await;
    let (mut studio, _) = Client::open(&rec.running).await;
    let id = studio
        .send(|id| ClientFrame::BenchmarkStart { id, payload: Empty {} })
        .await;
    studio.expect_error(&id, ErrorCode::NotSupported).await;
    let id = studio
        .send(|id| ClientFrame::BenchmarkCancel { id, payload: Empty {} })
        .await;
    studio.expect_error(&id, ErrorCode::NotSupported).await;
}

#[tokio::test]
async fn the_session_alone_has_no_director() {
    let rec = start_recording(false).await;
    let (mut studio, _) = Client::open(&rec.running).await;
    let id = studio
        .send(|id| ClientFrame::DirectorSetMode {
            id,
            payload: bridge_contract::DirectorSetMode {
                mode: bridge_contract::DirectorMode::Auto,
            },
        })
        .await;
    studio.expect_error(&id, ErrorCode::NotSupported).await;
}

#[tokio::test]
async fn the_session_alone_cannot_pause_a_director() {
    let rec = start_recording(false).await;
    let (mut studio, _) = Client::open(&rec.running).await;
    let id = studio
        .send(|id| ClientFrame::DirectorPause { id, payload: Empty {} })
        .await;
    studio.expect_error(&id, ErrorCode::NotSupported).await;
}

#[tokio::test]
async fn the_session_alone_has_no_global_hotkeys() {
    let rec = start_recording(false).await;
    let (mut studio, _) = Client::open(&rec.running).await;
    let id = studio
        .send(|id| ClientFrame::HotkeysSet {
            id,
            payload: bridge_contract::HotkeysSet {
                enabled: true,
                bindings: Vec::new(),
            },
        })
        .await;
    studio.expect_error(&id, ErrorCode::NotSupported).await;
}

#[tokio::test]
async fn the_session_alone_has_no_scene_preview() {
    let rec = start_recording(false).await;
    let (mut studio, _) = Client::open(&rec.running).await;
    let id = studio
        .send(|id| ClientFrame::PreviewSetScene {
            id,
            payload: bridge_contract::PreviewSetScene { scene_id: None },
        })
        .await;
    studio.expect_error(&id, ErrorCode::NotSupported).await;
}

const FILM_SOURCE: &str = "00000000-0000-4000-8000-000000000006";
const OTHER_FILM_SOURCE: &str = "00000000-0000-4000-8000-000000000007";

fn film_document() -> Value {
    let path =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../bridge-project/tests/fixtures/studio/video-sound.json");
    serde_json::from_str(&fs::read_to_string(path).expect("fixture")).expect("json")
}

/// What the film port was asked, and what it says is not playing.
#[derive(Default)]
struct FakeFilms {
    calls: Mutex<Vec<String>>,
    held: Mutex<Vec<MediaFilm>>,
    notify: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
}

impl FakeFilms {
    fn calls(&self) -> Vec<String> {
        self.calls.lock().expect("calls").clone()
    }

    /// The decoders changed something, as the manager thread would say.
    fn change(&self, held: Vec<MediaFilm>) {
        *self.held.lock().expect("held") = held;
        let notify = self
            .notify
            .lock()
            .expect("notify")
            .clone()
            .expect("the session set a listener");
        notify();
    }
}

impl Films for FakeFilms {
    fn control(&self, _: &bridge_project::Project, source: &bridge_contract::SourceId, action: MediaAction) {
        self.calls
            .lock()
            .expect("calls")
            .push(format!("control {source} {action:?}"));
    }

    fn retain(&self, project: &bridge_project::Project) {
        self.calls
            .lock()
            .expect("calls")
            .push(format!("retain {} sources", project.sources.len()));
    }

    fn state(&self, _: &bridge_project::Project) -> Vec<MediaFilm> {
        self.held.lock().expect("held").clone()
    }

    fn on_change(&self, notify: Arc<dyn Fn() + Send + Sync>) {
        *self.notify.lock().expect("notify") = Some(notify);
    }
}

fn film_held(source: &str, state: MediaFilmState) -> MediaFilm {
    MediaFilm {
        source_id: source.into(),
        state,
    }
}

fn media(source: &str, action: MediaAction) -> impl FnOnce(bridge_contract::RequestId) -> ClientFrame {
    let payload = MediaControl {
        source_id: source.into(),
        action,
    };
    move |id| ClientFrame::MediaControl { id, payload }
}

impl Client {
    async fn media_state(&mut self) -> Vec<MediaFilm> {
        match self.frame().await {
            ServerFrame::MediaState { payload } => payload.films,
            other => panic!("expected media.state, got {other:?}"),
        }
    }
}

#[tokio::test]
async fn without_a_film_port_media_control_is_not_supported() {
    let running = start(true).await;
    let (mut studio, _) = Client::open(&running).await;
    studio.command(load(1, film_document())).await;
    studio.session().await;
    let id = studio.send(media(FILM_SOURCE, MediaAction::Pause)).await;
    studio.expect_error(&id, ErrorCode::NotSupported).await;
}

#[tokio::test]
async fn media_control_needs_a_document_and_a_film_source() {
    let films = Arc::new(FakeFilms::default());
    let running = start_all(true, None, Some(Arc::clone(&films))).await;
    let (mut studio, snapshot) = Client::open(&running).await;
    assert_eq!(snapshot.len(), 3);
    // The handshake sends media.state after the snapshot, even with no document.
    assert_eq!(studio.media_state().await, Vec::<MediaFilm>::new());
    let id = studio.send(media(FILM_SOURCE, MediaAction::Play)).await;
    studio.expect_error(&id, ErrorCode::InvalidState).await;

    studio.command(load(1, film_document())).await;
    studio.session().await;
    assert_eq!(studio.media_state().await, Vec::<MediaFilm>::new(), "after the load");
    for source in ["not-a-source", "00000000-0000-4000-8000-0000000000ff"] {
        let id = studio.send(media(source, MediaAction::Play)).await;
        studio.expect_error(&id, ErrorCode::InvalidPayload).await;
    }
    assert_eq!(films.calls(), ["retain 2 sources"], "nothing reached the decoders");
}

#[tokio::test]
async fn media_control_reaches_the_port_and_changes_nothing_else() {
    let films = Arc::new(FakeFilms::default());
    let running = start_all(true, None, Some(Arc::clone(&films))).await;
    let (mut studio, _) = Client::open(&running).await;
    studio.media_state().await;
    studio.command(load(1, film_document())).await;
    studio.session().await;
    studio.media_state().await;

    for action in [
        MediaAction::Pause,
        MediaAction::Stop,
        MediaAction::Restart,
        MediaAction::Play,
    ] {
        studio.command(media(FILM_SOURCE, action)).await;
    }
    assert_eq!(
        films.calls(),
        [
            "retain 2 sources".to_owned(),
            format!("control {FILM_SOURCE} Pause"),
            format!("control {FILM_SOURCE} Stop"),
            format!("control {FILM_SOURCE} Restart"),
            format!("control {FILM_SOURCE} Play"),
        ]
    );
    // The decoders say what changed, and that is the only event: no session.state, no project.
    films.change(vec![
        film_held(FILM_SOURCE, MediaFilmState::Paused),
        film_held(OTHER_FILM_SOURCE, MediaFilmState::Ended),
    ]);
    assert_eq!(
        studio.media_state().await,
        vec![
            film_held(FILM_SOURCE, MediaFilmState::Paused),
            film_held(OTHER_FILM_SOURCE, MediaFilmState::Ended)
        ]
    );
    // The same state again is not sent twice.
    films.change(vec![
        film_held(FILM_SOURCE, MediaFilmState::Paused),
        film_held(OTHER_FILM_SOURCE, MediaFilmState::Ended),
    ]);
    films.change(Vec::new());
    assert_eq!(studio.media_state().await, Vec::<MediaFilm>::new());
}

#[tokio::test]
async fn a_new_socket_and_a_new_document_get_the_films_that_do_not_play() {
    let films = Arc::new(FakeFilms::default());
    let running = start_all(true, None, Some(Arc::clone(&films))).await;
    let (mut studio, _) = Client::open(&running).await;
    studio.media_state().await;
    studio.command(load(1, film_document())).await;
    studio.session().await;
    studio.media_state().await;
    *films.held.lock().expect("held") = vec![film_held(FILM_SOURCE, MediaFilmState::Stopped)];

    let (mut second, _) = Client::open(&running).await;
    assert_eq!(
        second.media_state().await,
        vec![film_held(FILM_SOURCE, MediaFilmState::Stopped)],
        "a second Studio hears it after its handshake"
    );
    // The repeat goes to every connected Studio, so the first one hears it too.
    assert_eq!(studio.media_state().await.len(), 1);
    // A document that comes in prunes the holds of the port, and is answered with the list.
    studio.command(update(1, 2, film_document())).await;
    studio.session().await;
    assert_eq!(studio.media_state().await.len(), 1);
    assert_eq!(
        films.calls(),
        ["retain 2 sources", "retain 2 sources"],
        "each document is offered to the port"
    );
}

const HOST_CHANNEL: &str = "00000000-0000-4000-8000-000000000005";

fn audio_document() -> Value {
    let path =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../bridge-project/tests/fixtures/studio/audio-mixer.json");
    serde_json::from_str(&fs::read_to_string(path).expect("fixture")).expect("json")
}

/// `mixer.set` with a payload as Studio writes it.
fn mixer_set(payload: Value) -> impl FnOnce(bridge_contract::RequestId) -> ClientFrame {
    let payload = serde_json::from_value(payload).expect("payload");
    move |id| ClientFrame::MixerSet { id, payload }
}

fn host_fader(live: &watch::Receiver<LiveMix>) -> Option<f64> {
    live.borrow().channel(&HOST_CHANNEL.into())?.level()
}

#[tokio::test]
async fn without_a_mixer_mixer_set_is_not_supported() {
    let running = start(true).await;
    let (mut studio, _) = Client::open(&running).await;
    studio.command(load(1, audio_document())).await;
    studio.session().await;
    let id = studio
        .send(mixer_set(serde_json::json!({ "target": "master", "volume": 0.5 })))
        .await;
    studio.expect_error(&id, ErrorCode::NotSupported).await;
}

#[tokio::test]
async fn mixer_set_needs_a_document_and_a_strip_that_has_the_field() {
    let running = start_mixing(true, None, None, true).await;
    let live = running.live_mix.clone().expect("live values");
    let (mut studio, _) = Client::open(&running).await;
    let master = serde_json::json!({ "target": "master", "volume": 0.5 });
    let id = studio.send(mixer_set(master)).await;
    studio.expect_error(&id, ErrorCode::InvalidState).await;

    studio.command(load(1, audio_document())).await;
    studio.session().await;
    for payload in [
        serde_json::json!({ "target": "master" }),
        serde_json::json!({ "target": "master", "faderDb": -3.0 }),
        serde_json::json!({ "target": "master", "channelId": HOST_CHANNEL, "muted": true }),
        serde_json::json!({ "target": "overlay", "volume": 0.5 }),
        serde_json::json!({ "target": "channel", "faderDb": -3.0 }),
        serde_json::json!({ "target": "channel", "channelId": "nobody", "faderDb": -3.0 }),
        serde_json::json!({ "target": "channel", "channelId": HOST_CHANNEL, "volume": 0.5 }),
    ] {
        let id = studio.send(mixer_set(payload)).await;
        studio.expect_error(&id, ErrorCode::InvalidPayload).await;
    }
    assert_eq!(*live.borrow(), LiveMix::default(), "nothing reached the mixer");
}

#[tokio::test]
async fn a_live_fader_holds_until_the_document_changes_it() {
    let running = start_mixing(true, None, None, true).await;
    let live = running.live_mix.clone().expect("live values");
    let (mut studio, _) = Client::open(&running).await;
    let mut doc = audio_document();
    studio.command(load(1, doc.clone())).await;
    studio.session().await;

    for db in [-1.0, -2.0, -3.0] {
        let set = serde_json::json!({ "target": "channel", "channelId": HOST_CHANNEL, "faderDb": db });
        studio.command(mixer_set(set)).await;
    }
    let mute = serde_json::json!({ "target": "channel", "channelId": HOST_CHANNEL, "muted": true });
    studio.command(mixer_set(mute)).await;
    assert_eq!(host_fader(&live), Some(-3.0));

    // Somebody renames the channel while the hand is on the fader.
    doc["project"]["audioMixer"]["channels"][0]["name"] = "Anna".into();
    studio.command(update(1, 2, doc.clone())).await;
    studio.session().await;
    assert_eq!(host_fader(&live), Some(-3.0));

    // The hand lets go: the document gets the value, and only this value is the document's again.
    doc["project"]["audioMixer"]["channels"][0]["faderDb"] = (-3.0).into();
    studio.command(update(2, 3, doc.clone())).await;
    studio.session().await;
    assert_eq!(host_fader(&live), None);
    let muted = live
        .borrow()
        .channel(&HOST_CHANNEL.into())
        .and_then(bridge_session::LiveStrip::muted);
    assert_eq!(muted, Some(true));

    studio.command(load(4, doc)).await;
    studio.session().await;
    assert_eq!(*live.borrow(), LiveMix::default(), "a load starts from the document");
}
