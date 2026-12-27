//! Runs [`Session`] for the transport: executes its effects and feeds output reports back.
//!
//! [`SessionApp`] is the [`Application`] the server calls. Commands and output reports change
//! the session under one mutex, and the resulting events are published before the mutex is
//! released, so events leave in the order the state changed.

use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::Duration;

use bridge_contract::{
    ClientFrame, Device, DevicesChanged, ErrorCode, ErrorPayload, MediaFilm, MediaStatePayload, MixerSet,
    ProgramSetScene, RecordingState, RequestId, SceneId, ScreenPickOutcome, ScreenPickTarget, ScreenPickedPayload,
    ServerFrame, SessionState, SourceId, WindowInfo, WindowsListed,
};
use bridge_platform::{PickError, PickTarget, PickedScreen, ScreenPicker};
use bridge_project::{AssetId, AssetKind, AssetLocation, MediaKind, Project, Scene, SourceKind};
use bridge_server::{Application, Publisher, Snapshot};
use tokio::sync::{mpsc, watch};

use crate::films::Films;
use crate::live_mix::LiveMix;
use crate::overlay::{OverlayVoices, VoiceRequest};
use crate::recording::{Recorder, RecorderEvent};
use crate::session::{Command, Effect, LoadedProject, OutputCommand, OutputEvent, ProgramChange, Session};

/// Where the program goes: `ffmpeg` from stage 6, a simulation before that.
///
/// [`Output::command`] must not block. Progress comes back through the [`Reporter`] the
/// output was built with.
pub trait Output: Send + 'static {
    /// `false` makes `stream.start` answer `not_supported`.
    fn available(&self) -> bool {
        true
    }

    /// Why the output is not available, for `details.reason` of `not_supported`.
    fn unavailable_reason(&self) -> Option<&'static str> {
        None
    }

    /// Starts, stops, pauses, or resumes. Returns at once.
    fn command(&mut self, command: OutputCommand);
}

/// Sends output reports to the session.
#[derive(Debug, Clone)]
pub struct Reporter(mpsc::UnboundedSender<OutputEvent>);

impl Reporter {
    /// A reporter and the receiving end, for an output tested without a session.
    pub fn channel() -> (Self, mpsc::UnboundedReceiver<OutputEvent>) {
        let (tx, rx) = mpsc::unbounded_channel();
        (Self(tx), rx)
    }

    /// Queues a report. A report after shutdown is dropped.
    pub fn report(&self, event: OutputEvent) {
        let _ = self.0.send(event);
    }
}

/// Sends recorder reports to the session.
#[derive(Debug, Clone)]
pub struct RecorderReporter(mpsc::UnboundedSender<RecorderEvent>);

impl RecorderReporter {
    /// A reporter and the receiving end, for a recorder tested without a session.
    pub fn channel() -> (Self, mpsc::UnboundedReceiver<RecorderEvent>) {
        let (tx, rx) = mpsc::unbounded_channel();
        (Self(tx), rx)
    }

    /// Queues a report. A report after shutdown is dropped.
    pub fn report(&self, event: RecorderEvent) {
        let _ = self.0.send(event);
    }
}

/// A Bridge without an output. `stream.start` is `not_supported`.
#[derive(Debug, Default)]
pub struct NoOutput;

impl Output for NoOutput {
    fn available(&self) -> bool {
        false
    }

    fn command(&mut self, _command: OutputCommand) {}
}

/// Pretends to publish: `start` and `resume` report `live` after a delay, `stop` reports
/// `stopped` at once. For Studio work before the encoder exists (`--simulate-output`).
#[derive(Debug)]
pub struct SimulatedOutput {
    reporter: Reporter,
    connect_delay: Duration,
    /// Bumped by every command, so a pending `live` from an older command is dropped.
    generation: Arc<Mutex<u64>>,
}

impl SimulatedOutput {
    /// Simulated output that reports `live` `connect_delay` after `start` or `resume`.
    pub fn new(reporter: Reporter, connect_delay: Duration) -> Self {
        Self {
            reporter,
            connect_delay,
            generation: Arc::new(Mutex::new(0)),
        }
    }

