//! [`FfmpegRecorder`]: writes Program to a Matroska file with its own `ffmpeg`.
//!
//! The recorder is a second, independent process (D1): its own frame subscription, its own mix
//! bus and its own encoder. Nothing it does can reach the stream. One task owns it. Commands
//! from the session arrive over a channel, so [`Recorder::command`] never blocks, and no file
//! system call runs on the async threads: a hung network drive blocks one helper thread, and
//! `recording.stop` still works.
//!
//! `ffmpeg -n` exits with status 0 when the file exists. So a recording counts as started only
//! when this run's file really holds data, and as finished cleanly only when `ffmpeg` ended
//! with success and the file still holds data. A refused name is never overwritten and never
//! deleted: only a zero-byte file that this run made is removed.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime};

use bridge_audio::PcmBus;
use bridge_contract::{EncoderInfo, ErrorCode, ErrorPayload};
use bridge_project::Rate;
use bridge_render::{FrameBus, Size, frame_size};
use bridge_session::{Recorder, RecorderCommand, RecorderEvent, RecorderReporter, RecordingSettings};
use serde_json::{Map, Value};
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::JoinHandle;

use crate::args::{EncoderJob, Input};
use crate::disk::{DiskLimits, FreeSpace};
use crate::encoders::pick;
use crate::output::{ShutdownSignal, wait_for_shutdown};
use crate::process::{ProgramFeed, RunEnd, RunEvent, Telemetry, Timing, run};
use crate::recording_file::file_name;
use crate::target::Destination;

/// How long `ffmpeg` may take to write the first data.
pub const START_TIMEOUT: Duration = Duration::from_secs(10);
/// How long `ffmpeg` may take to finish the file after `q`. A Matroska trailer is small, but a
/// slow disk may be busy.
pub const RECORDER_STOP_GRACE: Duration = Duration::from_secs(15);
/// How often the free space is read.
pub const DISK_CHECK: Duration = Duration::from_secs(1);
/// How long the file may stay the same size before the recorder gives up on it.
pub const STALL_TIMEOUT: Duration = Duration::from_secs(15);
/// Names tried when the chosen one turns out to be taken at the last moment.
const MAX_NAME_ATTEMPTS: u32 = 5;
/// How long a file system call of the recorder may take before it counts as hung.
const FS_CALL_TIMEOUT: Duration = Duration::from_secs(5);
/// How long the file may take to show data after `ffmpeg` said it wrote some.
const GROW_POLLS: u32 = 20;
/// A file made this long before the run started is not this run's.
const CLAIM_SLACK: Duration = Duration::from_millis(50);

/// A function the recorder calls with the path it just chose.
pub type NamedHook = Arc<dyn Fn(&Path) + Send + Sync>;

/// What the recorder needs from Bridge.
#[derive(Clone)]
pub struct RecorderConfig {
    /// The `ffmpeg` executable.
    pub ffmpeg: PathBuf,
    /// Encoders that work here, most preferred first.
    pub encoders: Vec<EncoderInfo>,
    /// Program frames. The recorder subscribes on its own.
    pub frames: FrameBus,
    /// The recorder's own copy of the program mix.
    pub audio: PcmBus,
    /// The folder of the files. It is created when a recording starts.
    pub dir: PathBuf,
    /// How free space is read.
    pub free_space: FreeSpace,
    /// `YYYYMMDD-HHMMSS` of now, in the time the user lives in.
    pub stamp: Arc<dyn Fn() -> String + Send + Sync>,
    /// The disk thresholds.
    pub limits: DiskLimits,
    /// See [`DISK_CHECK`].
    pub disk_check: Duration,
    /// See [`START_TIMEOUT`].
    pub start_timeout: Duration,
    /// See [`RECORDER_STOP_GRACE`].
    pub stop_grace: Duration,
    /// See [`STALL_TIMEOUT`].
    pub stall_timeout: Duration,
    /// How long `ffmpeg` may take to open Bridge's PCM input after the first frame.
    pub pcm_accept_timeout: Duration,
    /// Free bytes of the recording folder's disk as the recorder last read them, `None` while no
    /// recording runs. Bridge reads it for `runtime.stats`.
    pub free: watch::Sender<Option<u64>>,
    /// Called with the path just chosen, before `ffmpeg` starts. A test puts a file there to
    /// make the race between the name check and the start happen.
    pub on_named: Option<NamedHook>,
}

