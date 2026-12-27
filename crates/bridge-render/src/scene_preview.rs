//! The scene preview: a second draw of the Program loop, of a scene that is not on Program.
//!
//! Program comes first. The preview draws after Program's frame went out, in a submission of its
//! own, at most [`RATE`] apart, and not at all while Program is late or has little time left.
//! Its scene is known to this module and the renderer only, never to the mixer. Nothing here can
//! make Program rebuild its GPU device: a panic is caught and switches the preview off.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use bridge_contract::SceneId;
use bridge_project::{Project, Scene};
use bridge_session::ProgramView;
use tokio::sync::watch;

use crate::geometry::Size;
use crate::gpu::Compositor;
use crate::layout::{Background, DrawList, layout};
use crate::program::{FrameBus, ProgramStats, panic_message};

/// The time between two passes: at most 10 a second.
const RATE: Duration = Duration::from_millis(100);

/// A tick due this much before [`RATE`] has passed is on time: frame times are rounded.
const RATE_SLACK: Duration = Duration::from_millis(1);

/// How long no pass runs after Program was late.
const LATE_PAUSE: Duration = Duration::from_millis(500);

/// The least time a pass needs before the next Program tick.
const MIN_LEFT: Duration = Duration::from_millis(2);

/// How long the sources of the preview are kept after its last reader left. A browser closes and
/// opens the stream when a tab is hidden, and a film must not start over for that.
pub(crate) const HOLD: Duration = Duration::from_secs(2);

/// How long the preview is off after a panic, and after how many it stays off.
const OFF_AFTER_PANIC: Duration = Duration::from_secs(5);
const MAX_PANICS: u32 = 3;

/// How often the loop logs what the preview did.
const LOG_EVERY: Duration = Duration::from_secs(10);

/// What [`preview_due`] decides from.
#[derive(Debug, Clone, Copy)]
struct Due {
    /// Since the tick of the last pass, `None` before the first.
    since_pass: Option<Duration>,
    /// Since Program was last late, `None` when it never was.
    since_late: Option<Duration>,
    /// Until the next Program tick is due.
    left: Duration,
    /// The time between two Program ticks.
    period: Duration,
    /// How long the last pass took.
    cost: Duration,
    /// The picture of the last pass is still on its way back.
    reading: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Pass {
    Run,
    /// Not the time yet.
    Wait,
    /// The time, but Program or the GPU is busy.
    Skip,
}

fn rate_due(since_pass: Option<Duration>) -> bool {
    since_pass.is_none_or(|since| since + RATE_SLACK >= RATE)
}

fn preview_due(due: Due) -> Pass {
    if !rate_due(due.since_pass) {
        return Pass::Wait;
    }
    // Twice the last cost, but no more than half a period: one slow pass (the first one draws the
    // text and the layers of the scene) must not stop the preview for good.
    let needed = (due.cost * 2).min(due.period / 2).max(MIN_LEFT);
    if due.since_late.is_some_and(|since| since < LATE_PAUSE) || due.left < needed || due.reading {
        return Pass::Skip;
    }
    Pass::Run
}

/// What the preview did since the last log line.
#[derive(Debug, Default)]
struct Tally {
    since: Option<Instant>,
    frames: u64,
    skipped: u64,
    max: Duration,
}

impl Tally {
    fn log(&mut self, now: Instant) {
        let since = *self.since.get_or_insert(now);
        if now.saturating_duration_since(since) < LOG_EVERY {
            return;
        }
        if self.frames > 0 || self.skipped > 0 {
            tracing::debug!(
                frames = self.frames,
                skipped = self.skipped,
                max_ms = self.max.as_secs_f64() * 1000.0,
                "scene preview"
            );
        }
        *self = Self {
            since: Some(now),
            ..Self::default()
        };
    }
}

/// When the Program tick that was just drawn and the next one are due.
#[derive(Debug, Clone, Copy)]
pub(crate) struct TickTimes {
    pub(crate) at: Instant,
    pub(crate) next: Instant,
}

/// The state of the preview in the Program loop.
#[derive(Debug)]
pub(crate) struct ScenePreviewLoop {
    /// The scene `preview.setScene` chose.
    chosen: Option<watch::Receiver<Option<SceneId>>>,
    /// Makes the next pass panic, for tests.
    fault: Option<Arc<AtomicBool>>,
    /// The scene shown since the last tick.
    shown: Option<SceneId>,
    last_pass: Option<Instant>,
    last_late: Option<Instant>,
    cost: Duration,
    panics: u32,
    off_until: Option<Instant>,
    seq: u64,
    tally: Tally,
}

impl ScenePreviewLoop {
    pub(crate) fn new(chosen: Option<watch::Receiver<Option<SceneId>>>, fault: Option<Arc<AtomicBool>>) -> Self {
        Self {
            chosen,
            fault,
            shown: None,
            last_pass: None,
            last_late: None,
            cost: Duration::ZERO,
            panics: 0,
            off_until: None,
            seq: 0,
            tally: Tally::default(),
        }
    }

