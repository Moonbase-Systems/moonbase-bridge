//! The session and RTMP machines from `docs/contract.md`, without I/O.
//!
//! [`Session`] takes a command or an output report and the current time. It changes its state
//! and returns [`Effect`]s. It never sends, waits, or starts anything. The driver does that.

use std::sync::Arc;

use bridge_contract::{
    ClientFrame, ErrorCode, ErrorPayload, ProjectUpdate, RtmpState, RtmpStatePayload, SceneId, ServerFrame,
    SessionLoad, SessionState, SessionStatePayload,
};
use bridge_project::{Parsed, Project, ProjectIssue};
use serde_json::{Map, Value};

/// A command that changes the session or the publication.
///
/// `hello` belongs to the transport and `devices.list` to the device layer, so neither is here.
#[derive(Debug, Clone, PartialEq)]
pub enum Command {
    /// `session.load`.
    Load(SessionLoad),
    /// `project.update`.
    Update(ProjectUpdate),
    /// `program.setScene`.
    SetScene(SceneId),
    /// `stream.start`.
    Start,
    /// `stream.stop`.
    Stop,
    /// `stream.pause`.
    Pause,
    /// `stream.resume`.
    Resume,
}

impl Command {
    /// The session command inside a frame. `None` for `hello` and `devices.list`.
    pub fn from_frame(frame: ClientFrame) -> Option<Self> {
        Some(match frame {
            ClientFrame::SessionLoad { payload, .. } => Self::Load(payload),
            ClientFrame::ProjectUpdate { payload, .. } => Self::Update(payload),
            ClientFrame::ProgramSetScene { payload, .. } => Self::SetScene(payload.scene_id),
            ClientFrame::StreamStart { .. } => Self::Start,
            ClientFrame::StreamStop { .. } => Self::Stop,
            ClientFrame::StreamPause { .. } => Self::Pause,
            ClientFrame::StreamResume { .. } => Self::Resume,
            ClientFrame::Hello { .. } | ClientFrame::DevicesList { .. } => return None,
        })
    }

    /// Wire name, for messages.
    pub const fn name(&self) -> &'static str {
        match self {
            Self::Load(_) => "session.load",
            Self::Update(_) => "project.update",
            Self::SetScene(_) => "program.setScene",
            Self::Start => "stream.start",
            Self::Stop => "stream.stop",
            Self::Pause => "stream.pause",
            Self::Resume => "stream.resume",
        }
    }
}

/// What the output reports back. Stage 6 sends these from `ffmpeg`.
#[derive(Debug, Clone, PartialEq)]
pub enum OutputEvent {
    /// The publication is up.
    Live,
    /// Connecting failed, or a live publication was lost.
    Failed(ErrorPayload),
    /// `stop` finished.
    Stopped,
    /// `stop` failed.
    StopFailed(ErrorPayload),
}

/// What the output publishes, taken from the loaded document.
#[derive(Debug, Clone, PartialEq)]
pub struct StreamSettings {
    /// Frame width in pixels.
    pub width: f64,
    /// Frame height in pixels.
    pub height: f64,
    /// Frames per second.
    pub frame_rate: f64,
}

/// An instruction for the output.
#[derive(Debug, Clone, PartialEq)]
pub enum OutputCommand {
    /// Start the program and connect.
    Start(StreamSettings),
    /// Stop the program. Report [`OutputEvent::Stopped`] or [`OutputEvent::StopFailed`].
    Stop,
    /// Disconnect RTMP. The program keeps running.
    Pause,
    /// Connect again. Report [`OutputEvent::Live`] or [`OutputEvent::Failed`].
    Resume,
}

/// Why Program changed scene.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProgramChange {
    /// A project was loaded and Program took its first scene (or none).
    Loaded,
    /// `program.setScene`.
    Requested,
    /// The document lost the Program scene. Program took the first scene, or none is left.
    SceneRemoved,
}

