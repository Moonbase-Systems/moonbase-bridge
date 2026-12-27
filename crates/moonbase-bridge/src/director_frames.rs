//! The camera pictures of the director plugin (`GET /director/cameras/...`).
//!
//! A thread holds a subscription to each watched camera while a plugin that asked for frames runs
//! in `auto`, so the camera is open also when Program does not show it. A picture is scaled on the
//! thread of the request that asks for it: the renderer and the camera threads do no extra work,
//! and none of the `--max-previews` places is taken.

use std::collections::HashMap;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::thread;
use std::time::Duration;

use bridge_director::{CameraFrames, Handle, Stage, WatchedCamera};
use bridge_platform::{MediaClock, SessionKey, SourceManager, Subscription};
use bridge_server::{CameraAnswer, CameraPicture, DirectorCameras};
use bridge_session::{LoadedProject, ProgramView};
use tokio::sync::watch;
use tracing::error;

use crate::previews::camera_device_request;

/// How often the subscriptions follow the document and the mode.
const PERIOD: Duration = Duration::from_millis(250);

/// One watched camera.
struct Held {
    source_id: String,
    /// What the project asks of the camera. Not the key of the subscription: that is the session
    /// of the device that was open, which may ask for something else. A change of what the project
    /// asks moves the subscription, so the device can open in the new mode.
    asked: SessionKey,
    subscription: Subscription,
}

/// The sequence numbers of one camera as the plugin sees them. A reopened camera counts from the
/// start again; these go on.
#[derive(Default, Clone, Copy)]
struct Sequence {
    base: u64,
    last: u64,
}

impl Sequence {
    fn next(&mut self, frame: u64) -> u64 {
        if frame < self.last {
            self.base += self.last;
        }
        self.last = frame;
        self.base + frame
    }
}

#[derive(Default)]
struct Cameras {
    /// Studio camera id -> what it holds.
    open: HashMap<String, Held>,
    sequences: HashMap<String, Sequence>,
}

/// The pictures, and the director they belong to once it runs.
#[derive(Default)]
pub(crate) struct Pictures {
    cameras: Mutex<Cameras>,
    director: OnceLock<Handle>,
}

impl Pictures {
    fn lock(&self) -> MutexGuard<'_, Cameras> {
        self.cameras.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The director, once it started.
    pub(crate) fn director(&self) -> Option<&Handle> {
        self.director.get()
    }

    /// The newest picture of the open camera `camera_id` that draws `source_id`.
    fn newest(&self, camera_id: &str, source_id: &str, width: u32) -> Option<CameraPicture> {
        // Cloned out, so scaling holds no lock.
        let (frame, seq) = {
            let mut cameras = self.lock();
            let held = cameras.open.get(camera_id).filter(|held| held.source_id == source_id)?;
            let frame = held.subscription.source().frames.borrow().clone()?;
            let seq = cameras
                .sequences
                .entry(camera_id.to_owned())
                .or_default()
                .next(frame.seq);
            (frame, seq)
        };
        let (width, height, rgba) = frame.downscaled_rgba(width)?;
        let age_ms = if frame.captured_ns == 0 {
            0
        } else {
            MediaClock::now_ns().saturating_sub(frame.captured_ns) / 1_000_000
        };
        Some(CameraPicture {
            seq,
            age_ms,
            width,
            height,
            rgba,
        })
    }
}

impl DirectorCameras for Pictures {
    fn picture(&self, camera_id: &str, width: Option<u32>) -> CameraAnswer {
        let Some(director) = self.director() else {
            return CameraAnswer::Unknown;
        };
        match director.camera_frames(camera_id) {
            CameraFrames::Unknown => CameraAnswer::Unknown,
            CameraFrames::NotNow => CameraAnswer::NotNow,
            CameraFrames::Source {
                source_id,
                width: default,
            } => self
                .newest(camera_id, &source_id, width.unwrap_or(default))
                .map_or(CameraAnswer::NotNow, CameraAnswer::Picture),
        }
    }
}

