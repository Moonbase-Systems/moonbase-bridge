//! What a Studio preview asks of a capture session, and the small picture it gets back.
//!
//! Program Output and Preview share one session. Preview never holds a capture slot: the session
//! publishes at most one downscaled picture, and a newer one replaces it. A client that falls
//! behind reads the latest picture, not a queue.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use tokio::sync::watch;

use crate::clock::MediaClock;
use crate::frame::VideoFrame;
use crate::live::LiveSink;

/// How the small preview picture was produced.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PreviewPath {
    /// Scaled on the GPU from the capture texture. Only the small picture was read back.
    Gpu,
    /// Scaled from a frame that was already in memory.
    Cpu,
}

impl PreviewPath {
    /// `runtime.stats` and the MJPEG headers use these names.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Gpu => "gpu",
            Self::Cpu => "cpu",
        }
    }
}

/// One downscaled preview picture. Rows are tight RGBA.
#[derive(Debug, Clone)]
pub struct PreviewPicture {
    /// Capture sequence this picture came from.
    pub seq: u64,
    /// [`MediaClock`](crate::MediaClock) time of the capture, in nanoseconds.
    pub captured_ns: u64,
    /// [`MediaClock`](crate::MediaClock) time when this picture was published.
    pub ready_ns: u64,
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    /// Tight RGBA.
    pub rgba: Vec<u8>,
    /// Time from submitting the resize until the small picture was ready, in nanoseconds.
    /// `0` when it was not measured.
    pub gpu_resize_ns: u64,
    /// Time to map the small picture and copy it out, in nanoseconds.
    pub readback_ns: u64,
    /// Where the picture was scaled.
    pub path: PreviewPath,
}

/// What one preview client wants. The session serves the widest and the fastest.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PreviewDemand {
    /// Width in pixels. The height follows the frame.
    pub width: u32,
    /// Frames per second. The session does not invent pictures to reach it.
    pub fps: u32,
}

/// Shared by the session and its subscribers.
#[derive(Debug)]
pub(crate) struct PreviewShared {
    requests: Mutex<HashMap<u64, PreviewDemand>>,
    next: AtomicU64,
    pictures: watch::Sender<Option<Arc<PreviewPicture>>>,
    skipped: AtomicU64,
}

/// A client's place in the preview. Dropping it stops asking for pictures.
#[derive(Debug)]
pub struct PreviewLease {
    shared: Arc<PreviewShared>,
    id: u64,
}

impl PreviewShared {
    pub(crate) fn new(pictures: watch::Sender<Option<Arc<PreviewPicture>>>) -> Arc<Self> {
        Arc::new(Self {
            requests: Mutex::new(HashMap::new()),
            next: AtomicU64::new(1),
            pictures,
            skipped: AtomicU64::new(0),
        })
    }

    pub(crate) fn lease(self: &Arc<Self>, width: u32, fps: u32) -> PreviewLease {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        self.requests
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(id, PreviewDemand { width, fps });
        PreviewLease {
            shared: Arc::clone(self),
            id,
        }
    }

    /// Widest width and highest rate among the leases. `None` when nobody is watching.
    pub(crate) fn demand(&self) -> Option<PreviewDemand> {
        let requests = self.requests.lock().unwrap_or_else(PoisonError::into_inner);
        if requests.is_empty() {
            return None;
        }
        let width = requests.values().map(|demand| demand.width).max().unwrap_or(0);
        let fps = requests.values().map(|demand| demand.fps).max().unwrap_or(0);
        (width > 0 && fps > 0).then_some(PreviewDemand { width, fps })
    }

    pub(crate) fn publish(&self, picture: PreviewPicture) {
        self.pictures.send_replace(Some(Arc::new(picture)));
    }

    pub(crate) fn note_skipped(&self) {
        self.skipped.fetch_add(1, Ordering::Relaxed);
    }

    pub(crate) fn skipped(&self) -> u64 {
        self.skipped.load(Ordering::Relaxed)
    }
}

