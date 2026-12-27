//! The Program loop: draws the Program scene on its own clock and publishes frames (D5).
//!
//! The loop runs on an OS thread because `wgpu` waits for the GPU by blocking. It reads the
//! document and the Program scene from the session's [`ProgramView`], draws one frame per tick
//! of the output profile's [`Rate`], and puts every frame on the [`FrameBus`]. It sleeps
//! while nobody subscribes to the bus, so an idle Bridge does not keep the GPU busy.

use std::any::Any;
use std::collections::{HashMap, HashSet, VecDeque};
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use bridge_contract::{SceneId, SourceError, SourceId, SourceRecovered, source_error_code};
use bridge_platform::{LiveSource, MediaClock, Subscription};
use bridge_project::{Asset, ElementKind, Rate, Scene, SourceBacked};
use bridge_session::{LoadedProject, ProgramView};
use tokio::sync::{mpsc, watch};

use crate::geometry::Size;
use crate::gpu::{Compositor, Frame, RenderError};
use crate::layout::{Background, DrawList, layout};
use crate::live::LiveReport;
use crate::scene_preview::{HOLD, ScenePreviewLoop, TickTimes};
use crate::textures::TextureStatus;
use crate::transition::TransitionTracker;

/// How long the loop waits before looking again when no document is loaded.
const IDLE_POLL: Duration = Duration::from_millis(50);

/// The last part of the wait for a deadline, which [`Loop::sleep_until`] measures with a finer timer.
/// A `Condvar` on Windows follows the system timer and can wake 15.6 ms late.
const FINE_WAIT: Duration = Duration::from_millis(20);

/// How long that part sleeps before it looks at the demand again.
const FINE_SLICE: Duration = Duration::from_millis(2);

/// How often a sleeping renderer looks at the document for sources the scene no longer shows.
const PRUNE_POLL: Duration = Duration::from_millis(250);

/// How many publications the bus remembers. The GPU often gives two frames back at once, so at
/// 60 fps this covers a consumer that wakes 33 ms late.
const RECENT_FRAMES: usize = 4;

/// Newest Program frame, for every consumer. Most consumers take the newest frame. The frame
/// writer needs every frame: the bus remembers the last [`RECENT_FRAMES`] for
/// [`FrameSubscription::take_new`]. Nothing else queues, and a slow consumer never holds the loop.
#[derive(Debug, Clone)]
pub struct FrameBus {
    frames: watch::Sender<Option<Arc<Frame>>>,
    recent: Arc<Mutex<Recent>>,
    /// Downscaled copy for `GET /program.mjpeg`.
    preview: watch::Sender<Option<Arc<Frame>>>,
    /// Downscaled picture of the previewed scene, for `GET /preview.mjpeg`.
    scene_preview: watch::Sender<Option<Arc<Frame>>>,
    demand: Arc<Demand>,
}

/// The last frames on the bus, oldest first.
#[derive(Debug, Default)]
struct Recent {
    /// Frames published since the start. The last one in `frames` is number `published - 1`.
    published: u64,
    frames: VecDeque<Arc<Frame>>,
}

impl Recent {
    /// The number of the oldest frame in `frames`.
    fn first(&self) -> u64 {
        self.published - self.frames.len() as u64
    }
}

fn lock_recent(recent: &Mutex<Recent>) -> MutexGuard<'_, Recent> {
    recent.lock().unwrap_or_else(PoisonError::into_inner)
}

#[derive(Debug, Default)]
struct Demand {
    state: Mutex<DemandState>,
    changed: Condvar,
}

#[derive(Debug, Default)]
struct DemandState {
    consumers: usize,
    /// A stream or a recording is on, also a paused one: the sources stay open without consumers.
    keep_sources: bool,
    shutdown: bool,
    /// Open preview clients, `(id, width)`.
    previews: Vec<(u64, u32)>,
    /// Open clients of the scene preview, `(id, width)`.
    scene_previews: Vec<(u64, u32)>,
    /// When the last client of the scene preview left, `None` while there is one or never was.
    scene_left: Option<Instant>,
    next_preview: u64,
}

impl Demand {
    fn lock(&self) -> MutexGuard<'_, DemandState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn update(&self, change: impl FnOnce(&mut DemandState)) {
        change(&mut self.lock());
        self.changed.notify_all();
    }
}

impl Default for FrameBus {
    fn default() -> Self {
        Self::new()
    }
}

impl FrameBus {
    /// An empty bus with no consumers.
    pub fn new() -> Self {
        Self {
            frames: watch::Sender::new(None),
            recent: Arc::default(),
            preview: watch::Sender::new(None),
            scene_preview: watch::Sender::new(None),
            demand: Arc::default(),
        }
    }

    /// Starts consuming: the loop draws while at least one subscription is alive.
    pub fn subscribe(&self) -> FrameSubscription {
        self.demand.update(|state| state.consumers += 1);
        FrameSubscription {
            frames: self.frames.subscribe(),
            recent: Arc::clone(&self.recent),
            taken: lock_recent(&self.recent).first(),
            demand: Arc::clone(&self.demand),
        }
    }

    /// Whether the sources of Program stay open while nobody consumes frames: a paused stream goes
    /// on where it was. Otherwise the sleeping renderer lets them go after a moment.
    pub fn keep_sources(&self, keep: bool) {
        self.demand.update(|state| state.keep_sources = keep);
    }

    /// Live subscriptions.
    pub fn consumers(&self) -> usize {
        self.demand.lock().consumers
    }

    /// The newest frame, `None` while the loop sleeps or has not drawn yet.
    pub fn latest(&self) -> Option<Arc<Frame>> {
        self.frames.borrow().clone()
    }

