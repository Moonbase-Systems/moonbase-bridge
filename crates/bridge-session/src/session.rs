//! The session and RTMP machines from `docs/contract.md`, without I/O.
//!
//! [`Session`] takes a command or an output report and the current time. It changes its state
//! and returns [`Effect`]s. It never sends, waits, or starts anything. The driver does that.

use std::fmt;
use std::sync::Arc;

use bridge_contract::{
    ClientFrame, ErrorCode, ErrorPayload, ProjectUpdate, RecordingState, RecordingStatePayload, RtmpState,
    RtmpStatePayload, SceneId, ServerFrame, SessionLoad, SessionState, SessionStatePayload,
};
use bridge_project::{Parsed, Project, ProjectIssue};
use serde_json::{Map, Value};

use crate::recording::{RecorderCommand, RecorderEvent, RecordingSettings};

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
    /// `recording.start`.
    RecordStart,
    /// `recording.stop`.
    RecordStop,
}

impl Command {
    /// The session command inside a frame. `None` for `hello`, `devices.list`, `windows.list`, `recording.openFolder`, `overlay.voice.*`, `benchmark.*`, `media.control`, `director.setMode`, `director.pause`, `director.modules.install`, `director.modules.choose`, `hotkeys.set`, `preview.setScene`, `mixer.set` and `screen.pick`.
    pub fn from_frame(frame: ClientFrame) -> Option<Self> {
        Some(match frame {
            ClientFrame::SessionLoad { payload, .. } => Self::Load(payload),
            ClientFrame::ProjectUpdate { payload, .. } => Self::Update(payload),
            ClientFrame::ProgramSetScene { payload, .. } => Self::SetScene(payload.scene_id),
            ClientFrame::StreamStart { .. } => Self::Start,
            ClientFrame::StreamStop { .. } => Self::Stop,
            ClientFrame::StreamPause { .. } => Self::Pause,
            ClientFrame::StreamResume { .. } => Self::Resume,
            ClientFrame::RecordingStart { .. } => Self::RecordStart,
            ClientFrame::RecordingStop { .. } => Self::RecordStop,
            ClientFrame::Hello { .. }
            | ClientFrame::DevicesList { .. }
            | ClientFrame::WindowsList { .. }
            | ClientFrame::RecordingOpenFolder { .. }
            | ClientFrame::OverlayVoiceStart { .. }
            | ClientFrame::OverlayVoiceStop { .. }
            | ClientFrame::OverlayVoiceGain { .. }
            | ClientFrame::BenchmarkStart { .. }
            | ClientFrame::BenchmarkCancel { .. }
            | ClientFrame::MediaControl { .. }
            | ClientFrame::DirectorSetMode { .. }
            | ClientFrame::DirectorPause { .. }
            | ClientFrame::DirectorPluginsRescan { .. }
            | ClientFrame::DirectorPluginsRestart { .. }
            | ClientFrame::DirectorPluginsOpenFolder { .. }
            | ClientFrame::DirectorCancelNext { .. }
            | ClientFrame::DirectorModulesInstall { .. }
            | ClientFrame::DirectorModulesChoose { .. }
            | ClientFrame::HotkeysSet { .. }
            | ClientFrame::PreviewSetScene { .. }
            | ClientFrame::MixerSet { .. }
            | ClientFrame::ScreenPick { .. } => {
                return None;
            }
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
            Self::RecordStart => "recording.start",
            Self::RecordStop => "recording.stop",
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

/// What the output publishes, taken from the loaded document when `stream.start` runs.
///
/// `Debug` hides the stream key.
#[derive(Clone, PartialEq)]
pub struct StreamSettings {
    /// Frame width in pixels.
    pub width: u32,
    /// Frame height in pixels.
    pub height: u32,
    /// Frames per second. May be fractional, for example 29.97.
    pub frame_rate: f64,
    /// Server address without the key, `rtmp://` or `rtmps://`.
    pub url: String,
    /// Stream key. May be empty. Never logged.
    pub stream_key: String,
    /// `auto` or an encoder id.
    pub encoder: String,
    /// Video bitrate in kbit/s.
    pub video_bitrate_kbps: u32,
    /// Seconds between keyframes.
    pub keyframe_interval_sec: f64,
    /// AAC bitrate in kbit/s.
    pub audio_bitrate_kbps: u32,
    /// Program mix sample rate.
    pub sample_rate: u32,
    /// Program mix channel count.
    pub channels: u32,
}

impl fmt::Debug for StreamSettings {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("StreamSettings")
            .field("width", &self.width)
            .field("height", &self.height)
            .field("frame_rate", &self.frame_rate)
            .field("url", &self.url)
            .field("stream_key", &if self.stream_key.is_empty() { "" } else { "****" })
            .field("encoder", &self.encoder)
            .field("video_bitrate_kbps", &self.video_bitrate_kbps)
            .field("keyframe_interval_sec", &self.keyframe_interval_sec)
            .field("audio_bitrate_kbps", &self.audio_bitrate_kbps)
            .field("sample_rate", &self.sample_rate)
            .field("channels", &self.channels)
            .finish()
    }
}

impl StreamSettings {
    /// Reads the stream settings of a project, or says which one is missing.
    ///
    /// The error is `stream_not_configured` with `details.field`.
    pub fn from_project(project: &Project) -> Result<Self, ErrorPayload> {
        let settings = &project.settings;
        let output = &settings.output;
        let Some(destination) = &output.destination else {
            return Err(not_configured("settings.output.destination", "no RTMP destination"));
        };
        let url = destination.url.trim().trim_end_matches('/');
        if url.is_empty() {
            return Err(not_configured(
                "settings.output.destination.url",
                "the RTMP address is empty",
            ));
        }
        let scheme_ok = ["rtmp://", "rtmps://"]
            .iter()
            .any(|scheme| url.len() > scheme.len() && url[..scheme.len()].eq_ignore_ascii_case(scheme));
        if !scheme_ok {
            return Err(not_configured(
                "settings.output.destination.url",
                "the address must start with rtmp:// or rtmps://",
            ));
        }
        let profile = &settings.output_profile;
        let width = positive_int(profile.width, "settings.outputProfile.width")?;
        let height = positive_int(profile.height, "settings.outputProfile.height")?;
        if !(profile.frame_rate.is_finite() && profile.frame_rate > 0.0) {
            return Err(not_configured(
                "settings.outputProfile.frameRate",
                "the frame rate must be positive",
            ));
        }
        let video_bitrate_kbps = positive_int(output.video.bitrate_kbps, "settings.output.video.bitrateKbps")?;
        let audio_bitrate_kbps = positive_int(output.audio.bitrate_kbps, "settings.output.audio.bitrateKbps")?;
        let keyframe_interval_sec = output.video.keyframe_interval_sec;
        if !(keyframe_interval_sec.is_finite() && keyframe_interval_sec > 0.0) {
            return Err(not_configured(
                "settings.output.video.keyframeIntervalSec",
                "the keyframe interval must be positive",
            ));
        }
        let sample_rate = positive_int(settings.audio.sample_rate, "settings.audio.sampleRate")?;
        let encoder = output.video.encoder.trim();
        Ok(Self {
            width,
            height,
            frame_rate: profile.frame_rate,
            url: url.to_owned(),
            stream_key: destination.stream_key.trim().to_owned(),
            encoder: if encoder.is_empty() {
                bridge_project::AUTO_ENCODER
            } else {
                encoder
            }
            .to_owned(),
            video_bitrate_kbps,
            keyframe_interval_sec,
            audio_bitrate_kbps,
            sample_rate,
            channels: settings.audio.channels.max(1),
        })
    }
}

fn not_configured(field: &str, message: &str) -> ErrorPayload {
    let mut details = Map::new();
    details.insert("field".to_owned(), Value::from(field));
    ErrorPayload {
        code: ErrorCode::StreamNotConfigured,
        message: format!("stream.start: {message} ({field})"),
        details: Some(details),
    }
}

#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "range checked above"
)]
fn positive_int(value: f64, field: &str) -> Result<u32, ErrorPayload> {
    if value.is_finite() && value >= 1.0 && value <= f64::from(u32::MAX) {
        Ok(value.round() as u32)
    } else {
        Err(not_configured(field, "the value must be a positive number"))
    }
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
#[expect(clippy::large_enum_variant, reason = "Publish carries the event as it is sent")]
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
    /// Drive the recorder.
    Recorder(RecorderCommand),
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
    unavailable_reason: Option<&'static str>,
    recording: RecordingStatePayload,
    recorder_available: bool,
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
            unavailable_reason: None,
            recording: RecordingStatePayload {
                state: RecordingState::Idle,
                since: now.to_owned(),
                folder: None,
                file: None,
                low_disk: false,
                error: None,
            },
            recorder_available: false,
        }
    }

    /// Tells the session a recorder exists. Without one `recording.start` is `not_supported`.
    pub fn set_recorder_available(&mut self, available: bool) {
        self.recorder_available = available;
    }

    /// Names why there is no output, as `details.reason` of `not_supported`.
    #[must_use]
    pub fn unavailable_because(mut self, reason: &'static str) -> Self {
        self.unavailable_reason = Some(reason);
        self
    }

    /// Session state now.
    pub const fn state(&self) -> SessionState {
        self.state
    }

    /// RTMP state now.
    pub const fn rtmp_state(&self) -> RtmpState {
        self.rtmp.state
    }

    /// Recording state now.
    pub const fn recording_state(&self) -> RecordingState {
        self.recording.state
    }

    /// `recording.state` payload for events and the repeat after the snapshot.
    pub fn recording_payload(&self) -> RecordingStatePayload {
        self.recording.clone()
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
            project_id: self.loaded.as_ref().map(|loaded| loaded.project.id.to_string()),
            project_name: self.loaded.as_ref().map(|loaded| loaded.project.name.clone()),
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
            Command::Load(load) => self.load(&load, now),
            Command::Update(update) => self.update(&update, now),
            Command::SetScene(scene_id) => self.set_scene(scene_id),
            Command::Start => self.start(now),
            Command::Stop => self.stop(now),
            Command::Pause => self.pause(now),
            Command::Resume => self.resume(now),
            Command::RecordStart => self.record_start(now),
            Command::RecordStop => self.record_stop(now),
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

    /// Applies a report from the recorder. A report that no longer fits the state is ignored.
    pub fn on_recorder(&mut self, event: RecorderEvent, now: &str) -> Vec<Effect> {
        use RecordingState::{Error, Idle, Recording, Starting, Stopping};
        match (event, self.recording.state) {
            (RecorderEvent::Opening { folder, file }, Starting | Stopping) => {
                self.recording.folder = Some(folder);
                self.recording.file = Some(file);
                vec![self.publish_recording()]
            }
            (RecorderEvent::Started, Starting) => vec![self.set_recording(Recording, now)],
            (RecorderEvent::LowDisk(low), Starting | Recording) if low != self.recording.low_disk => {
                self.recording.low_disk = low;
                vec![self.publish_recording()]
            }
            (RecorderEvent::Stopped, Stopping) => self.end_recording(Idle, None, now),
            (RecorderEvent::Failed(error), Starting | Recording | Stopping) => {
                self.end_recording(Error, Some(error), now)
            }
            _ => Vec::new(),
        }
    }

    fn recording_active(&self) -> bool {
        matches!(
            self.recording.state,
            RecordingState::Starting | RecordingState::Recording | RecordingState::Stopping
        )
    }

    fn set_recording(&mut self, state: RecordingState, now: &str) -> Effect {
        self.recording.state = state;
        now.clone_into(&mut self.recording.since);
        self.publish_recording()
    }

    fn publish_recording(&self) -> Effect {
        Effect::Publish(ServerFrame::RecordingState {
            payload: self.recording.clone(),
        })
    }

    /// A recording ends, in `idle` or `error`. The session state goes out again, unchanged: a tab
    /// that waited for the end of a recording on air retries on a session event.
    fn end_recording(&mut self, state: RecordingState, error: Option<ErrorPayload>, now: &str) -> Vec<Effect> {
        self.recording.low_disk = false;
        self.recording.error = error;
        vec![self.set_recording(state, now), self.publish_session()]
    }

    fn record_start(&mut self, now: &str) -> Result<Vec<Effect>, ErrorPayload> {
        self.recorder_needed("recording.start")?;
        let (Some(loaded), SessionState::Ready | SessionState::Running | SessionState::Stopping) =
            (&self.loaded, self.state)
        else {
            return Err(self.invalid_recording_state("recording.start"));
        };
        if !matches!(self.recording.state, RecordingState::Idle | RecordingState::Error) {
            return Err(self.invalid_recording_state("recording.start"));
        }
        let settings = RecordingSettings::from_project(&loaded.project)?;
        self.recording.folder = None;
        self.recording.file = None;
        self.recording.low_disk = false;
        self.recording.error = None;
        Ok(vec![
            self.set_recording(RecordingState::Starting, now),
            Effect::Recorder(RecorderCommand::Start(settings)),
        ])
    }

    fn record_stop(&mut self, now: &str) -> Result<Vec<Effect>, ErrorPayload> {
        self.recorder_needed("recording.stop")?;
        if !matches!(
            self.recording.state,
            RecordingState::Starting | RecordingState::Recording
        ) {
            return Err(self.invalid_recording_state("recording.stop"));
        }
        Ok(vec![
            self.set_recording(RecordingState::Stopping, now),
            Effect::Recorder(RecorderCommand::Stop),
        ])
    }

    fn recorder_needed(&self, command: &str) -> Result<(), ErrorPayload> {
        if self.recorder_available {
            return Ok(());
        }
        Err(ErrorPayload {
            code: ErrorCode::NotSupported,
            message: format!("{command} needs a recorder; this Bridge has none"),
            details: None,
        })
    }

    /// A recording needs the project it started with: another one would change the picture and
    /// the name under it.
    fn refuse_foreign_project(&self, parsed: &Parsed, command: &str) -> Result<(), ErrorPayload> {
        let same = self
            .loaded
            .as_ref()
            .is_none_or(|loaded| loaded.project.id == parsed.project.id);
        if self.recording_active() && !same {
            return Err(self.invalid_recording_state(command));
        }
        Ok(())
    }

    /// After a new document is installed: a recording in `starting` or `recording` goes on in a
    /// new file when the picture has another size or rate. When the new profile cannot be recorded
    /// the recording is stopped instead.
    fn restart_recording(&mut self, before: Option<&RecordingSettings>, now: &str) -> Vec<Effect> {
        let (Some(before), Some(loaded)) = (before, &self.loaded) else {
            return Vec::new();
        };
        if !matches!(
            self.recording.state,
            RecordingState::Starting | RecordingState::Recording
        ) {
            return Vec::new();
        }
        match RecordingSettings::from_project(&loaded.project) {
            Ok(after) if after.same_picture(before) => Vec::new(),
            Ok(after) => {
                self.recording.file = None;
                self.recording.low_disk = false;
                vec![
                    self.set_recording(RecordingState::Starting, now),
                    Effect::Recorder(RecorderCommand::Restart(after)),
                ]
            }
            Err(_) => vec![
                self.set_recording(RecordingState::Stopping, now),
                Effect::Recorder(RecorderCommand::Stop),
            ],
        }
    }

    fn load(&mut self, load: &SessionLoad, now: &str) -> Result<Vec<Effect>, ErrorPayload> {
        if !matches!(
            self.state,
            SessionState::Connected | SessionState::Ready | SessionState::Error
        ) {
            return Err(self.invalid_state("session.load"));
        }
        let parsed = bridge_project::parse(&load.project)?;
        self.refuse_foreign_project(&parsed, "session.load")?;
        let mut effects = self.install(load.revision, parsed, ProgramChange::Loaded, now);
        effects.push(self.set_session(SessionState::Ready, None));
        Ok(effects)
    }

    fn update(&mut self, update: &ProjectUpdate, now: &str) -> Result<Vec<Effect>, ErrorPayload> {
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
        self.refuse_foreign_project(&parsed, "project.update")?;
        let mut effects = self.install(update.revision, parsed, ProgramChange::SceneRemoved, now);
        effects.push(self.publish_session());
        Ok(effects)
    }

    /// Replaces the loaded document. Program keeps its scene when the document still has it.
    fn install(&mut self, revision: u64, parsed: Parsed, lost: ProgramChange, now: &str) -> Vec<Effect> {
        let before = self
            .loaded
            .as_ref()
            .and_then(|loaded| RecordingSettings::from_project(&loaded.project).ok());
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
        effects.extend(self.restart_recording(before.as_ref(), now));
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
                message: "stream.start needs an output; this Bridge has none".to_owned(),
                details: self
                    .unavailable_reason
                    .map(|reason| serde_json::Map::from_iter([("reason".to_owned(), serde_json::Value::from(reason))])),
            });
        }
        let (Some(loaded), SessionState::Ready, RtmpState::Idle) = (&self.loaded, self.state, self.rtmp.state) else {
            return Err(self.invalid_state("stream.start"));
        };
        let settings = StreamSettings::from_project(&loaded.project)?;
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

    fn invalid_recording_state(&self, command: &str) -> ErrorPayload {
        ErrorPayload {
            code: ErrorCode::InvalidState,
            message: format!(
                "{command} is not valid in session {} with recording {}",
                name(&self.state),
                name(&self.recording.state)
            ),
            details: Some(details([
                ("session", serde_json::to_value(self.state).unwrap_or(Value::Null)),
                (
                    "recording",
                    serde_json::to_value(self.recording.state).unwrap_or(Value::Null),
                ),
            ])),
        }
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