    /// The scene to preview now: there is a reader, or the last one left a moment ago; the chosen
    /// scene is in the document and is not Program's.
    pub(crate) fn pick<'a>(&self, bus: &FrameBus, view: &ProgramView, project: &'a Project) -> Option<&'a Scene> {
        let (width, left) = bus.scene_preview_demand();
        if width == 0 && left.is_none_or(|left| left.elapsed() >= HOLD) {
            return None;
        }
        let id = self.chosen.as_ref()?.borrow().clone()?;
        if view.scene_id.as_ref() == Some(&id) {
            return None;
        }
        project.scene(&id)
    }

    /// Takes over the scene of this tick. A change drops the picture of the old scene, also one
    /// still on its way back from the GPU.
    pub(crate) fn show(&mut self, scene: Option<&Scene>, compositor: &mut Compositor, bus: &FrameBus) {
        let id = scene.map(|scene| scene.id.clone());
        if id == self.shown {
            return;
        }
        self.shown = id;
        self.last_pass = None;
        compositor.request_scene_preview(0);
        bus.publish_scene_preview(None);
    }

    /// Forgets the scene, when the loop goes to sleep or lost its device.
    pub(crate) fn forget(&mut self, bus: &FrameBus) {
        self.shown = None;
        self.last_pass = None;
        bus.publish_scene_preview(None);
    }

    /// Whether the pass of this tick is likely to run, so the sources only the preview shows are
    /// worth uploading. The time left is not known yet.
    pub(crate) fn upload_due(&self, at: Instant, compositor: &Compositor, bus: &FrameBus) -> bool {
        self.shown.is_some()
            && bus.scene_preview_demand().0 > 0
            && !self.off(at)
            && rate_due(self.since_pass(at))
            && self.last_late.is_none_or(|late| late.elapsed() >= LATE_PAUSE)
            && !compositor.scene_preview_busy()
    }

    /// Program dropped ticks.
    pub(crate) fn program_was_late(&mut self) {
        self.last_late = Some(Instant::now());
    }

    fn off(&self, now: Instant) -> bool {
        self.panics >= MAX_PANICS || self.off_until.is_some_and(|until| now < until)
    }

    fn since_pass(&self, at: Instant) -> Option<Duration> {
        self.last_pass.map(|last| at.saturating_duration_since(last))
    }

    /// Publishes the picture that came back and draws the next one when it is due. Call after
    /// Program's frame of the tick went out.
    pub(crate) fn pass(
        &mut self,
        compositor: &mut Compositor,
        bus: &FrameBus,
        stats: &ProgramStats,
        project: &Project,
        size: Size,
        tick: TickTimes,
    ) {
        self.tally.log(Instant::now());
        let ran = catch_unwind(AssertUnwindSafe(|| {
            self.draw(compositor, bus, stats, project, size, tick);
        }));
        if let Err(panic) = ran {
            self.panics += 1;
            self.off_until = Some(Instant::now() + OFF_AFTER_PANIC);
            tracing::error!(
                panic = panic_message(panic.as_ref()),
                panics = self.panics,
                "the scene preview failed; it is off for a while, after {MAX_PANICS} failures until Bridge restarts"
            );
            // The next pass starts with a new target.
            compositor.request_scene_preview(0);
            bus.publish_scene_preview(None);
        }
    }

    fn draw(
        &mut self,
        compositor: &mut Compositor,
        bus: &FrameBus,
        stats: &ProgramStats,
        project: &Project,
        size: Size,
        tick: TickTimes,
    ) {
        if let Some(frame) = compositor.take_scene_preview()
            // A readback after a removal holds stale or zero pixels.
            && compositor.device_problem().is_none()
        {
            self.tally.frames += 1;
            stats.count_preview_frame();
            bus.publish_scene_preview(Some(Arc::new(frame)));
        }
        let width = bus.scene_preview_demand().0;
        let now = Instant::now();
        let Some(id) = self.shown.clone() else {
            return;
        };
        let Some(scene) = project.scene(&id) else {
            return;
        };
        if width == 0 || self.off(now) {
            return;
        }
        match preview_due(Due {
            since_pass: self.since_pass(tick.at),
            since_late: self.last_late.map(|late| now.saturating_duration_since(late)),
            left: tick.next.saturating_duration_since(now),
            period: tick.next.saturating_duration_since(tick.at),
            cost: self.cost,
            reading: compositor.scene_preview_busy(),
        }) {
            Pass::Wait => return,
            Pass::Skip => {
                self.tally.skipped += 1;
                stats.count_preview_skip();
                return;
            }
            Pass::Run => {}
        }
        let fault = self.fault.as_ref().is_some_and(|fault| fault.load(Ordering::Relaxed));
        assert!(!fault, "injected scene preview fault");
        compositor.request_scene_preview(width);
        let list = layout(project, scene, size, &compositor.media_sizes());
        load_pictures(compositor, &list);
        if compositor.draw_scene_preview(&list, self.seq) {
            self.seq += 1;
            self.last_pass = Some(tick.at);
            self.cost = now.elapsed();
            self.tally.max = self.tally.max.max(self.cost);
        }
    }
}