/// A loaded document with the revision Studio gave it.
#[derive(Debug, Clone, PartialEq)]
pub struct LoadedProject {
    /// Revision from `session.load` or `project.update`.
    pub revision: u64,
    /// The parsed document.
    pub project: Project,
    /// Dangling references found while parsing.
    pub issues: Vec<ProjectIssue>,
}

/// Something the driver has to do.
#[derive(Debug, Clone, PartialEq)]
pub enum Effect {
    /// Send this event to every socket.
    Publish(ServerFrame),
    /// A new document replaced the loaded one.
    ProjectLoaded(Arc<LoadedProject>),
    /// Program shows another scene, or nothing when the project has no scenes.
    ProgramChanged {
        /// The new Program scene. `None` when the project has no scenes.
        scene_id: Option<SceneId>,
        /// Why.
        reason: ProgramChange,
    },
    /// Drive the output.
    Output(OutputCommand),
}

/// Session state, RTMP state, the loaded project, and the Program scene.
#[derive(Debug, Clone)]
pub struct Session {
    state: SessionState,
    error: Option<ErrorPayload>,
    rtmp: RtmpStatePayload,
    loaded: Option<Arc<LoadedProject>>,
    program: Option<SceneId>,
    output_available: bool,
}

impl Session {
    /// A connected session with nothing loaded and RTMP idle since `now`.
    ///
    /// Without an output, `stream.start` is `not_supported`.
    pub fn new(now: &str, output_available: bool) -> Self {
        Self {
            state: SessionState::Connected,
            error: None,
            rtmp: RtmpStatePayload {
                state: RtmpState::Idle,
                since: now.to_owned(),
                error: None,
            },
            loaded: None,
            program: None,
            output_available,
        }
    }

    /// Session state now.
    pub const fn state(&self) -> SessionState {
        self.state
    }

    /// RTMP state now.
    pub const fn rtmp_state(&self) -> RtmpState {
        self.rtmp.state
    }

    /// The loaded document, if any.
    pub fn loaded(&self) -> Option<&Arc<LoadedProject>> {
        self.loaded.as_ref()
    }

    /// The Program scene, present whenever the loaded project has a scene.
    pub fn program_scene(&self) -> Option<&SceneId> {
        self.program.as_ref()
    }

    /// `session.state` payload for the snapshot and events.
    pub fn session_payload(&self) -> SessionStatePayload {
        SessionStatePayload {
            state: self.state,
            revision: self.loaded.as_ref().map(|loaded| loaded.revision),
            program_scene_id: self.program.clone(),
            error: self.error.clone(),
        }
    }

    /// `rtmp.state` payload for the snapshot and events.
    pub fn rtmp_payload(&self) -> RtmpStatePayload {
        self.rtmp.clone()
    }

    /// Runs one command. `Ok` becomes `ack`, `Err` becomes `error`. An error changes nothing.
    pub fn handle(&mut self, command: Command, now: &str) -> Result<Vec<Effect>, ErrorPayload> {
        match command {
            Command::Load(load) => self.load(&load),
            Command::Update(update) => self.update(&update),
            Command::SetScene(scene_id) => self.set_scene(scene_id),
            Command::Start => self.start(now),
            Command::Stop => self.stop(now),
            Command::Pause => self.pause(now),
            Command::Resume => self.resume(now),
        }
    }

    /// Applies a report from the output. A report that no longer fits the state is ignored.
    pub fn on_output(&mut self, event: OutputEvent, now: &str) -> Vec<Effect> {
        match (event, self.state, self.rtmp.state) {
            (OutputEvent::Live, SessionState::Running, RtmpState::Connecting) => {
                vec![self.set_rtmp(RtmpState::Live, None, now)]
            }
            (OutputEvent::Failed(error), SessionState::Running, RtmpState::Connecting | RtmpState::Live) => {
                vec![self.set_rtmp(RtmpState::Error, Some(error), now)]
            }
            (OutputEvent::Stopped, SessionState::Stopping, _) => vec![self.set_session(SessionState::Ready, None)],
            (OutputEvent::StopFailed(error), SessionState::Stopping, _) => {
                vec![self.set_session(SessionState::Error, Some(error))]
            }
            _ => Vec::new(),
        }
    }