    fn next_generation(&self) -> u64 {
        let mut generation = lock(&self.generation);
        *generation += 1;
        *generation
    }
}

impl Output for SimulatedOutput {
    fn command(&mut self, command: OutputCommand) {
        let generation = self.next_generation();
        match command {
            OutputCommand::Start(settings) => {
                tracing::info!(?settings, "simulated output: connecting");
                self.go_live_later(generation);
            }
            OutputCommand::Resume => {
                tracing::info!("simulated output: reconnecting");
                self.go_live_later(generation);
            }
            OutputCommand::Pause => tracing::info!("simulated output: paused"),
            OutputCommand::Stop => {
                tracing::info!("simulated output: stopped");
                self.reporter.report(OutputEvent::Stopped);
            }
        }
    }
}

impl SimulatedOutput {
    fn go_live_later(&self, generation: u64) {
        let reporter = self.reporter.clone();
        let current = Arc::clone(&self.generation);
        let delay = self.connect_delay;
        tokio::spawn(async move {
            tokio::time::sleep(delay).await;
            if *lock(&current) == generation {
                reporter.report(OutputEvent::Live);
            }
        });
    }
}

/// What Program Output draws: the loaded document and the scene on Program.
///
/// Both change in one send, so a reader never sees a new document with the scene of the old
/// one. `session.load` would otherwise show a frame of nothing on air.
#[derive(Debug, Clone, Default)]
pub struct ProgramView {
    /// The loaded document, `None` before the first `session.load`.
    pub project: Option<Arc<LoadedProject>>,
    /// The scene on Program, `None` when the document has no scenes.
    pub scene_id: Option<SceneId>,
}

impl ProgramView {
    /// The Program scene in the loaded document.
    pub fn scene(&self) -> Option<&Scene> {
        let project = self.project.as_ref()?;
        project.project.scene(self.scene_id.as_ref()?)
    }
}

/// Current time as RFC 3339, for `since` fields.
pub type Clock = Arc<dyn Fn() -> String + Send + Sync>;

struct Core<O> {
    session: Session,
    output: O,
}

struct Shared<O> {
    core: Mutex<Core<O>>,
    publisher: Publisher,
    project: watch::Sender<Option<Arc<LoadedProject>>>,
    program: watch::Sender<ProgramView>,
    /// What `mixer.set` changed over the document. Always sent after `program`.
    live_mix: watch::Sender<LiveMix>,
    state: watch::Sender<SessionState>,
    recording: watch::Sender<RecordingState>,
    clock: Clock,
    /// Devices the platform backend lists. Empty until [`SessionApp::with_devices`].
    devices: OnceLock<watch::Receiver<Vec<Device>>>,
    /// Lists windows for `windows.list`. Without it the list is empty.
    windows: OnceLock<WindowLister>,
    /// Shows the system's dialog for `screen.pick`. Without it the command is `not_supported`.
    screen_picker: OnceLock<Arc<dyn ScreenPicker>>,
    /// Plays overlay sounds. Without it `overlay.voice.*` is `not_supported`.
    overlay: OnceLock<Arc<dyn OverlayVoices>>,
    /// Writes Program to a file. Without it `recording.*` is `not_supported`.
    recorder: OnceLock<Arc<dyn Recorder>>,
    /// Plays, pauses and stops films. Without it `media.control` is `not_supported`.
    films: OnceLock<Arc<dyn Films>>,
    /// The films last reported in `media.state`, in the order of the sources of the document.
    reported_films: Mutex<Vec<MediaFilm>>,
}

/// Lists the windows Studio can pick (D4). Blocks for a few milliseconds, so it runs on a
/// blocking thread.
pub type WindowLister = Arc<dyn Fn() -> Vec<WindowInfo> + Send + Sync>;

/// The [`Application`] Bridge gives the server.
pub struct SessionApp<O> {
    shared: Arc<Shared<O>>,
}