/// The state of the thread, apart from the thread, so a test can drive it.
struct Tap {
    manager: Arc<SourceManager>,
    pictures: Arc<Pictures>,
    project: Option<Arc<LoadedProject>>,
    watched: Vec<WatchedCamera>,
}

impl Tap {
    fn new(manager: Arc<SourceManager>, pictures: Arc<Pictures>) -> Self {
        Self {
            manager,
            pictures,
            project: None,
            watched: Vec::new(),
        }
    }

    /// One pass. `active`: a plugin wants pictures now.
    fn step(&mut self, view: &ProgramView, active: bool) {
        let Some(loaded) = view.project.as_ref().filter(|_| active) else {
            self.pictures.lock().open.clear();
            self.watched.clear();
            self.project = None;
            return;
        };
        if !self.project.as_ref().is_some_and(|known| Arc::ptr_eq(known, loaded)) {
            self.watched = Stage::from_project(&loaded.project).watched;
            self.project = Some(Arc::clone(loaded));
        }
        let mut cameras = self.pictures.lock();
        cameras
            .open
            .retain(|camera_id, _| self.watched.iter().any(|watched| &watched.camera_id == camera_id));
        for camera in &self.watched {
            let Some((device, request)) = camera_device_request(&loaded.project, &camera.source_id) else {
                cameras.open.remove(&camera.camera_id);
                continue;
            };
            let asked = SessionKey::Camera {
                id: device.clone(),
                request,
            };
            if cameras
                .open
                .get(&camera.camera_id)
                .is_none_or(|held| held.asked != asked || held.source_id != camera.source_id)
            {
                // Let the old subscription go first: `camera_key` would join it again.
                cameras.open.remove(&camera.camera_id);
                let subscription = self.manager.acquire(self.manager.camera_key(&device, request));
                cameras.open.insert(
                    camera.camera_id.clone(),
                    Held {
                        source_id: camera.source_id.clone(),
                        asked,
                        subscription,
                    },
                );
            }
        }
    }
}

/// Gives the pictures their director and, with cameras, starts the thread.
pub(crate) fn start(
    pictures: &Arc<Pictures>,
    director: Option<&Handle>,
    manager: Option<Arc<SourceManager>>,
    program: &watch::Receiver<ProgramView>,
    attended: &watch::Receiver<bool>,
) {
    let Some(director) = director else {
        return;
    };
    let _ = pictures.director.set(director.clone());
    let Some(manager) = manager else {
        return;
    };
    let tap = Tap::new(manager, Arc::clone(pictures));
    let (program, attended, director) = (program.clone(), attended.clone(), director.clone());
    let spawned = thread::Builder::new()
        .name("director-frames".to_owned())
        .spawn(move || {
            let outcome = catch_unwind(AssertUnwindSafe(|| run(tap, &program, &director, &attended)));
            if let Err(panic) = outcome {
                let reason = panic
                    .downcast_ref::<&str>()
                    .map(|text| (*text).to_owned())
                    .or_else(|| panic.downcast_ref::<String>().cloned())
                    .unwrap_or_default();
                error!(panic = %reason, "the director's frames failed; the plugin gets no pictures");
            }
        });
    if let Err(error) = spawned {
        error!(%error, "cannot start the director's frames; the plugin gets no pictures");
    }
}