impl std::fmt::Debug for RecorderConfig {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("RecorderConfig")
            .field("ffmpeg", &self.ffmpeg)
            .field("dir", &self.dir)
            .field("limits", &self.limits)
            .finish_non_exhaustive()
    }
}

impl RecorderConfig {
    /// The default limits and the real disk.
    pub fn new(
        ffmpeg: PathBuf,
        encoders: Vec<EncoderInfo>,
        frames: FrameBus,
        audio: PcmBus,
        dir: PathBuf,
        stamp: Arc<dyn Fn() -> String + Send + Sync>,
    ) -> Self {
        Self {
            ffmpeg,
            encoders,
            frames,
            audio,
            dir,
            free_space: Arc::new(crate::disk::free_bytes),
            stamp,
            limits: DiskLimits::default(),
            disk_check: DISK_CHECK,
            start_timeout: START_TIMEOUT,
            stop_grace: RECORDER_STOP_GRACE,
            stall_timeout: STALL_TIMEOUT,
            pcm_accept_timeout: crate::output::PCM_ACCEPT_TIMEOUT,
            free: watch::channel(None).0,
            on_named: None,
        }
    }
}

/// Records Program with `ffmpeg`.
#[derive(Debug)]
pub struct FfmpegRecorder {
    commands: mpsc::UnboundedSender<RecorderCommand>,
}

impl FfmpegRecorder {
    /// Starts the task that owns the recording. Must run inside a Tokio runtime.
    ///
    /// `telemetry` receives the process id and progress of the running `ffmpeg`.
    pub fn new(
        config: RecorderConfig,
        reporter: RecorderReporter,
        telemetry: watch::Sender<Telemetry>,
        shutdown: Option<ShutdownSignal>,
    ) -> Self {
        let (commands, rx) = mpsc::unbounded_channel();
        let (internal_tx, internal) = mpsc::unbounded_channel();
        let actor = Actor {
            config,
            reporter,
            telemetry,
            settings: None,
            generation: 0,
            current: None,
            attempts: 0,
            avoided: Vec::new(),
            started: false,
            low: false,
            last_size: None,
            stalled: Duration::ZERO,
            disk_busy: Arc::new(AtomicBool::new(false)),
            internal_tx,
        };
        tokio::spawn(actor.run(rx, internal, shutdown));
        Self { commands }
    }
}

impl Recorder for FfmpegRecorder {
    fn command(&self, command: RecorderCommand) {
        let _ = self.commands.send(command);
    }
}

/// What the helper tasks tell the actor. Each is tagged with the generation it belongs to.
enum Internal {
    Prepared(Result<Prepared, ErrorPayload>),
    Run(RunEvent),
    Grown(bool),
    Disk(io::Result<u64>),
}

/// The folder is ready and the name is chosen.
struct Prepared {
    path: PathBuf,
    file: String,
    free: u64,
}

/// The `ffmpeg` of the current recording.
struct Active {
    stop: oneshot::Sender<()>,
    task: JoinHandle<io::Result<RunEnd>>,
    path: PathBuf,
    /// When the run began: a zero-byte file older than this is not ours.
    spawned: SystemTime,
    /// `ffmpeg` said it wrote data.
    live: bool,
}

/// How a run ended when the recorder stopped it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Ended {
    /// There was no file: nothing started, or the run was cancelled before it wrote anything.
    Nothing,
    /// `ffmpeg` finished and the file holds data.
    Complete,
    /// The file may lack its trailer, or is gone, or is empty.
    Incomplete,
}