impl<O> Clone for SessionApp<O> {
    fn clone(&self) -> Self {
        Self {
            shared: Arc::clone(&self.shared),
        }
    }
}

impl<O> fmt::Debug for SessionApp<O> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.debug_struct("SessionApp").finish_non_exhaustive()
    }
}

impl<O: Output> SessionApp<O> {
    /// Builds the session and starts the task that reads output reports.
    ///
    /// `output` receives the [`Reporter`] it reports through. Must run inside a Tokio runtime.
    pub fn new(publisher: Publisher, clock: Clock, output: impl FnOnce(Reporter) -> O) -> Self {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let output = output(Reporter(tx));
        let mut session = Session::new(&clock(), output.available());
        if let Some(reason) = output.unavailable_reason() {
            session = session.unavailable_because(reason);
        }
        let (project, _) = watch::channel(None);
        let (program, _) = watch::channel(ProgramView::default());
        let (live_mix, _) = watch::channel(LiveMix::default());
        let (state, _) = watch::channel(session.state());
        let (recording, _) = watch::channel(session.recording_state());
        let shared = Arc::new(Shared {
            core: Mutex::new(Core { session, output }),
            publisher,
            project,
            program,
            live_mix,
            state,
            recording,
            clock,
            devices: OnceLock::new(),
            windows: OnceLock::new(),
            screen_picker: OnceLock::new(),
            overlay: OnceLock::new(),
            recorder: OnceLock::new(),
            films: OnceLock::new(),
            reported_films: Mutex::new(Vec::new()),
        });

        let weak = Arc::downgrade(&shared);
        tokio::spawn(async move {
            while let Some(event) = rx.recv().await {
                let Some(shared) = weak.upgrade() else {
                    break;
                };
                shared.on_output(event);
            }
        });
        Self { shared }
    }

    /// Switch Program as `program.setScene` does. For the director, which must not go through
    /// Bridge's own `program.setScene` handling (that one turns the director to manual).
    ///
    /// Runs on a plain thread, so a Program change must never start sending `Effect::Output`
    /// here (that would need a Tokio runtime): today it only changes the watch channels and
    /// publishes `session.state`.
    pub fn set_program_scene(&self, scene_id: SceneId) -> Result<(), ErrorPayload> {
        self.shared.handle(ClientFrame::ProgramSetScene {
            id: RequestId::from("director"),
            payload: ProgramSetScene {
                scene_id,
                keep_auto: false,
            },
        })
    }

    /// Serves `devices` to Studio: in the snapshot after the handshake, as the answer to
    /// `devices.list`, and as a `devices.changed` event whenever the list changes (D9).
    ///
    /// Call it once, right after [`SessionApp::new`], inside a Tokio runtime.
    #[must_use]
    pub fn with_devices(self, devices: watch::Receiver<Vec<Device>>) -> Self {
        if self.shared.devices.set(devices.clone()).is_ok() {
            let weak = Arc::downgrade(&self.shared);
            let mut devices = devices;
            tokio::spawn(async move {
                // The value present now is in every snapshot; only changes become events.
                devices.mark_unchanged();
                while devices.changed().await.is_ok() {
                    let Some(shared) = weak.upgrade() else {
                        break;
                    };
                    let list = devices.borrow_and_update().clone();
                    shared.publisher.publish(&ServerFrame::DevicesChanged {
                        payload: DevicesChanged { devices: list },
                    });
                }
            });
        }
        self
    }

    /// Answers `windows.list` with what `list` returns (D4). Call it once, right after
    /// [`SessionApp::new`].
    #[must_use]
    pub fn with_windows(self, list: WindowLister) -> Self {
        let _ = self.shared.windows.set(list);
        self
    }

    /// Answers `screen.pick` with the dialog `picker` shows. Call it once, right after
    /// [`SessionApp::new`]. Without it Bridge answers `screen.pick` with `not_supported`.
    #[must_use]
    pub fn with_screen_picker(self, picker: Arc<dyn ScreenPicker>) -> Self {
        let _ = self.shared.screen_picker.set(picker);
        self
    }

