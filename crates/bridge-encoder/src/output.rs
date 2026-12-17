//! [`FfmpegOutput`]: the session's [`Output`] backed by `ffmpeg`.
//!
//! One task owns the process. Commands from the session reach it over a channel, so
//! [`Output::command`] never blocks. Every run gets a generation, and a report from a run the
//! output already left behind (stopped, paused, replaced) never reaches the session.

use std::path::PathBuf;
use std::time::Duration;

use bridge_audio::PcmBus;
use bridge_contract::{EncoderInfo, ErrorCode, ErrorPayload};
use bridge_session::{Output, OutputCommand, OutputEvent, Reporter, StreamSettings};
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::JoinHandle;

use crate::args::{EncoderJob, Input};
use crate::classify::FailureReason;
use crate::encoders::pick;
use crate::process::{ProgramFeed, RunEnd, RunEvent, Telemetry, Timing, failure, run};
use crate::target::{Destination, Target};
use bridge_project::Rate;
use bridge_render::{FrameBus, Size, frame_size};

/// How long `ffmpeg` may take to put data on the wire.
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// How long `ffmpeg` may take to finish after `q`.
pub const STOP_GRACE: Duration = Duration::from_secs(5);
/// How long `ffmpeg` may take to open Bridge's PCM input after the first frame.
pub const PCM_ACCEPT_TIMEOUT: Duration = Duration::from_secs(5);

/// How the output runs `ffmpeg`.
#[derive(Debug, Clone)]
pub struct FfmpegConfig {
    /// The executable. `None` makes `stream.start` answer `not_supported`.
    pub ffmpeg: Option<PathBuf>,
    /// Encoders that work here, most preferred first.
    pub encoders: Vec<EncoderInfo>,
    /// Picture and sound source.
    pub input: Input,
    /// Program frames for [`Input::RawPipe`]. Without them that input cannot start.
    pub frames: Option<FrameBus>,
    /// The program mix for [`Input::RawPipe`]. Without it the stream carries silence from
    /// `anullsrc`.
    pub audio: Option<PcmBus>,
    /// See [`CONNECT_TIMEOUT`].
    pub connect_timeout: Duration,
    /// See [`STOP_GRACE`].
    pub stop_grace: Duration,
    /// See [`PCM_ACCEPT_TIMEOUT`].
    pub pcm_accept_timeout: Duration,
}

impl FfmpegConfig {
    /// The test pattern with the default limits.
    pub fn new(ffmpeg: Option<PathBuf>, encoders: Vec<EncoderInfo>) -> Self {
        Self {
            ffmpeg,
            encoders,
            input: Input::TestPattern,
            frames: None,
            audio: None,
            connect_timeout: CONNECT_TIMEOUT,
            stop_grace: STOP_GRACE,
            pcm_accept_timeout: PCM_ACCEPT_TIMEOUT,
        }
    }

    /// Publishes Program Output from `frames` instead of the test pattern.
    #[must_use]
    pub fn with_program(mut self, frames: FrameBus) -> Self {
        self.input = Input::RawPipe;
        self.frames = Some(frames);
        self
    }

    /// Sends the program mix to `ffmpeg` as its sound instead of silence.
    #[must_use]
    pub fn with_audio(mut self, pcm: PcmBus) -> Self {
        self.audio = Some(pcm);
        self
    }

    /// Program Output was asked for but there is no renderer.
    fn render_missing(&self) -> bool {
        self.input == Input::RawPipe && self.frames.is_none()
    }
}

/// `details.reason` of `not_supported` when Program Output cannot render.
pub const RENDER_UNAVAILABLE: &str = "render_unavailable";

/// Lets `main` stop a running `ffmpeg` cleanly before Bridge exits.
#[derive(Debug)]
pub struct ShutdownTrigger(watch::Sender<bool>);

/// The output's end of [`ShutdownTrigger`].
#[derive(Debug, Clone)]
pub struct ShutdownSignal(pub(crate) watch::Receiver<bool>);

/// A connected trigger and signal.
pub fn shutdown_pair() -> (ShutdownTrigger, ShutdownSignal) {
    let (tx, rx) = watch::channel(false);
    (ShutdownTrigger(tx), ShutdownSignal(rx))
}

