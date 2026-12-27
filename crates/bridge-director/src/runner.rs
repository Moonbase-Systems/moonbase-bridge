//! The director's thread: it keeps the plugin of the loaded document running, tells it what
//! changes and executes its cuts, when the three guards allow them.
//!
//! A panic is caught: automatic choice stops, the program goes on.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender, channel, sync_channel};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use bridge_contract::{
    AudioLevels, CutCode, DIRECTOR_PLUGIN_API, DecisionReason, DirectorDecision, DirectorMode, DirectorNext,
    DirectorPluginsStatePayload, DirectorStatePayload, ErrorPayload, HostBridge, HostMedia, HostMessage, HostPlugin,
    PluginError, PluginMessage, PluginStage, PluginState, SceneId, SceneScore, SelectedPlugin, SessionState, Signal,
    StateCause, director_reason, plugin_error,
};
use bridge_session::{LoadedProject, ProgramView};
use serde_json::{Map, Value};
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;
use tokio::sync::watch;
use tracing::{error, info, warn};

use crate::board;
use crate::handle::{AskedAudio, AskedFrames, Handle, Input, Operator, Parts, Shared, idle_state, lock};
use crate::manifest::{PluginFolder, platform};
use crate::process::{FromPlugin, Process, Start};
use crate::registry::Registry;
use crate::stage::{Media, Stage, plugin_stage};
use crate::values::clean_values;

/// How often a lossy `director.state` goes out while a document is loaded.
const STATE_PERIOD: Duration = Duration::from_millis(200);
/// Inputs waiting for the thread. A full queue drops levels and holds back the plugin.
const QUEUE: usize = 256;
/// Inputs taken in one turn, so a plugin that writes without end cannot stop the turns.
const BURST: usize = 64;
/// How long after an exit the rest of stdout may still arrive.
const DRAIN: Duration = Duration::from_millis(200);
/// Longest time to a cut a `next` may announce, in milliseconds.
const MAX_IN_MS: u64 = 600_000;
/// Longest id of a `next`.
const MAX_NEXT_ID: usize = 64;

/// How a `director.state` goes out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Delivery {
    /// Never dropped.
    Reliable,
    /// May be dropped for a slow socket.
    Lossy,
}

/// Switches Program like `program.setScene`.
pub type SwitchScene = Box<dyn Fn(&SceneId) -> Result<(), ErrorPayload> + Send>;
/// Sends a `director.state`.
pub type PublishState = Arc<dyn Fn(&DirectorStatePayload, Delivery) + Send + Sync>;
/// Sends a `director.plugins.state`, never dropped.
pub type PublishPlugins = Arc<dyn Fn(&DirectorPluginsStatePayload) + Send + Sync>;

/// What the director needs from Bridge.
pub struct Ports {
    /// The document and the Program scene.
    pub program: watch::Receiver<ProgramView>,
    /// The session state. A cut is executed only in `ready` and `running`.
    pub session: watch::Receiver<SessionState>,
    /// Switches Program.
    pub switch: SwitchScene,
    /// Sends `director.state`.
    pub publish: PublishState,
    /// Sends `director.plugins.state`.
    pub publish_plugins: PublishPlugins,
}

impl std::fmt::Debug for Ports {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Ports").finish_non_exhaustive()
    }
}

/// How long the host waits. Only tests change them.
#[derive(Debug, Clone, Copy)]
pub struct Timeouts {
    /// How often the thread wakes without input.
    pub tick: Duration,
    /// From `hello` to `ready`.
    pub handshake: Duration,
    /// Without a line from a running plugin.
    pub silence: Duration,
    /// From the closed stdin to the kill.
    pub stop: Duration,
}

impl Default for Timeouts {
    fn default() -> Self {
        Self {
            tick: Duration::from_millis(100),
            handshake: Duration::from_secs(10),
            silence: Duration::from_secs(5),
            stop: Duration::from_secs(3),
        }
    }
}

