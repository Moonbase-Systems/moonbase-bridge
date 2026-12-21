//! The director's thread and the handle the rest of Bridge uses.
//!
//! Locks: `Shared` (here) comes before the session's `core`, which comes before the publisher's
//! `hub`. The session never calls the director and the publisher calls nobody, so there is one
//! order. A panic is caught: automatic choice stops, the program goes on.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender, TryRecvError, sync_channel};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use bridge_contract::{
    AudioLevels, DirectorMode, DirectorStatePayload, ErrorCode, ErrorPayload, SceneId, SessionState,
};
use bridge_session::{LoadedProject, ProgramView};
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;
use tokio::sync::watch;
use tracing::{error, info, warn};

use crate::analyzer::{CameraFrame, FaceReading};
use crate::core::Director;
use crate::stage::Stage;

/// How often the loop wakes without input.
pub const TICK: Duration = Duration::from_millis(100);
/// How often a lossy `director.state` goes out while a document is loaded.
pub const STATE_PERIOD_MS: u64 = 200;
/// Readings waiting for the director. A full queue drops the new reading.
pub const LEVELS_QUEUE: usize = 8;

/// How a `director.state` goes out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Delivery {
    /// Never dropped.
    Reliable,
    /// May be dropped for a slow socket.
    Lossy,
}

/// Switches Program like `program.setScene`.
pub type SwitchScene = Box<dyn Fn(&SceneId) -> Result<(), ErrorPayload> + Send>;
/// Sends a `director.state`.
pub type PublishState = Arc<dyn Fn(&DirectorStatePayload, Delivery) + Send + Sync>;

/// What the director needs from Bridge.
pub struct Ports {
    /// The document and the Program scene.
    pub program: watch::Receiver<ProgramView>,
    /// The session state. The director switches only in `ready` and `running`.
    pub session: watch::Receiver<SessionState>,
    /// Switches Program.
    pub switch: SwitchScene,
    /// Sends `director.state`.
    pub publish: PublishState,
}

impl std::fmt::Debug for Ports {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Ports").finish_non_exhaustive()
    }
}

struct Shared {
    mode: DirectorMode,
    failed: bool,
    last: Option<DirectorStatePayload>,
}

enum Input {
    Levels(AudioLevels),
    Frame(CameraFrame),
    Faces(FaceReading),
    Wake,
}

/// The rest of Bridge talks to the director through this.
#[derive(Clone)]
pub struct Handle {
    shared: Arc<Mutex<Shared>>,
    input: SyncSender<Input>,
    publish: PublishState,
}

impl std::fmt::Debug for Handle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let shared = lock(&self.shared);
        f.debug_struct("Handle")
            .field("mode", &shared.mode)
            .field("failed", &shared.failed)
            .finish_non_exhaustive()
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn idle_state(mode: DirectorMode, failed: bool) -> DirectorStatePayload {
    DirectorStatePayload {
        mode,
        failed,
        paused: false,
        decision: None,
        signals: Vec::new(),
        scores: Vec::new(),
    }
}

/// Start the director with the standard analyses and rules.
pub fn spawn(ports: Ports) -> std::io::Result<Handle> {
    spawn_with(ports, Director::standard())
}

/// Start a director you built (for tests).
pub fn spawn_with(ports: Ports, director: Director) -> std::io::Result<Handle> {
    let shared = Arc::new(Mutex::new(Shared {
        mode: DirectorMode::Manual,
        failed: false,
        // Before anything happens Studio still learns the mode after a handshake.
        last: Some(idle_state(DirectorMode::Manual, false)),
    }));
    let (input, rx) = sync_channel(LEVELS_QUEUE);
    let handle = Handle {
        shared: Arc::clone(&shared),
        input,
        publish: Arc::clone(&ports.publish),
    };
    // The thread is detached: it ends when every `Handle` is gone, or with the process.
    thread::Builder::new().name("director".to_owned()).spawn(move || {
        let outcome = catch_unwind(AssertUnwindSafe(|| run(&ports, &shared, director, &rx)));
        if let Err(panic) = outcome {
            let reason = panic
                .downcast_ref::<&str>()
                .map(|text| (*text).to_owned())
                .or_else(|| panic.downcast_ref::<String>().cloned())
                .unwrap_or_default();
            error!(panic = %reason, "the director failed; the automatic choice is off, the program goes on");
            let payload = idle_state(DirectorMode::Manual, true);
            // Send and store under one lock, so a repeat after a handshake never sends an older state later.
            let mut guard = lock(&shared);
            guard.failed = true;
            guard.mode = DirectorMode::Manual;
            (ports.publish)(&payload, Delivery::Reliable);
            guard.last = Some(payload);
        }
    })?;
    Ok(handle)
}