struct Actor {
    config: RecorderConfig,
    reporter: RecorderReporter,
    telemetry: watch::Sender<Telemetry>,
    /// Settings of the recording in progress. `None` when idle or failed.
    settings: Option<RecordingSettings>,
    /// Counts every start and every end. A report tagged with an older number is ignored.
    generation: u64,
    current: Option<Active>,
    /// Names tried in this start.
    attempts: u32,
    avoided: Vec<String>,
    /// `Started` was reported.
    started: bool,
    /// `LowDisk(true)` was reported last.
    low: bool,
    /// `total_size` of `ffmpeg` at the last tick.
    last_size: Option<u64>,
    /// Time of ticks (not of the clock) in which `total_size` did not change.
    stalled: Duration,
    /// A free-space call is in flight. One per recording, so a hung drive holds one thread.
    disk_busy: Arc<AtomicBool>,
    internal_tx: mpsc::UnboundedSender<(u64, Internal)>,
}

impl Actor {
    async fn run(
        mut self,
        mut commands: mpsc::UnboundedReceiver<RecorderCommand>,
        mut internal: mpsc::UnboundedReceiver<(u64, Internal)>,
        shutdown: Option<ShutdownSignal>,
    ) {
        let mut shutdown = shutdown.map(|signal| signal.0);
        let mut tick = tokio::time::interval(self.config.disk_check);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                command = commands.recv() => {
                    let Some(command) = command else { break };
                    self.command(command).await;
                }
                Some((generation, event)) = internal.recv() => {
                    if generation == self.generation {
                        self.on_internal(event).await;
                    }
                }
                _ = tick.tick(), if self.started => {
                    self.check_disk();
                    self.check_progress().await;
                }
                () = wait_for_shutdown(shutdown.as_mut()) => {
                    tracing::info!("finishing the recording before exit");
                    break;
                }
            }
        }
        // Nothing is reported: the session is going away. The file is finished if it can be.
        let ended = self.end().await;
        tracing::info!(?ended, "recorder done");
        drop(shutdown);
    }

    async fn command(&mut self, command: RecorderCommand) {
        match command {
            RecorderCommand::Start(settings) | RecorderCommand::Restart(settings) => {
                // A start while one runs is a Restart: the old file is finished first.
                match self.end().await {
                    Ended::Incomplete => self.fail(error("not_finalized", "the previous file may be unfinished")),
                    Ended::Nothing | Ended::Complete => {
                        self.settings = Some(settings);
                        self.attempts = 0;
                        self.avoided.clear();
                        self.begin();
                    }
                }
            }
            RecorderCommand::Stop => {
                self.settings = None;
                match self.end().await {
                    Ended::Nothing | Ended::Complete => self.reporter.report(RecorderEvent::Stopped),
                    Ended::Incomplete => self.fail(error("not_finalized", "the file may be unfinished")),
                }
            }
        }
    }

    /// Reports a failure. The recording is over.
    fn fail(&mut self, payload: ErrorPayload) {
        self.settings = None;
        self.config.free.send_replace(None);
        self.reporter.report(RecorderEvent::Failed(payload));
    }

    /// Starts a new attempt: folder, free space, name. Runs on a helper thread.
    fn begin(&mut self) {
        self.generation += 1;
        self.started = false;
        self.low = false;
        self.reset_stall();
        self.disk_busy = Arc::new(AtomicBool::new(false));
        let Some(settings) = self.settings.clone() else {
            return;
        };
        self.attempts += 1;
        let (generation, events) = (self.generation, self.internal_tx.clone());
        let config = self.config.clone();
        let avoided = self.avoided.clone();
        tokio::spawn(async move {
            let work = move || prepare(&config, &settings.project_name, &avoided);
            let result = match blocking(work, FS_CALL_TIMEOUT_START).await {
                Some(result) => result,
                None => Err(error(
                    "folder_unavailable",
                    "the recording folder did not answer in time",
                )),
            };
            let _ = events.send((generation, Internal::Prepared(result)));
        });
    }

    async fn on_internal(&mut self, event: Internal) {
        match event {
            Internal::Prepared(Err(payload)) => self.fail(payload),
            Internal::Prepared(Ok(prepared)) => self.spawn_run(prepared),
            Internal::Run(RunEvent::Live) => {
                if let Some(active) = self.current.as_mut() {
                    active.live = true;
                    let path = active.path.clone();
                    self.watch_growth(path);
                }
            }
            Internal::Run(RunEvent::Failed(payload)) => self.on_run_failed(payload).await,
            Internal::Grown(true) => {
                self.started = true;
                self.reset_stall();
                self.reporter.report(RecorderEvent::Started);
            }
            Internal::Grown(false) => {
                self.end().await;
                self.fail(error(
                    "write_failed",
                    "ffmpeg reported output, but the recording file holds no data",
                ));
            }
            Internal::Disk(result) => self.on_disk(result).await,
        }
    }

    fn spawn_run(&mut self, prepared: Prepared) {
        let Some(settings) = self.settings.clone() else {
            return;
        };
        let Prepared { path, file, free } = prepared;
        let folder = self.config.dir.to_string_lossy().into_owned();
        self.reporter.report(RecorderEvent::Opening { folder, file });
        self.config.free.send_replace(Some(free));
        if self.config.limits.is_low(free) {
            self.low = true;
            self.reporter.report(RecorderEvent::LowDisk(true));
        }
        let Some(chosen) = pick(&settings.encoder, &self.config.encoders) else {
            self.fail(error("encoder_failed", "no H.264 encoder works on this machine"));
            return;
        };
        if chosen.fallback {
            tracing::warn!(
                requested = %settings.encoder,
                using = %chosen.id,
                "the project's encoder does not work here, using another one"
            );
        }
        let destination = match Destination::file(&path) {
            Ok(destination) => destination,
            Err(refused) => {
                self.fail(error("folder_unavailable", &refused.to_string()));
                return;
            }
        };
        let (width, height) = frame_size(Size::new(f64::from(settings.width), f64::from(settings.height)));
        let job = EncoderJob {
            input: Input::RawPipe,
            width,
            height,
            rate: Rate::from_fps(settings.frame_rate),
            encoder: chosen.id,
            // A recording has constant quality: these three are not used for a file.
            video_bitrate_kbps: 0,
            keyframe_interval_sec: 2.0,
            audio_bitrate_kbps: 192,
            sample_rate: 48_000,
            channels: 2,
            destination,
            pcm_port: None,
        };

        let (generation, events) = (self.generation, self.internal_tx.clone());
        let (stop, stop_rx) = oneshot::channel();
        let (run_events_tx, mut run_events) = mpsc::unbounded_channel();
        tokio::spawn(async move {
            while let Some(event) = run_events.recv().await {
                if events.send((generation, Internal::Run(event))).is_err() {
                    break;
                }
            }
        });
        let timing = Timing {
            connect_timeout: self.config.start_timeout,
            stop_grace: self.config.stop_grace,
            pcm_accept: self.config.pcm_accept_timeout,
        };
        let (ffmpeg, telemetry) = (self.config.ffmpeg.clone(), self.telemetry.clone());
        // Subscribing wakes the renderer, so frames are ready while `ffmpeg` starts.
        let program = Some(ProgramFeed {
            frames: self.config.frames.subscribe(),
            pcm: Some(self.config.audio.clone()),
        });
        let spawned = SystemTime::now();
        let task =
            tokio::spawn(async move { run(&ffmpeg, job, timing, run_events_tx, stop_rx, telemetry, program).await });
        self.current = Some(Active {
            stop,
            task,
            path,
            spawned,
            live: false,
        });
    }

    /// The recording starts only when the file really holds data.
    fn watch_growth(&self, path: PathBuf) {
        let (generation, events) = (self.generation, self.internal_tx.clone());
        tokio::spawn(async move {
            let mut grown = false;
            for _ in 0..GROW_POLLS {
                let probe = path.clone();
                let size = blocking(move || std::fs::metadata(probe).map(|meta| meta.len()), FS_CALL_TIMEOUT).await;
                if size.is_some_and(|size| size.is_ok_and(|size| size > 0)) {
                    grown = true;
                    break;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            let _ = events.send((generation, Internal::Grown(grown)));
        });
    }

    /// `ffmpeg` ended without being asked to.
    async fn on_run_failed(&mut self, payload: ErrorPayload) {
        let Some(active) = self.current.take() else {
            return;
        };
        // The task is finishing: it sent the event as its last act.
        let _ = tokio::time::timeout(Duration::from_secs(2), active.task).await;
        let error = recording_error(payload);
        let reason = reason_of(&error);
        let path = active.path.clone();
        if reason == "file_exists" {
            // The file is someone else's. `-n` refused it with status 0. Another name.
            let name = path.file_name().map(|name| name.to_string_lossy().into_owned());
            if let Some(name) = name {
                self.avoided.push(name);
            }
            if self.attempts < MAX_NAME_ATTEMPTS && !self.started {
                self.begin();
                return;
            }
        } else {
            // Only a file that this run made goes, and only an empty one, or one that never got
            // data and was ended at the timeout (it may hold a header and a trailer). A file
            // `ffmpeg` refused is not ours.
            let never_wrote = reason == "start_timeout" && !active.live;
            remove_own(path, active.spawned, never_wrote).await;
        }
        self.fail(error);
    }

    fn reset_stall(&mut self) {
        self.last_size = None;
        self.stalled = Duration::ZERO;
    }

    /// Ends a recording whose file stopped growing. Only `total_size` counts: the frame writer
    /// changes the other telemetry every tick, and `ffmpeg` may keep printing blocks while the
    /// disk is stuck. Ticks are counted, not clock time, so a computer that wakes from sleep does
    /// not kill a good recording.
    async fn check_progress(&mut self) {
        let size = self
            .telemetry
            .borrow()
            .progress
            .as_ref()
            .and_then(|progress| progress.total_size);
        if size.is_some() && size != self.last_size {
            self.last_size = size;
            self.stalled = Duration::ZERO;
            return;
        }
        self.stalled += self.config.disk_check;
        if self.stalled < self.config.stall_timeout {
            return;
        }
        tracing::warn!(?size, "the recording file stopped growing");
        // Whatever `end()` finds, the recording is lost: it is a failure, not a stop.
        self.end().await;
        self.fail(error(
            "write_failed",
            "the recording file stopped growing; the disk may not answer",
        ));
    }

    fn check_disk(&mut self) {
        if self.disk_busy.swap(true, Ordering::AcqRel) {
            return;
        }
        let (generation, events) = (self.generation, self.internal_tx.clone());
        let (free_space, dir, busy) = (
            Arc::clone(&self.config.free_space),
            self.config.dir.clone(),
            Arc::clone(&self.disk_busy),
        );
        // A hung drive holds this one thread, and the next check waits for it.
        tokio::task::spawn_blocking(move || {
            let result = free_space(&dir);
            busy.store(false, Ordering::Release);
            let _ = events.send((generation, Internal::Disk(result)));
        });
    }

    async fn on_disk(&mut self, result: io::Result<u64>) {
        let free = match result {
            Ok(free) => free,
            Err(cause) => {
                // The folder is gone or its drive does not answer. Finish what can be finished.
                tracing::warn!(%cause, "cannot read the free space of the recording folder");
                self.end().await;
                self.fail(error(
                    "folder_unavailable",
                    &format!("the recording folder is not available: {cause}"),
                ));
                return;
            }
        };
        if self.config.limits.must_stop(free) {
            let ended = self.end().await;
            let mut payload = if ended == Ended::Incomplete {
                error(
                    "not_finalized",
                    "the disk is almost full and the file may be unfinished",
                )
            } else {
                error("disk_low", "the disk is almost full; the recording was finished")
            };
            add_detail(&mut payload, "freeBytes", Value::from(free));
            self.fail(payload);
            return;
        }
        self.config.free.send_replace(Some(free));
        let low = self.config.limits.is_low(free);
        if low != self.low {
            self.low = low;
            self.reporter.report(RecorderEvent::LowDisk(low));
        }
    }

    /// Ends the run and everything tied to it: later reports of it are ignored. Waits for
    /// `ffmpeg` to finish the file, at most the grace period.
    async fn end(&mut self) -> Ended {
        self.generation += 1;
        self.started = false;
        self.config.free.send_replace(None);
        let Some(active) = self.current.take() else {
            return Ended::Nothing;
        };
        let _ = active.stop.send(());
        // `ffmpeg` was alive when it was asked to stop, so a file it opened is this run's.
        let (clean, was_alive) = match active.task.await {
            Ok(Ok(RunEnd::Stopped { clean })) => (clean, true),
            // It had already ended on its own.
            Ok(Ok(RunEnd::Reported) | Err(_)) | Err(_) => (false, false),
        };
        let path = active.path.clone();
        let size = blocking(move || std::fs::metadata(path).map(|meta| meta.len()), FS_CALL_TIMEOUT).await;
        let data = size.is_some_and(|size| size.is_ok_and(|size| size > 0));
        if !active.live && (!data || was_alive) {
            // Cancelled before `ffmpeg` wrote anything. It leaves a header and a trailer at most.
            remove_own(active.path, active.spawned, was_alive).await;
            Ended::Nothing
        } else if clean && data {
            Ended::Complete
        } else {
            Ended::Incomplete
        }
    }
}

/// The bound for the helper that makes the folder and chooses the name. A drive that does not
/// answer ends the start.
const FS_CALL_TIMEOUT_START: Duration = Duration::from_secs(10);

/// Runs `work` on a helper thread. `None` when it takes longer than `limit` or panics. The thread
/// itself cannot be stopped: a call that hangs holds it until the drive answers.
async fn blocking<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static, limit: Duration) -> Option<T> {
    tokio::time::timeout(limit, tokio::task::spawn_blocking(work))
        .await
        .ok()
        .and_then(Result::ok)
}