/// Where the plugins are and what they are told about Bridge.
#[derive(Debug, Clone)]
pub struct HostConfig {
    /// The directors folder. Created when it is missing.
    pub plugins_dir: PathBuf,
    /// The data folders of the plugins are made in here.
    pub data_dir: PathBuf,
    /// `hello.bridge.version`.
    pub bridge_version: String,
    /// `http://127.0.0.1:{port}`, set once the server listens.
    pub media_url: Arc<OnceLock<String>>,
    /// `director.plugins.openFolder` works on this machine.
    pub can_open_folder: bool,
    /// How long the host waits.
    pub timeouts: Timeouts,
}

/// Starts the director host. Fails only when its thread cannot start.
pub fn spawn(ports: Ports, config: HostConfig) -> std::io::Result<Handle> {
    if let Err(error) = std::fs::create_dir_all(&config.plugins_dir) {
        warn!(%error, dir = %config.plugins_dir.display(), "cannot create the directors folder");
    }
    let shared = Arc::new(Mutex::new(Shared::new()));
    let (input, inbox) = sync_channel(QUEUE);
    let (done, finished) = channel::<()>();
    let levels = Arc::new(AtomicBool::new(false));
    let handle = Handle::new(Parts {
        shared: Arc::clone(&shared),
        input: input.clone(),
        publish: Arc::clone(&ports.publish),
        publish_plugins: Arc::clone(&ports.publish_plugins),
        program: ports.program.clone(),
        plugins_dir: config.plugins_dir.clone(),
        levels: Arc::clone(&levels),
        done: finished,
    });
    let publish = Arc::clone(&ports.publish);
    let mut runner = Runner::new(ports, config, Arc::clone(&shared), input, levels);
    // Before the thread: the first handshake already finds the list.
    runner.scan();
    runner.publish_plugins();
    // The thread is detached: it ends when every `Handle` is gone, or with the process.
    thread::Builder::new().name("director".to_owned()).spawn(move || {
        let _done = done;
        let outcome = catch_unwind(AssertUnwindSafe(|| runner.run(&inbox)));
        // Dropping the runner kills a plugin that is still there.
        drop(runner);
        if let Err(panic) = outcome {
            let reason = panic
                .downcast_ref::<&str>()
                .map(|text| (*text).to_owned())
                .or_else(|| panic.downcast_ref::<String>().cloned())
                .unwrap_or_default();
            error!(panic = %reason, "the director failed; the automatic choice is off, the program goes on");
            let payload = idle_state(DirectorMode::Manual, true);
            // Send and store under one lock, so a repeat after a handshake never sends an older state later.
            let mut guard = lock(&shared);
            guard.broken = true;
            guard.mode = DirectorMode::Manual;
            guard.paused = false;
            guard.running = false;
            guard.frames = None;
            guard.audio = None;
            guard.next = None;
            publish(&payload, Delivery::Reliable);
            guard.last = Some(payload);
        }
    })?;
    Ok(handle)
}

/// What a running plugin was told last, to send only changes.
#[derive(Default)]
struct Told {
    stage: Option<PluginStage>,
    values: Option<Map<String, Value>>,
    state: Option<StateKey>,
    epoch: u64,
}

#[derive(Debug, Clone, PartialEq)]
struct StateKey {
    mode: DirectorMode,
    paused: bool,
    can_cut: bool,
    program: Option<SceneId>,
    session: SessionState,
}

struct Running {
    id: String,
    folder: PluginFolder,
    process: Process,
    generation: u64,
    started: Instant,
    /// When `ready` arrived.
    ready: Option<Instant>,
    exited: Option<Instant>,
    told: Told,
}

/// The decision of `director.state`.
struct Decided {
    scene_id: SceneId,
    at: String,
    reason: DecisionReason,
    /// The reason of the cut a pause replaced, for the resume.
    paused_reason: Option<DecisionReason>,
}

/// Why a `state` message is due, gathered over one turn.
#[derive(Default, Clone, Copy)]
struct Causes {
    operator: bool,
    director: bool,
    project: bool,
}

