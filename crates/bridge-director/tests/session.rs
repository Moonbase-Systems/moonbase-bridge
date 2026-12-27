//! The director on a real session (`SessionApp` with a simulated output).

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use bridge_contract::{
    AudioLevels, Capabilities, ChannelLevel, ClientFrame, DevicePlatform, DirectorMode, DirectorStatePayload, Empty,
    LevelReading, ProgramSetScene, ProjectBlob, RequestId, RtmpState, SceneId, SessionLoad, SessionState,
};
use bridge_director::{Analyzer, AnalyzerInput, Delivery, Director, Handle, Observation, Ports, Stage};
use bridge_server::{Application, Config, Server};
use bridge_session::{Clock, SessionApp, SimulatedOutput};
use serde_json::Value;

const HOST_CHANNEL: &str = "00000000-0000-4000-8000-000000000018";
const WIDE: &str = "00000000-0000-4000-8000-000000000002";
const HOST_SCENE: &str = "00000000-0000-4000-8000-000000000003";
const GUEST_SCENE: &str = "00000000-0000-4000-8000-000000000004";
const BOARD_SCENE: &str = "00000000-0000-4000-8000-000000000005";

fn document() -> Value {
    let path =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../bridge-project/tests/fixtures/studio/studio-room.json");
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

fn test_clock() -> Clock {
    let tick = Arc::new(AtomicU64::new(0));
    Arc::new(move || format!("2026-01-01T00:00:{:02}Z", tick.fetch_add(1, Ordering::SeqCst) % 60))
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
        late_features: bridge_server::LateFeatures::default(),
        capabilities: Capabilities {
            device_platform: DevicePlatform::None,
            encoders: Vec::new(),
            features: Vec::new(),
            project_format_versions: bridge_project::SUPPORTED_FORMAT_VERSIONS.to_vec(),
            renderer: None,
            effects: Vec::new(),
        },
    }
}

fn levels(db: f64) -> AudioLevels {
    let reading = LevelReading {
        peak_db: -60.0,
        rms_db: -60.0,
    };
    AudioLevels {
        channels: vec![ChannelLevel {
            channel_id: HOST_CHANNEL.to_owned(),
            peak_db: db,
            rms_db: db,
            live: true,
            position_ms: None,
        }],
        master: reading,
        overlay: reading,
        reductions: Vec::new(),
    }
}

struct Panicker;

impl Analyzer for Panicker {
    fn id(&self) -> &'static str {
        "panicker"
    }

    fn inputs(&self) -> &'static [AnalyzerInput] {
        &[AnalyzerInput::Levels]
    }

    fn on_levels(&mut self, _: &AudioLevels, _: &Stage, _: u64, _: &mut Vec<Observation>) {
        panic!("a broken analysis");
    }
}

type Output = SimulatedOutput;

struct Rig {
    app: SessionApp<Output>,
    states: Arc<Mutex<Vec<(DirectorStatePayload, Delivery)>>>,
    // The server keeps the publisher alive.
    _server: Server,
}

impl Rig {
    async fn new() -> Self {
        let slot = Arc::new(Mutex::new(None));
        let in_build = Arc::clone(&slot);
        let (server, _publisher) = Server::bind(config(), move |publisher| {
            let app = SessionApp::new(publisher, test_clock(), |reporter| {
                SimulatedOutput::new(reporter, Duration::from_millis(30))
            });
            *in_build.lock().expect("slot") = Some(app.clone());
            app
        })
        .await
        .expect("bind");
        let app = slot.lock().expect("slot").take().expect("app");
        Self {
            app,
            states: Arc::new(Mutex::new(Vec::new())),
            _server: server,
        }
    }

    fn ports(&self) -> Ports {
        let app = self.app.clone();
        let states = Arc::clone(&self.states);
        Ports {
            program: self.app.program(),
            session: self.app.session_state(),
            switch: Box::new(move |scene| app.set_program_scene(scene.clone())),
            publish: Arc::new(move |payload, delivery| {
                states.lock().expect("states").push((payload.clone(), delivery));
            }),
        }
    }

    async fn load(&self) {
        self.app
            .handle(ClientFrame::SessionLoad {
                id: RequestId::from("c-1"),
                payload: SessionLoad {
                    revision: 1,
                    project: blob(document()),
                },
            })
            .await
            .expect("session.load");
    }

    fn program(&self) -> Option<SceneId> {
        self.app.program().borrow().scene_id.clone()
    }

    async fn until(&self, what: &str, mut done: impl FnMut(&Self) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if done(self) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("timed out: {what}");
    }

