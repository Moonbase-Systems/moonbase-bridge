//! What the rest of Bridge says to the host, and the state both sides share.
//!
//! Locks: `Shared` (here) comes before the session's `core`, which comes before the publisher's
//! `hub`. The session never calls the director and the publisher calls nobody, so there is one
//! order. The program watch is only read for as long as it takes to clone it.

use std::collections::{BTreeSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use bridge_contract::{
    AudioLevels, DirectorMode, DirectorNext, DirectorPluginsStatePayload, DirectorStatePayload, ErrorCode,
    ErrorPayload, SceneId,
};
use bridge_project::ChannelId;
use bridge_session::ProgramView;
use serde_json::{Map, Value};
use tokio::sync::watch;

use crate::process::FromPlugin;
use crate::runner::{Delivery, PublishPlugins, PublishState};
use crate::stage::{Stage, heard_microphones};

/// Cancelled announcements that are remembered.
const CANCELLED: usize = 16;

/// What the director thread takes from its queue.
#[derive(Debug)]
pub(crate) enum Input {
    Levels(AudioLevels),
    /// From the plugin process of this generation.
    Plugin(u64, FromPlugin),
    /// Something in `Shared` changed.
    Wake,
}

/// What the operator did, in the order it happened.
#[derive(Debug, Clone)]
pub(crate) enum Operator {
    /// A scene picked in `auto` with `keepAuto`, or any accepted `program.setScene`.
    Pick(SceneId),
    Pause,
    /// `director.setMode { auto }`.
    Resume,
    /// `director.setMode { manual }`.
    Manual,
}

/// A running plugin that asked for camera pictures.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct AskedFrames {
    /// The default width of a picture.
    pub(crate) width: u32,
}

/// A running plugin that asked for the sound of the microphones.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct AskedAudio {
    /// The sample rate of the manifest.
    pub(crate) sample_rate: u32,
}

#[expect(clippy::struct_excessive_bools, reason = "independent flags under one lock")]
pub(crate) struct Shared {
    pub(crate) mode: DirectorMode,
    /// The plugin of the document failed.
    pub(crate) failed: bool,
    /// The director thread itself failed; nothing clears it.
    pub(crate) broken: bool,
    /// `auto` without switching.
    pub(crate) paused: bool,
    /// A plugin is running: it answered `hello`.
    pub(crate) running: bool,
    pub(crate) frames: Option<AskedFrames>,
    pub(crate) audio: Option<AskedAudio>,
    /// Ids of the plugins in the folder.
    pub(crate) installed: BTreeSet<String>,
    pub(crate) operator: Vec<Operator>,
    /// Counts operator picks. A cut written before the plugin was told of the newest one loses.
    pub(crate) pick_epoch: u64,
    /// The newest cancelled announcements.
    pub(crate) cancelled: VecDeque<String>,
    /// Cancellations the plugin has not been told.
    pub(crate) tell_cancelled: Vec<String>,
    pub(crate) next: Option<DirectorNext>,
    pub(crate) restart: bool,
    pub(crate) rescan: bool,
    pub(crate) shutdown: bool,
    pub(crate) last: Option<DirectorStatePayload>,
    pub(crate) last_plugins: Option<DirectorPluginsStatePayload>,
}

impl Shared {
    pub(crate) fn new() -> Self {
        Self {
            mode: DirectorMode::Manual,
            failed: false,
            broken: false,
            paused: false,
            running: false,
            frames: None,
            audio: None,
            installed: BTreeSet::new(),
            operator: Vec::new(),
            pick_epoch: 0,
            cancelled: VecDeque::new(),
            tell_cancelled: Vec::new(),
            next: None,
            restart: false,
            rescan: false,
            shutdown: false,
            // Before anything happens Studio still learns the mode after a handshake.
            last: Some(idle_state(DirectorMode::Manual, false)),
            last_plugins: None,
        }
    }
}