struct Runner {
    ports: Ports,
    config: HostConfig,
    shared: Arc<Mutex<Shared>>,
    input: SyncSender<Input>,
    wants_levels: Arc<AtomicBool>,
    registry: Registry,
    project: Option<Arc<LoadedProject>>,
    stage: Stage,
    /// The plugin the document names.
    wanted: Option<String>,
    plugin: Option<Running>,
    /// Why the wanted plugin failed. It is not started again until it is asked for anew.
    failure: Option<PluginError>,
    generations: u64,
    stopping: Vec<JoinHandle<()>>,
    mode: DirectorMode,
    /// The Program scene the decision was last checked against, once one was seen.
    program: Option<SceneId>,
    seen_program: bool,
    decision: Option<Decided>,
    scores: Vec<SceneScore>,
    signals: Vec<Signal>,
    causes: Causes,
    published: Option<DirectorStatePayload>,
    published_at: Instant,
}

fn timestamp(offset: Duration) -> String {
    (OffsetDateTime::now_utc() + offset)
        .format(&Rfc3339)
        .unwrap_or_default()
}

fn operator_reason() -> DecisionReason {
    DecisionReason {
        code: director_reason::OPERATOR.to_owned(),
        person_id: None,
        camera_id: None,
    }
}

fn operator_decision(scene: &SceneId) -> Decided {
    Decided {
        scene_id: scene.clone(),
        at: timestamp(Duration::ZERO),
        reason: operator_reason(),
        paused_reason: None,
    }
}

fn line(message: &HostMessage) -> String {
    let mut line = serde_json::to_string(message).unwrap_or_default();
    line.push('\n');
    line
}

impl Running {
    /// `false` when the plugin does not read.
    fn send(&self, message: &HostMessage, epoch: Option<u64>) -> bool {
        self.process.send(line(message), epoch)
    }

    fn frames(&self) -> Option<AskedFrames> {
        self.folder
            .manifest
            .inputs
            .frames
            .width()
            .map(|width| AskedFrames { width })
    }

    fn audio(&self) -> Option<AskedAudio> {
        self.folder
            .manifest
            .inputs
            .audio
            .sample_rate()
            .map(|sample_rate| AskedAudio { sample_rate })
    }
}

impl Runner {
    fn new(
        ports: Ports,
        config: HostConfig,
        shared: Arc<Mutex<Shared>>,
        input: SyncSender<Input>,
        wants_levels: Arc<AtomicBool>,
    ) -> Self {
        Self {
            ports,
            config,
            shared,
            input,
            wants_levels,
            registry: Registry::default(),
            project: None,
            stage: Stage::default(),
            wanted: None,
            plugin: None,
            failure: None,
            generations: 0,
            stopping: Vec::new(),
            mode: DirectorMode::Manual,
            program: None,
            seen_program: false,
            decision: None,
            scores: Vec::new(),
            signals: Vec::new(),
            causes: Causes::default(),
            published: None,
            published_at: Instant::now(),
        }
    }

    fn scan(&mut self) {
        self.registry = Registry::scan(&self.config.plugins_dir, &platform());
        let installed = self
            .registry
            .list(None)
            .into_iter()
            .filter_map(|plugin| plugin.id)
            .collect();
        lock(&self.shared).installed = installed;
    }

    fn run(&mut self, inbox: &Receiver<Input>) {
        loop {
            let mut inputs = Vec::new();
            match inbox.recv_timeout(self.config.timeouts.tick) {
                Ok(input) => inputs.push(input),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => break,
            }
            inputs.extend(inbox.try_iter().take(BURST));
            if !self.turn(inputs) {
                break;
            }
        }
        self.stop(self.config.timeouts.stop);
        for stopping in self.stopping.drain(..) {
            let _ = stopping.join();
        }
    }