impl ShutdownTrigger {
    /// Asks the output to stop `ffmpeg` and waits until it has, or `wait` passes.
    pub async fn shutdown(self, wait: Duration) {
        let _ = self.0.send(true);
        if tokio::time::timeout(wait, self.0.closed()).await.is_err() {
            tracing::warn!(?wait, "output did not stop in time");
        }
    }
}

/// Publishes the program with `ffmpeg`.
#[derive(Debug)]
pub struct FfmpegOutput {
    commands: mpsc::UnboundedSender<OutputCommand>,
    available: bool,
    render_missing: bool,
}

impl FfmpegOutput {
    /// Starts the task that owns `ffmpeg`. Must run inside a Tokio runtime.
    ///
    /// `telemetry` receives the process id and progress of the running process.
    pub fn new(
        config: FfmpegConfig,
        reporter: Reporter,
        telemetry: watch::Sender<Telemetry>,
        shutdown: Option<ShutdownSignal>,
    ) -> Self {
        let render_missing = config.render_missing();
        let available = config.ffmpeg.is_some() && !config.encoders.is_empty() && !render_missing;
        let (commands, rx) = mpsc::unbounded_channel();
        let (events_tx, events) = mpsc::unbounded_channel();
        let actor = Actor {
            config,
            reporter,
            telemetry,
            settings: None,
            current: None,
            generation: 0,
            events_tx,
        };
        tokio::spawn(actor.run(rx, events, shutdown));
        Self {
            commands,
            available,
            render_missing,
        }
    }
}

impl Output for FfmpegOutput {
    fn available(&self) -> bool {
        self.available
    }

    fn unavailable_reason(&self) -> Option<&'static str> {
        self.render_missing.then_some(RENDER_UNAVAILABLE)
    }

    fn command(&mut self, command: OutputCommand) {
        let _ = self.commands.send(command);
    }
}

struct Run {
    generation: u64,
    stop: oneshot::Sender<()>,
    task: JoinHandle<std::io::Result<RunEnd>>,
}

struct Actor {
    config: FfmpegConfig,
    reporter: Reporter,
    telemetry: watch::Sender<Telemetry>,
    /// Settings frozen at `stream.start`. `resume` publishes with these.
    settings: Option<StreamSettings>,
    current: Option<Run>,
    generation: u64,
    events_tx: mpsc::UnboundedSender<(u64, RunEvent)>,
}

impl Actor {
    async fn run(
        mut self,
        mut commands: mpsc::UnboundedReceiver<OutputCommand>,
        mut events: mpsc::UnboundedReceiver<(u64, RunEvent)>,
        shutdown: Option<ShutdownSignal>,
    ) {
        let mut shutdown = shutdown.map(|signal| signal.0);
        loop {
            tokio::select! {
                command = commands.recv() => {
                    let Some(command) = command else { break };
                    self.command(command).await;
                }
                Some((generation, event)) = events.recv() => self.on_run_event(generation, event),
                () = wait_for_shutdown(shutdown.as_mut()) => {
                    tracing::info!("stopping the output before exit");
                    break;
                }
            }
        }
        if let Err(error) = self.stop_current().await {
            tracing::warn!(%error, "ffmpeg did not stop cleanly");
        }
        // Dropping the shutdown receiver here tells the trigger the output is done.
        drop(shutdown);
    }

    async fn command(&mut self, command: OutputCommand) {
        match command {
            OutputCommand::Start(settings) => {
                if let Err(error) = self.stop_current().await {
                    tracing::warn!(%error, "a previous ffmpeg did not stop cleanly");
                }
                self.settings = Some(settings);
                self.spawn_run();
            }
            OutputCommand::Resume => {
                if let Err(error) = self.stop_current().await {
                    tracing::warn!(%error, "a previous ffmpeg did not stop cleanly");
                }
                self.spawn_run();
            }
            OutputCommand::Pause => {
                if let Err(error) = self.stop_current().await {
                    tracing::warn!(%error, "ffmpeg did not stop cleanly on pause");
                }
            }
            OutputCommand::Stop => {
                let result = self.stop_current().await;
                self.settings = None;
                match result {
                    Ok(()) => self.reporter.report(OutputEvent::Stopped),
                    Err(error) => self.reporter.report(OutputEvent::StopFailed(ErrorPayload {
                        code: ErrorCode::OutputFailed,
                        message: format!("cannot end ffmpeg: {error}"),
                        details: None,
                    })),
                }
            }
        }
    }

