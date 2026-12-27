//! Small frames of the director's cameras for the occlusion analysis (stage 11, part G) and, while
//! the face package runs, for the face model (part H).
//!
//! Its own thread, 4 times a second: it holds a subscription to each camera of the scenes the
//! director evaluates, only while the director is in `auto`, reads the newest memory frame and
//! hands a 64 px luma picture to the director. It never touches the renderer, never leases a
//! preview (the camera thread does no extra work) and takes none of the `--max-previews` places.

use std::collections::{HashMap, HashSet};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use bridge_director::{CameraFrame, FACE_FPS, FRAME_FPS, FRAME_WIDTH, OCCLUSION, Stage, WatchedCamera};
use bridge_faces::{FacePicture, PICTURE_WIDTH};
use bridge_platform::{SessionKey, SourceManager, Subscription};
use bridge_session::{LoadedProject, ProgramView};
use tokio::sync::watch;
use tracing::{debug, error};

use crate::director_faces::Faces;
use crate::previews::camera_device_request;

/// Time between two passes.
pub(crate) const PERIOD: Duration = Duration::from_millis(1000 / FRAME_FPS as u64);

/// How often the thread says what it did, at `debug`.
const REPORT_EVERY: Duration = Duration::from_secs(10);

/// One watched camera.
struct Held {
    /// What the project asks of the camera. Not the key of the subscription: that is the session
    /// of the device that was open, which may ask for something else. A change of what the project
    /// asks moves the subscription, so the device can open in the new mode.
    asked: SessionKey,
    subscription: Subscription,
    last_seq: Option<u64>,
}

/// The state of the thread, apart from the thread, so a test can drive it.
pub(crate) struct Tap {
    manager: Arc<SourceManager>,
    project: Option<Arc<LoadedProject>>,
    watched: Vec<WatchedCamera>,
    /// Whether the occlusion analysis reads the frames.
    occlusion: bool,
    /// Cameras whose faces the model reads (empty while the model does not run).
    face_cameras: HashSet<String>,
    /// The `faces` of the last pass: a change makes the cameras count again.
    faces: bool,
    /// Passes since the tap started; every `PASSES_PER_FACE`th one makes face pictures.
    pass: u32,
    /// Studio camera id -> what it holds.
    open: HashMap<String, Held>,
}

/// A face picture every this many passes: `FACE_FPS` a second at `FRAME_FPS` passes a second.
const PASSES_PER_FACE: u32 = FRAME_FPS.div_ceil(FACE_FPS);

impl Tap {
    pub(crate) fn new(manager: Arc<SourceManager>) -> Self {
        Self {
            manager,
            project: None,
            watched: Vec::new(),
            occlusion: false,
            face_cameras: HashSet::new(),
            faces: false,
            pass: 0,
            open: HashMap::new(),
        }
    }

