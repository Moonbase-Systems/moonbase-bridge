//! The Program loop: draws the Program scene on its own clock and publishes frames (D5).
//!
//! The loop runs on an OS thread because `wgpu` waits for the GPU by blocking. It reads the
//! document and the Program scene from the session's [`ProgramView`], draws one frame per tick
//! of the output profile's [`Rate`], and puts the newest frame on the [`FrameBus`]. It sleeps
//! while nobody subscribes to the bus, so an idle Bridge does not keep the GPU busy.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use bridge_project::Rate;
use bridge_session::ProgramView;
use tokio::sync::watch;

use crate::geometry::Size;
use crate::gpu::{Compositor, Frame};
use crate::layout::{Background, DrawList, MetadataSizes, layout};

/// How long the loop waits before looking again when no document is loaded.
const IDLE_POLL: Duration = Duration::from_millis(50);

/// Newest Program frame, for every consumer. Consumers take the newest frame; nothing queues.
#[derive(Debug, Clone)]
pub struct FrameBus {
    frames: watch::Sender<Option<Arc<Frame>>>,
    demand: Arc<Demand>,
}

#[derive(Debug, Default)]
struct Demand {
    state: Mutex<DemandState>,
    changed: Condvar,
}

#[derive(Debug, Default)]
struct DemandState {
    consumers: usize,
    shutdown: bool,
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
            demand: Arc::default(),
        }
    }

    /// Starts consuming: the loop draws while at least one subscription is alive.
    pub fn subscribe(&self) -> FrameSubscription {
        self.demand.update(|state| state.consumers += 1);
        FrameSubscription {
            frames: self.frames.subscribe(),
            demand: Arc::clone(&self.demand),
        }
    }

    /// Live subscriptions.
    pub fn consumers(&self) -> usize {
        self.demand.lock().consumers
    }

    /// The newest frame, `None` while the loop sleeps or has not drawn yet.
    pub fn latest(&self) -> Option<Arc<Frame>> {
        self.frames.borrow().clone()
    }

    fn publish(&self, frame: Option<Arc<Frame>>) {
        self.frames.send_replace(frame);
    }
}

/// A consumer of the [`FrameBus`]. Dropping it lets the loop sleep when it was the last one.
#[derive(Debug)]
pub struct FrameSubscription {
    frames: watch::Receiver<Option<Arc<Frame>>>,
    demand: Arc<Demand>,
}

impl FrameSubscription {
    /// The newest frame, marking it seen.
    pub fn latest(&mut self) -> Option<Arc<Frame>> {
        self.frames.borrow_and_update().clone()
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
}

#[derive(Debug, Default)]
struct Counters {
    frames: AtomicU64,
    late: AtomicU64,
}

impl ProgramStats {
    /// Frames put on the bus since the start.
    pub fn frames(&self) -> u64 {
        self.counters.frames.load(Ordering::Relaxed)
    }

    /// Ticks skipped because drawing took longer than a frame (`renderLateFrames`).
    pub fn late_frames(&self) -> u64 {
        self.counters.late.load(Ordering::Relaxed)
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
        let stats = ProgramStats::default();
        let demand = Arc::clone(&bus.demand);
        let program = Loop {
            compositor,
            view,
            bus,
            stats: stats.clone(),
            failing: false,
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

struct Loop {
    compositor: Compositor,
    view: watch::Receiver<ProgramView>,
    bus: FrameBus,
    stats: ProgramStats,
    /// A draw failed and was logged; the next failures stay quiet until one succeeds.
    failing: bool,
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
            let Some(project) = view.project.as_deref() else {
                clock = None;
                self.sleep(IDLE_POLL);
                continue;
            };
            let profile = &project.project.settings.output_profile;
            let rate = Rate::from_fps(profile.frame_rate);
            let size = Size::new(profile.width, profile.height);
            let tick = match clock {
                Some(tick) if tick.rate == rate && tick.size == size => tick,
                _ => {
                    self.compositor.resize(size);
                    Clock {
                        rate,
                        size,
                        start: Instant::now(),
                        next: 0,
                    }
                }
            };

            let deadline = tick.start + rate.frame_time(tick.next);
            let now = Instant::now();
            if deadline > now && !self.sleep(deadline - now) {
                // Demand or shutdown changed while waiting: look again before drawing.
                clock = Some(tick);
                continue;
            }

            let list = match view.scene() {
                Some(scene) => layout(&project.project, scene, size, &MetadataSizes),
                None => DrawList {
                    background: Background::None,
                    items: Vec::new(),
                },
            };
            match self.compositor.submit(&list, tick.next) {
                Ok(frame) => {
                    self.failing = false;
                    if let Some(frame) = frame {
                        self.stats.counters.frames.fetch_add(1, Ordering::Relaxed);
                        self.bus.publish(Some(Arc::new(frame)));
                    }
                }
                Err(error) => {
                    if !self.failing {
                        tracing::error!(%error, "Program Output frame failed");
                    }
                    self.failing = true;
                }
            }

            // The frame whose period has started; ticks before it are late and skipped.
            let current = rate.frame_at(tick.start.elapsed());
            let next = (tick.next + 1).max(current);
            self.stats
                .counters
                .late
                .fetch_add(next - (tick.next + 1), Ordering::Relaxed);
            clock = Some(Clock { next, ..tick });
        }
    }

    /// Blocks while nobody consumes. `None` on shutdown, else whether it slept.
    fn wait_for_demand(&mut self, was_drawing: bool) -> Option<bool> {
        let demand = Arc::clone(&self.bus.demand);
        let mut state = demand.lock();
        if state.consumers == 0 && !state.shutdown && was_drawing {
            drop(state);
            // Nobody to draw for: drop frames in flight and stale ones on the bus.
            if let Err(error) = self.compositor.flush() {
                tracing::warn!(%error, "Program Output flush failed");
            }
            self.bus.publish(None);
            tracing::debug!("Program Output sleeps: no consumers");
            state = demand.lock();
        }
        let slept = state.consumers == 0;
        while state.consumers == 0 && !state.shutdown {
            state = demand.changed.wait(state).unwrap_or_else(PoisonError::into_inner);
        }
        (!state.shutdown).then_some(slept)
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