/// Folder, free space and name: the file system calls of a start.
fn prepare(config: &RecorderConfig, project: &str, avoided: &[String]) -> Result<Prepared, ErrorPayload> {
    std::fs::create_dir_all(&config.dir).map_err(|cause| {
        error(
            "folder_unavailable",
            &format!("cannot create {}: {cause}", config.dir.display()),
        )
    })?;
    let free = (config.free_space)(&config.dir).map_err(|cause| {
        error(
            "folder_unavailable",
            &format!("cannot read the free space of {}: {cause}", config.dir.display()),
        )
    })?;
    if config.limits.refuses_start(free) {
        let mut payload = error("disk_low", "there is not enough free space to start a recording");
        add_detail(&mut payload, "freeBytes", Value::from(free));
        add_detail(&mut payload, "neededBytes", Value::from(config.limits.start));
        return Err(payload);
    }
    let taken =
        |name: &str| avoided.iter().any(|avoided| avoided == name) || config.dir.join(name).symlink_metadata().is_ok();
    let file = file_name(project, &(config.stamp)(), taken);
    let path = config.dir.join(&file);
    if let Some(hook) = &config.on_named {
        hook(&path);
    }
    Ok(Prepared { path, file, free })
}

/// Deletes `path` when it was made by the run that started at `spawned`, and is empty or, with
/// `any_size`, holds only what `ffmpeg` wrote before it was stopped. Anything else stays: it may
/// be the user's.
async fn remove_own(path: PathBuf, spawned: SystemTime, any_size: bool) {
    let removed = blocking(
        move || {
            let meta = std::fs::symlink_metadata(&path).ok()?;
            let modified = meta.modified().ok()?;
            let ours = meta.is_file() && (any_size || meta.len() == 0) && modified + CLAIM_SLACK >= spawned;
            ours.then(|| std::fs::remove_file(&path).is_ok())
        },
        FS_CALL_TIMEOUT,
    )
    .await;
    tracing::debug!(?removed, "empty recording file");
}

