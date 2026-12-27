//! The host through the real process boundary: a real session (`SessionApp` with a simulated
//! output) and the scriptable plugin of `examples/fake_director.rs`.

use std::fs::{self, OpenOptions};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use bridge_contract::{
    AudioLevels, Capabilities, ChannelLevel, ClientFrame, DevicePlatform, DirectorMode, DirectorPluginsStatePayload,
    DirectorStatePayload, ErrorCode, ErrorPayload, LevelReading, PluginState, ProjectBlob, RequestId, SceneId,
    SessionLoad, SessionState,
};
use bridge_director::{CameraFrames, Delivery, Handle, HostConfig, MicrophoneSound, Ports, Timeouts};
use bridge_server::{Application, Config, DirectorSound, DirectorSoundSource, Server, SoundAnswer};
use bridge_session::{Clock, SessionApp, SimulatedOutput};
use serde_json::{Value, json};
use tokio::sync::watch;

const HOST_CHANNEL: &str = "00000000-0000-4000-8000-000000000018";
const CAMERA: &str = "00000000-0000-4000-8000-000000000025";
const WIDE: &str = "00000000-0000-4000-8000-000000000002";
const HOST_SCENE: &str = "00000000-0000-4000-8000-000000000003";
const GUEST_SCENE: &str = "00000000-0000-4000-8000-000000000004";
const BOARD_SCENE: &str = "00000000-0000-4000-8000-000000000005";
const PLUGIN: &str = "test.fake";

