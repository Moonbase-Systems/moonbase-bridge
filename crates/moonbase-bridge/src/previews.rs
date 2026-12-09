//! `GET /sources/{sourceId}.mjpeg`: a source as the editor sees it (D8).
//!
//! A preview captures through its own session, always through memory, so Program Output and its
//! GPU path never wait for it. Frames are scaled down on the CPU when the server asks for them.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};

use bridge_platform::{SessionKey, SourceManager, Subscription};
use bridge_project::{CaptureTarget, SourceKind};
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
    /// it is not a whole display.
    fn key(&self, source_id: &str) -> Option<SessionKey> {
        let program = self.program.get()?.borrow().clone();
        let loaded = program.project?;
        let source = loaded.project.source(&source_id.into())?;
        let SourceKind::Screen(screen) = &source.kind else {
            return None;
        };
        let window = screen
            .settings
            .as_ref()
            .and_then(|settings| settings.capture_target)
            .is_some_and(|target| target == CaptureTarget::Window);
        if window {
            return None;
        }
        Some(SessionKey::DisplayPreview {
            id: screen.display_id.clone()?,
        })
    }
}

impl SourcePreviews for Hub {
    fn open(&self, source_id: &str) -> Result<Box<dyn SourceWatch>, SourcePreviewError> {
        let key = self.key(source_id).ok_or(SourcePreviewError::NotFound)?;
        // Take the place first, so two clients that arrive together cannot both get the last one.
        if self.open.fetch_add(1, Ordering::AcqRel) >= self.max {
            self.open.fetch_sub(1, Ordering::AcqRel);
            return Err(SourcePreviewError::Busy);
        }
        Ok(Box::new(Watch {
            subscription: self.manager.acquire(key),
            place: Place(Arc::clone(&self.open)),
        }))
    }
}

/// One of the places `--max-previews` allows.
struct Place(Arc<AtomicUsize>);

impl Drop for Place {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

struct Watch {
    subscription: Subscription,
    place: Place,
}

impl SourceWatch for Watch {
    fn newest(&self) -> Option<u64> {
        self.subscription
            .source()
            .frames
            .borrow()
            .as_ref()
            .map(|frame| frame.seq)
    }

    fn latest(&self, width: u32) -> Option<(u64, PreviewPixels)> {
        let _ = &self.place;
        let frame = self.subscription.source().frames.borrow().clone()?;
        let (width, height, rgba) = frame.downscaled_rgba(width)?;
        Some((frame.seq, PreviewPixels { width, height, rgba }))
    }
}