    /// Puts `frame` on the bus, or clears the bus. The loop calls it, and tests.
    #[doc(hidden)]
    pub fn publish(&self, frame: Option<Arc<Frame>>) {
        // `recent` goes first: a consumer that `frames` wakes always finds the frame there.
        // What leaves is freed after the lock is released.
        let _gone = {
            let mut recent = lock_recent(&self.recent);
            if let Some(frame) = &frame {
                recent.published += 1;
                recent.frames.push_back(Arc::clone(frame));
                let over = recent.frames.len().saturating_sub(RECENT_FRAMES);
                recent.frames.drain(..over).collect()
            } else {
                std::mem::take(&mut recent.frames)
            }
        };
        self.frames.send_replace(frame);
    }

    /// Publishes the downscaled frame the monitor encodes.
    pub fn publish_preview(&self, frame: Option<Arc<Frame>>) {
        self.preview.send_replace(frame);
    }

    /// Publishes the picture of the previewed scene.
    pub fn publish_scene_preview(&self, frame: Option<Arc<Frame>>) {
        self.scene_preview.send_replace(frame);
    }

    /// Starts a monitor client: the renderer draws, and the preview is at least `width` wide.
    pub fn open_preview(&self, width: u32) -> PreviewSubscription {
        self.open(width, false)
    }

    /// Starts a client of the scene preview: the renderer draws Program and the chosen scene, the
    /// latter at least `width` wide.
    pub fn open_scene_preview(&self, width: u32) -> PreviewSubscription {
        self.open(width, true)
    }

    fn open(&self, width: u32, scene: bool) -> PreviewSubscription {
        let subscription = self.subscribe();
        let id = {
            let mut state = self.demand.lock();
            let id = state.next_preview;
            state.next_preview = state.next_preview.wrapping_add(1);
            if scene {
                state.scene_previews.push((id, width));
                state.scene_left = None;
            } else {
                state.previews.push((id, width));
            }
            id
        };
        let frames = if scene { &self.scene_preview } else { &self.preview };
        PreviewSubscription {
            frames: frames.subscribe(),
            subscription,
            id,
            scene,
            demand: Arc::clone(&self.demand),
        }
    }

    /// Widest open monitor, or `0` when nobody is watching.
    pub fn preview_width(&self) -> u32 {
        widest(&self.demand.lock().previews)
    }

    /// The widest open client of the scene preview, or `0` when there is none, and when the last
    /// one left.
    pub(crate) fn scene_preview_demand(&self) -> (u32, Option<Instant>) {
        let state = self.demand.lock();
        (widest(&state.scene_previews), state.scene_left)
    }
}

fn widest(clients: &[(u64, u32)]) -> u32 {
    clients.iter().map(|(_, width)| *width).max().unwrap_or(0)
}

/// One `GET /program.mjpeg` or `GET /preview.mjpeg` client. Dropping it lets the renderer sleep when it was the last consumer.
#[derive(Debug)]
pub struct PreviewSubscription {
    frames: watch::Receiver<Option<Arc<Frame>>>,
    #[expect(dead_code, reason = "dropping the subscription is what releases the renderer")]
    subscription: FrameSubscription,
    id: u64,
    /// A client of the scene preview.
    scene: bool,
    demand: Arc<Demand>,
}

impl PreviewSubscription {
    /// The newest preview, including one already seen. The monitor repeats it.
    pub fn latest(&self) -> Option<Arc<Frame>> {
        self.frames.borrow().clone()
    }
}

impl Drop for PreviewSubscription {
    fn drop(&mut self) {
        self.demand.update(|state| {
            if self.scene {
                state.scene_previews.retain(|(id, _)| *id != self.id);
                if state.scene_previews.is_empty() {
                    state.scene_left = Some(Instant::now());
                }
            } else {
                state.previews.retain(|(id, _)| *id != self.id);
            }
        });
    }
}

/// A consumer of the [`FrameBus`]. Dropping it lets the loop sleep when it was the last one.
#[derive(Debug)]
pub struct FrameSubscription {
    frames: watch::Receiver<Option<Arc<Frame>>>,
    recent: Arc<Mutex<Recent>>,
    /// Frames before this number were taken with [`take_new`](Self::take_new).
    taken: u64,
    demand: Arc<Demand>,
}

impl FrameSubscription {
    /// The newest frame, marking it seen.
    pub fn latest(&mut self) -> Option<Arc<Frame>> {
        self.frames.borrow_and_update().clone()
    }

    /// The frames published since the last call, oldest first, marking them seen. A consumer that
    /// was away for more than [`RECENT_FRAMES`] publications gets the newest of them.
    pub fn take_new(&mut self) -> Vec<Arc<Frame>> {
        self.frames.borrow_and_update();
        let recent = lock_recent(&self.recent);
        let seen = usize::try_from(self.taken.saturating_sub(recent.first())).unwrap_or(usize::MAX);
        self.taken = recent.published;
        recent.frames.iter().skip(seen).cloned().collect()
    }

    /// Waits for a frame newer than the last one seen. `false` when the bus is gone.
    pub async fn changed(&mut self) -> bool {
        self.frames.changed().await.is_ok()
    }
}

impl Drop for FrameSubscription {
    fn drop(&mut self) {
        self.demand
            .update(|state| state.consumers = state.consumers.saturating_sub(1));
    }
}

/// Counters for `runtime.stats`. They only grow; the sampler takes differences.
#[derive(Debug, Clone, Default)]
pub struct ProgramStats {
    counters: Arc<Counters>,
    live: Arc<Mutex<Vec<(SourceId, LiveSource)>>>,
}

#[derive(Debug, Default)]
struct Counters {
    frames: AtomicU64,
    late: AtomicU64,
    resets: AtomicU64,
    transitions: AtomicU64,
    lost: AtomicBool,
    preview_frames: AtomicU64,
    preview_skipped: AtomicU64,
}