    /// One turn of the loop. `false` ends the thread.
    fn turn(&mut self, inputs: Vec<Input>) -> bool {
        // Taken with the Program under one lock: `operator_scene` changes both under it.
        let (operator, restart, rescan, cancelled, view) = {
            let mut shared = lock(&self.shared);
            if shared.shutdown {
                return false;
            }
            (
                std::mem::take(&mut shared.operator),
                std::mem::take(&mut shared.restart),
                std::mem::take(&mut shared.rescan),
                std::mem::take(&mut shared.tell_cancelled),
                self.ports.program.borrow().clone(),
            )
        };
        self.stopping.retain(|stopping| !stopping.is_finished());
        self.sync_document(&view);
        if rescan || restart {
            self.scan();
        }
        if restart {
            self.stop(self.config.timeouts.stop);
            self.failure = None;
        }
        self.reconcile();
        self.apply_operator(operator, &view);
        self.observe_program(view.scene_id.clone());
        if let Some(running) = &self.plugin {
            for id in cancelled {
                info!(plugin = %running.id, announcement = ?id, "the operator cancelled the announced cut");
                if running.ready.is_some() && !running.send(&HostMessage::NextCancelled { id }, None) {
                    self.fail_stuck();
                    break;
                }
            }
        }
        for input in inputs {
            match input {
                Input::Levels(levels) => self.levels(levels),
                Input::Plugin(generation, from) => self.plugin_input(generation, from),
                Input::Wake => {}
            }
        }
        self.watch_plugin();
        self.tell_plugin();
        self.publish_state();
        self.publish_plugins();
        true
    }

    fn sync_document(&mut self, view: &ProgramView) {
        let changed = match (&self.project, &view.project) {
            (None, None) => false,
            (Some(old), Some(new)) => !Arc::ptr_eq(old, new),
            _ => true,
        };
        if !changed {
            return;
        }
        let other_project = match (&self.project, &view.project) {
            (Some(old), Some(new)) => old.project.id != new.project.id,
            _ => true,
        };
        self.causes.project = true;
        self.project.clone_from(&view.project);
        self.stage = self
            .project
            .as_ref()
            .map_or_else(Stage::default, |loaded| Stage::from_project(&loaded.project));
        let wanted = self
            .project
            .as_ref()
            .and_then(|loaded| loaded.project.settings.director.plugin.clone());
        // Another project ends a pause and names its plugin anew.
        if other_project {
            self.decision = None;
            self.seen_program = false;
            let mut shared = lock(&self.shared);
            shared.paused = false;
            shared.next = None;
        }
        if wanted != self.wanted {
            self.stop(self.config.timeouts.stop);
            self.wanted = wanted;
            self.clear_failure();
        } else if other_project {
            self.clear_failure();
        }
        let scenes = &self.stage;
        self.scores.retain(|score| scenes.is_available(&score.scene_id));
    }

    fn clear_failure(&mut self) {
        if self.failure.take().is_some() {
            lock(&self.shared).failed = false;
        }
    }

    /// Starts and stops so that the plugin of the document runs, when it can.
    fn reconcile(&mut self) {
        let folder = self
            .wanted
            .as_deref()
            .and_then(|id| self.registry.find(id))
            .filter(|folder| folder.program.is_some())
            .cloned();
        if self
            .plugin
            .as_ref()
            .is_some_and(|running| Some(&running.folder) != folder.as_ref())
        {
            self.stop(self.config.timeouts.stop);
        }
        let Some(folder) = folder else {
            // Nothing can run, so nothing can be in `auto`.
            let mut shared = lock(&self.shared);
            shared.mode = DirectorMode::Manual;
            shared.paused = false;
            return;
        };
        if self.plugin.is_none() && self.failure.is_none() {
            self.start(folder);
        }
    }