    /// Plays `overlay.voice.*` commands with `voices`. Call it once, right after
    /// [`SessionApp::new`]. Without it Bridge answers them `not_supported`.
    pub fn set_overlay(&self, voices: Arc<dyn OverlayVoices>) {
        let _ = self.shared.overlay.set(voices);
    }

    /// Controls films with `films`. Call it once, right after [`SessionApp::new`]. Without it Bridge
    /// answers `media.control` with `not_supported`, and sends no `media.state`.
    pub fn set_films(&self, films: Arc<dyn Films>) {
        if self.shared.films.set(films).is_err() {
            return;
        }
        let Some(films) = self.shared.films.get() else {
            return;
        };
        let weak = Arc::downgrade(&self.shared);
        films.on_change(Arc::new(move || {
            if let Some(shared) = weak.upgrade() {
                // Under the core lock, like every other event, so it cannot overtake a newer state.
                let _core = lock(&shared.core);
                shared.publish_films(false);
            }
        }));
    }

    /// Records with the recorder `build` makes. Call it once, right after [`SessionApp::new`],
    /// inside a Tokio runtime. `build` gets the [`RecorderReporter`] the recorder reports
    /// through. Without it Bridge answers `recording.*` with `not_supported`, and sends no
    /// `recording.state`.
    pub fn set_recorder(&self, build: impl FnOnce(RecorderReporter) -> Arc<dyn Recorder>) {
        if self.shared.recorder.get().is_some() {
            return;
        }
        let (tx, mut rx) = mpsc::unbounded_channel();
        let recorder = build(RecorderReporter(tx));
        if self.shared.recorder.set(recorder).is_err() {
            return;
        }
        lock(&self.shared.core).session.set_recorder_available(true);
        let weak = Arc::downgrade(&self.shared);
        tokio::spawn(async move {
            while let Some(event) = rx.recv().await {
                let Some(shared) = weak.upgrade() else {
                    break;
                };
                shared.on_recorder(event);
            }
        });
    }

    /// The loaded document. Render and mix subscribe to this from later stages.
    pub fn project(&self) -> watch::Receiver<Option<Arc<LoadedProject>>> {
        self.shared.project.subscribe()
    }

    /// The document and the Program scene, changed together. Program Output reads this.
    pub fn program(&self) -> watch::Receiver<ProgramView> {
        self.shared.program.subscribe()
    }

    /// The mixer values `mixer.set` changed. The mixer reads this. Without a reader Bridge answers
    /// `mixer.set` with `not_supported`.
    ///
    /// A reader of both takes this one first and [`Self::program`] second: a document is sent
    /// before the live values it replaces go.
    pub fn live_mix(&self) -> watch::Receiver<LiveMix> {
        self.shared.live_mix.subscribe()
    }

    /// Recording state as it changes.
    pub fn recording_state(&self) -> watch::Receiver<RecordingState> {
        self.shared.recording.subscribe()
    }

    /// Session state as it changes. The runtime-stats sampler reads this.
    pub fn session_state(&self) -> watch::Receiver<SessionState> {
        self.shared.state.subscribe()
    }
}

impl<O: Output> Shared<O> {
    fn devices_now(&self) -> Vec<Device> {
        self.devices
            .get()
            .map(|devices| devices.borrow().clone())
            .unwrap_or_default()
    }