impl ProgramStats {
    /// Frames put on the bus since the start.
    pub fn frames(&self) -> u64 {
        self.counters.frames.load(Ordering::Relaxed)
    }

    /// Pictures of the previewed scene published since the start.
    pub fn preview_frames(&self) -> u64 {
        self.counters.preview_frames.load(Ordering::Relaxed)
    }

    /// Passes of the scene preview left out for Program's sake, since the start.
    pub fn preview_skipped(&self) -> u64 {
        self.counters.preview_skipped.load(Ordering::Relaxed)
    }

    pub(crate) fn count_preview_frame(&self) {
        self.counters.preview_frames.fetch_add(1, Ordering::Relaxed);
    }

    pub(crate) fn count_preview_skip(&self) {
        self.counters.preview_skipped.fetch_add(1, Ordering::Relaxed);
    }

    /// The live sources the Program scene shows now, with their sessions.
    pub fn live_sources(&self) -> Vec<(SourceId, LiveSource)> {
        self.live.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// Ticks skipped because drawing took longer than a frame (`renderLateFrames`). The time
    /// Program spends without a GPU device counts too.
    pub fn late_frames(&self) -> u64 {
        self.counters.late.load(Ordering::Relaxed)
    }

    /// Fades started since the renderer began.
    pub fn transitions(&self) -> u64 {
        self.counters.transitions.load(Ordering::Relaxed)
    }

    /// Times the renderer was rebuilt on a new GPU device (D12).
    pub fn device_resets(&self) -> u64 {
        self.counters.resets.load(Ordering::Relaxed)
    }

    /// Whether the renderer is without a GPU device now.
    pub fn device_lost(&self) -> bool {
        self.counters.lost.load(Ordering::Relaxed)
    }
}

/// Rebuilds the renderer after its GPU device was lost (D12).
pub trait Rebuild: Send {
    /// The device is lost. Runs once per loss, before the first [`rebuild`](Self::rebuild).
    fn lost(&mut self) {}

    /// A new compositor for frames of `logical` size. `attempt` counts from 1 for each loss.
    fn rebuild(&mut self, logical: Size, attempt: u32) -> Result<Compositor, RenderError>;
}

impl<F> Rebuild for F
where
    F: FnMut(Size, u32) -> Result<Compositor, RenderError> + Send,
{
    fn rebuild(&mut self, logical: Size, attempt: u32) -> Result<Compositor, RenderError> {
        self(logical, attempt)
    }
}

/// Waits between tries to rebuild the renderer: the first try is at once, then these, the last
/// one repeating (D12).
pub const RECOVERY_DELAYS: [Duration; 4] = [
    Duration::from_secs(1),
    Duration::from_secs(2),
    Duration::from_secs(5),
    Duration::from_secs(10),
];

/// A device lost again this soon after a rebuild keeps counting tries, so a device that never
/// holds does not make the loop spin.
const LOST_AGAIN: Duration = Duration::from_secs(5);

/// What the loop reports to, and how it recovers.
#[derive(Default)]
pub struct ProgramHooks {
    /// Source problems, as `source.error` and `source.recovered`.
    pub events: Option<mpsc::UnboundedSender<SourceEvent>>,
    /// Builds a new compositor after the device was lost. Without it Program stays on its last
    /// frame until Bridge restarts.
    pub rebuild: Option<Box<dyn Rebuild>>,
    /// Waits between tries, [`RECOVERY_DELAYS`] when `None`. Tests pass shorter ones.
    pub delays: Option<Vec<Duration>>,
    /// The scene the scene preview shows. Only the renderer reads it: the mixer must not know of
    /// it. Without it there is no scene preview.
    pub preview_scene: Option<watch::Receiver<Option<SceneId>>>,
    /// Makes the next pass of the scene preview panic. For tests.
    #[doc(hidden)]
    pub preview_fault: Option<Arc<AtomicBool>>,
}

impl std::fmt::Debug for ProgramHooks {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ProgramHooks")
            .field("events", &self.events.is_some())
            .field("rebuild", &self.rebuild.is_some())
            .field("delays", &self.delays)
            .field("preview_scene", &self.preview_scene.is_some())
            .finish_non_exhaustive()
    }
}

/// What the loop tells Studio about sources, as `source.error` and `source.recovered`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SourceEvent {
    /// A source cannot draw.
    Error(SourceError),
    /// A source that failed draws again.
    Recovered(SourceRecovered),
}

/// Sends each source problem once per cause and document revision, and its recovery (D7).
#[derive(Debug, Default)]
struct SourceReports {
    events: Option<mpsc::UnboundedSender<SourceEvent>>,
    reported: HashMap<SourceId, (String, u64)>,
}

impl SourceReports {
    fn failed(&mut self, error: SourceError, revision: u64) {
        let cause = (error.code.clone(), revision);
        if self.reported.get(&error.source_id) == Some(&cause) {
            return;
        }
        tracing::warn!(source = %error.source_id, code = %error.code, "{}", error.message);
        self.reported.insert(error.source_id.clone(), cause);
        self.send(SourceEvent::Error(error));
    }

    fn drawing(&mut self, source_id: &SourceId) {
        if self.reported.remove(source_id).is_some() {
            tracing::info!(source = %source_id, "source draws again");
            self.send(SourceEvent::Recovered(SourceRecovered {
                source_id: source_id.clone(),
            }));
        }
    }

    fn send(&self, event: SourceEvent) {
        if let Some(events) = &self.events {
            let _ = events.send(event);
        }
    }
}

/// The running loop. Dropping it stops the thread and waits for it.
#[derive(Debug)]
pub struct ProgramRenderer {
    demand: Arc<Demand>,
    stats: ProgramStats,
    thread: Option<JoinHandle<()>>,
}

impl ProgramRenderer {
    /// Starts the loop on its own thread.
    pub fn spawn(compositor: Compositor, view: watch::Receiver<ProgramView>, bus: FrameBus) -> std::io::Result<Self> {
        Self::spawn_with(compositor, view, bus, ProgramHooks::default())
    }