    fn load(&mut self, load: &SessionLoad) -> Result<Vec<Effect>, ErrorPayload> {
        if !matches!(
            self.state,
            SessionState::Connected | SessionState::Ready | SessionState::Error
        ) {
            return Err(self.invalid_state("session.load"));
        }
        let parsed = bridge_project::parse(&load.project)?;
        let mut effects = self.install(load.revision, parsed, ProgramChange::Loaded);
        effects.push(self.set_session(SessionState::Ready, None));
        Ok(effects)
    }

    fn update(&mut self, update: &ProjectUpdate) -> Result<Vec<Effect>, ErrorPayload> {
        let (Some(loaded), SessionState::Ready | SessionState::Running | SessionState::Stopping) =
            (&self.loaded, self.state)
        else {
            return Err(self.invalid_state("project.update"));
        };
        if update.base_revision != loaded.revision {
            return Err(ErrorPayload {
                code: ErrorCode::RevisionConflict,
                message: format!(
                    "baseRevision {} does not match the loaded revision {}",
                    update.base_revision, loaded.revision
                ),
                details: Some(details([
                    ("baseRevision", update.base_revision.into()),
                    ("revision", loaded.revision.into()),
                ])),
            });
        }
        if update.revision <= update.base_revision {
            return Err(ErrorPayload {
                code: ErrorCode::InvalidPayload,
                message: format!(
                    "revision {} must be greater than baseRevision {}",
                    update.revision, update.base_revision
                ),
                details: None,
            });
        }
        let parsed = bridge_project::parse(&update.project)?;
        let mut effects = self.install(update.revision, parsed, ProgramChange::SceneRemoved);
        effects.push(self.publish_session());
        Ok(effects)
    }

    /// Replaces the loaded document. Program keeps its scene when the document still has it.
    fn install(&mut self, revision: u64, parsed: Parsed, lost: ProgramChange) -> Vec<Effect> {
        let loaded = Arc::new(LoadedProject {
            revision,
            project: parsed.project,
            issues: parsed.issues,
        });
        let mut effects = vec![Effect::ProjectLoaded(Arc::clone(&loaded))];
        let kept = self
            .program
            .as_ref()
            .is_some_and(|scene| loaded.project.scene(scene).is_some());
        if !kept {
            let first = loaded.project.first_scene().map(|scene| scene.id.clone());
            let reason = if self.program.is_some() {
                lost
            } else {
                ProgramChange::Loaded
            };
            if first != self.program {
                self.program.clone_from(&first);
                effects.push(Effect::ProgramChanged {
                    scene_id: first,
                    reason,
                });
            }
        }
        self.loaded = Some(loaded);
        effects
    }

    fn set_scene(&mut self, scene_id: SceneId) -> Result<Vec<Effect>, ErrorPayload> {
        let (Some(loaded), SessionState::Ready | SessionState::Running) = (&self.loaded, self.state) else {
            return Err(self.invalid_state("program.setScene"));
        };
        if loaded.project.scene(&scene_id).is_none() {
            return Err(ErrorPayload {
                code: ErrorCode::InvalidPayload,
                message: format!("scene {scene_id} is not in the loaded project"),
                details: Some(details([("sceneId", scene_id.0.into())])),
            });
        }
        if self.program.as_ref() == Some(&scene_id) {
            return Ok(Vec::new());
        }
        self.program = Some(scene_id.clone());
        Ok(vec![
            Effect::ProgramChanged {
                scene_id: Some(scene_id),
                reason: ProgramChange::Requested,
            },
            self.publish_session(),
        ])
    }