    fn handle(&self, frame: ClientFrame) -> Result<(), ErrorPayload> {
        if let ClientFrame::DevicesList { payload, .. } = &frame {
            let mut devices = self.devices_now();
            if let Some(kinds) = &payload.kinds {
                devices.retain(|device| kinds.contains(&device.kind));
            }
            self.publisher.publish(&ServerFrame::DevicesChanged {
                payload: DevicesChanged { devices },
            });
            return Ok(());
        }
        if let ClientFrame::WindowsList { .. } = frame {
            let Some(list) = self.windows.get().cloned() else {
                // No window capture here: the list is empty, and Studio still gets its event.
                self.publisher.publish(&ServerFrame::WindowsListed {
                    payload: WindowsListed { windows: Vec::new() },
                });
                return Ok(());
            };
            // Listing opens every window's process, so it leaves the socket's task. The ack goes
            // out first and `windows.listed` follows.
            let publisher = self.publisher.clone();
            tokio::task::spawn_blocking(move || {
                let windows = list();
                publisher.publish(&ServerFrame::WindowsListed {
                    payload: WindowsListed { windows },
                });
            });
            return Ok(());
        }
        if let ClientFrame::ScreenPick { id, payload } = &frame {
            return self.screen_pick(id.clone(), payload.target);
        }
        if let ClientFrame::OverlayVoiceStart { .. }
        | ClientFrame::OverlayVoiceStop { .. }
        | ClientFrame::OverlayVoiceGain { .. } = frame
        {
            return self.overlay_voice(frame);
        }
        if let Some(message) = belongs_to_the_executable(&frame) {
            return Err(ErrorPayload {
                code: ErrorCode::NotSupported,
                message: message.to_owned(),
                details: None,
            });
        }
        if let ClientFrame::MediaControl { payload, .. } = frame {
            return self.media_control(&payload.source_id, payload.action);
        }
        if let ClientFrame::MixerSet { payload, .. } = frame {
            return self.mixer_set(&payload);
        }
        let Some(command) = Command::from_frame(frame) else {
            return Err(ErrorPayload {
                code: ErrorCode::Internal,
                message: "hello reached the session".to_owned(),
                details: None,
            });
        };
        let name = command.name();
        let load = matches!(command, Command::Load(_));
        let mut core = lock(&self.core);
        let now = (self.clock)();
        match core.session.handle(command, &now) {
            Ok(effects) => {
                self.apply(&mut core, effects);
                if load {
                    // The document of a load is the whole truth: a move that was cut short by a
                    // lost connection does not stay in the mix.
                    self.live_mix
                        .send_if_modified(|live| std::mem::take(live) != LiveMix::default());
                }
                Ok(())
            }
            Err(error) => {
                tracing::info!(command = name, code = ?error.code, message = %error.message, "command rejected");
                Err(error)
            }
        }
    }

    /// `overlay.voice.*`. Studio decides when a sound plays, so the session only checks the
    /// command against the document and hands it to the mixer.
    fn overlay_voice(&self, frame: ClientFrame) -> Result<(), ErrorPayload> {
        let fail = |code, message: &str| {
            Err(ErrorPayload {
                code,
                message: message.to_owned(),
                details: None,
            })
        };
        let Some(voices) = self.overlay.get() else {
            return fail(ErrorCode::NotSupported, "this Bridge does not play overlay sounds yet");
        };
        if !matches!(
            *self.state.borrow(),
            SessionState::Ready | SessionState::Running | SessionState::Stopping
        ) {
            return fail(ErrorCode::InvalidState, "no document is loaded");
        }
        match frame {
            ClientFrame::OverlayVoiceStart { payload, .. } => {
                let numbers = [
                    Some(payload.volume_db),
                    Some(payload.playback_rate),
                    Some(payload.start_time_sec),
                ]
                .into_iter()
                .chain([payload.end_time_sec]);
                if !numbers.flatten().all(f64::is_finite) {
                    return fail(ErrorCode::InvalidPayload, "a number of the voice is not finite");
                }
                let project = self.project.borrow().clone();
                let asset = project
                    .as_ref()
                    .and_then(|loaded| loaded.project.asset(&AssetId::from(payload.asset_id.as_str())))
                    .filter(|asset| asset.kind == AssetKind::Audio);
                let Some(asset) = asset else {
                    return fail(
                        ErrorCode::InvalidPayload,
                        "the asset is not an audio asset of the loaded document",
                    );
                };
                voices.start(VoiceRequest {
                    instance_id: payload.instance_id,
                    sha256: asset.sha256().map(str::to_owned),
                    volume_db: payload.volume_db,
                    muted: payload.muted,
                    looping: payload.looping,
                    playback_rate: payload.playback_rate,
                    start_time_sec: payload.start_time_sec,
                    end_time_sec: payload.end_time_sec,
                });
            }
            ClientFrame::OverlayVoiceStop { payload, .. } => voices.stop(&payload.instance_id),
            ClientFrame::OverlayVoiceGain { payload, .. } => {
                voices.gain(&payload.instance_id, payload.volume_db, payload.muted);
            }
            _ => {}
        }
        Ok(())
    }