impl Handle {
    /// From the levels task. Never blocks: a full queue drops the reading.
    pub fn push_levels(&self, levels: AudioLevels) {
        let _ = self.input.try_send(Input::Levels(levels));
    }

    /// From the frames thread. Never blocks: a full queue drops the frame, the next one comes in
    /// a quarter of a second.
    pub fn push_frame(&self, frame: CameraFrame) {
        let _ = self.input.try_send(Input::Frame(frame));
    }

    /// From the face thread. Never blocks: a full queue drops the reading.
    pub fn push_faces(&self, reading: FaceReading) {
        let _ = self.input.try_send(Input::Faces(reading));
    }

    /// Whether the director wants camera frames now: it is in `auto` and did not fail. The lock
    /// is released before this returns, so call it before anything else that waits.
    pub fn watches_cameras(&self) -> bool {
        let shared = lock(&self.shared);
        shared.mode == DirectorMode::Auto && !shared.failed
    }

    /// `director.setMode`.
    pub fn set_mode(&self, mode: DirectorMode) -> Result<(), ErrorPayload> {
        {
            let mut shared = lock(&self.shared);
            if shared.failed && mode == DirectorMode::Auto {
                return Err(ErrorPayload {
                    code: ErrorCode::Internal,
                    message: "the director failed and is off".to_owned(),
                    details: Some(serde_json::Map::from_iter([(
                        "reason".to_owned(),
                        serde_json::Value::from("director_failed"),
                    )])),
                });
            }
            shared.mode = mode;
        }
        let _ = self.input.try_send(Input::Wake);
        Ok(())
    }

    /// `program.setScene` from Studio. `apply` runs the session command under the director's
    /// lock: the thread switches under it too, so its late switch cannot overwrite the
    /// operator's choice.
    pub fn operator_scene(&self, apply: impl FnOnce() -> Result<(), ErrorPayload>) -> Result<(), ErrorPayload> {
        let result = {
            let mut shared = lock(&self.shared);
            let result = apply();
            if result.is_ok() {
                shared.mode = DirectorMode::Manual;
            }
            result
        };
        let _ = self.input.try_send(Input::Wake);
        result
    }

    /// After a handshake: send the newest state again, reliably.
    pub fn repeat(&self) {
        // Under the lock: the thread sends and stores under it too.
        let shared = lock(&self.shared);
        if let Some(payload) = &shared.last {
            (self.publish)(payload, Delivery::Reliable);
        }
    }

    /// The director stopped after an internal failure.
    pub fn failed(&self) -> bool {
        lock(&self.shared).failed
    }
}

/// Write the decision that the last switch made, so the log can be counted by reason.
fn log_decision(director: &Director) {
    if let (_, Some(decision)) = director.summary() {
        info!(
            scene = %decision.scene_id,
            reason = %decision.reason.code,
            person = ?decision.reason.person_id,
            camera = ?decision.reason.camera_id,
            "the director decided"
        );
    }
}

