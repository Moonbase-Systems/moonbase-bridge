//! The benchmark of the configuration wizard: how fast the renderer and each encoder are on this
//! machine (stage 10, `docs/stage-10-benchmark.md`).
//!
//! [`Benchmark`] runs one measurement at a time in a task of its own and tells every Studio tab
//! with `benchmark.state`. What is measured sits behind [`Speeds`], so the order of the runs, the
//! refusals, the pre-emption and the limits are tested without an encoder or a GPU.
//!
//! A benchmark never gets in the way. `stream.start`, `stream.resume` and `recording.start` end a
//! running one and wait for its encoder process to exit (at most [`STOP_WAIT`]) before they are
//! passed on, and the benchmark refuses to start while a stream or a recording needs the encoder.

use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use bridge_contract::{
    BenchmarkKind, BenchmarkProgress, BenchmarkResult, BenchmarkState, BenchmarkStatePayload, ClientFrame, EncoderInfo,
    EncoderSpeed, ErrorCode, ErrorPayload, RecordingState, ServerFrame, SessionState, SpeedSample,
};
use bridge_encoder::{BenchError, BenchFrames, BenchTiming, encoder_fps};
use bridge_render::bench::{RenderBench, RenderBenchError};
use bridge_server::Publisher;
use bridge_session::Clock;
use serde_json::{Map, Value};
use tokio::sync::watch;
use tokio::task::{AbortHandle, JoinHandle};
use tokio::time::Instant;

/// The whole run, from `benchmark.start`.
pub(crate) const LIMIT: Duration = Duration::from_secs(60);
/// How long a stop waits for the encoder process to exit before the run is dropped.
pub(crate) const STOP_WAIT: Duration = Duration::from_secs(1);
/// How long no Studio may be connected before the run ends.
pub(crate) const NO_CLIENTS_GRACE: Duration = Duration::from_secs(1);
/// How often the run looks for connected tabs.
const WATCH_EVERY: Duration = Duration::from_millis(250);
/// An encoder at least this fast at the first size is measured at the larger one.
pub(crate) const FAST_FPS: f64 = 90.0;
/// How long the renderer draws at each size.
const RENDER_WINDOW: Duration = Duration::from_secs(1);

/// Sizes the renderer is measured at.
pub(crate) const RENDER_SIZES: [(u32, u32); 2] = [(1920, 1080), (2560, 1440)];
/// The size every encoder is measured at first.
pub(crate) const FIRST: (u32, u32) = (1920, 1080);
/// The size of a fast encoder's second run.
pub(crate) const LARGER: (u32, u32) = (2560, 1440);
/// The size of the other encoders' second run.
pub(crate) const SMALLER: (u32, u32) = (1280, 720);

/// Video bitrate of a size, as a stream of that size would use it.
pub(crate) const fn bitrate_kbps(size: (u32, u32)) -> u32 {
    match size.1 {
        ..=720 => 4500,
        721..=1080 => 6000,
        _ => 12_000,
    }
}

/// Steps in a run: two for the renderer, two for each encoder.
pub(crate) fn total_steps(encoders: usize) -> u32 {
    2 + 2 * u32::try_from(encoders).unwrap_or(u32::MAX / 4)
}

/// Whether Bridge advertises `benchmark`: `ffmpeg` is there with at least one working H.264
/// encoder, and the output is a real one with Program as its picture (`program`: a renderer and no
/// `--test-pattern`). The simulated output encodes nothing the benchmark could stand for.
pub(crate) const fn announced(simulate: bool, program: bool, has_ffmpeg: bool, encoders: usize) -> bool {
    !simulate && program && has_ffmpeg && encoders > 0
}

/// Why a benchmark may not start now: a stream, or a recording, uses the encoder. A recording in
/// `idle` or `error` has no process, so it does not count, and neither does a session that only
/// holds a project.
pub(crate) const fn busy(session: SessionState, recording: RecordingState) -> Option<&'static str> {
    if matches!(session, SessionState::Running | SessionState::Stopping) {
        return Some("stream_active");
    }
    if matches!(
        recording,
        RecordingState::Starting | RecordingState::Recording | RecordingState::Stopping
    ) {
        return Some("recording_active");
    }
    None
}

/// Why a step gave no number.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum StepError {
    /// The run was cancelled. Nothing is left running.
    Cancelled,
    /// The step ran out of time.
    TimedOut,
    /// The step failed. The text is for logs.
    Failed(String),
}