/// Starts loading the pictures of `list`. What cannot load is not reported: the preview is no
/// scene on air.
fn load_pictures(compositor: &mut Compositor, list: &DrawList<'_>) {
    if let Background::Image { asset: Some(asset), .. } = &list.background {
        compositor.texture_status(asset);
    }
    for item in &list.items {
        if let Some(asset) = item.effects.mask.and_then(|mask| mask.asset) {
            compositor.texture_status(asset);
        }
        if !item.live
            && let Some(asset) = item.asset
        {
            compositor.texture_status(asset);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const fn ms(ms: u64) -> Duration {
        Duration::from_millis(ms)
    }

    /// A pass that is due at 30 fps, with most of the period left.
    fn ready() -> Due {
        Due {
            since_pass: Some(ms(100)),
            since_late: None,
            left: ms(25),
            period: ms(33),
            cost: ms(3),
            reading: false,
        }
    }

    #[test]
    fn a_pass_runs_when_program_has_time_for_it() {
        assert_eq!(preview_due(ready()), Pass::Run);
        let first = Due {
            since_pass: None,
            cost: Duration::ZERO,
            ..ready()
        };
        assert_eq!(preview_due(first), Pass::Run);
    }

    #[test]
    fn at_most_ten_passes_a_second() {
        let soon = Due {
            since_pass: Some(ms(67)),
            ..ready()
        };
        assert_eq!(preview_due(soon), Pass::Wait);
        // Three ticks of 30 fps, rounded down.
        let rounded = Due {
            since_pass: Some(Duration::from_nanos(99_999_999)),
            ..ready()
        };
        assert_eq!(preview_due(rounded), Pass::Run);
    }

    #[test]
    fn a_late_program_pauses_the_preview() {
        let late = |since| Due {
            since_late: Some(ms(since)),
            ..ready()
        };
        assert_eq!(preview_due(late(0)), Pass::Skip);
        assert_eq!(preview_due(late(499)), Pass::Skip);
        assert_eq!(preview_due(late(500)), Pass::Run);
    }

    #[test]
    fn a_pass_needs_time_before_the_next_tick() {
        let left = |left, cost| Due {
            left: ms(left),
            cost: ms(cost),
            ..ready()
        };
        // This tick is late already.
        assert_eq!(preview_due(left(0, 0)), Pass::Skip);
        assert_eq!(preview_due(left(1, 0)), Pass::Skip);
        assert_eq!(preview_due(left(2, 0)), Pass::Run);
        assert_eq!(preview_due(left(9, 5)), Pass::Skip);
        assert_eq!(preview_due(left(10, 5)), Pass::Run);
        // One slow pass does not stop the preview for good: half a period is enough to try again.
        assert_eq!(preview_due(left(17, 500)), Pass::Run);
    }

    #[test]
    fn a_readback_in_flight_skips_the_pass() {
        let reading = Due {
            reading: true,
            ..ready()
        };
        assert_eq!(preview_due(reading), Pass::Skip);
    }
}