fn run(ports: &Ports, shared: &Mutex<Shared>, mut director: Director, input: &Receiver<Input>) {
    let start = Instant::now();
    let wall = OffsetDateTime::now_utc();
    let now = || u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX);
    let at = |ms: u64| {
        let ms = i64::try_from(ms).unwrap_or(i64::MAX);
        (wall + time::Duration::milliseconds(ms))
            .format(&Rfc3339)
            .unwrap_or_default()
    };
    let mut project: Option<Arc<LoadedProject>> = None;
    let mut published = director.summary();
    let mut last_state_ms: Option<u64> = None;
    let mut switch_error_logged = false;
    loop {
        match input.recv_timeout(TICK) {
            Ok(Input::Levels(levels)) => director.on_levels(&levels, now()),
            Ok(Input::Frame(frame)) => director.on_frame(&frame, now()),
            Ok(Input::Faces(reading)) => director.on_faces(&reading, now()),
            Ok(Input::Wake) | Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return,
        }
        // Take what else is waiting.
        loop {
            match input.try_recv() {
                Ok(Input::Levels(levels)) => director.on_levels(&levels, now()),
                Ok(Input::Frame(frame)) => director.on_frame(&frame, now()),
                Ok(Input::Faces(reading)) => director.on_faces(&reading, now()),
                Ok(Input::Wake) => {}
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => return,
            }
        }
        let t = now();
        // The borrow ends with this statement: a switch takes the write lock of the watch.
        let view = ports.program.borrow().clone();
        let session = *ports.session.borrow();
        let changed = match (&project, &view.project) {
            (None, None) => false,
            (Some(old), Some(new)) => !Arc::ptr_eq(old, new),
            _ => true,
        };
        if changed {
            // An edit of the same project keeps the timing and the speakers.
            let same_project = match (&project, &view.project) {
                (Some(old), Some(new)) => old.project.id == new.project.id,
                _ => false,
            };
            let stage = view
                .project
                .as_ref()
                .map_or_else(Stage::default, |loaded| Stage::from_project(&loaded.project));
            director.set_stage(stage, !same_project);
            project.clone_from(&view.project);
        }
        let mode = lock(shared).mode;
        if director.set_mode(mode, t) {
            info!(mode = ?mode, "director mode");
            switch_error_logged = false;
        }
        director.observe_program(view.scene_id.clone(), t);
        if let Some(target) = director.evaluate(t)
            && matches!(session, SessionState::Ready | SessionState::Running)
        {
            let guard = lock(shared);
            if guard.mode == DirectorMode::Auto && !guard.failed {
                match (ports.switch)(&target) {
                    Ok(()) => {
                        switch_error_logged = false;
                        director.switched(target, now());
                        log_decision(&director);
                    }
                    Err(failure) => {
                        if !switch_error_logged {
                            warn!(code = ?failure.code, message = %failure.message, "the director could not switch Program");
                            switch_error_logged = true;
                        }
                        director.switch_failed(now());
                    }
                }
            }
        }
        let t = now();
        let summary = director.summary();
        let delivery = if summary != published {
            Some(Delivery::Reliable)
        } else if project.is_some() && last_state_ms.is_none_or(|last| t.saturating_sub(last) >= STATE_PERIOD_MS) {
            Some(Delivery::Lossy)
        } else {
            None
        };
        if let Some(delivery) = delivery {
            let payload = director.payload(t, &at);
            let mut guard = lock(shared);
            (ports.publish)(&payload, delivery);
            guard.last = Some(payload);
            drop(guard);
            published = summary;
            last_state_ms = Some(t);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;
    use std::sync::mpsc;

    use bridge_contract::{ProjectBlob, signal_kind};
    use serde_json::Value;

    use super::*;
    use crate::analyzer::{Analyzer, AnalyzerInput};
    use crate::signal::Observation;
    use crate::testing::levels;

    const HOST_CHANNEL: &str = "00000000-0000-4000-8000-000000000018";
    const WIDE: &str = "00000000-0000-4000-8000-000000000002";
    const HOST_SCENE: &str = "00000000-0000-4000-8000-000000000003";
    const WAIT: Duration = Duration::from_secs(2);

    fn loaded() -> Arc<LoadedProject> {
        let path =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../bridge-project/tests/fixtures/studio/studio-room.json");
        let Value::Object(map) = serde_json::from_str(&fs::read_to_string(path).expect("fixture")).expect("json")
        else {
            panic!("not an object")
        };
        let parsed = bridge_project::parse(&ProjectBlob(map)).expect("parses");
        Arc::new(LoadedProject {
            revision: 1,
            project: parsed.project,
            issues: parsed.issues,
        })
    }

    struct Rig {
        program: Arc<watch::Sender<ProgramView>>,
        session: watch::Sender<SessionState>,
        states: Mutex<mpsc::Receiver<(DirectorStatePayload, Delivery)>>,
        switches: Arc<Mutex<Vec<SceneId>>>,
        handle: Handle,
    }

    type Refuse = Arc<std::sync::atomic::AtomicBool>;

    fn rig_with(director: Director, refuse: &Refuse) -> Rig {
        let (program, program_rx) = watch::channel(ProgramView {
            project: Some(loaded()),
            scene_id: Some(SceneId::from(WIDE)),
        });
        let program = Arc::new(program);
        let (session, session_rx) = watch::channel(SessionState::Running);
        let (tx, rx) = mpsc::channel();
        let tx = Mutex::new(tx);
        let switches = Arc::new(Mutex::new(Vec::new()));
        let switch = {
            let program = Arc::clone(&program);
            let switches = Arc::clone(&switches);
            let refuse = Arc::clone(refuse);
            Box::new(move |scene: &SceneId| {
                if refuse.load(std::sync::atomic::Ordering::SeqCst) {
                    return Err(ErrorPayload {
                        code: ErrorCode::InvalidState,
                        message: "refused".to_owned(),
                        details: None,
                    });
                }
                switches.lock().expect("switches").push(scene.clone());
                program.send_modify(|view| view.scene_id = Some(scene.clone()));
                Ok(())
            })
        };
        let handle = spawn_with(
            Ports {
                program: program_rx,
                session: session_rx,
                switch,
                publish: Arc::new(move |payload, delivery| {
                    let _ = tx.lock().expect("tx").send((payload.clone(), delivery));
                }),
            },
            director,
        )
        .expect("spawn");
        Rig {
            program,
            session,
            states: Mutex::new(rx),
            switches,
            handle,
        }
    }

    fn rig() -> Rig {
        rig_with(Director::standard(), &Refuse::default())
    }

    impl Rig {
        /// Wait for a published state that `accept` likes.
        fn state(&self, accept: impl Fn(&DirectorStatePayload, Delivery) -> bool) -> (DirectorStatePayload, Delivery) {
            let deadline = Instant::now() + WAIT;
            let states = self.states.lock().expect("states");
            loop {
                let left = deadline.saturating_duration_since(Instant::now());
                let (payload, delivery) = states.recv_timeout(left).expect("a matching director.state in time");
                if accept(&payload, delivery) {
                    return (payload, delivery);
                }
            }
        }

        /// Push levels of the host until `done` is true, at most two seconds.
        fn pump_host(&self, db: f64, done: impl Fn(&Rig) -> bool) -> bool {
            let deadline = Instant::now() + WAIT;
            while Instant::now() < deadline {
                self.handle.push_levels(levels(&[(HOST_CHANNEL, db)]));
                if done(self) {
                    return true;
                }
                thread::sleep(Duration::from_millis(20));
            }
            false
        }

        fn switched(&self) -> Vec<SceneId> {
            self.switches.lock().expect("switches").clone()
        }
    }

    #[test]
    fn set_mode_publishes_at_once_and_reliably() {
        let rig = rig();
        rig.handle.set_mode(DirectorMode::Auto).expect("ok");
        let (payload, delivery) = rig.state(|payload, _| payload.mode == DirectorMode::Auto);
        assert_eq!(delivery, Delivery::Reliable);
        assert!(!payload.failed);
    }

    #[test]
    fn the_director_switches_in_auto_and_not_in_manual() {
        let rig = rig();
        assert!(!rig.pump_host(-20.0, |rig| !rig.switched().is_empty()));
        rig.handle.set_mode(DirectorMode::Auto).expect("ok");
        assert!(rig.pump_host(-20.0, |rig| !rig.switched().is_empty()));
        assert_eq!(rig.switched(), [SceneId::from(HOST_SCENE)]);
        let (payload, _) = rig.state(|payload, _| {
            payload
                .decision
                .as_ref()
                .is_some_and(|d| d.scene_id == SceneId::from(HOST_SCENE) && d.reason.code == "speaker")
        });
        assert_eq!(payload.mode, DirectorMode::Auto);
        assert!(payload.signals.iter().any(|s| s.kind == signal_kind::SPEAKING));
    }

    #[test]
    fn it_does_not_switch_while_the_session_is_not_ready() {
        let rig = rig();
        rig.session.send_replace(SessionState::Error);
        rig.handle.set_mode(DirectorMode::Auto).expect("ok");
        assert!(!rig.pump_host(-20.0, |rig| !rig.switched().is_empty()));
        rig.session.send_replace(SessionState::Running);
        assert!(rig.pump_host(-20.0, |rig| !rig.switched().is_empty()));
    }

    #[test]
    fn operator_scene_turns_auto_to_manual_only_when_accepted() {
        let rig = rig();
        rig.handle.set_mode(DirectorMode::Auto).expect("ok");
        rig.state(|payload, _| payload.mode == DirectorMode::Auto);
        let refused = rig.handle.operator_scene(|| {
            Err(ErrorPayload {
                code: ErrorCode::InvalidPayload,
                message: "no such scene".to_owned(),
                details: None,
            })
        });
        assert!(refused.is_err());
        assert_eq!(lock(&rig.handle.shared).mode, DirectorMode::Auto);
        rig.handle.operator_scene(|| Ok(())).expect("accepted");
        assert_eq!(lock(&rig.handle.shared).mode, DirectorMode::Manual);
        rig.state(|payload, _| payload.mode == DirectorMode::Manual);
        // Manual: the levels no longer move Program.
        assert!(!rig.pump_host(-20.0, |rig| !rig.switched().is_empty()));
    }

    /// Counts the frames it is given.
    struct FrameCounter(Arc<std::sync::atomic::AtomicUsize>);

    impl Analyzer for FrameCounter {
        fn id(&self) -> &'static str {
            "frame_counter"
        }

        fn inputs(&self) -> &'static [AnalyzerInput] {
            &[AnalyzerInput::Frames { width: 64, fps: 4 }]
        }

        fn on_frame(&mut self, _: &CameraFrame, _: &Stage, _: u64, _: &mut Vec<Observation>) {
            self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
    }

    #[test]
    fn frames_reach_an_analysis_that_reads_frames() {
        let count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let rig = rig_with(
            Director::new(vec![Box::new(FrameCounter(Arc::clone(&count)))], Vec::new()),
            &Refuse::default(),
        );
        assert!(!rig.handle.watches_cameras());
        rig.handle.set_mode(DirectorMode::Auto).expect("ok");
        assert!(rig.handle.watches_cameras());
        let frame = CameraFrame {
            camera_id: "camera".to_owned(),
            width: 2,
            height: 2,
            luma: vec![0; 4],
        };
        let deadline = Instant::now() + WAIT;
        while count.load(std::sync::atomic::Ordering::SeqCst) == 0 && Instant::now() < deadline {
            rig.handle.push_frame(frame.clone());
            thread::sleep(Duration::from_millis(20));
        }
        assert!(count.load(std::sync::atomic::Ordering::SeqCst) > 0);
    }

    /// Counts the face readings it is given.
    struct FaceCounter(Arc<std::sync::atomic::AtomicUsize>);

    impl Analyzer for FaceCounter {
        fn id(&self) -> &'static str {
            "face_counter"
        }

        fn inputs(&self) -> &'static [AnalyzerInput] {
            &[AnalyzerInput::Faces]
        }

        fn on_faces(&mut self, _: &crate::analyzer::FaceReading, _: &Stage, _: u64, _: &mut Vec<Observation>) {
            self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
    }

    #[test]
    fn face_readings_reach_an_analysis_that_reads_faces() {
        let count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let rig = rig_with(
            Director::new(vec![Box::new(FaceCounter(Arc::clone(&count)))], Vec::new()),
            &Refuse::default(),
        );
        let reading = crate::analyzer::FaceReading {
            camera_id: "camera".to_owned(),
            faces: 1,
            best_score: 0.9,
        };
        let deadline = Instant::now() + WAIT;
        while count.load(std::sync::atomic::Ordering::SeqCst) == 0 && Instant::now() < deadline {
            rig.handle.push_faces(reading.clone());
            thread::sleep(Duration::from_millis(20));
        }
        assert!(count.load(std::sync::atomic::Ordering::SeqCst) > 0);
    }

    struct Panicker;

    impl Analyzer for Panicker {
        fn id(&self) -> &'static str {
            "panicker"
        }

        fn inputs(&self) -> &'static [AnalyzerInput] {
            &[AnalyzerInput::Levels]
        }

        fn on_levels(&mut self, _: &AudioLevels, _: &Stage, _: u64, _: &mut Vec<Observation>) {
            panic!("a broken analysis");
        }
    }

    #[test]
    fn a_panicking_analyzer_turns_the_director_off() {
        let rig = rig_with(Director::new(vec![Box::new(Panicker)], Vec::new()), &Refuse::default());
        rig.handle.set_mode(DirectorMode::Auto).expect("ok");
        rig.state(|payload, _| payload.mode == DirectorMode::Auto);
        rig.handle.push_levels(levels(&[(HOST_CHANNEL, -20.0)]));
        let (payload, delivery) = rig.state(|payload, _| payload.failed);
        assert_eq!((payload.mode, delivery), (DirectorMode::Manual, Delivery::Reliable));
        assert!(payload.decision.is_none());
        assert!(rig.handle.failed());
        let error = rig.handle.set_mode(DirectorMode::Auto).expect_err("failed");
        assert_eq!(error.code, ErrorCode::Internal);
        assert_eq!(
            error.details.as_ref().and_then(|d| d.get("reason")),
            Some(&Value::from("director_failed"))
        );
        rig.handle.set_mode(DirectorMode::Manual).expect("manual is fine");
        for _ in 0..20 {
            rig.handle.push_levels(levels(&[(HOST_CHANNEL, -20.0)]));
        }
        // The operator still works, and a repeat after a handshake says `failed`.
        rig.handle.operator_scene(|| Ok(())).expect("operator");
        rig.handle.repeat();
        rig.state(|payload, delivery| payload.failed && delivery == Delivery::Reliable);
        assert!(rig.switched().is_empty());
        drop(rig.program);
    }

    #[test]
    fn a_refused_switch_does_not_stop_the_director() {
        let refuse = Refuse::default();
        refuse.store(true, std::sync::atomic::Ordering::SeqCst);
        let rig = rig_with(Director::standard(), &refuse);
        rig.handle.set_mode(DirectorMode::Auto).expect("ok");
        assert!(!rig.pump_host(-20.0, |rig| !rig.switched().is_empty()));
        assert!(!rig.handle.failed());
        refuse.store(false, std::sync::atomic::Ordering::SeqCst);
        // It tries again in a second.
        assert!(rig.pump_host(-20.0, |rig| !rig.switched().is_empty()));
    }

    #[test]
    fn the_first_state_is_ready_for_a_handshake() {
        let rig = rig();
        rig.handle.repeat();
        let (payload, delivery) = rig.state(|_, _| true);
        assert_eq!(delivery, Delivery::Reliable);
        assert_eq!(payload.mode, DirectorMode::Manual);
        assert!(!payload.failed);
    }

    #[test]
    fn levels_are_dropped_when_the_queue_is_full() {
        let rig = rig();
        let started = Instant::now();
        for _ in 0..100 {
            rig.handle.push_levels(levels(&[(HOST_CHANNEL, -20.0)]));
        }
        assert!(started.elapsed() < Duration::from_secs(1));
    }
}