impl StepError {
    fn text(&self) -> String {
        match self {
            Self::Cancelled => "cancelled".to_owned(),
            Self::TimedOut => "timed out".to_owned(),
            Self::Failed(text) => text.clone(),
        }
    }
}

/// The renderer's number and the adapter it was measured on.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Rendered {
    pub(crate) fps: f64,
    pub(crate) adapter: String,
}

/// A step's answer, later.
pub(crate) type Step<T> = Pin<Box<dyn Future<Output = T> + Send>>;

/// What is measured. Every method ends when `cancel` fires, with nothing left running.
pub(crate) trait Speeds: Send + Sync + 'static {
    /// The renderer at `size`. Keeps what it opened for the next call, until [`Speeds::release`].
    fn render(&self, size: (u32, u32), cancel: watch::Receiver<bool>) -> Step<Result<Rendered, StepError>>;

    /// Makes the pictures for `size` and keeps them, in place of the ones of the last call.
    fn prepare(&self, size: (u32, u32), cancel: watch::Receiver<bool>) -> Step<Result<(), StepError>>;

    /// One encoder at the size of the last [`Speeds::prepare`].
    fn encode(&self, encoder: &str, bitrate_kbps: u32, cancel: watch::Receiver<bool>) -> Step<Result<f64, StepError>>;

    /// Frees the GPU device and the pictures. Called between phases and at the end of every run,
    /// whatever its end.
    fn release(&self) -> Step<()>;
}

/// Where `benchmark.state` goes, and how many tabs listen.
pub(crate) trait Events: Send + Sync + 'static {
    fn publish(&self, frame: &ServerFrame);
    fn clients(&self) -> usize;
}

impl Events for Publisher {
    fn publish(&self, frame: &ServerFrame) {
        Publisher::publish(self, frame);
    }

    fn clients(&self) -> usize {
        self.subscribers()
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Resolves when the run is cancelled, or its flag is gone.
async fn cancelled(cancel: &mut watch::Receiver<bool>) {
    loop {
        if *cancel.borrow_and_update() {
            return;
        }
        if cancel.changed().await.is_err() {
            return;
        }
    }
}

/// Ends a run, and remembers why. The first reason stays.
struct CancelFlag {
    sender: watch::Sender<bool>,
    reason: Mutex<Option<&'static str>>,
}

impl CancelFlag {
    fn new() -> Self {
        Self {
            sender: watch::channel(false).0,
            reason: Mutex::new(None),
        }
    }

    fn cancel(&self, reason: &'static str) {
        lock(&self.reason).get_or_insert(reason);
        self.sender.send_replace(true);
    }

    fn reason(&self) -> Option<&'static str> {
        *lock(&self.reason)
    }

    fn subscribe(&self) -> watch::Receiver<bool> {
        self.sender.subscribe()
    }
}

/// How a run ended.
#[derive(Debug, Clone, PartialEq)]
enum Outcome {
    Completed(BenchmarkResult),
    Cancelled,
    Failed(&'static str),
}

/// The run that is going on.
struct Active {
    generation: u64,
    cancel: Arc<CancelFlag>,
    /// The run's task. Taken by the stop that waits for it.
    task: Option<JoinHandle<()>>,
    watchdog: AbortHandle,
}

struct Inner {
    /// The newest `benchmark.state`, repeated for a tab that connects later.
    last: BenchmarkStatePayload,
    active: Option<Active>,
    generation: u64,
}

struct Shared {
    events: Arc<dyn Events>,
    speeds: Arc<dyn Speeds>,
    encoders: Vec<EncoderInfo>,
    clock: Clock,
    inner: Mutex<Inner>,
}

/// The benchmark. Clones share it.
#[derive(Clone)]
pub(crate) struct Benchmark {
    shared: Arc<Shared>,
}

fn state_only(state: BenchmarkState) -> BenchmarkStatePayload {
    BenchmarkStatePayload {
        state,
        progress: None,
        reason: None,
        result: None,
    }
}

/// An `invalid_state` that says which part is busy.
fn refused(reason: &str) -> ErrorPayload {
    let mut details = Map::new();
    details.insert("reason".to_owned(), Value::from(reason));
    ErrorPayload {
        code: ErrorCode::InvalidState,
        message: format!("benchmark.start is refused: {reason}"),
        details: Some(details),
    }
}

impl Benchmark {
    pub(crate) fn new(
        events: Arc<dyn Events>,
        speeds: Arc<dyn Speeds>,
        encoders: Vec<EncoderInfo>,
        clock: Clock,
    ) -> Self {
        Self {
            shared: Arc::new(Shared {
                events,
                speeds,
                encoders,
                clock,
                inner: Mutex::new(Inner {
                    last: state_only(BenchmarkState::Idle),
                    active: None,
                    generation: 0,
                }),
            }),
        }
    }

