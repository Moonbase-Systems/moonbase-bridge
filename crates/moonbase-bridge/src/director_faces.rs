//! The face model of the director (stage 11, part H): its own thread, fed by director-frames.
//! It loads ONNX Runtime from the downloaded package when the package is ready, counts faces in
//! each picture and hands the counts to the director. A failure turns only the face analysis off.
//!
//! ONNX Runtime keeps the library it loaded until the process ends, so when the package goes away
//! (a new download starts) the thread lets go of the model and the session only. On Windows the
//! library file then stays locked and a repair download may need a restart of Bridge.

use std::any::Any;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender, TryRecvError, sync_channel};
use std::thread;
use std::time::{Duration, Instant};

use bridge_contract::{director_module, module_error};
use bridge_director::FaceReading;
use bridge_faces::{Detector, FaceBox, FaceError, FacePicture};
use bridge_modules::{Installed, MODEL_FILE, ModulesHandle, Runtime};
use tokio::sync::watch;
use tracing::{debug, error, info, warn};

/// Pictures waiting for the model. A full queue drops the picture.
pub(crate) const QUEUE: usize = 4;
/// Failed runs in a row that turn the analysis off.
const MAX_ERRORS_IN_A_ROW: u32 = 3;
/// The answer of a thread that panicked, to every package that comes after.
const DEAD: &str = "the face model crashed earlier; restart Bridge";
/// How often the thread looks at the package when it has nothing to do.
const POLL: Duration = Duration::from_secs(1);
/// How often the thread says what it did, at `debug`.
const REPORT_EVERY: Duration = Duration::from_secs(10);

/// The way to the model thread.
#[derive(Debug, Clone)]
pub(crate) struct Faces {
    tx: SyncSender<FacePicture>,
    wanted: Arc<AtomicBool>,
}

impl Faces {
    /// The model runs and the face rule can use it. Read by director-frames before each pass.
    pub(crate) fn wanted(&self) -> bool {
        self.wanted.load(Ordering::SeqCst)
    }

    /// Never blocks: a full queue drops the picture.
    pub(crate) fn push(&self, picture: FacePicture) {
        let _ = self.tx.try_send(picture);
    }
}

/// What the thread asks of a detector, so a test can put a fake in its place.
pub(crate) trait Detect {
    fn detect(&mut self, picture: &FacePicture) -> Result<Vec<FaceBox>, FaceError>;
}

impl Detect for Detector {
    fn detect(&mut self, picture: &FacePicture) -> Result<Vec<FaceBox>, FaceError> {
        Detector::detect(self, picture)
    }
}

/// Why the detector stopped.
#[derive(Debug, PartialEq, Eq)]
enum Ended {
    /// The package changed or went away.
    Package,
    /// Nobody can send pictures any more.
    Closed,
    /// The model failed. `panicked`: it is not safe to go on in this process.
    Failed { message: String, panicked: bool },
}

fn panic_text(panic: &(dyn Any + Send)) -> String {
    panic
        .downcast_ref::<&str>()
        .map(|text| (*text).to_owned())
        .or_else(|| panic.downcast_ref::<String>().cloned())
        .unwrap_or_default()
}

fn reading_of(picture: &FacePicture, faces: &[FaceBox]) -> FaceReading {
    let best = faces
        .iter()
        .map(|face| face.score)
        .filter(|score| score.is_finite())
        .fold(0.0_f32, f32::max);
    FaceReading {
        camera_id: picture.camera_id.clone(),
        faces: u32::try_from(faces.len()).unwrap_or(u32::MAX),
        best_score: best,
    }
}

