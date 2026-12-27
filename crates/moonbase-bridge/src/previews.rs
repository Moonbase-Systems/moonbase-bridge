//! `GET /sources/{sourceId}.mjpeg`: a source as the editor sees it (D8).
//!
//! Preview joins the display or window session Program Output uses. It never opens a second capture, and it
//! never holds a GPU slot: the session publishes a small picture, and a slow client reads the
//! latest one.

use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use bridge_platform::{
    CameraRequest, FramePixels, MediaClock, PreviewLease, PreviewPath, PreviewPicture, SessionKey, SourceManager,
    Subscription, VideoFrame,
};
use bridge_project::{CaptureTarget, ElementKind, Project, SourceKind};
use bridge_server::{
    PreviewMeter, PreviewPixels, SourcePreviewError, SourcePreviewSource, SourcePreviews, SourceWatch,
};
use bridge_session::ProgramView;
use tokio::sync::watch;

/// How many previews may be open at once (`--max-previews`).
pub(crate) const DEFAULT_MAX: usize = 8;

/// Opens previews for the sources of the loaded project.
pub(crate) struct Hub {
    manager: Arc<SourceManager>,
    program: OnceLock<watch::Receiver<ProgramView>>,
    open: Arc<AtomicUsize>,
    max: usize,
}

impl Hub {
    pub(crate) fn new(manager: Arc<SourceManager>, max: usize) -> Self {
        Self {
            manager,
            program: OnceLock::new(),
            open: Arc::new(AtomicUsize::new(0)),
            max,
        }
    }

    /// What the server needs to serve previews, counting into `meter`.
    pub(crate) fn source(hub: &Arc<Self>, meter: &Arc<PreviewMeter>) -> SourcePreviewSource {
        SourcePreviewSource {
            source: Arc::clone(hub) as Arc<dyn SourcePreviews>,
            meter: Arc::clone(meter),
        }
    }

    /// Where the loaded project comes from. Set once the session exists.
    pub(crate) fn set_program(&self, program: watch::Receiver<ProgramView>) {
        let _ = self.program.set(program);
    }

    /// What previewing `source_id` captures, `None` when the loaded project has no such source or
    /// it is not a display, a window, or a camera. An existing Program session is joined.
    fn key(&self, source_id: &str) -> Option<SessionKey> {
        session_key(self.program.get(), &self.manager, source_id)
    }
}

fn session_key(
    program: Option<&watch::Receiver<ProgramView>>,
    manager: &SourceManager,
    source_id: &str,
) -> Option<SessionKey> {
    let program = program?.borrow().clone();
    let loaded = program.project.as_ref()?;
    let source = loaded.project.source(&source_id.into())?;
    match &source.kind {
        SourceKind::Screen(screen) => {
            let id = screen.display_id.clone().filter(|id| !id.is_empty())?;
            let cursor = cursor_on_program(&program, source_id);
            let settings = screen.settings.as_ref();
            if settings
                .and_then(|settings| settings.capture_target)
                .is_some_and(|target| target == CaptureTarget::Window)
            {
                let title = settings.and_then(|settings| settings.window_title.as_deref());
                return Some(manager.window_key(&id, title, cursor));
            }
            Some(manager.display_key(&id, cursor))
        }
        SourceKind::Camera(_) => {
            let (id, request) = camera_device_request(&loaded.project, source_id)?;
            // A camera that Program shows already is joined; otherwise it opens as the source asks.
            Some(manager.camera_key(&id, request))
        }
        _ => None,
    }
}

/// The device and the request of the camera source `source_id`, `None` when the project has no such
/// camera source or it has no device. Program, Preview and the director all ask for this, then
/// join an open session of the device with `SourceManager::camera_key`.
pub(crate) fn camera_device_request(project: &Project, source_id: &str) -> Option<(String, CameraRequest)> {
    let source = project.source(&source_id.into())?;
    let SourceKind::Camera(camera) = &source.kind else {
        return None;
    };
    let id = camera.device_id.as_ref()?.to_string();
    if id.is_empty() {
        return None;
    }
    Some((id, bridge_render::camera_request(project, camera)))
}