    /// Sends the newest state again, after the snapshot of a handshake.
    pub(crate) fn repeat(&self) {
        let inner = lock(&self.shared.inner);
        self.shared.events.publish(&ServerFrame::BenchmarkState {
            payload: inner.last.clone(),
        });
    }

    /// Records `payload` and sends it, under the lock that holds `inner`, so a late tab never sees
    /// one without the other.
    fn publish(&self, inner: &mut Inner, payload: BenchmarkStatePayload) {
        tracing::info!(state = ?payload.state, reason = ?payload.reason, "benchmark state");
        self.shared.events.publish(&ServerFrame::BenchmarkState {
            payload: payload.clone(),
        });
        inner.last = payload;
    }

    /// Starts a run. `blocked` is why a stream or a recording needs the encoder now, if it does.
    /// Must run inside a Tokio runtime.
    pub(crate) fn start(&self, blocked: Option<&'static str>) -> Result<(), ErrorPayload> {
        let mut inner = lock(&self.shared.inner);
        if inner.active.is_some() {
            return Err(refused("benchmark_active"));
        }
        if let Some(reason) = blocked {
            return Err(refused(reason));
        }
        inner.generation += 1;
        let generation = inner.generation;
        let cancel = Arc::new(CancelFlag::new());
        let first = RENDER_SIZES[0];
        self.publish(
            &mut inner,
            BenchmarkStatePayload {
                state: BenchmarkState::Running,
                progress: Some(BenchmarkProgress {
                    index: 1,
                    total: total_steps(self.shared.encoders.len()),
                    kind: BenchmarkKind::Render,
                    encoder: None,
                    width: first.0,
                    height: first.1,
                }),
                reason: None,
                result: None,
            },
        );
        let task = tokio::spawn(run(self.clone(), generation, Arc::clone(&cancel)));
        let watchdog = tokio::spawn(watch_limits(
            Arc::clone(&self.shared.events),
            Arc::clone(&cancel),
            LIMIT,
        ));
        inner.active = Some(Active {
            generation,
            cancel,
            task: Some(task),
            watchdog: watchdog.abort_handle(),
        });
        Ok(())
    }

    /// Ends the run, if one goes on, and returns once its encoder process has exited, or after
    /// [`STOP_WAIT`]. The end is published before this returns. `reason` is the `reason` of the
    /// `cancelled` state, unless an earlier cause already ended the run.
    pub(crate) async fn stop(&self, reason: &'static str) {
        let (generation, flag, task) = {
            let mut inner = lock(&self.shared.inner);
            let Some(active) = inner.active.as_mut() else {
                return;
            };
            active.cancel.cancel(reason);
            (active.generation, Arc::clone(&active.cancel), active.task.take())
        };
        if let Some(mut task) = task
            && tokio::time::timeout(STOP_WAIT, &mut task).await.is_err()
        {
            // Dropping its futures kills the process and tells the blocking steps to stop.
            tracing::warn!("the benchmark did not stop in time; dropping it");
            task.abort();
            let _ = task.await;
            self.shared.speeds.release().await;
        }
        // The run publishes its own end. When it could not, this does.
        self.finish(generation, &Outcome::Cancelled, flag.reason());
    }

    /// Publishes how run `generation` ended, once.
    fn finish(&self, generation: u64, outcome: &Outcome, reason: Option<&'static str>) {
        let mut inner = lock(&self.shared.inner);
        if inner.generation != generation || inner.last.state != BenchmarkState::Running {
            return;
        }
        let payload = match outcome {
            Outcome::Completed(result) => BenchmarkStatePayload {
                result: Some(result.clone()),
                ..state_only(BenchmarkState::Completed)
            },
            Outcome::Failed(reason) => BenchmarkStatePayload {
                reason: Some((*reason).to_owned()),
                ..state_only(BenchmarkState::Failed)
            },
            Outcome::Cancelled => match reason.unwrap_or("user") {
                reason @ "timed_out" => BenchmarkStatePayload {
                    reason: Some(reason.to_owned()),
                    ..state_only(BenchmarkState::Failed)
                },
                reason => BenchmarkStatePayload {
                    reason: Some(reason.to_owned()),
                    ..state_only(BenchmarkState::Cancelled)
                },
            },
        };
        self.publish(&mut inner, payload);
        if let Some(active) = inner.active.take() {
            active.watchdog.abort();
        }
    }