    async fn speak(&self, director: &Handle, what: &str, mut done: impl FnMut(&Self) -> bool) {
        self.until(what, |rig| {
            director.push_levels(levels(-20.0));
            done(rig)
        })
        .await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_director_switches_program_through_the_session() {
    let rig = Rig::new().await;
    rig.load().await;
    // The first scene of the document is on Program.
    assert_eq!(rig.program(), Some(SceneId::from(WIDE)));
    let director = bridge_director::spawn(rig.ports()).expect("spawn");
    director.set_mode(DirectorMode::Auto).expect("auto");
    rig.speak(&director, "Program moves to the host", |rig| {
        rig.program() == Some(SceneId::from(HOST_SCENE))
    })
    .await;
    let snapshot = rig.app.snapshot().await;
    assert_eq!(snapshot.session.program_scene_id, Some(SceneId::from(HOST_SCENE)));
    assert!(!director.failed());
    let states = rig.states.lock().expect("states");
    assert!(states.iter().any(|(payload, delivery)| {
        *delivery == Delivery::Reliable
            && payload.mode == DirectorMode::Auto
            && payload
                .decision
                .as_ref()
                .is_some_and(|d| d.scene_id == SceneId::from(HOST_SCENE))
    }));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_director_panic_leaves_the_stream_live() {
    let rig = Rig::new().await;
    rig.load().await;
    rig.app
        .handle(ClientFrame::StreamStart {
            id: RequestId::from("c-2"),
            payload: Empty {},
        })
        .await
        .expect("stream.start");
    for _ in 0..250 {
        if rig.app.snapshot().await.rtmp.state == RtmpState::Live {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(rig.app.snapshot().await.rtmp.state, RtmpState::Live);
    let director =
        bridge_director::spawn_with(rig.ports(), Director::new(vec![Box::new(Panicker)], Vec::new())).expect("spawn");
    director.push_levels(levels(-20.0));
    rig.until("the director failed", |_| director.failed()).await;
    assert!(
        rig.states
            .lock()
            .expect("states")
            .iter()
            .any(|(payload, _)| payload.failed)
    );
    let snapshot = rig.app.snapshot().await;
    assert_eq!(snapshot.rtmp.state, RtmpState::Live);
    assert_eq!(snapshot.session.state, SessionState::Running);
    // Program still answers the operator.
    director
        .operator_scene(&SceneId::from(GUEST_SCENE), false, || {
            rig.app.set_program_scene(SceneId::from(GUEST_SCENE))
        })
        .expect("operator");
    assert_eq!(rig.program(), Some(SceneId::from(GUEST_SCENE)));
    rig.app
        .handle(ClientFrame::ProgramSetScene {
            id: RequestId::from("c-3"),
            payload: ProgramSetScene {
                scene_id: SceneId::from(WIDE),
                keep_auto: false,
            },
        })
        .await
        .expect("program.setScene");
    assert_eq!(rig.program(), Some(SceneId::from(WIDE)));
}

#[tokio::test(flavor = "multi_thread")]
async fn program_set_scene_from_studio_turns_auto_off() {
    let rig = Rig::new().await;
    rig.load().await;
    let director = bridge_director::spawn(rig.ports()).expect("spawn");
    director.set_mode(DirectorMode::Auto).expect("auto");
    rig.speak(&director, "Program moves to the host", |rig| {
        rig.program() == Some(SceneId::from(HOST_SCENE))
    })
    .await;
    director
        .operator_scene(&SceneId::from(GUEST_SCENE), false, || {
            rig.app.set_program_scene(SceneId::from(GUEST_SCENE))
        })
        .expect("operator");
    rig.until("manual mode is published", |rig| {
        rig.states
            .lock()
            .expect("states")
            .last()
            .is_some_and(|(payload, _)| payload.mode == DirectorMode::Manual)
    })
    .await;
    for _ in 0..30 {
        director.push_levels(levels(-20.0));
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    assert_eq!(rig.program(), Some(SceneId::from(GUEST_SCENE)));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_studio_pick_outside_the_director_pauses_it_and_auto_resumes() {
    let rig = Rig::new().await;
    rig.load().await;
    let director = bridge_director::spawn(rig.ports()).expect("spawn");
    director.set_mode(DirectorMode::Auto).expect("auto");
    rig.speak(&director, "Program moves to the host", |rig| {
        rig.program() == Some(SceneId::from(HOST_SCENE))
    })
    .await;
    let board = SceneId::from(BOARD_SCENE);
    director
        .operator_scene(&board, true, || rig.app.set_program_scene(board.clone()))
        .expect("operator");
    rig.until("the pause is published", |rig| {
        rig.states
            .lock()
            .expect("states")
            .last()
            .is_some_and(|(payload, _)| payload.mode == DirectorMode::Auto && payload.paused)
    })
    .await;
    for _ in 0..30 {
        director.push_levels(levels(-20.0));
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    assert_eq!(rig.program(), Some(board));
    director.set_mode(DirectorMode::Auto).expect("resume");
    rig.speak(&director, "Program leaves the board", |rig| {
        rig.program() == Some(SceneId::from(HOST_SCENE))
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_studio_pause_holds_program_and_auto_resumes() {
    let rig = Rig::new().await;
    rig.load().await;
    let director = bridge_director::spawn(rig.ports()).expect("spawn");
    director.set_mode(DirectorMode::Auto).expect("auto");
    rig.speak(&director, "Program moves to the host", |rig| {
        rig.program() == Some(SceneId::from(HOST_SCENE))
    })
    .await;
    director.pause().expect("pause");
    rig.until("the pause is published", |rig| {
        rig.states
            .lock()
            .expect("states")
            .last()
            .is_some_and(|(payload, _)| payload.mode == DirectorMode::Auto && payload.paused)
    })
    .await;
    // Silence takes an active director back to the wide scene once the shot lock of the fixture
    // (4 s) is over, so it lasts longer than that.
    let paused = std::time::Instant::now();
    while paused.elapsed() < Duration::from_secs(5) {
        director.push_levels(levels(-60.0));
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    assert_eq!(rig.program(), Some(SceneId::from(HOST_SCENE)));
    director.set_mode(DirectorMode::Auto).expect("resume");
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while rig.program() == Some(SceneId::from(HOST_SCENE)) {
        assert!(std::time::Instant::now() < deadline, "Program never left the host");
        director.push_levels(levels(-60.0));
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
}