    fn on_run_event(&mut self, generation: u64, event: RunEvent) {
        if self.current.as_ref().map(|run| run.generation) != Some(generation) {
            tracing::debug!(generation, ?event, "report from a finished run ignored");
            return;
        }
        match event {
            RunEvent::Live => self.reporter.report(OutputEvent::Live),
            RunEvent::Failed(error) => {
                self.current = None;
                self.reporter.report(OutputEvent::Failed(error));
            }
        }
    }

    fn spawn_run(&mut self) {
        self.generation += 1;
        let Some(settings) = self.settings.clone() else {
            self.reporter.report(OutputEvent::Failed(ErrorPayload {
                code: ErrorCode::Internal,
                message: "resume without stream settings".to_owned(),
                details: None,
            }));
            return;
        };
        let Some(ffmpeg) = self.config.ffmpeg.clone() else {
            self.reporter.report(OutputEvent::Failed(failure(
                FailureReason::FfmpegMissing,
                "ffmpeg was not found".to_owned(),
                None,
                None,
                Vec::new(),
            )));
            return;
        };
        let Some(chosen) = pick(&settings.encoder, &self.config.encoders) else {
            self.reporter.report(OutputEvent::Failed(failure(
                FailureReason::EncoderFailed,
                "no H.264 encoder works on this machine".to_owned(),
                None,
                None,
                Vec::new(),
            )));
            return;
        };
        if chosen.fallback {
            tracing::warn!(
                requested = %settings.encoder,
                using = %chosen.id,
                "the project's encoder does not work here, using another one"
            );
        }
        // Program frames have even sides (`yuv420p`); the stream takes the same size.
        let (width, height) = match self.config.input {
            Input::RawPipe => frame_size(Size::new(f64::from(settings.width), f64::from(settings.height))),
            Input::TestPattern => (settings.width, settings.height),
        };
        let job = EncoderJob {
            input: self.config.input,
            width,
            height,
            rate: Rate::from_fps(settings.frame_rate),
            encoder: chosen.id,
            video_bitrate_kbps: settings.video_bitrate_kbps,
            keyframe_interval_sec: settings.keyframe_interval_sec,
            audio_bitrate_kbps: settings.audio_bitrate_kbps,
            sample_rate: settings.sample_rate,
            channels: settings.channels,
            destination: Destination::Rtmp(Target::new(&settings.url, &settings.stream_key)),
            pcm_port: None,
        };

        let generation = self.generation;
        let (stop, stop_rx) = oneshot::channel();
        let (run_events_tx, mut run_events) = mpsc::unbounded_channel();
        let events = self.events_tx.clone();
        tokio::spawn(async move {
            while let Some(event) = run_events.recv().await {
                if events.send((generation, event)).is_err() {
                    break;
                }
            }
        });
        let timing = Timing {
            connect_timeout: self.config.connect_timeout,
            stop_grace: self.config.stop_grace,
            pcm_accept: self.config.pcm_accept_timeout,
        };
        let telemetry = self.telemetry.clone();
        // Subscribing wakes the renderer, so frames are ready while `ffmpeg` starts.
        let program = match job.input {
            Input::RawPipe => self.config.frames.as_ref().map(|bus| ProgramFeed {
                frames: bus.subscribe(),
                pcm: self.config.audio.clone(),
            }),
            Input::TestPattern => None,
        };
        let task =
            tokio::spawn(async move { run(&ffmpeg, job, timing, run_events_tx, stop_rx, telemetry, program).await });
        self.current = Some(Run { generation, stop, task });
    }

    /// Ends the running process, if any, and waits for it.
    async fn stop_current(&mut self) -> std::io::Result<()> {
        let Some(run) = self.current.take() else {
            return Ok(());
        };
        let _ = run.stop.send(());
        match run.task.await {
            // The stream does not care how the run ended: it reports through the events.
            Ok(result) => result.map(|_end| ()),
            Err(error) => Err(std::io::Error::other(error)),
        }
    }
}

pub(crate) async fn wait_for_shutdown(signal: Option<&mut watch::Receiver<bool>>) {
    match signal {
        Some(signal) => {
            if signal.wait_for(|stop| *stop).await.is_err() {
                std::future::pending::<()>().await;
            }
        }
        None => std::future::pending().await,
    }
}