    /// Tells every tab which step starts, once.
    fn progress(&self, generation: u64, progress: BenchmarkProgress) {
        let mut inner = lock(&self.shared.inner);
        if inner.generation != generation || inner.last.state != BenchmarkState::Running {
            return;
        }
        if inner.last.progress.as_ref() == Some(&progress) {
            return;
        }
        self.publish(
            &mut inner,
            BenchmarkStatePayload {
                progress: Some(progress),
                ..state_only(BenchmarkState::Running)
            },
        );
    }

    /// Runs `command`, or passes it on to the session. `blocked` says why a stream or a recording
    /// needs the encoder, and is read only for `benchmark.start`.
    ///
    /// `stream.start`, `stream.resume` and `recording.start` end a running benchmark and wait for
    /// its encoder process to exit before `pass_on` runs, so a stream or a recording never meets
    /// the benchmark's encoder, and an invalid command still gets the session's own error.
    pub(crate) async fn handle<Next, Fut>(
        &self,
        command: ClientFrame,
        blocked: impl FnOnce() -> Option<&'static str>,
        pass_on: Next,
    ) -> Result<(), ErrorPayload>
    where
        Next: FnOnce(ClientFrame) -> Fut,
        Fut: Future<Output = Result<(), ErrorPayload>>,
    {
        match command {
            ClientFrame::BenchmarkStart { .. } => self.start(blocked()),
            ClientFrame::BenchmarkCancel { .. } => {
                self.stop("user").await;
                Ok(())
            }
            ClientFrame::StreamStart { .. } | ClientFrame::StreamResume { .. } => {
                self.stop("stream_started").await;
                pass_on(command).await
            }
            ClientFrame::RecordingStart { .. } => {
                self.stop("recording_started").await;
                pass_on(command).await
            }
            other => pass_on(other).await,
        }
    }
}

/// The task of one run.
async fn run(benchmark: Benchmark, generation: u64, flag: Arc<CancelFlag>) {
    let cancel = flag.subscribe();
    let report = |progress| benchmark.progress(generation, progress);
    let outcome = measure(
        &*benchmark.shared.speeds,
        &benchmark.shared.encoders,
        &cancel,
        &report,
        &*benchmark.shared.clock,
    )
    .await;
    benchmark.shared.speeds.release().await;
    benchmark.finish(generation, &outcome, flag.reason());
}

/// Ends the run when it takes too long, or when no Studio is left to see it.
async fn watch_limits(events: Arc<dyn Events>, flag: Arc<CancelFlag>, limit: Duration) {
    let deadline = Instant::now() + limit;
    let mut empty_since: Option<Instant> = None;
    let mut ticks = tokio::time::interval(WATCH_EVERY);
    let mut done = flag.subscribe();
    loop {
        tokio::select! {
            () = tokio::time::sleep_until(deadline) => {
                flag.cancel("timed_out");
                return;
            }
            _ = ticks.tick() => {
                if events.clients() == 0 {
                    let since = *empty_since.get_or_insert_with(Instant::now);
                    if since.elapsed() >= NO_CLIENTS_GRACE {
                        flag.cancel("no_clients");
                        return;
                    }
                } else {
                    empty_since = None;
                }
            }
            () = cancelled(&mut done) => return,
        }
    }
}

fn sample(size: (u32, u32), fps: f64) -> SpeedSample {
    SpeedSample {
        width: size.0,
        height: size.1,
        fps,
    }
}

/// The steps of one run, counted.
struct Steps<'a> {
    speeds: &'a dyn Speeds,
    cancel: &'a watch::Receiver<bool>,
    report: &'a (dyn Fn(BenchmarkProgress) + Sync),
    total: u32,
    index: u32,
}

impl Steps<'_> {
    /// Counts the next step and tells every tab about it.
    fn announce(&mut self, kind: BenchmarkKind, encoder: Option<&str>, size: (u32, u32)) {
        self.index += 1;
        (self.report)(BenchmarkProgress {
            index: self.index,
            total: self.total,
            kind,
            encoder: encoder.map(str::to_owned),
            width: size.0,
            height: size.1,
        });
    }