    /// `mixer.set`. The values go to the mixer beside the document, which does not change.
    fn mixer_set(&self, set: &MixerSet) -> Result<(), ErrorPayload> {
        let fail = |code, message: &str| {
            Err(ErrorPayload {
                code,
                message: message.to_owned(),
                details: None,
            })
        };
        if self.live_mix.receiver_count() == 0 {
            return fail(ErrorCode::NotSupported, "this Bridge does not mix the program");
        }
        // Under the core lock, so the document cannot change between the check and the send.
        let _core = lock(&self.core);
        if !matches!(
            *self.state.borrow(),
            SessionState::Ready | SessionState::Running | SessionState::Stopping
        ) {
            return fail(ErrorCode::InvalidState, "no document is loaded");
        }
        let Some(loaded) = self.project.borrow().clone() else {
            return fail(ErrorCode::InvalidState, "no document is loaded");
        };
        let mut live = self.live_mix.borrow().clone();
        if let Err(message) = live.set(&loaded.project.audio_mixer, set) {
            return fail(ErrorCode::InvalidPayload, message);
        }
        self.live_mix.send_replace(live);
        Ok(())
    }

    /// `screen.pick`. The `ack` goes out first and `screen.picked` follows when the operator has
    /// answered the dialog.
    fn screen_pick(&self, command_id: RequestId, target: ScreenPickTarget) -> Result<(), ErrorPayload> {
        let not_supported = |message: &str| ErrorPayload {
            code: ErrorCode::NotSupported,
            message: message.to_owned(),
            details: None,
        };
        let Some(picker) = self.screen_picker.get().cloned() else {
            return Err(not_supported("this Bridge cannot pick screens"));
        };
        let publisher = self.publisher.clone();
        let target = match target {
            ScreenPickTarget::Display => PickTarget::Display,
            ScreenPickTarget::Window => PickTarget::Window,
        };
        // A thread of its own, not the blocking pool: the dialog can stay open for minutes, and
        // the runtime waits for its pool when Bridge exits.
        std::thread::Builder::new()
            .name("screen-pick".to_owned())
            .spawn(move || {
                let payload = screen_picked(command_id, picker.pick(target));
                publisher.publish(&ServerFrame::ScreenPicked { payload });
            })
            .map(drop)
            .map_err(|error| {
                tracing::error!(%error, "cannot start the screen pick thread");
                not_supported("this Bridge cannot show the dialog now")
            })
    }

    /// `media.control`. The session finds the source in the document, and the port finds its film.
    fn media_control(&self, source_id: &SourceId, action: bridge_contract::MediaAction) -> Result<(), ErrorPayload> {
        let fail = |code, message: &str| {
            Err(ErrorPayload {
                code,
                message: message.to_owned(),
                details: None,
            })
        };
        let Some(films) = self.films.get() else {
            return fail(ErrorCode::NotSupported, "this Bridge cannot control films");
        };
        if !matches!(
            *self.state.borrow(),
            SessionState::Ready | SessionState::Running | SessionState::Stopping
        ) {
            return fail(ErrorCode::InvalidState, "no document is loaded");
        }
        let project = self.project.borrow().clone();
        let Some(loaded) = project.filter(|loaded| is_film_source(&loaded.project, source_id)) else {
            return fail(
                ErrorCode::InvalidPayload,
                "the source is not an animation that is a video file with a stored file",
            );
        };
        films.control(&loaded.project, source_id, action);
        Ok(())
    }