    /// [`spawn`](Self::spawn), reporting source problems on `events`.
    pub fn spawn_with_events(
        compositor: Compositor,
        view: watch::Receiver<ProgramView>,
        bus: FrameBus,
        events: Option<mpsc::UnboundedSender<SourceEvent>>,
    ) -> std::io::Result<Self> {
        Self::spawn_with(
            compositor,
            view,
            bus,
            ProgramHooks {
                events,
                ..ProgramHooks::default()
            },
        )
    }

    /// [`spawn`](Self::spawn) with reports and the rebuild after a lost GPU device.
    pub fn spawn_with(
        compositor: Compositor,
        view: watch::Receiver<ProgramView>,
        bus: FrameBus,
        hooks: ProgramHooks,
    ) -> std::io::Result<Self> {
        let stats = ProgramStats::default();
        let demand = Arc::clone(&bus.demand);
        let program = Loop {
            compositor: Some(Box::new(compositor)),
            recovery: None,
            rebuild: hooks.rebuild,
            delays: hooks
                .delays
                .filter(|delays| !delays.is_empty())
                .unwrap_or_else(|| RECOVERY_DELAYS.to_vec()),
            held: Vec::new(),
            rebuilt_at: None,
            pending_loss: None,
            view,
            bus,
            stats: stats.clone(),
            failing: false,
            transitions: TransitionTracker::default(),
            reports: SourceReports {
                events: hooks.events,
                reported: HashMap::new(),
            },
            preview: ScenePreviewLoop::new(hooks.preview_scene, hooks.preview_fault),
            preview_held: false,
            idle: false,
        };
        let thread = std::thread::Builder::new()
            .name("program-output".to_owned())
            .spawn(move || program.run())?;
        Ok(Self {
            demand,
            stats,
            thread: Some(thread),
        })
    }

    /// Counters for `runtime.stats`.
    pub fn stats(&self) -> &ProgramStats {
        &self.stats
    }
}

impl Drop for ProgramRenderer {
    fn drop(&mut self) {
        self.demand.update(|state| state.shutdown = true);
        if let Some(thread) = self.thread.take()
            && thread.join().is_err()
        {
            tracing::error!("Program Output thread panicked");
        }
    }
}

/// Where the clock stands for the current profile.
#[derive(Debug, Clone, Copy)]
struct Clock {
    rate: Rate,
    size: Size,
    start: Instant,
    next: u64,
}

/// The loop without a GPU device, waiting to rebuild it.
#[derive(Debug, Clone, Copy)]
struct Recovery {
    since: Instant,
    /// Tries made for this loss.
    attempt: u32,
    next_try: Instant,
}

struct Loop {
    /// `None` while the device is lost.
    compositor: Option<Box<Compositor>>,
    recovery: Option<Recovery>,
    rebuild: Option<Box<dyn Rebuild>>,
    delays: Vec<Duration>,
    /// Subscriptions of a lost compositor, kept until the new one has subscribed, so no session
    /// drops to zero consumers and closes meanwhile (D6).
    held: Vec<Subscription>,
    /// When the last rebuild finished, and after how many tries.
    rebuilt_at: Option<(Instant, u32)>,
    /// A loss found while waiting for consumers, handled on the next tick.
    pending_loss: Option<String>,
    view: watch::Receiver<ProgramView>,
    bus: FrameBus,
    stats: ProgramStats,
    /// A draw failed and was logged; the next failures stay quiet until one succeeds.
    failing: bool,
    /// Decides when a scene change fades.
    transitions: TransitionTracker,
    reports: SourceReports,
    /// The second draw, of a scene that is not on Program.
    preview: ScenePreviewLoop,
    /// Asleep, and the sources of the scene preview are still held.
    preview_held: bool,
    /// Asleep for longer than [`HOLD`] with nothing on air: Program's sources are let go.
    idle: bool,
}

/// When the tick due at `deadline` was due on the media clock, given that it is `now` (`media_now` on
/// that clock). A draw that starts late does not move it.
fn planned_ns(media_now: u64, now: Instant, deadline: Instant) -> u64 {
    let behind = now.saturating_duration_since(deadline);
    media_now.saturating_sub(u64::try_from(behind.as_nanos()).unwrap_or(0))
}