fn error(reason: &str, message: &str) -> ErrorPayload {
    let mut details = Map::new();
    details.insert("reason".to_owned(), Value::from(reason));
    ErrorPayload {
        code: ErrorCode::RecordingFailed,
        message: message.to_owned(),
        details: Some(details),
    }
}

fn add_detail(payload: &mut ErrorPayload, key: &str, value: Value) {
    payload
        .details
        .get_or_insert_with(Map::new)
        .insert(key.to_owned(), value);
}

fn reason_of(payload: &ErrorPayload) -> String {
    payload
        .details
        .as_ref()
        .and_then(|details| details.get("reason"))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned()
}

/// What stderr of `ffmpeg` says about a file that cannot be written. Checked before the stream's
/// classification, which knows nothing of files.
const FILE_REASONS: [(&str, &[&str]); 4] = [
    ("file_exists", &["already exists"]),
    (
        "disk_full",
        &["no space left on device", "disk full", "not enough space on the disk"],
    ),
    (
        "write_failed",
        &[
            "permission denied",
            "input/output error",
            "read-only file system",
            "i/o error",
            "access is denied",
        ],
    ),
    (
        "folder_unavailable",
        &["no such file or directory", "the system cannot find the path"],
    ),
];

/// The recording error for an `output_failed` that the run reported: the code is
/// `recording_failed`, and `details.reason` is one the contract lists.
pub(crate) fn recording_error(payload: ErrorPayload) -> ErrorPayload {
    let mut details = payload.details.unwrap_or_default();
    let stderr = details
        .get("stderr")
        .and_then(Value::as_array)
        .map(|lines| {
            lines
                .iter()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join("\n")
                .to_lowercase()
        })
        .unwrap_or_default();
    let found = FILE_REASONS
        .iter()
        .find(|(_, needles)| needles.iter().any(|needle| stderr.contains(needle)))
        .map(|(reason, _)| (*reason).to_owned());
    let reason = found.unwrap_or_else(|| match details.get("reason").and_then(Value::as_str) {
        Some("connect_timeout") => "start_timeout".to_owned(),
        Some(reason @ ("ffmpeg_missing" | "spawn_failed" | "encoder_failed")) => reason.to_owned(),
        _ => "exited".to_owned(),
    });
    details.insert("reason".to_owned(), Value::from(reason));
    ErrorPayload {
        code: ErrorCode::RecordingFailed,
        message: payload.message,
        details: Some(details),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Mutex, PoisonError};

    use super::*;
    use crate::process::failure;

    fn run_error(reason: crate::FailureReason, stderr: &[&str]) -> ErrorPayload {
        failure(
            reason,
            "ffmpeg exited".to_owned(),
            None,
            None,
            stderr.iter().map(|line| (*line).to_owned()).collect(),
        )
    }

    fn reason(payload: ErrorPayload) -> String {
        let payload = recording_error(payload);
        assert_eq!(payload.code, ErrorCode::RecordingFailed);
        reason_of(&payload)
    }

    #[test]
    fn disk_and_file_failures_win_over_the_stream_classification() {
        use crate::FailureReason::{ConnectionRefused, EncoderFailed, Exited};
        let cases = [
            (Exited, "File 'a.mkv' already exists. Exiting.", "file_exists"),
            (
                Exited,
                "Error submitting a packet to the muxer: No space left on device",
                "disk_full",
            ),
            (
                Exited,
                "av_interleaved_write_frame(): Input/output error",
                "write_failed",
            ),
            (Exited, "file:/x/a.mkv: Permission denied", "write_failed"),
            (
                Exited,
                "file:/gone/a.mkv: No such file or directory",
                "folder_unavailable",
            ),
            // A refused connection means nothing for a file, but the words may appear.
            (ConnectionRefused, "Connection refused", "exited"),
            (EncoderFailed, "Cannot load nvcuda.dll", "encoder_failed"),
            (Exited, "something else", "exited"),
        ];
        for (kind, line, want) in cases {
            assert_eq!(reason(run_error(kind, &[line])), want, "{line}");
        }
    }

    #[test]
    fn the_stream_timeout_is_a_start_timeout() {
        let payload = run_error(crate::FailureReason::ConnectTimeout, &[]);
        assert_eq!(reason(payload), "start_timeout");
    }

    #[test]
    fn a_helper_that_hangs_is_given_up_on() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .expect("runtime");
        let release = Arc::new(Mutex::new(()));
        let hold = release.lock().unwrap_or_else(PoisonError::into_inner);
        let gate = Arc::clone(&release);
        let result = runtime.block_on(blocking(
            move || {
                let _wait = gate.lock().unwrap_or_else(PoisonError::into_inner);
            },
            Duration::from_millis(50),
        ));
        assert!(result.is_none());
        drop(hold);
        // The runtime waits for the helper on drop: it is free now.
    }
}