/// `director.state` when no plugin runs and nothing happened.
pub(crate) fn idle_state(mode: DirectorMode, failed: bool) -> DirectorStatePayload {
    DirectorStatePayload {
        mode,
        failed,
        paused: false,
        decision: None,
        signals: Vec::new(),
        scores: Vec::new(),
        plugin: None,
        next: None,
    }
}

pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What a camera picture request finds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CameraFrames {
    /// No such camera, or no plugin that asked for frames.
    Unknown,
    /// A camera without a picture now.
    NotNow,
    /// The picture comes from this source.
    Source {
        /// The camera source of the document.
        source_id: String,
        /// The width of the manifest.
        width: u32,
    },
}

/// What a request for the sound of a microphone finds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MicrophoneSound {
    /// No such microphone or none of the ones a plugin hears, or no plugin that asked for audio.
    Unknown,
    /// The sound of this mixer channel.
    Channel {
        /// The channel of the microphone.
        channel_id: ChannelId,
        /// The sample rate of the manifest.
        sample_rate: u32,
    },
}

/// The last handle gone ends the thread and the plugin.
pub(crate) struct Alive {
    shared: Arc<Mutex<Shared>>,
    input: SyncSender<Input>,
}

impl Drop for Alive {
    fn drop(&mut self) {
        lock(&self.shared).shutdown = true;
        let _ = self.input.try_send(Input::Wake);
    }
}

/// The rest of Bridge talks to the director host through this.
#[derive(Clone)]
pub struct Handle {
    shared: Arc<Mutex<Shared>>,
    input: SyncSender<Input>,
    publish: PublishState,
    publish_plugins: PublishPlugins,
    /// To tell whether a scene is an available one, and which plugin the document names.
    program: watch::Receiver<ProgramView>,
    plugins_dir: Arc<PathBuf>,
    /// The running plugin asked for levels.
    levels: Arc<AtomicBool>,
    /// Disconnects when the thread ends.
    done: Arc<Mutex<Receiver<()>>>,
    _alive: Arc<Alive>,
}

impl std::fmt::Debug for Handle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let shared = lock(&self.shared);
        f.debug_struct("Handle")
            .field("mode", &shared.mode)
            .field("failed", &shared.failed)
            .field("paused", &shared.paused)
            .finish_non_exhaustive()
    }
}

/// The parts of a [`Handle`].
pub(crate) struct Parts {
    pub(crate) shared: Arc<Mutex<Shared>>,
    pub(crate) input: SyncSender<Input>,
    pub(crate) publish: PublishState,
    pub(crate) publish_plugins: PublishPlugins,
    pub(crate) program: watch::Receiver<ProgramView>,
    pub(crate) plugins_dir: PathBuf,
    pub(crate) levels: Arc<AtomicBool>,
    pub(crate) done: Receiver<()>,
}

fn refused(code: ErrorCode, message: &str, reason: Option<&str>) -> ErrorPayload {
    ErrorPayload {
        code,
        message: message.to_owned(),
        details: reason.map(|reason| Map::from_iter([("reason".to_owned(), Value::from(reason))])),
    }
}

impl Handle {
    pub(crate) fn new(parts: Parts) -> Self {
        let alive = Arc::new(Alive {
            shared: Arc::clone(&parts.shared),
            input: parts.input.clone(),
        });
        Self {
            shared: parts.shared,
            input: parts.input,
            publish: parts.publish,
            publish_plugins: parts.publish_plugins,
            program: parts.program,
            plugins_dir: Arc::new(parts.plugins_dir),
            levels: parts.levels,
            done: Arc::new(Mutex::new(parts.done)),
            _alive: alive,
        }
    }

    fn wake(&self) {
        // A full queue means the thread is busy; it reads `Shared` on every turn anyway.
        let _ = self.input.try_send(Input::Wake);
    }

    /// From the levels task. Never blocks: a full queue drops the reading.
    pub fn push_levels(&self, levels: AudioLevels) {
        if self.levels.load(Ordering::Relaxed) {
            let _ = self.input.try_send(Input::Levels(levels));
        }
    }