impl Loop {
    fn run(mut self) {
        let mut clock: Option<Clock> = None;
        loop {
            match self.wait_for_demand(clock.is_some()) {
                None => return,
                // The clock restarts after a sleep, or the sleep would count as late frames.
                Some(true) => clock = None,
                Some(false) => {}
            }
            let view = self.view.borrow().clone();
            let Some(project) = view.project.clone() else {
                clock = None;
                self.sleep(IDLE_POLL);
                continue;
            };
            let profile = &project.project.settings.output_profile;
            let rate = Rate::from_fps(profile.frame_rate);
            let size = Size::new(profile.width, profile.height);
            if let Some(why) = self.pending_loss.take() {
                self.enter_lost(&why, &view, project.revision);
            }
            // Without a device the bus keeps the last frame, and the encoder repeats it (D12).
            // The clock keeps running, so the gap shows in `renderLateFrames`.
            // A rebuild can take a while: the next pass reads the scene again before drawing.
            if self.compositor.is_none() {
                self.recover(size);
                continue;
            }
            let tick = match clock {
                Some(tick) if tick.rate == rate && tick.size == size => tick,
                _ => {
                    // A new clock has no frame before it to fade from.
                    self.transitions.reset();
                    Clock {
                        rate,
                        size,
                        start: Instant::now(),
                        next: 0,
                    }
                }
            };

            let deadline = tick.start + rate.frame_time(tick.next);
            if !self.sleep_until(deadline) {
                // Demand or shutdown changed while waiting: look again before drawing.
                clock = Some(tick);
                continue;
            }

            // The scene is read at the deadline, not before the wait, or a change made during
            // the wait would show one period late. The wait is not cut short by a change.
            let view = self.view.borrow().clone();
            let Some(project) = view.project.clone() else {
                clock = Some(tick);
                continue;
            };
            let profile = &project.project.settings.output_profile;
            if Rate::from_fps(profile.frame_rate) != rate || Size::new(profile.width, profile.height) != size {
                // The deadline is stale. The next pass starts a new clock, whose first tick is
                // due at once, so this cannot wait twice or spin.
                clock = Some(tick);
                continue;
            }

            // The decoders align to when this tick was due, not to when its draw begins.
            let planned = planned_ns(MediaClock::now_ns(), Instant::now(), deadline);
            let period = u64::try_from(rate.frame_time(1).as_nanos()).unwrap_or(0);
            if let Some(compositor) = self.compositor.as_deref_mut() {
                compositor.plan_tick(planned, period);
            }
            let drawn = catch_unwind(AssertUnwindSafe(|| {
                self.draw_tick(&view, &project, size, rate, tick.next, deadline)
            }));
            let lost = match drawn {
                Ok(Ok(())) => None,
                Ok(Err(why)) => Some(why),
                Err(panic) => Some(self.loss_after_panic(panic)),
            };
            if let Some(why) = lost {
                self.enter_lost(&why, &view, project.revision);
            } else if !self.failing
                && let Some(compositor) = self.compositor.as_deref_mut()
            {
                // Program's frame is out: what is left of the period is for the scene preview.
                let times = TickTimes {
                    at: deadline,
                    next: tick.start + rate.frame_time(tick.next + 1),
                };
                self.preview
                    .pass(compositor, &self.bus, &self.stats, &project.project, size, times);
            }

            // The frame whose period has started; ticks before it are late and skipped.
            let current = rate.frame_at(tick.start.elapsed());
            let next = (tick.next + 1).max(current);
            self.stats
                .counters
                .late
                .fetch_add(next - (tick.next + 1), Ordering::Relaxed);
            if next > tick.next + 1 {
                self.preview.program_was_late();
            }
            clock = Some(Clock { next, ..tick });
        }
    }

    /// Draws one frame and publishes it. `Err` says why the device cannot be used any more.
    fn draw_tick(
        &mut self,
        view: &ProgramView,
        project: &LoadedProject,
        size: Size,
        rate: Rate,
        seq: u64,
        deadline: Instant,
    ) -> Result<(), String> {
        let Some(compositor) = self.compositor.as_deref_mut() else {
            return Ok(());
        };
        if let Some(why) = compositor.device_problem() {
            return Err(why);
        }
        if compositor.logical() != size {
            compositor.resize(size);
            self.transitions.reset();
        }
        compositor.update_textures(project.revision);
        let preview = self.preview.pick(&self.bus, view, &project.project);
        self.preview.show(preview, compositor, &self.bus);
        let upload = self.preview.upload_due(deadline, compositor, &self.bus);
        compositor.update_live_with_preview(&project.project, view.scene(), preview, upload);
        // The new compositor holds the sessions now: the old subscriptions may go.
        self.held.clear();
        *self.stats.live.lock().unwrap_or_else(PoisonError::into_inner) = compositor.live_sources();
        let list = match view.scene() {
            Some(scene) => layout(&project.project, scene, size, &compositor.media_sizes()),
            None => DrawList {
                background: Background::None,
                items: Vec::new(),
            },
        };
        check_sources(compositor, &mut self.reports, &list, project.revision);
        compositor.request_preview(self.bus.preview_width());
        let (mix, started) = self.transitions.step(view, seq, 1000.0 / rate.as_f64());
        if started {
            self.stats.counters.transitions.fetch_add(1, Ordering::Relaxed);
        }
        match compositor.submit_mixed(&list, seq, mix) {
            Ok(frames) => {
                // A readback after a removal holds stale or zero pixels: it must not go out.
                if let Some(why) = compositor.device_problem() {
                    return Err(why);
                }
                self.failing = false;
                for frame in frames {
                    self.stats.counters.frames.fetch_add(1, Ordering::Relaxed);
                    self.bus.publish(Some(Arc::new(frame)));
                }
                if self.bus.preview_width() > 0
                    && let Some(preview) = compositor.take_preview()
                {
                    self.bus.publish_preview(Some(Arc::new(preview)));
                }
            }
            Err(error) => {
                if let Some(why) = compositor.device_problem() {
                    return Err(why);
                }
                if !self.failing {
                    tracing::error!(%error, "Program Output frame failed");
                }
                self.failing = true;
            }
        }
        Ok(())
    }

    /// Why a panic in a GPU call means the device is gone. wgpu panics in `poll` when waiting
    /// reports a lost device. A debug build without a device problem panics on: that is a bug.
    fn loss_after_panic(&self, panic: Box<dyn Any + Send>) -> String {
        let problem = self.compositor.as_deref().and_then(|compositor| {
            catch_unwind(AssertUnwindSafe(|| compositor.device_problem()))
                .ok()
                .flatten()
        });
        if let Some(why) = problem {
            return why;
        }
        if cfg!(debug_assertions) {
            resume_unwind(panic);
        }
        format!("a GPU call panicked: {}", panic_message(panic.as_ref()))
    }