    fn start(&mut self, folder: PluginFolder) {
        let Some((program, args)) = folder.program.clone() else {
            return;
        };
        // A plugin runs only with the address of the pictures, which the server has soon.
        let Some(media_url) = self.config.media_url.get().cloned() else {
            return;
        };
        let id = folder.manifest.id.clone();
        self.generations += 1;
        let generation = self.generations;
        let epoch = lock(&self.shared).pick_epoch;
        let start = Start {
            id: &id,
            program: &program,
            args: &args,
            dir: &folder.dir,
            data_dir: self.config.data_dir.join(&id),
            epoch,
        };
        let spawned = Process::spawn(&start, self.input.clone(), move |from| Input::Plugin(generation, from));
        match spawned {
            Ok(process) => {
                info!(plugin = %id, version = %folder.manifest.version, "director plugin started");
                let running = Running {
                    id: id.clone(),
                    folder,
                    process,
                    generation,
                    started: Instant::now(),
                    ready: None,
                    exited: None,
                    told: Told {
                        epoch,
                        ..Told::default()
                    },
                };
                let hello = HostMessage::Hello {
                    api: DIRECTOR_PLUGIN_API,
                    bridge: HostBridge {
                        version: self.config.bridge_version.clone(),
                    },
                    plugin: HostPlugin { id },
                    media: HostMedia { base_url: media_url },
                };
                running.send(&hello, None);
                self.plugin = Some(running);
            }
            Err(failure) => self.fail(plugin_error::SPAWN_FAILED, format!("{}: {failure}", program.display())),
        }
    }

    /// Ends the running plugin and forgets what it reported.
    fn stop(&mut self, grace: Duration) {
        if let Some(running) = self.plugin.take() {
            info!(plugin = %running.id, "director plugin stops");
            self.stopping.extend(running.process.stop(grace));
        }
        self.wants_levels.store(false, Ordering::Relaxed);
        self.scores.clear();
        self.signals.clear();
        let mut shared = lock(&self.shared);
        shared.running = false;
        shared.frames = None;
        shared.audio = None;
        shared.next = None;
    }

    /// The plugin failed: manual, until the operator asks for it again.
    fn fail(&mut self, code: &str, message: String) {
        error!(plugin = ?self.wanted, code, %message, "the director plugin failed; the automatic choice is off");
        // A plugin that ended, or must end, gets no time; one of the wrong API is asked to leave.
        let grace = if code == plugin_error::API_UNSUPPORTED {
            self.config.timeouts.stop
        } else {
            Duration::ZERO
        };
        self.stop(grace);
        self.failure = Some(PluginError {
            code: code.to_owned(),
            message,
        });
        self.decision = None;
        let mut shared = lock(&self.shared);
        shared.failed = true;
        shared.mode = DirectorMode::Manual;
        shared.paused = false;
    }

    fn fail_stuck(&mut self) {
        self.fail(plugin_error::PROTOCOL, "the plugin does not read its input".to_owned());
    }

    fn apply_operator(&mut self, operator: Vec<Operator>, view: &ProgramView) {
        if !operator.is_empty() {
            self.causes.operator = true;
        }
        for action in operator {
            match action {
                Operator::Pick(scene) => {
                    info!(scene = %scene, "the operator picked a scene");
                    self.decision = Some(operator_decision(&scene));
                    self.saw(Some(scene));
                }
                Operator::Pause => {
                    info!("the operator paused the director");
                    if let Some(decision) = &mut self.decision {
                        let reason = std::mem::replace(&mut decision.reason, operator_reason());
                        decision.paused_reason = Some(reason);
                    } else if let Some(scene) = &view.scene_id {
                        self.decision = Some(operator_decision(scene));
                    }
                }
                Operator::Resume => {
                    if let Some(decision) = &mut self.decision
                        && let Some(reason) = decision.paused_reason.take()
                    {
                        decision.reason = reason;
                    }
                }
                Operator::Manual => {}
            }
        }
        let mode = lock(&self.shared).mode;
        if mode != self.mode {
            info!(mode = ?mode, "director mode");
            self.mode = mode;
            self.decision = match mode {
                DirectorMode::Manual => view.scene_id.as_ref().map(operator_decision),
                DirectorMode::Auto => None,
            };
        }
    }

    /// Keeps the decision about the scene that is on Program.
    fn observe_program(&mut self, scene: Option<SceneId>) {
        if self.seen_program && self.program == scene {
            return;
        }
        if self.decision.as_ref().map(|decision| &decision.scene_id) != scene.as_ref() {
            self.decision = match self.mode {
                DirectorMode::Manual => scene.as_ref().map(operator_decision),
                DirectorMode::Auto => None,
            };
        }
        self.saw(scene);
    }

    fn saw(&mut self, scene: Option<SceneId>) {
        self.program = scene;
        self.seen_program = true;
    }