    /// One pass. `active`: the director is in auto and did not fail. `faces`: the face model runs.
    /// Calls `push` for each camera that has a new frame and `push_face` for each close or medium
    /// camera with a new frame on every second pass. Holds no lock of the director while it runs.
    pub(crate) fn step(
        &mut self,
        view: &ProgramView,
        active: bool,
        faces: bool,
        push: &mut dyn FnMut(CameraFrame),
        push_face: &mut dyn FnMut(FacePicture),
    ) {
        let Some(loaded) = view.project.as_ref().filter(|_| active) else {
            self.open.clear();
            self.watched.clear();
            self.face_cameras.clear();
            self.project = None;
            return;
        };
        let known = self.project.as_ref().is_some_and(|known| Arc::ptr_eq(known, loaded));
        if !known || faces != self.faces {
            let stage = Stage::from_project(&loaded.project);
            self.watched = stage.watched_cameras_with(faces);
            self.occlusion = stage.rule_enabled(OCCLUSION);
            self.face_cameras = if faces {
                stage
                    .face_cameras()
                    .into_iter()
                    .map(|camera| camera.camera_id)
                    .collect()
            } else {
                HashSet::new()
            };
            self.project = Some(Arc::clone(loaded));
            self.faces = faces;
        }
        self.pass = self.pass.wrapping_add(1);
        let face_pass = self.pass.is_multiple_of(PASSES_PER_FACE);
        self.open
            .retain(|camera_id, _| self.watched.iter().any(|watched| &watched.camera_id == camera_id));
        for camera in &self.watched {
            let Some((device, request)) = camera_device_request(&loaded.project, &camera.source_id) else {
                self.open.remove(&camera.camera_id);
                continue;
            };
            let asked = SessionKey::Camera {
                id: device.clone(),
                request,
            };
            if self.open.get(&camera.camera_id).is_none_or(|held| held.asked != asked) {
                // Let the old subscription go first: `camera_key` would join it again.
                self.open.remove(&camera.camera_id);
                let subscription = self.manager.acquire(self.manager.camera_key(&device, request));
                self.open.insert(
                    camera.camera_id.clone(),
                    Held {
                        asked,
                        subscription,
                        last_seq: None,
                    },
                );
            }
            let Some(held) = self.open.get_mut(&camera.camera_id) else {
                continue;
            };
            // The borrow ends with this statement: the camera thread publishes under the write lock.
            let frame = held.subscription.source().frames.borrow().clone();
            let Some(frame) = frame.filter(|frame| Some(frame.seq) != held.last_seq) else {
                continue;
            };
            held.last_seq = Some(frame.seq);
            if face_pass
                && self.face_cameras.contains(&camera.camera_id)
                && let Some((width, height, rgba)) = frame.downscaled_rgba(PICTURE_WIDTH)
            {
                push_face(FacePicture {
                    camera_id: camera.camera_id.clone(),
                    width,
                    height,
                    rgba,
                });
            }
            if self.occlusion
                && let Some((width, height, luma)) = frame.luma_grid(FRAME_WIDTH)
            {
                push(CameraFrame {
                    camera_id: camera.camera_id.clone(),
                    width,
                    height,
                    luma,
                });
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn held(&self) -> usize {
        self.open.len()
    }

    #[cfg(test)]
    fn session_of(&self, camera_id: &str) -> Option<&SessionKey> {
        self.open.get(camera_id).map(|held| held.subscription.key())
    }
}

/// Starts the thread for the director and the cameras Bridge has, when it has both.
pub(crate) fn start(
    director: Option<&bridge_director::Handle>,
    manager: Option<Arc<SourceManager>>,
    program: &watch::Receiver<ProgramView>,
    attended: &watch::Receiver<bool>,
    faces: Option<Faces>,
) {
    if let (Some(director), Some(manager)) = (director, manager) {
        spawn(manager, program.clone(), director.clone(), attended.clone(), faces)
            .inspect_err(|error| error!(%error, "cannot start the director's frames; the lens check is off"))
            .ok();
    }
}

/// Starts the thread. A panic ends it: the signals expire and the director goes on with sound.
pub(crate) fn spawn(
    manager: Arc<SourceManager>,
    program: watch::Receiver<ProgramView>,
    director: bridge_director::Handle,
    attended: watch::Receiver<bool>,
    faces: Option<Faces>,
) -> std::io::Result<()> {
    thread::Builder::new()
        .name("director-frames".to_owned())
        .spawn(move || {
            let outcome = catch_unwind(AssertUnwindSafe(|| {
                run(manager, &program, &director, &attended, faces.as_ref());
            }));
            if let Err(panic) = outcome {
                let reason = panic
                    .downcast_ref::<&str>()
                    .map(|text| (*text).to_owned())
                    .or_else(|| panic.downcast_ref::<String>().cloned())
                    .unwrap_or_default();
                error!(panic = %reason, "the director's frames failed; the lens check is off, the program goes on");
            }
        })?;
    Ok(())
}

fn run(
    manager: Arc<SourceManager>,
    program: &watch::Receiver<ProgramView>,
    director: &bridge_director::Handle,
    attended: &watch::Receiver<bool>,
    faces: Option<&Faces>,
) {
    let mut tap = Tap::new(manager);
    let (mut frames, mut slowest, mut reported) = (0_u64, Duration::ZERO, Instant::now());
    loop {
        thread::sleep(PERIOD);
        // Three separate statements, in this order. `watches_cameras` takes the director's lock,
        // which the director holds while it switches Program, and a switch waits for the write
        // lock of `program`: holding the borrow of `program` here would wait in a circle.
        // With no Studio and nothing on air there is nobody to choose a scene for.
        let active = director.watches_cameras() && *attended.borrow();
        let faces_run = faces.is_some_and(Faces::wanted);
        let view = program.borrow().clone();
        let started = Instant::now();
        tap.step(
            &view,
            active,
            faces_run,
            &mut |frame| {
                frames += 1;
                director.push_frame(frame);
            },
            &mut |picture| {
                if let Some(faces) = faces {
                    faces.push(picture);
                }
            },
        );
        slowest = slowest.max(started.elapsed());
        if reported.elapsed() >= REPORT_EVERY {
            debug!(
                cameras = tap.open.len(),
                frames,
                max_ms = u64::try_from(slowest.as_millis()).unwrap_or(u64::MAX),
                "director frames"
            );
            (frames, slowest, reported) = (0, Duration::ZERO, Instant::now());
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;

    use bridge_contract::ProjectBlob;
    use bridge_platform::{LiveError, LiveSink, Session, SessionFactory, VideoFrame};
    use serde_json::{Value, json};

    use super::*;

    const CAMERAS: [&str; 3] = [
        "00000000-0000-4000-8000-000000000024",
        "00000000-0000-4000-8000-000000000025",
        "00000000-0000-4000-8000-000000000026",
    ];

    /// Publishes one 64 x 36 frame as soon as a session opens.
    struct Frames;

    struct Idle;

    impl Session for Idle {}

    impl SessionFactory for Frames {
        fn open(&self, _key: &SessionKey, sink: LiveSink) -> Result<Box<dyn Session>, LiveError> {
            sink.publish(VideoFrame::bgra(1, 0, 64, 36, 256, vec![0; 64 * 36 * 4]));
            Ok(Box::new(Idle))
        }
    }

    fn manager() -> Arc<SourceManager> {
        Arc::new(SourceManager::manual(
            Box::new(Frames),
            Duration::from_secs(10),
            Duration::from_secs(1),
        ))
    }

    fn view(edit: impl FnOnce(&mut Value)) -> ProgramView {
        let path =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../bridge-project/tests/fixtures/studio/studio-room.json");
        let mut value: Value = serde_json::from_str(&fs::read_to_string(path).expect("fixture")).expect("json");
        value["project"]["settings"]["director"]["analyses"]["occlusion"] = json!({ "enabled": true, "weight": 5 });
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

    /// `step`, then let the manager open what the step asked for, then `step` again.
    fn run_twice(tap: &mut Tap, view: &ProgramView, active: bool) -> Vec<CameraFrame> {
        let mut sent = Vec::new();
        tap.step(view, active, false, &mut |frame| sent.push(frame), &mut |_| {});
        tap.manager.sweep(Instant::now());
        tap.step(view, active, false, &mut |frame| sent.push(frame), &mut |_| {});
        sent
    }

    #[test]
    fn an_active_tap_sends_a_luma_frame_of_each_watched_camera() {
        let mut tap = Tap::new(manager());
        let sent = run_twice(&mut tap, &view(|_| {}), true);
        let ids: Vec<&str> = sent.iter().map(|frame| frame.camera_id.as_str()).collect();
        assert_eq!(ids, CAMERAS);
        for frame in &sent {
            assert_eq!((frame.width, frame.height, frame.luma.len()), (64, 36, 2304));
        }
    }

    #[test]
    fn the_same_frame_is_sent_once() {
        let mut tap = Tap::new(manager());
        let program = view(|_| {});
        assert_eq!(run_twice(&mut tap, &program, true).len(), 3);
        let mut again = Vec::new();
        tap.step(&program, true, false, &mut |frame| again.push(frame), &mut |_| {});
        assert!(again.is_empty());
    }

    #[test]
    fn an_inactive_tap_lets_the_cameras_go() {
        let mut tap = Tap::new(manager());
        let program = view(|_| {});
        run_twice(&mut tap, &program, true);
        assert_eq!(tap.held(), 3);
        assert!(run_twice(&mut tap, &program, false).is_empty());
        assert_eq!(tap.held(), 0);
    }

    #[test]
    fn a_disabled_rule_watches_nothing() {
        let mut tap = Tap::new(manager());
        let program = view(|value| {
            value["project"]["settings"]["director"]["analyses"]["occlusion"] =
                json!({ "enabled": false, "weight": 5 });
        });
        assert!(run_twice(&mut tap, &program, true).is_empty());
        assert_eq!(tap.held(), 0);
    }

    #[test]
    fn a_new_camera_mode_moves_the_tap() {
        let mut tap = Tap::new(manager());
        run_twice(&mut tap, &view(|_| {}), true);
        let camera = CAMERAS[0];
        let before = tap.session_of(camera).cloned().expect("held");
        // The operator asks for another size of the first camera.
        let changed = view(|value| {
            let sources = value["project"]["sources"].as_array_mut().expect("sources");
            let source = sources
                .iter_mut()
                .find(|source| source["id"] == "00000000-0000-4000-8000-000000000007")
                .expect("source");
            source["settings"] = json!({ "width": 640, "height": 360, "frameRate": 15 });
        });
        run_twice(&mut tap, &changed, true);
        let after = tap.session_of(camera).cloned().expect("held");
        assert_ne!(before, after);
        match after {
            SessionKey::Camera { request, .. } => assert_eq!((request.width, request.height), (640, 360)),
            other => panic!("not a camera: {other:?}"),
        }
    }

    /// Opens every camera with a sink the test keeps, so it can publish frame after frame.
    #[derive(Clone, Default)]
    struct Sinks(Arc<std::sync::Mutex<Vec<LiveSink>>>);

    impl SessionFactory for Sinks {
        fn open(&self, _key: &SessionKey, sink: LiveSink) -> Result<Box<dyn Session>, LiveError> {
            self.0.lock().expect("lock").push(sink);
            Ok(Box::new(Idle))
        }
    }

    impl Sinks {
        fn publish_all(&self, seq: u64) {
            for sink in self.0.lock().expect("lock").iter() {
                sink.publish(VideoFrame::bgra(seq, 0, 640, 360, 2560, vec![90; 640 * 360 * 4]));
            }
        }
    }

    fn face_pictures(faces: bool, occlusion: bool) -> (Vec<String>, usize, usize) {
        let sinks = Sinks::default();
        let mut tap = Tap::new(Arc::new(SourceManager::manual(
            Box::new(sinks.clone()),
            Duration::from_secs(10),
            Duration::from_secs(1),
        )));
        let program = view(|value| {
            value["project"]["settings"]["director"]["analyses"]["occlusion"] =
                json!({ "enabled": occlusion, "weight": 5 });
        });
        let (mut pictures, mut frames) = (Vec::new(), 0);
        let mut sizes = std::collections::HashSet::new();
        // The first pass opens the cameras; four passes follow, each with a new frame.
        tap.step(&program, true, faces, &mut |_| {}, &mut |_| {});
        tap.manager.sweep(Instant::now());
        for seq in 1..=4 {
            sinks.publish_all(seq);
            tap.step(&program, true, faces, &mut |_| frames += 1, &mut |picture| {
                sizes.insert((picture.width, picture.height, picture.rgba.len()));
                pictures.push(picture.camera_id);
            });
        }
        assert!(
            sizes.len() <= 1 && sizes.iter().all(|&s| s == (320, 180, 320 * 180 * 4)),
            "{sizes:?}"
        );
        (pictures, frames, tap.held())
    }

    #[test]
    fn an_active_tap_with_faces_sends_pictures_of_close_cameras_twice_a_second() {
        let (pictures, _, _) = face_pictures(true, true);
        let count = |id: &str| pictures.iter().filter(|camera| camera.as_str() == id).count();
        // Four passes at 4 a second: two pictures each of the two close cameras, none of the wide one.
        assert_eq!(count(CAMERAS[1]), 2, "{pictures:?}");
        assert_eq!(count(CAMERAS[2]), 2, "{pictures:?}");
        assert_eq!(count(CAMERAS[0]), 0, "{pictures:?}");
    }

    #[test]
    fn without_faces_no_pictures_are_made() {
        let (pictures, frames, _) = face_pictures(false, true);
        assert!(pictures.is_empty());
        assert_eq!(frames, 12, "the grey frames go on");
    }

    #[test]
    fn faces_alone_watch_the_cameras_but_send_no_grey_frames() {
        let (pictures, frames, held) = face_pictures(true, false);
        assert_eq!(pictures.len(), 4);
        assert_eq!(frames, 0);
        assert_eq!(held, 3);
    }

    #[test]
    fn switching_faces_on_and_off_moves_the_subscriptions() {
        let sinks = Sinks::default();
        let mut tap = Tap::new(Arc::new(SourceManager::manual(
            Box::new(sinks.clone()),
            Duration::from_secs(10),
            Duration::from_secs(1),
        )));
        // `occlusion` is off: only the face model needs the cameras.
        let program = view(|value| {
            value["project"]["settings"]["director"]["analyses"]["occlusion"] =
                json!({ "enabled": false, "weight": 5 });
        });
        tap.step(&program, true, false, &mut |_| {}, &mut |_| {});
        assert_eq!(tap.held(), 0);
        tap.step(&program, true, true, &mut |_| {}, &mut |_| {});
        assert_eq!(tap.held(), 3);
        tap.step(&program, true, false, &mut |_| {}, &mut |_| {});
        assert_eq!(tap.held(), 0);
    }
}