/// Cursor of the Program element that shows `source_id`. Preview follows it so both share the
/// session Windows Graphics Capture opened. Without that element the cursor is captured.
fn cursor_on_program(program: &ProgramView, source_id: &str) -> bool {
    let Some(scene) = program.scene() else {
        return true;
    };
    scene
        .elements
        .iter()
        .find_map(|element| {
            let ElementKind::Screen(screen) = &element.kind else {
                return None;
            };
            (screen.source_id.as_ref() == source_id).then_some(screen.settings.show_cursor)
        })
        .unwrap_or(true)
}

impl SourcePreviews for Hub {
    fn open(&self, source_id: &str) -> Result<Box<dyn SourceWatch>, SourcePreviewError> {
        let key = self.key(source_id).ok_or(SourcePreviewError::NotFound)?;
        // Take the place first, so two clients that arrive together cannot both get the last one.
        if self.open.fetch_add(1, Ordering::AcqRel) >= self.max {
            self.open.fetch_sub(1, Ordering::AcqRel);
            return Err(SourcePreviewError::Busy);
        }
        Ok(self.watch(source_id, key, 960, Some(Place(Arc::clone(&self.open)))))
    }

    fn still(&self, source_id: &str, width: u32) -> Option<Box<dyn SourceWatch>> {
        Some(self.watch(source_id, self.key(source_id)?, width, None))
    }
}

impl Hub {
    fn watch(&self, source_id: &str, key: SessionKey, width: u32, place: Option<Place>) -> Box<dyn SourceWatch> {
        let subscription = self.manager.acquire(key);
        let lease = subscription.source().lease_preview(width, 30);
        Box::new(Watch {
            manager: Arc::clone(&self.manager),
            program: self.program.get().cloned(),
            source_id: source_id.to_owned(),
            subscription: Mutex::new(subscription),
            lease: Mutex::new(lease),
            width: AtomicU32::new(width),
            fps: AtomicU32::new(30),
            place,
        })
    }
}

/// One of the places `--max-previews` allows. A still takes none.
struct Place(Arc<AtomicUsize>);

impl Drop for Place {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

struct Watch {
    manager: Arc<SourceManager>,
    program: Option<watch::Receiver<ProgramView>>,
    source_id: String,
    subscription: Mutex<Subscription>,
    lease: Mutex<PreviewLease>,
    width: AtomicU32,
    fps: AtomicU32,
    place: Option<Place>,
}

impl Watch {
    /// Follows Program onto the session it opened, so a cursor change does not leave Preview on
    /// its own capture.
    fn subscription(&self) -> std::sync::MutexGuard<'_, Subscription> {
        let mut subscription = self.subscription.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(key) = session_key(self.program.as_ref(), &self.manager, &self.source_id) else {
            return subscription;
        };
        if subscription.key() == &key {
            return subscription;
        }
        let next = self.manager.acquire(key);
        let mut lease = self.lease.lock().unwrap_or_else(PoisonError::into_inner);
        *lease = next
            .source()
            .lease_preview(self.width.load(Ordering::Relaxed), self.fps.load(Ordering::Relaxed));
        *subscription = next;
        subscription
    }
}

impl SourceWatch for Watch {
    fn configure(&self, width: u32, fps: u32) {
        self.width.store(width, Ordering::Relaxed);
        self.fps.store(fps, Ordering::Relaxed);
        self.lease
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .set(width, fps);
    }

    fn newest(&self) -> Option<u64> {
        let subscription = self.subscription();
        let source = subscription.source();
        let frame = source.frames.borrow().clone();
        let picture = source.latest_preview();
        match pick(frame.as_deref(), picture.as_deref())? {
            Pick::Picture(picture) => Some(picture.seq),
            Pick::Frame(frame) => Some(frame.seq),
        }
    }