impl PreviewLease {
    /// Changes what this client asks for. The session keeps serving until the lease is dropped.
    pub fn set(&self, width: u32, fps: u32) {
        if let Some(demand) = self
            .shared
            .requests
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get_mut(&self.id)
        {
            *demand = PreviewDemand { width, fps };
        }
    }
}

impl Drop for PreviewLease {
    fn drop(&mut self) {
        self.shared
            .requests
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&self.id);
    }
}

/// Width and height of a preview. Never upscales. Height keeps the frame's aspect.
pub fn preview_size(source_width: u32, source_height: u32, max_width: u32) -> (u32, u32) {
    let source_width = source_width.max(1);
    let width = max_width.min(source_width).max(1);
    let height = u32::try_from(u64::from(width) * u64::from(source_height.max(1)) / u64::from(source_width))
        .unwrap_or(1)
        .max(1);
    (width, height)
}

/// Paces preview pictures on their own clock.
///
/// Capture frames arrive on the display's clock, not the preview's, so a strict "one interval
/// since the last picture" test misses every other frame whenever the two rates match: a 30 fps
/// preview of a 30 fps source fell to 15. A frame up to a quarter interval early takes the slot,
/// and slots follow a fixed schedule, so the average is the requested rate (or the source rate,
/// when that is lower) and never more.
#[derive(Debug, Clone, Copy, Default)]
pub struct PreviewPace {
    next: Option<Instant>,
}

impl PreviewPace {
    /// A pace whose first picture is due at once.
    pub const fn new() -> Self {
        Self { next: None }
    }

    /// Whether a picture would be due at `now`, without taking the slot.
    pub fn due(&self, now: Instant, fps: u32) -> bool {
        let early = Duration::from_secs(1) / fps.max(1) / 4;
        self.next.is_none_or(|due| now + early >= due)
    }

    /// Whether a picture is due at `now`. Takes the slot when it is.
    pub fn take(&mut self, now: Instant, fps: u32) -> bool {
        let interval = Duration::from_secs(1) / fps.max(1);
        let early = interval / 4;
        let Some(due) = self.next else {
            self.next = Some(now + interval);
            return true;
        };
        if now + early < due {
            return false;
        }
        let next = due + interval;
        // A long pause (no new frames, or a slow GPU) starts a new schedule instead of bursting.
        self.next = Some(if next + early <= now { now + interval } else { next });
        true
    }

    /// Forgets the schedule. The next frame is due at once.
    pub fn reset(&mut self) {
        self.next = None;
    }
}

/// Makes the preview pictures of a session whose frames are in memory.
#[cfg_attr(windows, allow(dead_code, reason = "the frames of Windows stay on the GPU"))]
#[derive(Debug, Default)]
pub(crate) struct CpuPreview {
    pace: PreviewPace,
    /// The frame and width of the newest picture.
    made: Option<(u64, u32)>,
}

#[cfg_attr(windows, allow(dead_code, reason = "the frames of Windows stay on the GPU"))]
impl CpuPreview {
    /// Publishes a picture of `frame` when a client wants one now. Offered the newest frame again,
    /// it makes the picture a still source owes: such a source sends no further frame when a preview
    /// starts to watch, or when its frame came too soon after the previous picture.
    pub(crate) fn offer(&mut self, sink: &LiveSink, frame: &VideoFrame) {
        if let Some(picture) = self.make(sink, frame) {
            sink.publish_preview(picture);
        }
    }