    fn levels(&mut self, levels: AudioLevels) {
        if let Some(running) = &self.plugin
            && running.ready.is_some()
            && running.folder.manifest.inputs.levels
        {
            running.process.send_lossy(line(&HostMessage::Levels {
                channels: levels.channels,
            }));
        }
    }

    fn plugin_input(&mut self, generation: u64, from: FromPlugin) {
        let Some(running) = &self.plugin else {
            return;
        };
        // Left over from a process that is gone.
        if running.generation != generation {
            return;
        }
        let ready = running.ready.is_some();
        match from {
            FromPlugin::Closed => self.fail(plugin_error::EXITED, "the program ended".to_owned()),
            FromPlugin::Broken(message) => self.fail(plugin_error::PROTOCOL, message),
            FromPlugin::Message(PluginMessage::Ready { api }, _) => self.ready(api),
            // Nothing else counts before `ready`.
            FromPlugin::Message(..) if !ready => {}
            FromPlugin::Message(PluginMessage::Status { scores, signals }, _) => {
                self.scores = board::scores(&scores, &self.stage);
                let source = running.id.clone();
                self.signals = board::signals(signals, &source, &timestamp(Duration::ZERO));
            }
            FromPlugin::Message(
                PluginMessage::Next {
                    id,
                    scene_id,
                    in_ms,
                    reason,
                },
                _,
            ) => self.next(id, scene_id, in_ms, reason),
            FromPlugin::Message(PluginMessage::Cut { scene_id, next, reason }, told) => {
                self.cut(scene_id, next.as_deref(), reason, told);
            }
        }
    }

    fn ready(&mut self, api: u32) {
        if api != DIRECTOR_PLUGIN_API {
            self.fail(
                plugin_error::API_UNSUPPORTED,
                format!("the plugin speaks API {api}, this Bridge {DIRECTOR_PLUGIN_API}"),
            );
            return;
        }
        let Some(running) = &mut self.plugin else {
            return;
        };
        if running.ready.is_some() {
            return;
        }
        running.ready = Some(Instant::now());
        self.wants_levels
            .store(running.folder.manifest.inputs.levels, Ordering::Relaxed);
        let mut shared = lock(&self.shared);
        shared.running = true;
        shared.frames = running.frames();
        shared.audio = running.audio();
    }

    fn next(
        &mut self,
        id: Option<String>,
        scene_id: Option<SceneId>,
        in_ms: Option<u64>,
        reason: Option<DecisionReason>,
    ) {
        let Some(id) = id else {
            lock(&self.shared).next = None;
            return;
        };
        let (Some(scene_id), Some(reason)) = (scene_id, reason) else {
            warn!("the director plugin announced a next scene without sceneId or reason");
            return;
        };
        if id.chars().count() > MAX_NEXT_ID || !board::plugin_reason(&reason) || !self.stage.is_available(&scene_id) {
            return;
        }
        let at = in_ms.map(|ms| timestamp(Duration::from_millis(ms.min(MAX_IN_MS))));
        let mut shared = lock(&self.shared);
        if !shared.cancelled.contains(&id) {
            shared.next = Some(DirectorNext {
                id,
                scene_id,
                at,
                reason,
            });
        }
    }