    /// Sends `media.state` when the films that do not play changed, or always with `force`. The
    /// caller holds the core lock, so the event cannot overtake a newer one.
    fn publish_films(&self, force: bool) {
        let Some(films) = self.films.get() else {
            return;
        };
        let state = self
            .project
            .borrow()
            .as_ref()
            .map(|loaded| films.state(&loaded.project))
            .unwrap_or_default();
        {
            let mut reported = lock(&self.reported_films);
            if !force && *reported == state {
                return;
            }
            reported.clone_from(&state);
        }
        self.publisher.publish(&ServerFrame::MediaState {
            payload: MediaStatePayload { films: state },
        });
    }

    fn on_output(&self, event: OutputEvent) {
        let mut core = lock(&self.core);
        let now = (self.clock)();
        tracing::debug!(?event, "output report");
        let effects = core.session.on_output(event, &now);
        self.apply(&mut core, effects);
    }

    fn on_recorder(&self, event: RecorderEvent) {
        let mut core = lock(&self.core);
        let now = (self.clock)();
        tracing::debug!(?event, "recorder report");
        let effects = core.session.on_recorder(event, &now);
        self.apply(&mut core, effects);
    }

    fn apply(&self, core: &mut Core<O>, effects: Vec<Effect>) {
        let mut program: Option<ProgramView> = None;
        let mut films_loaded = false;
        for effect in effects {
            match effect {
                Effect::Publish(frame) => {
                    log_state(&frame);
                    if let ServerFrame::SessionState { payload } = &frame {
                        self.state.send_if_modified(|state| {
                            let changed = *state != payload.state;
                            *state = payload.state;
                            changed
                        });
                    }
                    if let ServerFrame::RecordingState { payload } = &frame {
                        self.recording.send_if_modified(|state| {
                            let changed = *state != payload.state;
                            *state = payload.state;
                            changed
                        });
                    }
                    self.publisher.publish(&frame);
                }
                Effect::ProjectLoaded(loaded) => {
                    tracing::info!(
                        revision = loaded.revision,
                        project = %loaded.project.id,
                        scenes = loaded.project.scenes.len(),
                        sources = loaded.project.sources.len(),
                        issues = loaded.issues.len(),
                        "project loaded"
                    );
                    for issue in &loaded.issues {
                        tracing::warn!(%issue, "project issue");
                    }
                    program.get_or_insert_with(|| self.program.borrow().clone()).project = Some(Arc::clone(&loaded));
                    self.project.send_replace(Some(Arc::clone(&loaded)));
                    if let Some(films) = self.films.get() {
                        films.retain(&loaded.project);
                        // After the other events of this command, so `session.state` comes first.
                        films_loaded = true;
                    }
                }
                Effect::ProgramChanged { scene_id, reason } => {
                    let scene = scene_id.as_ref().map_or("none", AsRef::as_ref);
                    if reason == ProgramChange::SceneRemoved {
                        tracing::warn!(scene, "program scene removed from the project, showing the first scene");
                    } else {
                        tracing::info!(scene, ?reason, "program scene");
                    }
                    program.get_or_insert_with(|| self.program.borrow().clone()).scene_id = scene_id;
                }
                Effect::Output(command) => core.output.command(command),
                Effect::Recorder(command) => {
                    if let Some(recorder) = self.recorder.get() {
                        recorder.command(command);
                    }
                }
            }
        }
        if let Some(program) = program {
            let loaded = program.project.clone();
            self.program.send_replace(program);
            if let Some(loaded) = loaded {
                self.live_mix.send_if_modified(|live| {
                    let before = live.clone();
                    live.follow(&loaded.project.audio_mixer);
                    *live != before
                });
            }
        }
        if films_loaded {
            self.publish_films(true);
        }
    }
}