    /// The renderer at each size. `Err` when the run was cancelled.
    async fn render(&mut self) -> Result<(Vec<SpeedSample>, String), Outcome> {
        let (mut samples, mut adapter) = (Vec::new(), String::new());
        for size in RENDER_SIZES {
            self.announce(BenchmarkKind::Render, None, size);
            match self.speeds.render(size, self.cancel.clone()).await {
                Ok(rendered) => {
                    samples.push(sample(size, rendered.fps));
                    adapter = rendered.adapter;
                }
                Err(StepError::Cancelled) => return Err(Outcome::Cancelled),
                Err(error) => tracing::warn!(?size, error = %error.text(), "the renderer gave no number"),
            }
        }
        self.speeds.release().await;
        Ok((samples, adapter))
    }

    /// Makes the pictures for `size`, runs each of `ids` on them, and frees them. One answer for
    /// each encoder. `Err` when the run was cancelled.
    async fn encode(&mut self, size: (u32, u32), ids: &[&str]) -> Result<Vec<Result<f64, StepError>>, Outcome> {
        let prepared = match self.speeds.prepare(size, self.cancel.clone()).await {
            Ok(()) => Ok(()),
            Err(StepError::Cancelled) => return Err(Outcome::Cancelled),
            Err(error) => Err(error.text()),
        };
        let mut answers = Vec::new();
        for id in ids {
            let answer = match &prepared {
                Ok(()) => {
                    self.announce(BenchmarkKind::Encode, Some(id), size);
                    self.speeds.encode(id, bitrate_kbps(size), self.cancel.clone()).await
                }
                Err(text) => {
                    self.index += 1;
                    Err(StepError::Failed(text.clone()))
                }
            };
            if answer == Err(StepError::Cancelled) {
                return Err(Outcome::Cancelled);
            }
            if let Err(error) = &answer {
                tracing::warn!(encoder = %id, size = ?size, error = %error.text(), "the encoder gave no number");
            }
            answers.push(answer);
        }
        self.speeds.release().await;
        Ok(answers)
    }
}

/// The measurement itself: the renderer at two sizes, then each encoder at the first size, then
/// each at a second one that depends on its speed. One ring of pictures lives at a time.
async fn measure(
    speeds: &dyn Speeds,
    encoders: &[EncoderInfo],
    cancel: &watch::Receiver<bool>,
    report: &(dyn Fn(BenchmarkProgress) + Sync),
    clock: &(dyn Fn() -> String + Sync),
) -> Outcome {
    let mut steps = Steps {
        speeds,
        cancel,
        report,
        total: total_steps(encoders.len()),
        index: 0,
    };
    let (render, adapter) = match steps.render().await {
        Ok(rendered) => rendered,
        Err(outcome) => return outcome,
    };
    if render.is_empty() {
        return Outcome::Failed("render_failed");
    }

    let mut results: Vec<EncoderSpeed> = encoders
        .iter()
        .map(|encoder| EncoderSpeed {
            id: encoder.id.clone(),
            samples: Vec::new(),
            error: None,
        })
        .collect();
    let ids: Vec<&str> = encoders.iter().map(|encoder| encoder.id.as_str()).collect();
    let first = match steps.encode(FIRST, &ids).await {
        Ok(answers) => answers,
        Err(outcome) => return outcome,
    };
    let (mut larger, mut smaller) = (Vec::new(), Vec::new());
    for (position, answer) in first.into_iter().enumerate() {
        match answer {
            Ok(fps) => {
                results[position].samples.push(sample(FIRST, fps));
                let group = if fps >= FAST_FPS { &mut larger } else { &mut smaller };
                group.push(position);
            }
            Err(error) => {
                results[position].error = Some(error.text());
                // It has no second step. Its place is counted, so the last step is the total.
                steps.index += 1;
            }
        }
    }

    for (size, group) in [(LARGER, larger), (SMALLER, smaller)] {
        if group.is_empty() {
            continue;
        }
        let ids: Vec<&str> = group.iter().map(|position| ids[*position]).collect();
        let answers = match steps.encode(size, &ids).await {
            Ok(answers) => answers,
            Err(outcome) => return outcome,
        };
        for (position, answer) in group.into_iter().zip(answers) {
            match answer {
                Ok(fps) => results[position].samples.push(sample(size, fps)),
                Err(error) => {
                    results[position].error.get_or_insert_with(|| error.text());
                }
            }
        }
    }

    if results.iter().all(|encoder| encoder.samples.is_empty()) {
        return Outcome::Failed("encoders_failed");
    }
    Outcome::Completed(BenchmarkResult {
        measured_at: clock(),
        adapter,
        render,
        encoders: results,
    })
}

/// Sets a flag when dropped, so a blocking step stops when its future is dropped.
struct StopOnDrop(Arc<AtomicBool>);