    /// Executes a cut when the guards allow it and answers it.
    fn cut(&mut self, scene: SceneId, next: Option<&str>, reason: DecisionReason, told_epoch: u64) {
        let refusal = {
            // The guards and the switch under one lock: the operator acts under it too.
            let mut shared = lock(&self.shared);
            let view = self.ports.program.borrow().clone();
            let session = *self.ports.session.borrow();
            let available = view.project.as_ref().is_some_and(|loaded| {
                if self.project.as_ref().is_some_and(|known| Arc::ptr_eq(known, loaded)) {
                    self.stage.is_available(&scene)
                } else {
                    Stage::from_project(&loaded.project).is_available(&scene)
                }
            });
            let refusal = if !board::plugin_reason(&reason) {
                Some((
                    CutCode::Refused,
                    Some("the reason code is not one a plugin may use".to_owned()),
                ))
            } else if shared.mode != DirectorMode::Auto {
                Some((CutCode::Manual, None))
            } else if shared.paused {
                Some((CutCode::Paused, None))
            } else if told_epoch < shared.pick_epoch {
                Some((CutCode::Operator, None))
            } else if !matches!(session, SessionState::Ready | SessionState::Running) {
                Some((CutCode::Session, None))
            } else if next.is_some_and(|id| shared.cancelled.iter().any(|cancelled| cancelled == id)) {
                Some((CutCode::Cancelled, None))
            } else if !available {
                Some((CutCode::NotAvailable, None))
            } else if view.scene_id.as_ref() == Some(&scene) {
                None
            } else {
                (self.ports.switch)(&scene)
                    .err()
                    .map(|failure| (CutCode::Refused, Some(failure.message)))
            };
            if refusal.is_none() {
                shared.next = None;
            }
            refusal
        };
        match &refusal {
            None => {
                info!(
                    scene = %scene,
                    reason = %reason.code,
                    person = ?reason.person_id,
                    camera = ?reason.camera_id,
                    "the director decided"
                );
                self.decision = Some(Decided {
                    scene_id: scene.clone(),
                    at: timestamp(Duration::ZERO),
                    reason,
                    paused_reason: None,
                });
                self.saw(Some(scene.clone()));
                self.causes.director = true;
            }
            Some((code, message)) => {
                tracing::debug!(scene = %scene, ?code, message, "a cut of the director plugin was refused");
            }
        }
        let (code, message) = refusal.map_or((None, None), |(code, message)| (Some(code), message));
        let answer = HostMessage::CutResult {
            scene_id: scene,
            ok: code.is_none(),
            code,
            message,
        };
        if self.plugin.as_ref().is_some_and(|running| !running.send(&answer, None)) {
            self.fail_stuck();
        }
    }

    /// The failures that time and the process show.
    fn watch_plugin(&mut self) {
        let timeouts = self.config.timeouts;
        let loaded = self.project.is_some();
        let Some(running) = &mut self.plugin else {
            return;
        };
        if running.exited.is_none() && running.process.exited().is_some() {
            running.exited = Some(Instant::now());
        }
        let failure = if running.exited.is_some_and(|at| at.elapsed() >= DRAIN) {
            let status = running.process.exited().unwrap_or_default();
            Some((plugin_error::EXITED, format!("the program ended: {status}")))
        } else {
            match running.ready {
                None if running.started.elapsed() >= timeouts.handshake => Some((
                    plugin_error::HANDSHAKE_TIMEOUT,
                    format!("no ready within {} ms", timeouts.handshake.as_millis()),
                )),
                Some(ready) if loaded && running.process.quiet_for(ready) >= timeouts.silence => Some((
                    plugin_error::SILENT,
                    format!("nothing written for {} ms", timeouts.silence.as_millis()),
                )),
                _ => None,
            }
        };
        if let Some((code, message)) = failure {
            self.fail(code, message);
        }
    }