    /// The device is lost: tells Studio, lets the compositor go, and starts the rebuild (D12).
    fn enter_lost(&mut self, why: &str, view: &ProgramView, revision: u64) {
        let now = Instant::now();
        self.stats.counters.lost.store(true, Ordering::Relaxed);
        self.preview.forget(&self.bus);
        if let Some(compositor) = self.compositor.take() {
            let live: Vec<SourceId> = compositor.live_sources().into_iter().map(|(id, _)| id).collect();
            self.report_lost(view, revision, &live);
            if let Ok(subscriptions) = catch_unwind(AssertUnwindSafe(move || compositor.abandon())) {
                self.held.extend(subscriptions);
            } else {
                tracing::warn!("letting go of the lost compositor panicked");
            }
        }
        if let Some(rebuild) = self.rebuild.as_mut()
            && catch_unwind(AssertUnwindSafe(|| rebuild.lost())).is_err()
        {
            tracing::warn!("preparing the rebuild panicked");
        }
        let attempt = match self.rebuilt_at {
            Some((at, attempt)) if now.saturating_duration_since(at) < LOST_AGAIN => attempt,
            _ => 0,
        };
        let next_try = if attempt == 0 { now } else { now + self.delay(attempt) };
        if self.rebuild.is_some() {
            tracing::error!(%why, "Program Output lost its GPU device; repeating the last frame while it is rebuilt");
        } else {
            tracing::error!(%why, "Program Output lost its GPU device and cannot rebuild it");
        }
        self.recovery = Some(Recovery {
            since: now,
            attempt,
            next_try,
        });
    }

    /// Tries to rebuild the compositor when it is due.
    fn recover(&mut self, size: Size) {
        let Some(mut recovery) = self.recovery else {
            return;
        };
        if self.rebuild.is_none() {
            self.sleep(Duration::from_secs(1));
            return;
        }
        let now = Instant::now();
        if now < recovery.next_try {
            self.sleep(recovery.next_try - now);
            return;
        }
        recovery.attempt += 1;
        let attempt = recovery.attempt;
        let built = self.rebuild.as_mut().map(|rebuild| {
            catch_unwind(AssertUnwindSafe(|| rebuild.rebuild(size, attempt)))
                .unwrap_or_else(|panic| Err(RenderError::Device(panic_message(panic.as_ref()))))
        });
        match built {
            Some(Ok(compositor)) => {
                let info = compositor.info();
                tracing::info!(
                    adapter = %info.adapter,
                    backend = %info.backend,
                    after_ms = recovery.since.elapsed().as_millis(),
                    attempt,
                    "Program Output is back on a new GPU device"
                );
                self.compositor = Some(Box::new(compositor));
                self.recovery = None;
                self.rebuilt_at = Some((Instant::now(), attempt));
                self.failing = false;
                // The held picture was on the old device.
                self.transitions.reset();
                self.stats.counters.resets.fetch_add(1, Ordering::Relaxed);
                self.stats.counters.lost.store(false, Ordering::Relaxed);
            }
            Some(Err(error)) => {
                let delay = self.delay(attempt);
                tracing::warn!(%error, attempt, next_in_ms = delay.as_millis(), "the GPU device could not be rebuilt yet");
                recovery.next_try = now + delay;
                self.recovery = Some(recovery);
            }
            None => {}
        }
    }

    /// The wait after `attempt` failed tries.
    fn delay(&self, attempt: u32) -> Duration {
        let index = usize::try_from(attempt.saturating_sub(1))
            .unwrap_or(usize::MAX)
            .min(self.delays.len() - 1);
        self.delays[index]
    }

    /// `source.error` `device_lost` for the live sources the Program scene shows. Each comes back
    /// with `source.recovered` once it draws on the new device.
    fn report_lost(&mut self, view: &ProgramView, revision: u64, live: &[SourceId]) {
        let Some(scene) = view.scene() else {
            return;
        };
        for element in scene.elements.iter().filter(|element| element.visibility) {
            let (ElementKind::Screen(SourceBacked { source_id, .. })
            | ElementKind::Camera(SourceBacked { source_id, .. })) = &element.kind
            else {
                continue;
            };
            if !live.contains(source_id) {
                continue;
            }
            self.reports.failed(
                SourceError {
                    source_id: source_id.clone(),
                    element_id: Some(element.id.to_string()),
                    asset_id: None,
                    code: source_error_code::DEVICE_LOST.to_owned(),
                    message: "the GPU was reset; the source returns with the renderer".to_owned(),
                },
                revision,
            );
        }
    }

    /// Blocks while nobody consumes. `None` on shutdown, else whether it slept.
    fn wait_for_demand(&mut self, was_drawing: bool) -> Option<bool> {
        let demand = Arc::clone(&self.bus.demand);
        let mut state = demand.lock();
        if state.consumers == 0 && !state.shutdown && was_drawing {
            drop(state);
            // Nobody to draw for: drop frames in flight and stale ones on the bus.
            self.flush();
            self.bus.publish(None);
            self.preview.forget(&self.bus);
            if let Some(compositor) = self.compositor.as_deref_mut() {
                compositor.request_scene_preview(0);
            }
            tracing::debug!("Program Output sleeps: no consumers");
            state = demand.lock();
        }
        let slept = state.consumers == 0;
        self.idle = false;
        let mut idle_since = Instant::now();
        if slept && !state.shutdown {
            // Let go of what the scene shown now no longer needs, so its sessions can close.
            drop(state);
            self.prune_live();
            state = demand.lock();
        }
        while state.consumers == 0 && !state.shutdown {
            state = demand
                .changed
                .wait_timeout(state, PRUNE_POLL)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
            // A document or scene sent while asleep: its old sources close without a draw. So do
            // the sources of the scene preview once its hold is over, and those of Program when
            // nothing is on air: nobody looks at the screen or the camera any more.
            let hold_over = self.preview_held && state.scene_left.is_none_or(|left| left.elapsed() >= HOLD);
            if state.keep_sources {
                idle_since = Instant::now();
            }
            let was_idle = std::mem::replace(&mut self.idle, idle_since.elapsed() >= HOLD);
            let went_idle = self.idle && !was_idle;
            if state.consumers == 0
                && !state.shutdown
                && (hold_over || went_idle || self.view.has_changed().unwrap_or(false))
            {
                drop(state);
                self.prune_live();
                state = demand.lock();
            }
        }
        (!state.shutdown).then_some(slept)
    }