impl Drop for StopOnDrop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

/// Waits for a blocking step, and tells it to stop when `cancel` fires.
async fn blocking<T: Send + 'static>(
    mut cancel: watch::Receiver<bool>,
    work: impl FnOnce(&AtomicBool) -> T + Send + 'static,
) -> Result<T, StepError> {
    let flag = Arc::new(AtomicBool::new(false));
    let _stop = StopOnDrop(Arc::clone(&flag));
    let mut job = tokio::task::spawn_blocking({
        let flag = Arc::clone(&flag);
        move || work(&flag)
    });
    let joined = tokio::select! {
        joined = &mut job => joined,
        () = cancelled(&mut cancel) => {
            flag.store(true, Ordering::Relaxed);
            job.await
        }
    };
    joined.map_err(|error| StepError::Failed(format!("the measurement stopped: {error}")))
}

/// The real thing: the renderer's `RenderBench` and `ffmpeg`.
pub(crate) struct FfmpegSpeeds {
    ffmpeg: PathBuf,
    /// `--gpu`.
    gpu: Option<String>,
    render: Arc<Mutex<Option<RenderBench>>>,
    ring: Arc<Mutex<Option<Arc<BenchFrames>>>>,
}

impl FfmpegSpeeds {
    pub(crate) fn new(ffmpeg: PathBuf, gpu: Option<String>) -> Self {
        Self {
            ffmpeg,
            gpu,
            render: Arc::default(),
            ring: Arc::default(),
        }
    }
}

impl Speeds for FfmpegSpeeds {
    fn render(&self, size: (u32, u32), cancel: watch::Receiver<bool>) -> Step<Result<Rendered, StepError>> {
        let (slot, gpu) = (Arc::clone(&self.render), self.gpu.clone());
        Box::pin(async move {
            let done = blocking(cancel, move |flag| -> Result<Rendered, RenderBenchError> {
                let kept = lock(&slot).take();
                let mut bench = match kept {
                    Some(bench) => bench,
                    None => RenderBench::open(gpu.as_deref())?,
                };
                let fps = bench.fps(size, RENDER_WINDOW, flag);
                let adapter = bench.adapter().to_owned();
                if fps.is_ok() && !flag.load(Ordering::Relaxed) {
                    *lock(&slot) = Some(bench);
                }
                // A cancelled or failed device is dropped here, on the blocking thread.
                fps.map(|fps| Rendered { fps, adapter })
            })
            .await?;
            done.map_err(|error| match error {
                RenderBenchError::Cancelled => StepError::Cancelled,
                other => StepError::Failed(other.to_string()),
            })
        })
    }

    fn prepare(&self, size: (u32, u32), cancel: watch::Receiver<bool>) -> Step<Result<(), StepError>> {
        let slot = Arc::clone(&self.ring);
        Box::pin(async move {
            let made = blocking(cancel, move |flag| {
                // The old pictures go first, so two rings are never alive together.
                drop(lock(&slot).take());
                let ring = BenchFrames::generate_until(size.0, size.1, flag)?;
                *lock(&slot) = Some(Arc::new(ring));
                Some(())
            })
            .await?;
            made.ok_or(StepError::Cancelled)
        })
    }

    fn encode(&self, encoder: &str, bitrate_kbps: u32, cancel: watch::Receiver<bool>) -> Step<Result<f64, StepError>> {
        let ring = lock(&self.ring).clone();
        let (ffmpeg, encoder) = (self.ffmpeg.clone(), encoder.to_owned());
        Box::pin(async move {
            let Some(ring) = ring else {
                return Err(StepError::Failed("there are no pictures to encode".to_owned()));
            };
            encoder_fps(&ffmpeg, &encoder, ring, bitrate_kbps, BenchTiming::default(), cancel)
                .await
                .map_err(|error| match error {
                    BenchError::Cancelled => StepError::Cancelled,
                    BenchError::TimedOut => StepError::TimedOut,
                    BenchError::Failed(text) => StepError::Failed(text),
                })
        })
    }

    fn release(&self) -> Step<()> {
        let (render, ring) = (Arc::clone(&self.render), Arc::clone(&self.ring));
        Box::pin(async move {
            // Dropping a GPU device and 100 MB of pictures is not for an async thread.
            let _ = tokio::task::spawn_blocking(move || {
                drop(lock(&render).take());
                drop(lock(&ring).take());
            })
            .await;
        })
    }
}

#[cfg(test)]
mod tests;