    /// Sends `stage`, `settings` and `state`, in this order, when they changed.
    fn tell_plugin(&mut self) {
        let causes = std::mem::take(&mut self.causes);
        let Some(loaded) = self.project.clone() else {
            return;
        };
        let (mode, paused, epoch, program, session) = {
            let shared = lock(&self.shared);
            let view = self.ports.program.borrow().clone();
            // Something changed since the turn began: the next one tells it with its cause.
            if !shared.operator.is_empty() || !view.project.as_ref().is_some_and(|new| Arc::ptr_eq(new, &loaded)) {
                self.causes = causes;
                return;
            }
            (
                shared.mode,
                shared.paused,
                shared.pick_epoch,
                view.scene_id,
                *self.ports.session.borrow(),
            )
        };
        let media = self.config.media_url.get();
        let Some(running) = &mut self.plugin else {
            return;
        };
        if running.ready.is_none() {
            return;
        }
        let mut sent = true;
        let media = media.map(String::as_str);
        let media = Media {
            frames: media.filter(|_| running.frames().is_some()),
            audio: media.filter(|_| running.audio().is_some()),
        };
        let stage = plugin_stage(&loaded.project, media);
        if running.told.stage.as_ref() != Some(&stage) {
            sent &= running.send(&HostMessage::Stage(stage.clone()), None);
            running.told.stage = Some(stage);
        }
        let values = clean_values(
            &running.folder.manifest,
            loaded.project.settings.director.values.get(&running.id),
        );
        if running.told.values.as_ref() != Some(&values) {
            sent &= running.send(&HostMessage::Settings { values: values.clone() }, None);
            running.told.values = Some(values);
        }
        let key = StateKey {
            mode,
            paused,
            can_cut: mode == DirectorMode::Auto
                && !paused
                && matches!(session, SessionState::Ready | SessionState::Running),
            program,
            session,
        };
        // A pick is told also when nothing else changed: the plugin's cuts count again from it.
        if running.told.state.as_ref() != Some(&key) || running.told.epoch != epoch {
            let cause = match &running.told.state {
                None => StateCause::Start,
                Some(_) if causes.operator || running.told.epoch != epoch => StateCause::Operator,
                Some(_) if causes.director => StateCause::Director,
                Some(_) if causes.project => StateCause::Project,
                Some(old) if old.session != key.session => StateCause::Session,
                Some(_) => StateCause::Project,
            };
            let message = HostMessage::State {
                mode: key.mode,
                paused: key.paused,
                can_cut: key.can_cut,
                program_scene_id: key.program.clone(),
                session: key.session,
                cause,
            };
            sent &= running.send(&message, Some(epoch));
            running.told.state = Some(key);
            running.told.epoch = epoch;
        }
        if !sent {
            self.fail_stuck();
        }
    }

    fn publish_state(&mut self) {
        let mut shared = lock(&self.shared);
        let failed = shared.failed;
        let payload = DirectorStatePayload {
            mode: shared.mode,
            failed,
            paused: shared.paused,
            decision: self
                .decision
                .as_ref()
                .filter(|_| !failed)
                .map(|decision| DirectorDecision {
                    scene_id: decision.scene_id.clone(),
                    at: decision.at.clone(),
                    reason: decision.reason.clone(),
                }),
            signals: self.signals.clone(),
            scores: self.scores.clone(),
            plugin: self
                .plugin
                .as_ref()
                .filter(|running| running.ready.is_some())
                .map(|running| running.id.clone()),
            next: shared.next.clone(),
        };
        let changed = self.published.as_ref().is_none_or(|last| {
            last.mode != payload.mode
                || last.failed != payload.failed
                || last.paused != payload.paused
                || last.decision != payload.decision
                || last.plugin != payload.plugin
                || last.next != payload.next
        });
        let delivery = if changed {
            Delivery::Reliable
        } else if self.project.is_some() && self.published_at.elapsed() >= STATE_PERIOD {
            Delivery::Lossy
        } else {
            return;
        };
        (self.ports.publish)(&payload, delivery);
        shared.last = Some(payload.clone());
        self.published = Some(payload);
        self.published_at = Instant::now();
    }

    fn publish_plugins(&mut self) {
        let running = self.wanted.as_deref().and_then(|id| {
            if let Some(failure) = &self.failure {
                return Some((id, PluginState::Failed, Some(failure)));
            }
            let plugin = self.plugin.as_ref()?;
            let state = if plugin.ready.is_some() {
                PluginState::Running
            } else {
                PluginState::Starting
            };
            Some((id, state, None))
        });
        let plugins = self.registry.list(running);
        let selected = self.wanted.as_ref().map(|id| SelectedPlugin {
            id: id.clone(),
            installed: self.registry.find(id).is_some(),
        });
        let payload = DirectorPluginsStatePayload {
            dir: self.config.plugins_dir.display().to_string(),
            can_open_folder: self.config.can_open_folder,
            selected,
            plugins,
        };
        let mut shared = lock(&self.shared);
        if shared.last_plugins.as_ref() != Some(&payload) {
            (self.ports.publish_plugins)(&payload);
            shared.last_plugins = Some(payload);
        }
    }
}