    fn start(&mut self, now: &str) -> Result<Vec<Effect>, ErrorPayload> {
        if !self.output_available {
            return Err(ErrorPayload {
                code: ErrorCode::NotSupported,
                message: "stream.start needs an output; this Bridge has none yet".to_owned(),
                details: None,
            });
        }
        let (Some(loaded), SessionState::Ready, RtmpState::Idle) = (&self.loaded, self.state, self.rtmp.state) else {
            return Err(self.invalid_state("stream.start"));
        };
        let profile = &loaded.project.settings.output_profile;
        let settings = StreamSettings {
            width: profile.width,
            height: profile.height,
            frame_rate: profile.frame_rate,
        };
        Ok(vec![
            self.set_session(SessionState::Running, None),
            self.set_rtmp(RtmpState::Connecting, None, now),
            Effect::Output(OutputCommand::Start(settings)),
        ])
    }

    fn stop(&mut self, now: &str) -> Result<Vec<Effect>, ErrorPayload> {
        if self.state != SessionState::Running {
            return Err(self.invalid_state("stream.stop"));
        }
        let mut effects = vec![self.set_session(SessionState::Stopping, None)];
        if self.rtmp.state != RtmpState::Idle {
            effects.push(self.set_rtmp(RtmpState::Idle, None, now));
        }
        effects.push(Effect::Output(OutputCommand::Stop));
        Ok(effects)
    }

    fn pause(&mut self, now: &str) -> Result<Vec<Effect>, ErrorPayload> {
        if (self.state, self.rtmp.state) != (SessionState::Running, RtmpState::Live) {
            return Err(self.invalid_state("stream.pause"));
        }
        Ok(vec![
            self.set_rtmp(RtmpState::Paused, None, now),
            Effect::Output(OutputCommand::Pause),
        ])
    }

    fn resume(&mut self, now: &str) -> Result<Vec<Effect>, ErrorPayload> {
        if self.state != SessionState::Running || !matches!(self.rtmp.state, RtmpState::Paused | RtmpState::Error) {
            return Err(self.invalid_state("stream.resume"));
        }
        Ok(vec![
            self.set_rtmp(RtmpState::Connecting, None, now),
            Effect::Output(OutputCommand::Resume),
        ])
    }

    fn set_session(&mut self, state: SessionState, error: Option<ErrorPayload>) -> Effect {
        self.state = state;
        self.error = error;
        self.publish_session()
    }

    fn publish_session(&self) -> Effect {
        Effect::Publish(ServerFrame::SessionState {
            payload: self.session_payload(),
        })
    }

    fn set_rtmp(&mut self, state: RtmpState, error: Option<ErrorPayload>, now: &str) -> Effect {
        self.rtmp = RtmpStatePayload {
            state,
            since: now.to_owned(),
            error,
        };
        Effect::Publish(ServerFrame::RtmpState {
            payload: self.rtmp.clone(),
        })
    }

    fn invalid_state(&self, command: &str) -> ErrorPayload {
        ErrorPayload {
            code: ErrorCode::InvalidState,
            message: format!(
                "{command} is not valid in session {} with RTMP {}",
                name(&self.state),
                name(&self.rtmp.state)
            ),
            details: Some(details([
                ("session", serde_json::to_value(self.state).unwrap_or(Value::Null)),
                ("rtmp", serde_json::to_value(self.rtmp.state).unwrap_or(Value::Null)),
            ])),
        }
    }
}

fn name<T: serde::Serialize>(value: &T) -> String {
    match serde_json::to_value(value) {
        Ok(Value::String(text)) => text,
        _ => "?".to_owned(),
    }
}

fn details<const N: usize>(entries: [(&str, Value); N]) -> Map<String, Value> {
    entries
        .into_iter()
        .map(|(key, value)| (key.to_owned(), value))
        .collect()
}