    /// The picture [`Self::offer`] would publish. It takes milliseconds, so a caller with a lock that
    /// others need makes it first and publishes it under the lock.
    pub(crate) fn make(&mut self, sink: &LiveSink, frame: &VideoFrame) -> Option<PreviewPicture> {
        let demand = sink.preview_demand()?;
        if self.made == Some((frame.seq, demand.width)) || !self.pace.take(Instant::now(), demand.fps) {
            return None;
        }
        let (width, height, rgba) = frame.downscaled_rgba(demand.width)?;
        self.made = Some((frame.seq, demand.width));
        Some(PreviewPicture {
            seq: frame.seq,
            captured_ns: frame.captured_ns,
            ready_ns: MediaClock::now_ns(),
            width,
            height,
            rgba,
            gpu_resize_ns: 0,
            readback_ns: 0,
            path: PreviewPath::Cpu,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_widest_and_fastest_client_sets_the_demand() {
        let (sender, _receiver) = watch::channel(None);
        let shared = PreviewShared::new(sender);
        let slow = shared.lease(640, 15);
        let fast = shared.lease(960, 60);
        assert_eq!(shared.demand(), Some(PreviewDemand { width: 960, fps: 60 }));
        drop(fast);
        assert_eq!(shared.demand(), Some(PreviewDemand { width: 640, fps: 15 }));
        slow.set(320, 30);
        assert_eq!(shared.demand(), Some(PreviewDemand { width: 320, fps: 30 }));
        drop(slow);
        assert_eq!(shared.demand(), None);
    }

    #[test]
    fn a_new_picture_replaces_the_old_one() {
        let (sender, receiver) = watch::channel(None);
        let shared = PreviewShared::new(sender);
        shared.publish(picture(1));
        shared.publish(picture(2));
        assert_eq!(receiver.borrow().as_ref().map(|picture| picture.seq), Some(2));
    }

    #[test]
    fn preview_size_keeps_the_aspect_and_does_not_upscale() {
        assert_eq!(preview_size(1920, 1080, 960), (960, 540));
        assert_eq!(preview_size(2560, 1440, 960), (960, 540));
        assert_eq!(preview_size(800, 600, 960), (800, 600));
    }

    fn count_paced(source_every: Duration, fps: u32, seconds: u64) -> u32 {
        let start = Instant::now();
        let mut pace = PreviewPace::new();
        let mut taken = 0;
        let mut at = start;
        let mut jitter = 0_u64;
        while at < start + Duration::from_secs(seconds) {
            // Frames arrive a little early or late, as the compositor delivers them.
            jitter = (jitter * 7 + 3) % 5;
            let arrival = at + Duration::from_micros(800 + jitter * 400);
            if pace.take(arrival, fps) {
                taken += 1;
            }
            at += source_every;
        }
        taken
    }

    #[test]
    fn a_preview_as_fast_as_its_source_takes_every_frame() {
        let sixty = Duration::from_micros(16_667);
        let thirty = Duration::from_micros(33_333);
        assert!((58..=61).contains(&count_paced(sixty, 60, 1)), "60 of 60");
        assert!((29..=31).contains(&count_paced(thirty, 30, 1)), "30 of 30");
    }

    #[test]
    fn a_preview_slower_than_its_source_keeps_its_own_rate() {
        let sixty = Duration::from_micros(16_667);
        let fast = Duration::from_micros(6_944);
        assert!((29..=31).contains(&count_paced(sixty, 30, 1)), "30 of 60");
        assert!((14..=16).contains(&count_paced(sixty, 15, 1)), "15 of 60");
        assert!((29..=31).contains(&count_paced(fast, 30, 1)), "30 of 144");
    }

    #[test]
    fn a_preview_never_runs_faster_than_its_source() {
        let thirty = Duration::from_micros(33_333);
        assert!((29..=31).contains(&count_paced(thirty, 60, 1)), "60 of 30");
    }

    #[test]
    fn a_pause_does_not_release_a_burst() {
        let start = Instant::now();
        let mut pace = PreviewPace::new();
        assert!(pace.take(start, 30));
        let later = start + Duration::from_secs(2);
        assert!(pace.take(later, 30));
        assert!(!pace.take(later + Duration::from_millis(5), 30));
    }

    fn picture(seq: u64) -> PreviewPicture {
        PreviewPicture {
            seq,
            captured_ns: 0,
            ready_ns: 0,
            width: 1,
            height: 1,
            rgba: vec![0, 0, 0, 255],
            gpu_resize_ns: 0,
            readback_ns: 0,
            path: PreviewPath::Cpu,
        }
    }
}