fn document(plugin: Option<&str>) -> Value {
    let path =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../bridge-project/tests/fixtures/studio/studio-room-v6.json");
    let mut doc: Value = serde_json::from_str(&fs::read_to_string(path).expect("fixture")).expect("json");
    doc["project"]["settings"]["output"]["destination"] =
        json!({ "service": "custom", "url": "rtmp://127.0.0.1:1935/live", "streamKey": "moonbase" });
    doc["project"]["settings"]["director"] = json!({ "plugin": plugin, "values": {} });
    doc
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
        director_cameras: None,
        director_sound: None,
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

/// Sound as the endpoint of Bridge answers it, with the director deciding what exists. Every
/// request gets 160 samples after the asked index, and the value of a sample is the last digit of
/// its channel.
#[derive(Default)]
struct Sound(Arc<OnceLock<Handle>>);

impl DirectorSound for Sound {
    fn sound(&self, microphone_id: &str, from: Option<u64>) -> SoundAnswer {
        let Some(MicrophoneSound::Channel {
            channel_id,
            sample_rate,
        }) = self.0.get().map(|director| director.microphone_sound(microphone_id))
        else {
            return SoundAnswer::Unknown;
        };
        let value = if channel_id.to_string() == HOST_CHANNEL {
            8_i16
        } else {
            1
        };
        let first = from.unwrap_or(1_000);
        SoundAnswer::Samples {
            rate: sample_rate,
            first,
            next: first + 160,
            pcm: std::iter::repeat_n(value.to_le_bytes(), 160).flatten().collect(),
        }
    }
}

/// The fake plugin that `cargo test` built beside this test.
fn fake() -> PathBuf {
    let test = std::env::current_exe().expect("test");
    let profile = test.parent().and_then(Path::parent).expect("target directory");
    profile
        .join("examples")
        .join(format!("fake_director{}", std::env::consts::EXE_SUFFIX))
}

/// Writes a plugin folder that runs the fake plugin.
fn install(directors: &Path, folder: &str, id: &str, args: &[&str]) -> PathBuf {
    let dir = directors.join(folder);
    fs::create_dir_all(&dir).expect("folder");
    let program = format!("fake{}", std::env::consts::EXE_SUFFIX);
    // A link, not a copy: a program another thread just wrote cannot be started on Linux.
    if fs::hard_link(fake(), dir.join(&program)).is_err() {
        fs::copy(fake(), dir.join(&program)).expect("the fake plugin was built");
    }
    let manifest = json!({
        "api": 1, "id": id, "name": "Fake", "version": "1.0.0",
        "run": { bridge_director::platform(): { "program": program, "args": args } },
        "inputs": {
            "levels": true, "frames": { "width": 160 },
            "audio": if args.contains(&"listen") { json!({ "sampleRate": 16000 }) } else { json!(false) },
        },
        "fields": [{ "id": "hold", "type": "slider", "name": "Hold", "min": 0, "max": 10, "step": 1, "default": 3 }]
    });
    fs::write(dir.join("manifest.json"), manifest.to_string()).expect("manifest");
    dir
}

struct Rig {
    app: SessionApp<SimulatedOutput>,
    director: Handle,
    session: watch::Sender<SessionState>,
    states: Arc<Mutex<Vec<(DirectorStatePayload, Delivery)>>>,
    plugins: Arc<Mutex<Vec<DirectorPluginsStatePayload>>>,
    /// Makes the switch of Program fail.
    refuse: Arc<AtomicBool>,
    /// The folder of the plugin `PLUGIN`.
    dir: PathBuf,
    directors: PathBuf,
    revision: AtomicU64,
    _root: tempfile::TempDir,
    // The server keeps the publisher alive.
    _server: tokio::task::JoinHandle<std::io::Result<()>>,
    /// The address the server listens on.
    address: String,
}

impl Rig {
    /// A host with the fake plugin installed with `args`, without a document.
    async fn new(args: &[&str]) -> Self {
        Self::with_media(args, false).await
    }

    /// A host whose plugin is told the address the server really listens on.
    async fn with_media(args: &[&str], real_address: bool) -> Self {
        let sound = Sound::default();
        let sound_director = Arc::clone(&sound.0);
        let config = Config {
            director_sound: Some(DirectorSoundSource(Arc::new(sound))),
            ..config()
        };
        let slot = Arc::new(Mutex::new(None));
        let in_build = Arc::clone(&slot);
        let (server, _publisher) = Server::bind(config, move |publisher| {
            let app = SessionApp::new(publisher, test_clock(), |reporter| {
                SimulatedOutput::new(reporter, Duration::from_millis(30))
            });
            *in_build.lock().expect("slot") = Some(app.clone());
            app
        })
        .await
        .expect("bind");
        let app = slot.lock().expect("slot").take().expect("app");

        // Beside the built fake, so it can be linked into the folders.
        let root = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).expect("root");
        let directors = root.path().join("directors");
        let dir = install(&directors, "fake", PLUGIN, args);
        let states = Arc::new(Mutex::new(Vec::new()));
        let plugins = Arc::new(Mutex::new(Vec::new()));
        let refuse = Arc::new(AtomicBool::new(false));
        let (session, session_rx) = watch::channel(SessionState::Ready);
        let ports = Ports {
            program: app.program(),
            session: session_rx,
            switch: Box::new({
                let (app, refuse) = (app.clone(), Arc::clone(&refuse));
                move |scene| {
                    if refuse.load(Ordering::SeqCst) {
                        return Err(ErrorPayload {
                            code: ErrorCode::InvalidState,
                            message: "the session says no".to_owned(),
                            details: None,
                        });
                    }
                    app.set_program_scene(scene.clone())
                }
            }),
            publish: Arc::new({
                let states = Arc::clone(&states);
                move |payload, delivery| {
                    states.lock().expect("states").push((payload.clone(), delivery));
                }
            }),
            publish_plugins: Arc::new({
                let plugins = Arc::clone(&plugins);
                move |payload| plugins.lock().expect("plugins").push(payload.clone())
            }),
        };
        let media_url = Arc::new(OnceLock::new());
        let address = format!("http://{}", server.local_addr());
        let told = if real_address {
            address.clone()
        } else {
            "http://127.0.0.1:1".to_owned()
        };
        media_url.set(told).expect("url");
        let director = bridge_director::spawn(
            ports,
            HostConfig {
                plugins_dir: directors.clone(),
                data_dir: root.path().join("data"),
                bridge_version: "9.9.9".to_owned(),
                media_url,
                can_open_folder: false,
                timeouts: Timeouts {
                    tick: Duration::from_millis(20),
                    handshake: Duration::from_millis(1500),
                    silence: Duration::from_millis(1500),
                    stop: Duration::from_millis(500),
                },
            },
        )
        .expect("spawn");
        assert!(sound_director.set(director.clone()).is_ok());
        Self {
            app,
            director,
            session,
            states,
            plugins,
            refuse,
            dir,
            directors,
            revision: AtomicU64::new(0),
            _root: root,
            _server: tokio::spawn(server.serve(std::future::pending())),
            address,
        }
    }

    /// A host whose plugin runs the loaded document.
    async fn running(args: &[&str]) -> Self {
        let rig = Self::new(args).await;
        rig.load(&document(Some(PLUGIN))).await;
        rig.until("the plugin has its state", |rig| !rig.received_of("state").is_empty())
            .await;
        rig
    }

    async fn in_auto() -> Self {
        let rig = Self::running(&[]).await;
        rig.director.set_mode(DirectorMode::Auto).expect("auto");
        rig.until("auto is told", |rig| {
            rig.last_of("state").is_some_and(|state| state["canCut"] == true)
        })
        .await;
        rig
    }

    async fn load(&self, doc: &Value) {
        let Value::Object(map) = doc.clone() else {
            panic!("not an object")
        };
        self.app
            .handle(ClientFrame::SessionLoad {
                id: RequestId::from("c-1"),
                payload: SessionLoad {
                    revision: self.revision.fetch_add(1, Ordering::SeqCst) + 1,
                    project: ProjectBlob(map),
                },
            })
            .await
            .expect("session.load");
    }

    fn pick(&self, scene: &str, keep_auto: bool) {
        let scene = SceneId::from(scene);
        self.director
            .operator_scene(&scene, keep_auto, || self.app.set_program_scene(scene.clone()))
            .expect("pick");
    }

    fn program(&self) -> String {
        self.app.program().borrow().scene_id.clone().expect("scene").0
    }

    /// Lets the plugin write a line, or obey a command.
    fn say(&self, line: &str) {
        let mut outbox = OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.dir.join("outbox.jsonl"))
            .expect("outbox");
        writeln!(outbox, "{line}").expect("line");
    }

    fn send(&self, message: &Value) {
        self.say(&message.to_string());
    }

    fn cut(&self, scene: &str) {
        self.send(&json!({ "type": "cut", "sceneId": scene, "reason": { "code": "speaker" } }));
    }

    fn received(&self) -> Vec<Value> {
        fs::read_to_string(self.dir.join("received.jsonl"))
            .unwrap_or_default()
            .lines()
            .filter_map(|line| serde_json::from_str(line).ok())
            .collect()
    }

    fn received_of(&self, kind: &str) -> Vec<Value> {
        self.received()
            .into_iter()
            .filter(|message| message["type"] == kind)
            .collect()
    }

    fn last_of(&self, kind: &str) -> Option<Value> {
        self.received_of(kind).pop()
    }

    /// How many processes of the plugin were started.
    fn starts(&self) -> usize {
        fs::read_to_string(self.dir.join("starts")).map_or(0, |text| text.lines().count())
    }

    fn state(&self) -> DirectorStatePayload {
        self.states.lock().expect("states").last().expect("a state").0.clone()
    }

    fn plugin_state(&self) -> Option<PluginState> {
        let plugins = self.plugins.lock().expect("plugins");
        plugins.last()?.plugins.first().map(|plugin| plugin.state)
    }

    fn failure(&self) -> Option<String> {
        let plugins = self.plugins.lock().expect("plugins");
        let error = plugins.last()?.plugins.first()?.error.as_ref()?;
        Some(error.code.clone())
    }

    async fn until(&self, what: &str, mut done: impl FnMut(&Self) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline {
            if done(self) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!(
            "timed out: {what}\nreceived: {:?}\nstate: {:?}\nplugins: {:?}",
            self.received(),
            self.states.lock().expect("states").last(),
            self.plugins.lock().expect("plugins").last(),
        );
    }

    /// The answer to the `count`th cut.
    async fn answer(&self, count: usize) -> Value {
        self.until("a cut.result", |rig| rig.received_of("cut.result").len() >= count)
            .await;
        self.received_of("cut.result").remove(count - 1)
    }

    async fn failed_with(&self, code: &str) {
        self.until(code, |rig| rig.failure().as_deref() == Some(code)).await;
        self.until("the director is off", |rig| rig.state().failed).await;
        let state = self.state();
        assert_eq!(state.mode, DirectorMode::Manual);
        assert_eq!((state.plugin, state.next, state.decision), (None, None, None));
        assert!(state.scores.is_empty() && state.signals.is_empty());
        assert_eq!(self.plugin_state(), Some(PluginState::Failed));
        assert_eq!(self.program(), WIDE, "the program goes on");
    }
}