/// The `screen.picked` that tells how the pick of command `command_id` ended.
fn screen_picked(command_id: RequestId, result: Result<PickedScreen, PickError>) -> ScreenPickedPayload {
    let mut payload = ScreenPickedPayload {
        command_id,
        outcome: ScreenPickOutcome::Picked,
        display_id: None,
        capture_target: None,
        width: None,
        height: None,
        code: None,
        message: None,
    };
    match result {
        Ok(picked) => {
            payload.capture_target = Some(match picked.target {
                PickTarget::Display => ScreenPickTarget::Display,
                PickTarget::Window => ScreenPickTarget::Window,
            });
            payload.display_id = Some(picked.id);
            payload.width = picked.width;
            payload.height = picked.height;
        }
        Err(PickError::Cancelled) => payload.outcome = ScreenPickOutcome::Cancelled,
        Err(PickError::Busy) => payload.outcome = ScreenPickOutcome::Busy,
        Err(PickError::Failed(error)) => {
            payload.outcome = ScreenPickOutcome::Failed;
            payload.code = Some(error.code.to_owned());
            payload.message = Some(error.message);
        }
    }
    payload
}

/// Why the session cannot answer a command Bridge's executable answers before it gets here: this
/// Bridge runs without the part the command is for.
const fn belongs_to_the_executable(frame: &ClientFrame) -> Option<&'static str> {
    Some(match frame {
        ClientFrame::BenchmarkStart { .. } | ClientFrame::BenchmarkCancel { .. } => "this Bridge has no benchmark",
        ClientFrame::DirectorSetMode { .. }
        | ClientFrame::DirectorPause { .. }
        | ClientFrame::DirectorPluginsRescan { .. }
        | ClientFrame::DirectorPluginsRestart { .. }
        | ClientFrame::DirectorPluginsOpenFolder { .. }
        | ClientFrame::DirectorCancelNext { .. } => "this Bridge has no director",
        ClientFrame::DirectorModulesInstall { .. } | ClientFrame::DirectorModulesChoose { .. } => {
            "this Bridge does not download packages"
        }
        ClientFrame::HotkeysSet { .. } => "this Bridge has no global hotkeys",
        ClientFrame::PreviewSetScene { .. } => "this Bridge has no scene preview",
        ClientFrame::RecordingOpenFolder { .. } => "this Bridge cannot open the recording folder",
        _ => return None,
    })
}

/// Whether `source_id` is an animation that is a video file with a stored file: what a film is.
fn is_film_source(project: &Project, source_id: &SourceId) -> bool {
    let Some(source) = project.source(source_id) else {
        return false;
    };
    let SourceKind::Animation(animation) = &source.kind else {
        return false;
    };
    animation.media_kind == MediaKind::Video
        && animation
            .asset_id
            .as_ref()
            .and_then(|id| project.asset(id))
            .is_some_and(|asset| matches!(asset.location, AssetLocation::StorageKey(_)) && asset.sha256().is_some())
}

fn log_state(frame: &ServerFrame) {
    match frame {
        ServerFrame::SessionState { payload } => {
            tracing::info!(state = ?payload.state, revision = ?payload.revision, "session state");
        }
        ServerFrame::RtmpState { payload } => {
            tracing::info!(state = ?payload.state, error = ?payload.error.as_ref().map(|e| &e.message), "rtmp state");
        }
        ServerFrame::RecordingState { payload } => {
            tracing::info!(
                state = ?payload.state,
                file = ?payload.file,
                error = ?payload.error.as_ref().map(|e| &e.message),
                "recording state"
            );
        }
        _ => {}
    }
}

impl<O: Output> Application for SessionApp<O> {
    fn snapshot(&self) -> impl Future<Output = Snapshot> + Send {
        let core = lock(&self.shared.core);
        // The new socket is already subscribed, so this reaches it after the snapshot. It goes out
        // under the core lock, so no later change of the state can overtake it.
        if self.shared.recorder.get().is_some() {
            self.shared.publisher.publish(&ServerFrame::RecordingState {
                payload: core.session.recording_payload(),
            });
        }
        if self.shared.films.get().is_some() {
            self.shared.publish_films(true);
        }
        std::future::ready(Snapshot {
            session: core.session.session_payload(),
            rtmp: core.session.rtmp_payload(),
            devices: DevicesChanged {
                devices: self.shared.devices_now(),
            },
        })
    }

    fn handle(&self, command: ClientFrame) -> impl Future<Output = Result<(), ErrorPayload>> + Send {
        std::future::ready(self.shared.handle(command))
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}