/// Runs the detector on the pictures until `stop` says so, the model fails or the queue closes.
fn serve<D: Detect>(
    detector: &mut D,
    pictures: &Receiver<FacePicture>,
    poll: Duration,
    stop: &dyn Fn() -> bool,
    publish: &dyn Fn(FaceReading),
) -> Ended {
    let (mut errors, mut count, mut slowest, mut reported) = (0_u32, 0_u64, Duration::ZERO, Instant::now());
    loop {
        if stop() {
            return Ended::Package;
        }
        let picture = match pictures.recv_timeout(poll) {
            Ok(picture) => picture,
            Err(RecvTimeoutError::Timeout) => continue,
            Err(RecvTimeoutError::Disconnected) => return Ended::Closed,
        };
        let started = Instant::now();
        let result = catch_unwind(AssertUnwindSafe(|| detector.detect(&picture)));
        slowest = slowest.max(started.elapsed());
        count += 1;
        match result {
            Ok(Ok(faces)) => {
                errors = 0;
                publish(reading_of(&picture, &faces));
            }
            Ok(Err(error)) => {
                errors += 1;
                warn!(%error, errors, "a face run failed");
                if errors >= MAX_ERRORS_IN_A_ROW {
                    return Ended::Failed {
                        message: error.to_string(),
                        panicked: false,
                    };
                }
            }
            Err(panic) => {
                return Ended::Failed {
                    message: format!("panic: {}", panic_text(&*panic)),
                    panicked: true,
                };
            }
        }
        if reported.elapsed() >= REPORT_EVERY {
            debug!(
                pictures = count,
                max_ms = u64::try_from(slowest.as_millis()).unwrap_or(u64::MAX),
                "director faces"
            );
            (count, slowest, reported) = (0, Duration::ZERO, Instant::now());
        }
    }
}

/// What the loop reports about the model, and where it gets what it needs.
struct Ports<'a, D> {
    load: &'a dyn Fn(&Installed) -> Result<D, FaceError>,
    publish: &'a dyn Fn(FaceReading),
    report: &'a dyn Fn(Runtime),
    wanted: &'a AtomicBool,
    poll: Duration,
}

/// The loop of the thread. Returns when the thread should end.
fn run<D: Detect>(
    mut installed: watch::Receiver<Option<Installed>>,
    pictures: &Receiver<FacePicture>,
    ports: &Ports<'_, D>,
) {
    // The package the model failed with: wait for another one (a repair download).
    let mut failed = false;
    // After a panic nothing in this process is safe to load again: every new package gets the same
    // answer, so a repair download does not look like it worked.
    let mut dead = false;
    loop {
        loop {
            match pictures.try_recv() {
                Ok(_) => {}
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => return,
            }
        }
        if installed.has_changed().is_err() {
            return;
        }
        // One read: a change between two reads would be marked as seen and missed.
        let (changed, current) = {
            let seen = installed.borrow_and_update();
            (seen.has_changed(), seen.clone())
        };
        if dead {
            if changed && current.is_some() {
                (ports.report)(Runtime::Failed {
                    code: module_error::MODEL_FAILED,
                    message: DEAD.to_owned(),
                });
            }
            thread::sleep(ports.poll);
            continue;
        }
        if changed {
            failed = false;
        }
        let Some(package) = current.filter(|_| !failed) else {
            thread::sleep(ports.poll);
            continue;
        };
        match catch_unwind(AssertUnwindSafe(|| (ports.load)(&package))) {
            Ok(Ok(mut detector)) => {
                (ports.report)(Runtime::Running);
                ports.wanted.store(true, Ordering::SeqCst);
                info!("the face model runs");
                let ended = serve(
                    &mut detector,
                    pictures,
                    ports.poll,
                    &|| installed.has_changed().unwrap_or(true),
                    ports.publish,
                );
                ports.wanted.store(false, Ordering::SeqCst);
                // Let go of the session before anything else touches the package.
                drop(detector);
                match ended {
                    Ended::Package => (ports.report)(Runtime::Idle),
                    Ended::Closed => return,
                    Ended::Failed { message, panicked } => {
                        error!(%message, "the face model failed; the face analysis is off");
                        let message = if panicked {
                            format!("{message}; restart Bridge")
                        } else {
                            message
                        };
                        (ports.report)(Runtime::Failed {
                            code: module_error::MODEL_FAILED,
                            message,
                        });
                        failed = true;
                        dead = panicked;
                    }
                }
            }
            Ok(Err(error)) => {
                let mut message = error.to_string();
                if bridge_faces::library_loaded() {
                    message.push_str("; restart Bridge if downloading the package again does not help");
                }
                error!(%message, "the face model does not load; the face analysis is off");
                (ports.report)(Runtime::Failed {
                    code: error.code(),
                    message,
                });
                failed = true;
            }
            Err(panic) => {
                let message = format!("panic: {}", panic_text(&*panic));
                error!(%message, "loading the face model panicked; the face analysis is off");
                (ports.report)(Runtime::Failed {
                    code: module_error::MODEL_FAILED,
                    message: format!("{message}; restart Bridge"),
                });
                dead = true;
            }
        }
    }
}