fn reason_of(error: &ErrorPayload) -> String {
    error.details.as_ref().expect("details")["reason"]
        .as_str()
        .expect("reason")
        .to_owned()
}

#[tokio::test(flavor = "multi_thread")]
async fn the_handshake_is_followed_by_stage_settings_and_state() {
    let rig = Rig::running(&[]).await;
    let kinds: Vec<_> = rig.received().iter().map(|message| message["type"].clone()).collect();
    assert_eq!(kinds[..4], ["hello", "stage", "settings", "state"]);
    let hello = &rig.received()[0];
    assert_eq!(hello["plugin"]["id"], PLUGIN);
    assert_eq!(hello["bridge"]["version"], "9.9.9");
    assert_eq!(hello["media"]["baseUrl"], "http://127.0.0.1:1");
    let stage = rig.last_of("stage").expect("stage");
    assert_eq!(stage["scenes"].as_array().expect("scenes").len(), 3);
    assert_eq!(
        stage["cameras"][1]["frameUrl"],
        format!("http://127.0.0.1:1/director/cameras/{CAMERA}.rgba")
    );
    assert_eq!(
        rig.last_of("settings").expect("settings")["values"],
        json!({ "hold": 3 })
    );
    let told = rig.last_of("state").expect("state");
    assert_eq!(
        told,
        json!({ "type": "state", "mode": "manual", "paused": false, "canCut": false,
            "programSceneId": WIDE, "session": "ready", "cause": "start" })
    );
    let env: Value = serde_json::from_str(&fs::read_to_string(rig.dir.join("env.json")).expect("env")).expect("json");
    assert_eq!(env["api"], "1");
    assert!(Path::new(env["data"].as_str().expect("data")).is_dir());
    rig.until("running", |rig| rig.plugin_state() == Some(PluginState::Running))
        .await;
    assert_eq!(rig.state().plugin.as_deref(), Some(PLUGIN));
}