    /// Whether camera sessions should be open for the plugin now: it runs, asked for frames and
    /// the mode is `auto`. The lock is released before this returns, so call it before anything
    /// else that waits.
    pub fn watches_cameras(&self) -> bool {
        let shared = lock(&self.shared);
        shared.mode == DirectorMode::Auto && !shared.failed && shared.running && shared.frames.is_some()
    }

    /// What `GET /director/cameras/{camera_id}` answers from.
    pub fn camera_frames(&self, camera_id: &str) -> CameraFrames {
        let (asked, auto) = {
            let shared = lock(&self.shared);
            (
                shared.frames.filter(|_| shared.running),
                shared.mode == DirectorMode::Auto,
            )
        };
        let Some(asked) = asked else {
            return CameraFrames::Unknown;
        };
        let Some(loaded) = self.program.borrow().project.clone() else {
            return CameraFrames::Unknown;
        };
        let exists = loaded
            .project
            .studio
            .as_ref()
            .is_some_and(|studio| studio.cameras.iter().any(|camera| camera.id.0 == camera_id));
        if !exists {
            return CameraFrames::Unknown;
        }
        let watched = Stage::from_project(&loaded.project)
            .watched
            .into_iter()
            .find(|watched| watched.camera_id == camera_id);
        match watched {
            Some(watched) if auto => CameraFrames::Source {
                source_id: watched.source_id,
                width: asked.width,
            },
            _ => CameraFrames::NotNow,
        }
    }

    fn asked_audio(&self) -> Option<AskedAudio> {
        let shared = lock(&self.shared);
        shared.audio.filter(|_| shared.running)
    }

    /// The mixer channels whose sound is to be kept now: those of the heard microphones of the
    /// loaded document while a plugin that asked for audio runs, in every mode.
    pub fn heard_channels(&self) -> Vec<ChannelId> {
        // The lock is released before the program is read, as for the camera pictures.
        if self.asked_audio().is_none() {
            return Vec::new();
        }
        let Some(loaded) = self.program.borrow().project.clone() else {
            return Vec::new();
        };
        heard_microphones(&loaded.project)
            .into_iter()
            .map(|heard| heard.channel_id)
            .collect()
    }

    /// What `GET /director/microphones/{microphone_id}` answers from.
    pub fn microphone_sound(&self, microphone_id: &str) -> MicrophoneSound {
        let Some(asked) = self.asked_audio() else {
            return MicrophoneSound::Unknown;
        };
        let Some(loaded) = self.program.borrow().project.clone() else {
            return MicrophoneSound::Unknown;
        };
        heard_microphones(&loaded.project)
            .into_iter()
            .find(|heard| heard.microphone_id == microphone_id)
            .map_or(MicrophoneSound::Unknown, |heard| MicrophoneSound::Channel {
                channel_id: heard.channel_id,
                sample_rate: asked.sample_rate,
            })
    }

    /// `director.setMode`.
    pub fn set_mode(&self, mode: DirectorMode) -> Result<(), ErrorPayload> {
        {
            let mut shared = lock(&self.shared);
            match mode {
                DirectorMode::Auto => {
                    if shared.failed || shared.broken {
                        return Err(refused(
                            ErrorCode::Internal,
                            "the director failed and is off",
                            Some("director_failed"),
                        ));
                    }
                    if !shared.running {
                        return Err(refused(
                            ErrorCode::InvalidState,
                            "no director plugin is running",
                            Some("no_plugin"),
                        ));
                    }
                    shared.operator.push(Operator::Resume);
                }
                DirectorMode::Manual => shared.operator.push(Operator::Manual),
            }
            // At once: a cut is checked against these under this lock.
            shared.paused = false;
            shared.mode = mode;
        }
        self.wake();
        Ok(())
    }

    /// `director.pause`: in `auto` every cut is refused and Program stays.
    pub fn pause(&self) -> Result<(), ErrorPayload> {
        {
            let mut shared = lock(&self.shared);
            if shared.failed || shared.broken || shared.mode != DirectorMode::Auto {
                return Err(refused(
                    ErrorCode::InvalidState,
                    "director.pause requires mode auto",
                    None,
                ));
            }
            if !shared.paused {
                shared.paused = true;
                shared.operator.push(Operator::Pause);
            }
        }
        self.wake();
        Ok(())
    }