    /// While asleep: releases the live sources the current scene does not show, and once `idle` all
    /// but those of the scene preview. It never subscribes to anything, and leaves a lost device and
    /// its recovery alone.
    fn prune_live(&mut self) {
        // Marks the view seen: the loop only reads it with `borrow`.
        let view = self.view.borrow_and_update().clone();
        let Some(project) = view.project.clone() else {
            return;
        };
        if self.idle {
            // The subscriptions of a lost compositor: the next one opens the sources again.
            self.held.clear();
        }
        if self.recovery.is_some() {
            return;
        }
        let scene = view.scene().filter(|_| !self.idle);
        let preview: Option<&Scene> = self.preview.pick(&self.bus, &view, &project.project);
        self.preview_held = preview.is_some();
        let Some(compositor) = self.compositor.as_deref_mut() else {
            return;
        };
        match catch_unwind(AssertUnwindSafe(|| {
            if compositor.device_problem().is_some() {
                return None;
            }
            compositor.prune_live_with_preview(&project.project, scene, preview);
            Some(compositor.live_sources())
        })) {
            Ok(Some(live)) => *self.stats.live.lock().unwrap_or_else(PoisonError::into_inner) = live,
            Ok(None) => {}
            Err(panic) => self.pending_loss = Some(self.loss_after_panic(panic)),
        }
    }

    /// Waits for the frames in flight, unless the device is gone.
    fn flush(&mut self) {
        let Some(compositor) = self.compositor.as_deref_mut() else {
            return;
        };
        if compositor.device_problem().is_some() {
            return;
        }
        match catch_unwind(AssertUnwindSafe(|| compositor.flush())) {
            Ok(Ok(_)) => {}
            Ok(Err(error)) => tracing::warn!(%error, "Program Output flush failed"),
            Err(panic) => self.pending_loss = Some(self.loss_after_panic(panic)),
        }
    }

    /// Sleeps until `deadline`. `false` when demand or shutdown changed meanwhile.
    ///
    /// The last [`FINE_WAIT`] is `thread::sleep` in slices: on Windows it uses a high-resolution
    /// timer, so the frames are drawn one period apart.
    fn sleep_until(&self, deadline: Instant) -> bool {
        let left = || deadline.saturating_duration_since(Instant::now());
        let state = || {
            let state = self.bus.demand.lock();
            (state.consumers == 0, state.shutdown)
        };
        let before = state();
        while left() > FINE_WAIT {
            if !self.sleep(left().saturating_sub(FINE_WAIT)) {
                return false;
            }
        }
        loop {
            let slice = left().min(FINE_SLICE);
            if slice.is_zero() {
                return true;
            }
            std::thread::sleep(slice);
            if state() != before {
                return false;
            }
        }
    }

    /// Sleeps up to `duration`. `false` when demand or shutdown changed meanwhile.
    fn sleep(&self, duration: Duration) -> bool {
        let state = self.bus.demand.lock();
        let (consumers, shutdown) = (state.consumers, state.shutdown);
        let (state, timeout) = self
            .bus
            .demand
            .changed
            .wait_timeout_while(state, duration, |state| {
                state.shutdown == shutdown && (state.consumers == 0) == (consumers == 0)
            })
            .unwrap_or_else(PoisonError::into_inner);
        drop(state);
        timeout.timed_out()
    }
}

/// The text of a panic payload.
pub(crate) fn panic_message(panic: &(dyn Any + Send)) -> String {
    panic
        .downcast_ref::<String>()
        .cloned()
        .or_else(|| panic.downcast_ref::<&str>().map(|text| (*text).to_owned()))
        .unwrap_or_else(|| "no message".to_owned())
}

/// Starts loading pictures and reports sources that cannot draw.
fn check_sources(compositor: &mut Compositor, reports: &mut SourceReports, list: &DrawList<'_>, revision: u64) {
    if let Background::Image { asset: Some(asset), .. } = &list.background
        && compositor.texture_status(asset) == TextureStatus::Missing
    {
        // A background has no source to report on; Studio uploads every digest anyway.
        tracing::trace!(asset = %asset.id, "background picture is not here yet");
    }
    let masks = check_masks(compositor, reports, list, revision);
    for item in &list.items {
        let element = item.element;
        let (source_id, problem) = match &element.kind {
            ElementKind::Image(image) => (&image.source_id, picture_problem(compositor, item.asset, "image")),
            ElementKind::Animation(animation) if !item.live => (
                &animation.source_id,
                picture_problem(compositor, item.asset, "animation"),
            ),
            ElementKind::Screen(_)
            | ElementKind::Camera(_)
            | ElementKind::Video(_)
            | ElementKind::Browser(_)
            | ElementKind::Animation(_)
                if item.live =>
            {
                let Some(source_id) = element.source_id() else {
                    continue;
                };
                let problem = match compositor.live_report(source_id) {
                    Some(LiveReport::Failed(error)) => Some((error.code, error.message)),
                    Some(LiveReport::Drawing) => {
                        if !masks.contains(source_id) {
                            reports.drawing(source_id);
                        }
                        None
                    }
                    Some(LiveReport::Waiting) | None => None,
                };
                (source_id, problem)
            }
            _ => continue,
        };
        match problem {
            Some((code, message)) => reports.failed(
                SourceError {
                    source_id: source_id.clone(),
                    element_id: Some(element.id.to_string()),
                    asset_id: item.asset.map(|asset| asset.id.to_string()),
                    code: code.to_owned(),
                    message,
                },
                revision,
            ),
            None => {
                // Live sources said so above; only pictures are decoded here.
                if !item.live
                    && matches!(element.kind, ElementKind::Image(_) | ElementKind::Animation(_))
                    && !masks.contains(source_id)
                    && compositor.texture_status_ready(item.asset)
                {
                    reports.drawing(source_id);
                }
            }
        }
    }
}