    fn latest(&self, width: u32) -> Option<(u64, PreviewPixels)> {
        let _ = &self.place;
        self.configure(width, self.fps.load(Ordering::Relaxed));
        let subscription = self.subscription();
        let source = subscription.source();
        let frame = source.frames.borrow().clone();
        let picture = source.latest_preview();
        match pick(frame.as_deref(), picture.as_deref())? {
            Pick::Picture(picture) => {
                let (out_width, out_height, rgba) = if picture.width <= width {
                    (picture.width, picture.height, picture.rgba.clone())
                } else {
                    VideoFrame::scale_rgba(picture.width, picture.height, &picture.rgba, width)?
                };
                Some((
                    picture.seq,
                    PreviewPixels::prepared(
                        out_width,
                        out_height,
                        rgba,
                        picture.captured_ns,
                        picture.ready_ns,
                        picture.gpu_resize_ns,
                        picture.readback_ns,
                        picture.path.as_str(),
                    ),
                ))
            }
            Pick::Frame(frame) => {
                let (out_width, out_height, rgba) = frame.downscaled_rgba(width)?;
                Some((
                    frame.seq,
                    PreviewPixels::prepared(
                        out_width,
                        out_height,
                        rgba,
                        frame.captured_ns,
                        MediaClock::now_ns(),
                        0,
                        0,
                        PreviewPath::Cpu.as_str(),
                    ),
                ))
            }
        }
    }

    fn skipped_readbacks(&self) -> u64 {
        self.subscription().source().skipped_readbacks()
    }
}

/// Where the next preview picture comes from.
enum Pick<'a> {
    /// The small picture the session scaled.
    Picture(&'a PreviewPicture),
    /// A full frame in memory, scaled here on a blocking thread.
    Frame(&'a VideoFrame),
}

/// `newest` and `latest` must agree, or the stream keeps waking for a sequence it cannot send.
///
/// A GPU frame can only be shown through the session's small picture. A memory frame is used
/// unless the session already published a picture of it or of a later frame (the full-frame
/// fallback does that). An old picture is never shown in place of newer memory frames, so a
/// session that left the GPU path does not freeze on the last picture it scaled there.
fn pick<'a>(frame: Option<&'a VideoFrame>, picture: Option<&'a PreviewPicture>) -> Option<Pick<'a>> {
    match (frame, picture) {
        (Some(frame), Some(picture)) if matches!(frame.pixels, FramePixels::Gpu(_)) || picture.seq >= frame.seq => {
            Some(Pick::Picture(picture))
        }
        (Some(frame), _) if !matches!(frame.pixels, FramePixels::Gpu(_)) => Some(Pick::Frame(frame)),
        (None, Some(picture)) => Some(Pick::Picture(picture)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use bridge_platform::{PreviewPath, PreviewPicture, VideoFrame};

    use super::{Pick, pick};

    fn frame(seq: u64) -> VideoFrame {
        VideoFrame::bgra(seq, 0, 2, 2, 8, vec![0; 16])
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
            path: PreviewPath::Gpu,
        }
    }

    #[test]
    fn newer_memory_frames_win_over_an_old_picture() {
        let frame = frame(10);
        let old = picture(4);
        assert!(matches!(pick(Some(&frame), Some(&old)), Some(Pick::Frame(f)) if f.seq == 10));
    }

    #[test]
    fn a_picture_of_the_newest_frame_is_used() {
        let frame = frame(10);
        let current = picture(10);
        assert!(matches!(pick(Some(&frame), Some(&current)), Some(Pick::Picture(p)) if p.seq == 10));
    }

    #[test]
    fn nothing_to_show_before_the_first_frame() {
        assert!(pick(None, None).is_none());
    }
}