    /// `program.setScene` from Studio or a hotkey. `apply` runs the session command under the
    /// director's lock: a cut is executed under it too, so a late cut cannot overwrite the
    /// operator's choice.
    ///
    /// Without `keep_auto` an accepted command turns the director to `manual`. With it, in `auto`,
    /// an available scene keeps `auto` and any other scene pauses it.
    pub fn operator_scene(
        &self,
        scene: &SceneId,
        keep_auto: bool,
        apply: impl FnOnce() -> Result<(), ErrorPayload>,
    ) -> Result<(), ErrorPayload> {
        // Before the lock: the lock order is `Shared`, then the session's `core`, then the `watch`.
        let available = keep_auto && self.available(scene);
        let result = {
            let mut shared = lock(&self.shared);
            let result = apply();
            if result.is_ok() {
                if keep_auto && shared.mode == DirectorMode::Auto && !shared.failed {
                    shared.paused = !available;
                } else {
                    shared.mode = DirectorMode::Manual;
                    shared.paused = false;
                }
                shared.pick_epoch += 1;
                shared.operator.push(Operator::Pick(scene.clone()));
            }
            result
        };
        self.wake();
        result
    }

    fn available(&self, scene: &SceneId) -> bool {
        let project = self.program.borrow().project.clone();
        project.is_some_and(|loaded| Stage::from_project(&loaded.project).is_available(scene))
    }

    /// `director.cancelNext`. Also when the announcement is already gone.
    pub fn cancel_next(&self, id: &str) {
        {
            let mut shared = lock(&self.shared);
            if shared.cancelled.len() >= CANCELLED {
                shared.cancelled.pop_front();
            }
            shared.cancelled.push_back(id.to_owned());
            if shared.next.as_ref().is_some_and(|next| next.id == id) {
                shared.next = None;
                shared.tell_cancelled.push(id.to_owned());
            }
        }
        self.wake();
    }

    /// `director.plugins.rescan`.
    pub fn rescan(&self) {
        lock(&self.shared).rescan = true;
        self.wake();
    }

    /// `director.plugins.restart`: starts the plugin of the loaded document again.
    pub fn restart(&self) -> Result<(), ErrorPayload> {
        let loaded = self.program.borrow().project.clone();
        let id = loaded.and_then(|loaded| loaded.project.settings.director.plugin.clone());
        {
            let mut shared = lock(&self.shared);
            if !id.is_some_and(|id| shared.installed.contains(&id)) {
                return Err(refused(
                    ErrorCode::InvalidState,
                    "the loaded document names no installed director plugin",
                    None,
                ));
            }
            shared.failed = false;
            shared.restart = true;
        }
        self.wake();
        Ok(())
    }

    /// The directors folder.
    pub fn plugins_dir(&self) -> &Path {
        &self.plugins_dir
    }

    /// After a handshake: send the newest states again, reliably.
    pub fn repeat(&self) {
        // Under the lock: the thread sends and stores under it too.
        let shared = lock(&self.shared);
        if let Some(payload) = &shared.last {
            (self.publish)(payload, Delivery::Reliable);
        }
        if let Some(payload) = &shared.last_plugins {
            (self.publish_plugins)(payload);
        }
    }

    /// The plugin or the director thread failed.
    pub fn failed(&self) -> bool {
        let shared = lock(&self.shared);
        shared.failed || shared.broken
    }

    /// Stops the plugin and the thread, waiting at most `wait`. For the exit of Bridge.
    pub fn shutdown(&self, wait: Duration) {
        lock(&self.shared).shutdown = true;
        self.wake();
        if matches!(lock(&self.done).recv_timeout(wait), Err(RecvTimeoutError::Timeout)) {
            tracing::warn!("the director did not stop in time");
        }
    }
}