/// Why a picture cannot be drawn yet, if it cannot. Starts decoding it when it is new. `what`
/// names the element in the message.
fn picture_problem(compositor: &mut Compositor, asset: Option<&Asset>, what: &str) -> Option<(&'static str, String)> {
    let Some(asset) = asset else {
        return Some((
            source_error_code::ASSET_MISSING,
            format!("the {what} source has no asset"),
        ));
    };
    match compositor.texture_status(asset) {
        TextureStatus::Ready | TextureStatus::Loading => None,
        TextureStatus::Missing => Some((
            source_error_code::ASSET_MISSING,
            format!("the file of asset {} is not in the Bridge cache", asset.id),
        )),
        TextureStatus::Unsupported => Some((
            source_error_code::UNSUPPORTED,
            format!("asset {} is not a stored file", asset.id),
        )),
        TextureStatus::Failed(error) => Some((source_error_code::DECODE_FAILED, error)),
    }
}

/// Starts loading masks and reports the ones that cannot be read, on the mask's source. Such an
/// element is not drawn. Returns the sources that failed, so another element does not count
/// them as recovered.
fn check_masks<'a>(
    compositor: &mut Compositor,
    reports: &mut SourceReports,
    list: &DrawList<'a>,
    revision: u64,
) -> HashSet<&'a SourceId> {
    let mut failed = HashSet::new();
    let mut ready = Vec::new();
    for item in &list.items {
        let Some(mask) = item.effects.mask else {
            continue;
        };
        let problem = match mask.asset {
            None => Some((
                source_error_code::ASSET_MISSING,
                "the mask source has no image".to_owned(),
            )),
            Some(asset) => match compositor.texture_status(asset) {
                TextureStatus::Ready => {
                    ready.push(mask.source_id);
                    None
                }
                TextureStatus::Loading => None,
                TextureStatus::Missing => Some((
                    source_error_code::ASSET_MISSING,
                    format!("the file of mask asset {} is not in the Bridge cache", asset.id),
                )),
                TextureStatus::Unsupported => Some((
                    source_error_code::UNSUPPORTED,
                    format!("mask asset {} is not a stored file", asset.id),
                )),
                TextureStatus::Failed(error) => Some((source_error_code::DECODE_FAILED, error)),
            },
        };
        if let Some((code, message)) = problem {
            failed.insert(mask.source_id);
            reports.failed(
                SourceError {
                    source_id: mask.source_id.clone(),
                    element_id: Some(item.element.id.to_string()),
                    asset_id: mask.asset.map(|asset| asset.id.to_string()),
                    code: code.to_owned(),
                    message,
                },
                revision,
            );
        }
    }
    for source_id in ready {
        if !failed.contains(source_id) {
            reports.drawing(source_id);
        }
    }
    failed
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_late_draw_does_not_move_the_planned_time_of_its_tick() {
        let now = Instant::now();
        let deadline = now.checked_sub(Duration::from_millis(7)).expect("an instant 7 ms ago");
        assert_eq!(planned_ns(1_000_000_000, now, deadline), 993_000_000);
        // On time, or before its deadline: the time is the media time.
        assert_eq!(planned_ns(1_000_000_000, now, now), 1_000_000_000);
        assert_eq!(
            planned_ns(1_000_000_000, now, now + Duration::from_millis(3)),
            1_000_000_000
        );
        // A clock younger than the lateness does not wrap.
        assert_eq!(planned_ns(2_000_000, now, deadline), 0);
    }

    fn frame(seq: u64) -> Arc<Frame> {
        Arc::new(Frame {
            seq,
            width: 1,
            height: 1,
            drawn_ns: 0,
            data: vec![0; 4],
        })
    }

    fn numbers(frames: &[Arc<Frame>]) -> Vec<u64> {
        frames.iter().map(|frame| frame.seq).collect()
    }

    #[test]
    fn a_reader_gets_every_frame_published_since_it_looked() {
        let bus = FrameBus::new();
        let mut reader = bus.subscribe();
        let mut newest_only = bus.subscribe();
        for seq in 0..3 {
            bus.publish(Some(frame(seq)));
        }
        assert_eq!(numbers(&reader.take_new()), [0, 1, 2]);
        assert!(reader.take_new().is_empty());
        // The other consumers still see only the newest.
        assert_eq!(newest_only.latest().map(|frame| frame.seq), Some(2));
        assert_eq!(bus.latest().map(|frame| frame.seq), Some(2));
        // A pair, as the GPU gives them back.
        bus.publish(Some(frame(3)));
        bus.publish(Some(frame(4)));
        assert_eq!(numbers(&reader.take_new()), [3, 4]);
    }

    #[test]
    fn a_reader_that_was_away_gets_the_newest_the_bus_remembers() {
        let bus = FrameBus::new();
        let mut reader = bus.subscribe();
        for seq in 0..6 {
            bus.publish(Some(frame(seq)));
        }
        assert_eq!(numbers(&reader.take_new()), [2, 3, 4, 5]);
        // A new subscriber starts with what is on the bus.
        assert_eq!(numbers(&bus.subscribe().take_new()), [2, 3, 4, 5]);
    }

    #[test]
    fn clearing_the_bus_leaves_nothing_to_take() {
        let bus = FrameBus::new();
        let mut reader = bus.subscribe();
        bus.publish(Some(frame(0)));
        bus.publish(None);
        assert!(bus.latest().is_none());
        assert!(reader.take_new().is_empty());
        bus.publish(Some(frame(1)));
        assert_eq!(numbers(&reader.take_new()), [1]);
    }
}