#[tokio::test(flavor = "multi_thread")]
async fn levels_reach_the_plugin() {
    let rig = Rig::running(&[]).await;
    let reading = LevelReading {
        peak_db: -60.0,
        rms_db: -60.0,
    };
    let levels = AudioLevels {
        channels: vec![ChannelLevel {
            channel_id: HOST_CHANNEL.to_owned(),
            peak_db: -15.0,
            rms_db: -22.0,
            live: true,
            position_ms: None,
        }],
        master: reading,
        overlay: reading,
        reductions: Vec::new(),
    };
    rig.until("levels", |rig| {
        rig.director.push_levels(levels.clone());
        !rig.received_of("levels").is_empty()
    })
    .await;
    let received = rig.last_of("levels").expect("levels");
    assert_eq!(received["channels"][0]["channelId"], HOST_CHANNEL);
    assert_eq!(received["channels"][0]["rmsDb"], -22.0);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_cut_switches_program_and_shows_its_reason() {
    let rig = Rig::in_auto().await;
    rig.cut(HOST_SCENE);
    assert_eq!(
        rig.answer(1).await,
        json!({ "type": "cut.result", "sceneId": HOST_SCENE, "ok": true })
    );
    assert_eq!(rig.program(), HOST_SCENE);
    rig.until("the decision", |rig| rig.state().decision.is_some()).await;
    let decision = rig.state().decision.expect("decision");
    assert_eq!(
        (decision.scene_id.0.as_str(), decision.reason.code.as_str()),
        (HOST_SCENE, "speaker")
    );
    rig.until("the cause", |rig| {
        rig.last_of("state").is_some_and(|state| state["cause"] == "director")
    })
    .await;
    // A cut to the scene already on Program only replaces the reason.
    rig.send(&json!({ "type": "cut", "sceneId": HOST_SCENE, "reason": { "code": "again" } }));
    assert_eq!(rig.answer(2).await["ok"], true);
    rig.until("the new reason", |rig| {
        rig.state().decision.is_some_and(|d| d.reason.code == "again")
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn every_guard_refuses_with_its_code() {
    let rig = Rig::running(&[]).await;
    rig.cut(HOST_SCENE);
    assert_eq!(rig.answer(1).await["code"], "manual");

    rig.director.set_mode(DirectorMode::Auto).expect("auto");
    rig.director.pause().expect("pause");
    rig.cut(HOST_SCENE);
    assert_eq!(rig.answer(2).await["code"], "paused");

    rig.director.set_mode(DirectorMode::Auto).expect("resume");
    rig.session.send_replace(SessionState::Error);
    rig.cut(HOST_SCENE);
    assert_eq!(rig.answer(3).await["code"], "session");
    rig.session.send_replace(SessionState::Running);

    rig.cut(BOARD_SCENE);
    assert_eq!(rig.answer(4).await["code"], "not_available");

    rig.send(&json!({ "type": "cut", "sceneId": HOST_SCENE, "reason": { "code": "operator" } }));
    assert_eq!(rig.answer(5).await["code"], "refused");

    rig.refuse.store(true, Ordering::SeqCst);
    rig.cut(HOST_SCENE);
    let refused = rig.answer(6).await;
    assert_eq!(refused["code"], "refused");
    assert_eq!(refused["message"], "the session says no");
    assert_eq!(rig.program(), WIDE);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_cut_written_before_the_plugin_knew_of_a_pick_loses() {
    let rig = Rig::in_auto().await;
    let scene = SceneId::from(GUEST_SCENE);
    rig.director
        .operator_scene(&scene, true, || {
            // The plugin cuts while the operator's command runs.
            rig.cut(HOST_SCENE);
            std::thread::sleep(Duration::from_millis(300));
            rig.app.set_program_scene(scene.clone())
        })
        .expect("pick");
    assert_eq!(rig.answer(1).await["code"], "operator");
    assert_eq!(rig.program(), GUEST_SCENE);
    // An available scene keeps `auto`, and after the state the plugin's cuts count again.
    rig.until("the pick is told", |rig| {
        rig.last_of("state").is_some_and(|state| {
            state["cause"] == "operator" && state["programSceneId"] == GUEST_SCENE && state["canCut"] == true
        })
    })
    .await;
    rig.cut(HOST_SCENE);
    assert_eq!(rig.answer(2).await["ok"], true);
    assert_eq!(rig.program(), HOST_SCENE);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_pick_of_another_scene_pauses_until_the_operator_resumes() {
    let rig = Rig::in_auto().await;
    rig.pick(BOARD_SCENE, true);
    rig.until("paused", |rig| {
        rig.last_of("state")
            .is_some_and(|state| state["paused"] == true && state["canCut"] == false && state["cause"] == "operator")
    })
    .await;
    rig.until("shown as paused", |rig| rig.state().paused).await;
    assert_eq!(rig.state().decision.expect("decision").reason.code, "operator");
    rig.cut(HOST_SCENE);
    assert_eq!(rig.answer(1).await["code"], "paused");
    rig.director.set_mode(DirectorMode::Auto).expect("resume");
    rig.cut(HOST_SCENE);
    assert_eq!(rig.answer(2).await["ok"], true);

    // Without keepAuto a pick turns the automatic off.
    rig.pick(WIDE, false);
    rig.until("manual", |rig| rig.state().mode == DirectorMode::Manual)
        .await;
    rig.cut(HOST_SCENE);
    assert_eq!(rig.answer(3).await["code"], "manual");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_pause_keeps_the_decision_and_a_resume_gives_its_reason_back() {
    let rig = Rig::in_auto().await;
    rig.cut(HOST_SCENE);
    rig.until("decided", |rig| rig.state().decision.is_some()).await;
    let at = rig.state().decision.expect("decision").at;
    rig.director.pause().expect("pause");
    rig.until("paused", |rig| {
        rig.state().decision.is_some_and(|d| d.reason.code == "operator")
    })
    .await;
    rig.director.set_mode(DirectorMode::Auto).expect("resume");
    rig.until("resumed", |rig| {
        rig.state()
            .decision
            .is_some_and(|d| d.reason.code == "speaker" && d.at == at)
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn next_status_and_cancel_next() {
    let rig = Rig::in_auto().await;
    rig.send(&json!({ "type": "status",
        "scores": [ { "sceneId": BOARD_SCENE, "score": 1 }, { "sceneId": GUEST_SCENE, "score": 7,
            "contributions": [ { "tool": "speaker", "value": 0.5 } ] }, { "sceneId": WIDE, "score": 0.5 } ],
        "signals": [ { "kind": "speaking", "subject": { "type": "person", "id": "p" }, "value": 1 } ] }));
    rig.until("scores", |rig| !rig.state().scores.is_empty()).await;
    let state = rig.state();
    let scores: Vec<_> = state.scores.iter().map(|s| (s.scene_id.0.as_str(), s.score)).collect();
    assert_eq!(
        scores,
        [(WIDE, 0.5), (GUEST_SCENE, 1.0)],
        "available only, in document order"
    );
    assert_eq!(state.scores[1].contributions[0].rule, "speaker");
    assert_eq!(state.signals[0].source, PLUGIN);
    assert_eq!((state.signals[0].ttl_ms, state.signals[0].confidence), (5000, 1.0));

    rig.send(
        &json!({ "type": "next", "id": "n-1", "sceneId": HOST_SCENE, "inMs": 2000,
        "reason": { "code": "speaker" } }),
    );
    rig.until("next", |rig| rig.state().next.is_some()).await;
    assert!(rig.state().next.expect("next").at.is_some());
    rig.director.cancel_next("n-1");
    rig.until("cancelled", |rig| rig.state().next.is_none()).await;
    rig.until("told", |rig| !rig.received_of("next.cancelled").is_empty())
        .await;
    assert_eq!(rig.last_of("next.cancelled").expect("message")["id"], "n-1");
    rig.send(&json!({ "type": "cut", "sceneId": HOST_SCENE, "next": "n-1", "reason": { "code": "speaker" } }));
    assert_eq!(rig.answer(1).await["code"], "cancelled");
    rig.director.cancel_next("gone already");

    // An accepted cut clears the announcement.
    rig.send(&json!({ "type": "next", "id": "n-2", "sceneId": HOST_SCENE, "reason": { "code": "speaker" } }));
    rig.until("next", |rig| rig.state().next.is_some()).await;
    rig.cut(HOST_SCENE);
    rig.until("cleared", |rig| rig.state().next.is_none()).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn values_and_the_stage_are_sent_when_they_change() {
    let rig = Rig::running(&[]).await;
    let mut doc = document(Some(PLUGIN));
    doc["project"]["settings"]["director"]["values"] = json!({ PLUGIN: { "hold": 99, "unknown": 1 } });
    rig.load(&doc).await;
    rig.until("new values", |rig| rig.received_of("settings").len() == 2)
        .await;
    assert_eq!(
        rig.last_of("settings").expect("settings")["values"],
        json!({ "hold": 10 })
    );
    assert_eq!(rig.received_of("stage").len(), 1, "the studio did not change");
    doc["project"]["name"] = json!("Another name");
    rig.load(&doc).await;
    rig.until("new stage", |rig| rig.received_of("stage").len() == 2).await;
    assert_eq!(rig.starts(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_silent_plugin_turns_the_director_off_and_a_restart_brings_it_back() {
    let rig = Rig::in_auto().await;
    rig.say("!quiet");
    rig.failed_with("silent").await;
    let error = rig.director.set_mode(DirectorMode::Auto).expect_err("off");
    assert_eq!(
        (error.code, reason_of(&error).as_str()),
        (ErrorCode::Internal, "director_failed")
    );
    assert!(rig.director.failed());

    rig.director.restart().expect("restart");
    rig.until("running again", |rig| {
        rig.starts() == 2 && rig.plugin_state() == Some(PluginState::Running) && !rig.state().failed
    })
    .await;
    rig.director.set_mode(DirectorMode::Auto).expect("auto");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_plugin_that_exits_or_breaks_the_protocol_fails() {
    for (command, code) in [("!exit", "exited"), ("!garbage", "protocol"), ("!long", "protocol")] {
        let rig = Rig::in_auto().await;
        rig.say(command);
        rig.failed_with(code).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_plugin_that_does_not_greet_right_fails() {
    for (arg, code) in [("no-ready", "handshake_timeout"), ("api=2", "api_unsupported")] {
        let rig = Rig::new(&[arg]).await;
        rig.load(&document(Some(PLUGIN))).await;
        rig.failed_with(code).await;
        assert_eq!(rig.starts(), 1, "it is not started again by itself");
    }
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn a_program_that_cannot_start_fails() {
    let rig = Rig::new(&[]).await;
    fs::remove_file(rig.dir.join("fake")).expect("remove");
    fs::write(rig.dir.join("fake"), "not a program").expect("text");
    rig.director.rescan();
    rig.load(&document(Some(PLUGIN))).await;
    rig.failed_with("spawn_failed").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_document_says_which_plugin_runs() {
    let rig = Rig::new(&[]).await;
    let other = install(&rig.directors, "other", "test.other", &[]);
    rig.director.rescan();
    rig.load(&document(Some(PLUGIN))).await;
    rig.until("the first", |rig| !rig.received_of("state").is_empty()).await;
    rig.director.set_mode(DirectorMode::Auto).expect("auto");

    rig.load(&document(Some("test.other"))).await;
    rig.until("the first is ended", |rig| rig.dir.join("eof").exists())
        .await;
    rig.until("the second greets", |_| other.join("received.jsonl").exists())
        .await;

    rig.load(&document(Some("test.missing"))).await;
    rig.until("not installed", |rig| {
        rig.plugins
            .lock()
            .expect("plugins")
            .last()
            .is_some_and(|payload| payload.selected.as_ref().is_some_and(|selected| !selected.installed))
    })
    .await;
    rig.until("manual", |rig| {
        let state = rig.state();
        state.mode == DirectorMode::Manual && state.plugin.is_none() && !state.failed
    })
    .await;
    let error = rig.director.set_mode(DirectorMode::Auto).expect_err("no plugin");
    assert_eq!(
        (error.code, reason_of(&error).as_str()),
        (ErrorCode::InvalidState, "no_plugin")
    );
    assert_eq!(
        rig.director.restart().expect_err("not installed").code,
        ErrorCode::InvalidState
    );

    rig.load(&document(None)).await;
    rig.until("none", |rig| {
        rig.plugins
            .lock()
            .expect("plugins")
            .last()
            .is_some_and(|payload| payload.selected.is_none())
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_plugin_that_never_reads_does_not_block_bridge() {
    let rig = Rig::new(&["deaf"]).await;
    rig.load(&document(Some(PLUGIN))).await;
    rig.until("running", |rig| rig.plugin_state() == Some(PluginState::Running))
        .await;
    rig.director.set_mode(DirectorMode::Auto).expect("auto");
    // Far more than a pipe holds.
    let started = Instant::now();
    let mut doc = document(Some(PLUGIN));
    for turn in 0..300 {
        doc["project"]["name"] = json!(format!("{turn} {}", "x".repeat(2000)));
        rig.load(&doc).await;
        rig.pick(if turn % 2 == 0 { HOST_SCENE } else { WIDE }, true);
        if turn % 10 == 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }
    assert!(started.elapsed() < Duration::from_secs(20));
    rig.director.set_mode(DirectorMode::Manual).expect("manual");
    rig.until("still alive", |rig| rig.state().mode == DirectorMode::Manual)
        .await;
}

#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread")]
async fn a_plugin_that_does_not_leave_is_killed() {
    let rig = Rig::running(&["stubborn"]).await;
    let pid = fs::read_to_string(rig.dir.join("starts")).expect("starts");
    let process = PathBuf::from("/proc").join(pid.trim());
    assert!(process.exists());
    rig.director.shutdown(Duration::from_secs(5));
    assert!(rig.dir.join("eof").exists(), "it was asked first");
    assert!(!process.exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn camera_pictures_are_there_only_in_auto() {
    let rig = Rig::new(&[]).await;
    assert_eq!(rig.director.camera_frames(CAMERA), CameraFrames::Unknown);
    rig.load(&document(Some(PLUGIN))).await;
    rig.until("running", |rig| rig.plugin_state() == Some(PluginState::Running))
        .await;
    assert_eq!(rig.director.camera_frames(CAMERA), CameraFrames::NotNow);
    assert!(!rig.director.watches_cameras());
    rig.director.set_mode(DirectorMode::Auto).expect("auto");
    assert!(rig.director.watches_cameras());
    assert!(matches!(
        rig.director.camera_frames(CAMERA),
        CameraFrames::Source { width: 160, .. }
    ));
    assert_eq!(rig.director.camera_frames("nobody"), CameraFrames::Unknown);
}

/// What the fake plugin reported of the sound.
fn heard(rig: &Rig) -> Vec<Value> {
    fs::read_to_string(rig.dir.join("heard.jsonl"))
        .unwrap_or_default()
        .lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_plugin_that_asked_for_audio_reads_every_microphone_in_manual_too() {
    let rig = Rig::with_media(&["listen"], true).await;
    rig.load(&document(Some(PLUGIN))).await;
    rig.until("both microphones are heard twice", |rig| heard(rig).len() >= 4)
        .await;
    let stage = rig.last_of("stage").expect("stage");
    let microphones = stage["microphones"].as_array().expect("microphones");
    assert_eq!(microphones.len(), 2);
    let first_id = microphones[0]["id"].as_str().expect("id");
    assert_eq!(
        microphones[0]["audioUrl"],
        format!("{}/director/microphones/{first_id}.pcm", rig.address)
    );
    let reports = heard(&rig);
    let of_first: Vec<_> = reports
        .iter()
        .filter(|report| report["microphone"] == first_id)
        .collect();
    assert_eq!(of_first[0]["status"], 200);
    assert_eq!(
        (&of_first[0]["from"], &of_first[0]["rate"]),
        (&Value::Null, &json!(16000))
    );
    assert_eq!((&of_first[0]["bytes"], &of_first[0]["peak"]), (&json!(320), &json!(8)));
    // The next request goes on where the answer ended.
    assert_eq!(of_first[1]["from"], of_first[0]["next"]);
    assert_eq!(rig.director.heard_channels().len(), 2);
    assert_eq!(rig.state().mode, DirectorMode::Manual);
    assert_eq!(rig.director.microphone_sound("nobody"), MicrophoneSound::Unknown);
}

#[tokio::test(flavor = "multi_thread")]
async fn without_asking_for_audio_or_without_a_plugin_there_is_none() {
    let rig = Rig::running(&[]).await;
    let stage = rig.last_of("stage").expect("stage");
    assert_eq!(stage["microphones"][0]["audioUrl"], Value::Null);
    let id = stage["microphones"][0]["id"].as_str().expect("id");
    assert_eq!(rig.director.microphone_sound(id), MicrophoneSound::Unknown);
    assert!(rig.director.heard_channels().is_empty());

    let rig = Rig::with_media(&["listen"], true).await;
    rig.load(&document(Some(PLUGIN))).await;
    rig.until("heard", |rig| !heard(rig).is_empty()).await;
    rig.load(&document(None)).await;
    rig.until("nothing is heard", |rig| rig.director.heard_channels().is_empty())
        .await;
    assert_eq!(rig.director.microphone_sound(id), MicrophoneSound::Unknown);
}