fn run(mut tap: Tap, program: &watch::Receiver<ProgramView>, director: &Handle, attended: &watch::Receiver<bool>) {
    loop {
        thread::sleep(PERIOD);
        // Separate statements, in this order. `watches_cameras` takes the director's lock, which the
        // director holds while it switches Program, and a switch waits for the write lock of
        // `program`: holding the borrow of `program` here would wait in a circle.
        // With no Studio and nothing on air there is nobody to choose a scene for.
        let active = director.watches_cameras() && *attended.borrow();
        let view = program.borrow().clone();
        tap.step(&view, active);
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;
    use std::time::Instant;

    use bridge_contract::ProjectBlob;
    use bridge_platform::{LiveError, LiveSink, Session, SessionFactory, VideoFrame};
    use serde_json::{Value, json};

    use super::*;

    const CAMERAS: [&str; 3] = [
        "00000000-0000-4000-8000-000000000024",
        "00000000-0000-4000-8000-000000000025",
        "00000000-0000-4000-8000-000000000026",
    ];
    const FIRST_SOURCE: &str = "00000000-0000-4000-8000-000000000007";

    /// Publishes one 640 x 360 frame as soon as a session opens.
    struct Frames;

    struct Idle;

    impl Session for Idle {}

    impl SessionFactory for Frames {
        fn open(&self, _key: &SessionKey, sink: LiveSink) -> Result<Box<dyn Session>, LiveError> {
            sink.publish(VideoFrame::bgra(7, 0, 640, 360, 2560, vec![90; 640 * 360 * 4]));
            Ok(Box::new(Idle))
        }
    }

    fn tap() -> Tap {
        let manager = SourceManager::manual(Box::new(Frames), Duration::from_secs(10), Duration::from_secs(1));
        Tap::new(Arc::new(manager), Arc::default())
    }

    fn view(edit: impl FnOnce(&mut Value)) -> ProgramView {
        let path =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../bridge-project/tests/fixtures/studio/studio-room.json");
        let mut value: Value = serde_json::from_str(&fs::read_to_string(path).expect("fixture")).expect("json");
        edit(&mut value);
        let Value::Object(map) = value else {
            panic!("not an object")
        };
        let parsed = bridge_project::parse(&ProjectBlob(map)).expect("parses");
        ProgramView {
            project: Some(Arc::new(LoadedProject {
                revision: 1,
                project: parsed.project,
                issues: parsed.issues,
            })),
            scene_id: None,
        }
    }

    fn open_all(tap: &mut Tap, view: &ProgramView) {
        tap.step(view, true);
        tap.manager.sweep(Instant::now());
    }

    #[test]
    fn an_active_tap_holds_the_watched_cameras_and_scales_on_request() {
        let mut tap = tap();
        open_all(&mut tap, &view(|_| {}));
        assert_eq!(tap.pictures.lock().open.len(), 3);
        let picture = tap.pictures.newest(CAMERAS[0], FIRST_SOURCE, 320).expect("a picture");
        assert_eq!((picture.width, picture.height, picture.seq), (320, 180, 7));
        assert_eq!(picture.rgba.len(), 320 * 180 * 4);
        assert!(tap.pictures.newest(CAMERAS[0], "another", 320).is_none());
    }

    #[test]
    fn an_inactive_tap_lets_the_cameras_go() {
        let mut tap = tap();
        let program = view(|_| {});
        open_all(&mut tap, &program);
        tap.step(&program, false);
        assert!(tap.pictures.lock().open.is_empty());
        assert!(tap.pictures.newest(CAMERAS[0], FIRST_SOURCE, 320).is_none());
    }

    #[test]
    fn a_new_camera_mode_moves_the_subscription() {
        let mut tap = tap();
        open_all(&mut tap, &view(|_| {}));
        let key = |tap: &Tap| tap.pictures.lock().open[CAMERAS[0]].subscription.key().clone();
        let before = key(&tap);
        // The operator asks for another size of the first camera.
        let changed = view(|value| {
            let sources = value["project"]["sources"].as_array_mut().expect("sources");
            let source = sources
                .iter_mut()
                .find(|source| source["id"] == FIRST_SOURCE)
                .expect("source");
            source["settings"] = json!({ "width": 640, "height": 360, "frameRate": 15 });
        });
        open_all(&mut tap, &changed);
        assert_ne!(before, key(&tap));
    }

    #[test]
    fn sequence_numbers_go_on_after_a_reopen() {
        let mut sequence = Sequence::default();
        assert_eq!(sequence.next(5), 5);
        assert_eq!(sequence.next(5), 5);
        assert_eq!(sequence.next(2), 7);
        assert_eq!(sequence.next(3), 8);
    }
}