/// Starts the thread. A panic of the model leaves it answering `model_failed`; the director goes
/// on with sound.
pub(crate) fn spawn(modules: ModulesHandle, director: bridge_director::Handle) -> std::io::Result<Faces> {
    let (tx, rx) = sync_channel(QUEUE);
    let wanted = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&wanted);
    thread::Builder::new()
        .name("director-faces".to_owned())
        .spawn(move || {
            let ports = Ports {
                load: &|package: &Installed| Detector::load(&package.library, &package.file(MODEL_FILE)),
                publish: &|reading| director.push_faces(reading),
                report: &|runtime| modules.set_runtime(director_module::FACE, runtime),
                wanted: &flag,
                poll: POLL,
            };
            if let Err(panic) = catch_unwind(AssertUnwindSafe(|| {
                run(modules.installed(director_module::FACE), &rx, &ports);
            })) {
                let message = format!("panic: {}; restart Bridge", panic_text(&*panic));
                error!(%message, "the face thread failed; the face analysis is off, the program goes on");
                flag.store(false, Ordering::SeqCst);
                modules.set_runtime(
                    director_module::FACE,
                    Runtime::Failed {
                        code: module_error::MODEL_FAILED,
                        message,
                    },
                );
            }
        })?;
    Ok(Faces { tx, wanted })
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::Mutex;
    use std::sync::atomic::AtomicUsize;

    use super::*;

    const POLL_TEST: Duration = Duration::from_millis(20);
    const WAIT: Duration = Duration::from_secs(5);

    fn picture(camera: &str) -> FacePicture {
        FacePicture {
            camera_id: camera.to_owned(),
            width: 4,
            height: 4,
            rgba: vec![0; 64],
        }
    }

    fn face(score: f32) -> FaceBox {
        FaceBox {
            x1: 0.0,
            y1: 0.0,
            x2: 1.0,
            y2: 1.0,
            score,
        }
    }

    fn package(name: &str) -> Installed {
        Installed {
            dir: PathBuf::from(name),
            library: PathBuf::from(name).join("library"),
        }
    }

    /// Answers from a script, then with no faces. Counts its drops.
    struct Fake {
        script: Vec<Result<Vec<FaceBox>, FaceError>>,
        panic_on: Option<usize>,
        calls: usize,
        drops: Arc<AtomicUsize>,
    }

    impl Fake {
        fn new(script: Vec<Result<Vec<FaceBox>, FaceError>>, drops: &Arc<AtomicUsize>) -> Self {
            Self {
                script,
                panic_on: None,
                calls: 0,
                drops: Arc::clone(drops),
            }
        }
    }

    impl Detect for Fake {
        fn detect(&mut self, _: &FacePicture) -> Result<Vec<FaceBox>, FaceError> {
            self.calls += 1;
            assert!(Some(self.calls) != self.panic_on, "the model crashed");
            if self.script.is_empty() {
                Ok(Vec::new())
            } else {
                self.script.remove(0)
            }
        }
    }

    impl Drop for Fake {
        fn drop(&mut self) {
            self.drops.fetch_add(1, Ordering::SeqCst);
        }
    }

    fn run_serve(fake: &mut Fake, pictures: Vec<FacePicture>) -> (Ended, Vec<FaceReading>) {
        let (tx, rx) = sync_channel(QUEUE.max(pictures.len()));
        for picture in pictures {
            tx.send(picture).expect("queued");
        }
        // The queue is closed: the loop ends when it is empty.
        drop(tx);
        let readings = Mutex::new(Vec::new());
        let ended = serve(fake, &rx, POLL_TEST, &|| false, &|reading| {
            readings.lock().expect("lock").push(reading);
        });
        (ended, readings.into_inner().expect("lock"))
    }

    #[test]
    fn a_reading_goes_to_the_director() {
        let drops = Arc::new(AtomicUsize::new(0));
        let mut fake = Fake::new(vec![Ok(vec![face(0.8), face(0.95)]), Ok(Vec::new())], &drops);
        let (ended, readings) = run_serve(&mut fake, vec![picture("a"), picture("b")]);
        assert_eq!(ended, Ended::Closed);
        assert_eq!(
            readings,
            [
                FaceReading {
                    camera_id: "a".to_owned(),
                    faces: 2,
                    best_score: 0.95
                },
                FaceReading {
                    camera_id: "b".to_owned(),
                    faces: 0,
                    best_score: 0.0
                },
            ]
        );
    }

    #[test]
    fn three_errors_in_a_row_turn_the_face_analysis_off() {
        let drops = Arc::new(AtomicUsize::new(0));
        let run_error = || Err(FaceError::Run("bad".to_owned()));
        // Two errors and a success do not count: the counter starts again.
        let mut fake = Fake::new(
            vec![run_error(), run_error(), Ok(Vec::new()), run_error(), run_error()],
            &drops,
        );
        let (ended, readings) = run_serve(&mut fake, (0..5).map(|_| picture("a")).collect());
        assert_eq!(ended, Ended::Closed);
        assert_eq!(readings.len(), 1);
        let mut fake = Fake::new(vec![run_error(), run_error(), run_error()], &drops);
        let (ended, readings) = run_serve(&mut fake, (0..5).map(|_| picture("a")).collect());
        assert!(matches!(ended, Ended::Failed { panicked: false, .. }), "{ended:?}");
        assert!(readings.is_empty());
    }

    #[test]
    fn a_panicking_detector_turns_only_faces_off() {
        let drops = Arc::new(AtomicUsize::new(0));
        let mut fake = Fake::new(Vec::new(), &drops);
        fake.panic_on = Some(2);
        let (ended, readings) = run_serve(&mut fake, vec![picture("a"), picture("a"), picture("a")]);
        assert_eq!(readings.len(), 1);
        match ended {
            Ended::Failed { message, panicked } => {
                assert!(panicked);
                assert!(message.contains("the model crashed"), "{message}");
            }
            other => panic!("{other:?}"),
        }
    }

    /// The loop on its own thread, with a fake loader and a recorded report.
    struct Rig {
        installed: watch::Sender<Option<Installed>>,
        pictures: SyncSender<FacePicture>,
        reports: Arc<Mutex<Vec<String>>>,
        readings: Arc<Mutex<Vec<FaceReading>>>,
        wanted: Arc<AtomicBool>,
        drops: Arc<AtomicUsize>,
        loads: Arc<AtomicUsize>,
        done: Option<thread::JoinHandle<()>>,
    }

    fn rig(fail_first_loads: usize, panic_in_detect: bool) -> Rig {
        let (installed, rx) = watch::channel(None);
        let (pictures, queue) = sync_channel(QUEUE);
        let reports = Arc::new(Mutex::new(Vec::new()));
        let readings = Arc::new(Mutex::new(Vec::new()));
        let wanted = Arc::new(AtomicBool::new(false));
        let drops = Arc::new(AtomicUsize::new(0));
        let loads = Arc::new(AtomicUsize::new(0));
        let done = {
            let (reports, readings, wanted, drops, loads) = (
                Arc::clone(&reports),
                Arc::clone(&readings),
                Arc::clone(&wanted),
                Arc::clone(&drops),
                Arc::clone(&loads),
            );
            thread::spawn(move || {
                let load = |_: &Installed| {
                    let n = loads.fetch_add(1, Ordering::SeqCst);
                    if n < fail_first_loads {
                        return Err(FaceError::WrongRuntime(None));
                    }
                    let mut fake = Fake::new(Vec::new(), &drops);
                    fake.panic_on = panic_in_detect.then_some(1);
                    Ok(fake)
                };
                let publish = |reading| readings.lock().expect("lock").push(reading);
                let report = |runtime: Runtime| {
                    reports.lock().expect("lock").push(match runtime {
                        Runtime::Idle => "idle".to_owned(),
                        Runtime::Running => "running".to_owned(),
                        Runtime::Failed { code, .. } => code.to_owned(),
                    });
                };
                let ports = Ports {
                    load: &load,
                    publish: &publish,
                    report: &report,
                    wanted: &wanted,
                    poll: POLL_TEST,
                };
                run(rx, &queue, &ports);
            })
        };
        Rig {
            done: Some(done),
            installed,
            pictures,
            reports,
            readings,
            wanted,
            drops,
            loads,
        }
    }

    fn wait_for(what: &str, condition: impl Fn() -> bool) {
        let deadline = Instant::now() + WAIT;
        while !condition() {
            assert!(Instant::now() < deadline, "timed out: {what}");
            thread::sleep(Duration::from_millis(10));
        }
    }

    impl Rig {
        fn join(&mut self) {
            self.done
                .take()
                .expect("not joined yet")
                .join()
                .expect("the thread ends without a panic");
        }

        fn reports(&self) -> Vec<String> {
            self.reports.lock().expect("lock").clone()
        }
    }

    #[test]
    fn the_model_runs_while_the_package_is_ready_and_is_released_when_it_goes() {
        let mut rig = rig(0, false);
        assert!(!rig.wanted.load(Ordering::SeqCst));
        rig.installed.send_replace(Some(package("one")));
        wait_for("running", || rig.wanted.load(Ordering::SeqCst));
        assert_eq!(rig.reports(), ["running"]);
        rig.pictures.send(picture("a")).expect("queue");
        wait_for("a reading", || !rig.readings.lock().expect("lock").is_empty());
        // A download starts: the model is let go.
        rig.installed.send_replace(None);
        wait_for("released", || rig.drops.load(Ordering::SeqCst) == 1);
        assert!(!rig.wanted.load(Ordering::SeqCst));
        wait_for("idle", || rig.reports() == ["running", "idle"]);
        // The new package loads again.
        rig.installed.send_replace(Some(package("two")));
        wait_for("running again", || rig.wanted.load(Ordering::SeqCst));
        assert_eq!(rig.loads.load(Ordering::SeqCst), 2);
        drop(std::mem::replace(&mut rig.pictures, sync_channel(1).0));
        rig.join();
    }

    #[test]
    fn a_load_failure_reports_load_failed() {
        let mut rig = rig(1, false);
        rig.installed.send_replace(Some(package("one")));
        wait_for("failed", || rig.reports() == ["load_failed"]);
        assert!(!rig.wanted.load(Ordering::SeqCst));
        // It does not try the same package again.
        thread::sleep(Duration::from_millis(150));
        assert_eq!(rig.loads.load(Ordering::SeqCst), 1);
        // A repair download is another package: it loads.
        rig.installed.send_replace(None);
        rig.installed.send_replace(Some(package("one")));
        wait_for("running", || rig.wanted.load(Ordering::SeqCst));
        assert_eq!(rig.reports(), ["load_failed", "running"]);
        drop(std::mem::replace(&mut rig.pictures, sync_channel(1).0));
        rig.join();
    }

    #[test]
    fn a_panic_in_a_run_reports_model_failed_and_a_repair_does_not_look_like_it_worked() {
        let mut rig = rig(0, true);
        rig.installed.send_replace(Some(package("one")));
        wait_for("running", || rig.wanted.load(Ordering::SeqCst));
        rig.pictures.send(picture("a")).expect("queue");
        wait_for("failed", || rig.reports() == ["running", "model_failed"]);
        assert!(!rig.wanted.load(Ordering::SeqCst));
        assert_eq!(rig.drops.load(Ordering::SeqCst), 1);
        // A repair download: the answer is the same and nothing loads again.
        rig.installed.send_replace(None);
        rig.installed.send_replace(Some(package("one")));
        wait_for("failed again", || rig.reports().len() == 3);
        assert_eq!(rig.reports()[2], "model_failed");
        assert_eq!(rig.loads.load(Ordering::SeqCst), 1);
        drop(std::mem::replace(&mut rig.pictures, sync_channel(1).0));
        rig.join();
    }

    #[test]
    fn faces_never_blocks_and_wanted_follows_the_flag() {
        let (tx, _rx) = sync_channel(1);
        let faces = Faces {
            tx,
            wanted: Arc::new(AtomicBool::new(false)),
        };
        assert!(!faces.wanted());
        faces.push(picture("a"));
        faces.push(picture("b"));
        faces.wanted.store(true, Ordering::SeqCst);
        assert!(faces.wanted());
    }
}
