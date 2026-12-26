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

/// A scene the operator picked in `auto` (`keepAuto`), for the thread to take over.
struct OperatorPick {
    scene_id: SceneId,
    /// The scene is not one the director evaluates: it pauses.
    paused: bool,
}

#[expect(clippy::struct_excessive_bools, reason = "independent flags under one lock")]
struct Shared {
    mode: DirectorMode,
    failed: bool,
    /// `auto` without switching, after an operator pick outside the director's scenes.
    paused: bool,
    /// Set under this lock by `operator_scene`, together with the Program change. The thread takes
    /// it before it reads the Program, so a switch cannot overwrite it.
    pick: Option<OperatorPick>,
    /// director.pause on its way to the thread.
    pause: bool,
    /// `director.setMode { auto }` while paused: evaluate at once.
    resume: bool,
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
    /// To tell whether a scene is one the director evaluates.
    program: watch::Receiver<ProgramView>,
}

impl std::fmt::Debug for Handle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let shared = lock(&self.shared);
        f.debug_struct("Handle")
            .field("mode", &shared.mode)
            .field("failed", &shared.failed)
            .field("paused", &shared.paused)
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
        plugin: None,
        next: None,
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
        paused: false,
        pick: None,
        pause: false,
        resume: false,
        // Before anything happens Studio still learns the mode after a handshake.
        last: Some(idle_state(DirectorMode::Manual, false)),
    }));
    let (input, rx) = sync_channel(LEVELS_QUEUE);
    let handle = Handle {
        shared: Arc::clone(&shared),
        input,
        publish: Arc::clone(&ports.publish),
        program: ports.program.clone(),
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
            guard.paused = false;
            guard.pick = None;
            guard.pause = false;
            guard.resume = false;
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
            match mode {
                // Resumes a paused director: the thread evaluates at once. Always asked, so a
                // `manual` and `auto` between two ticks cannot leave the pause behind; the
                // director ignores it when it is not paused.
                DirectorMode::Auto => {
                    shared.paused = false;
                    shared.resume = true;
                }
                DirectorMode::Manual => {
                    shared.paused = false;
                    shared.pick = None;
                    shared.resume = false;
                }
            }
            shared.pause = false;
            shared.mode = mode;
        }
        let _ = self.input.try_send(Input::Wake);
        Ok(())
    }

    /// `director.pause`: in `auto` the director stops switching and Program stays.
    pub fn pause(&self) -> Result<(), ErrorPayload> {
        {
            let mut shared = lock(&self.shared);
            if shared.failed || shared.mode != DirectorMode::Auto {
                return Err(ErrorPayload {
                    code: ErrorCode::InvalidState,
                    message: "director.pause requires mode auto".to_owned(),
                    details: None,
                });
            }
            // At once: the thread checks it under this lock right before a switch.
            shared.paused = true;
            shared.pause = true;
            shared.resume = false;
        }
        let _ = self.input.try_send(Input::Wake);
        Ok(())
    }

    /// `program.setScene` from Studio. `apply` runs the session command under the director's
    /// lock: the thread switches under it too, so its late switch cannot overwrite the
    /// operator's choice.
    ///
    /// Without `keep_auto` an accepted command turns the director to `manual`. With it, in `auto`,
    /// a scene the director evaluates becomes its new shot and any other scene pauses it.
    pub fn operator_scene(
        &self,
        scene: &SceneId,
        keep_auto: bool,
        apply: impl FnOnce() -> Result<(), ErrorPayload>,
    ) -> Result<(), ErrorPayload> {
        // Before the lock: the lock order is `Shared`, then the session's `core`, then the `watch`.
        // The read of the watch is released at once.
        let evaluated = keep_auto && self.evaluates(scene);
        let result = {
            let mut shared = lock(&self.shared);
            let result = apply();
            if result.is_ok() {
                if keep_auto && shared.mode == DirectorMode::Auto && !shared.failed {
                    shared.paused = !evaluated;
                    shared.pick = Some(OperatorPick {
                        scene_id: scene.clone(),
                        paused: !evaluated,
                    });
                } else {
                    shared.mode = DirectorMode::Manual;
                    shared.paused = false;
                    shared.pick = None;
                }
                shared.pause = false;
                shared.resume = false;
            }
            result
        };
        let _ = self.input.try_send(Input::Wake);
        result
    }

    /// Whether the director evaluates `scene` in the loaded project.
    fn evaluates(&self, scene: &SceneId) -> bool {
        let project = self.program.borrow().project.clone();
        project.is_some_and(|loaded| {
            Stage::from_project(&loaded.project)
                .scenes
                .iter()
                .any(|evaluated| &evaluated.scene_id == scene)
        })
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
    if let (_, _, Some(decision)) = director.summary() {
        info!(
            scene = %decision.scene_id,
            reason = %decision.reason.code,
            person = ?decision.reason.person_id,
            camera = ?decision.reason.camera_id,
            "the director decided"
        );
    }
}

/// Takes the document the session shows. An edit of the same project keeps the timing, the
/// speakers and a pause; another project starts over (and ends a pause).
fn sync_stage(director: &mut Director, project: &mut Option<Arc<LoadedProject>>, view: &ProgramView) {
    let changed = match (&*project, &view.project) {
        (None, None) => false,
        (Some(old), Some(new)) => !Arc::ptr_eq(old, new),
        _ => true,
    };
    if !changed {
        return;
    }
    let same_project = match (&*project, &view.project) {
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

/// What the operator did since the last tick: a pick in `auto`, then a pause, then a resume.
fn apply_operator(director: &mut Director, pick: Option<OperatorPick>, pause: bool, resume: bool, now_ms: u64) {
    if let Some(pick) = pick {
        info!(scene = %pick.scene_id, paused = pick.paused, "the operator picked a scene in auto");
        director.operator_pick(pick.scene_id, pick.paused, now_ms);
    }
    if pause && director.pause(now_ms) {
        info!("the operator paused the director");
    }
    if resume && director.resume(now_ms) {
        info!("the director resumes");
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
        // Before the Program is read: the session sends the new Program inside `operator_scene`,
        // under this lock, so a pick seen here has its scene in the watch already. Reading the
        // Program first would show the old scene as a change of its own.
        let (mode, pick, pause, resume) = {
            let mut guard = lock(shared);
            (
                guard.mode,
                guard.pick.take(),
                std::mem::take(&mut guard.pause),
                std::mem::take(&mut guard.resume),
            )
        };
        // The borrow ends with this statement: a switch takes the write lock of the watch.
        let view = ports.program.borrow().clone();
        let session = *ports.session.borrow();
        sync_stage(&mut director, &mut project, &view);
        if director.set_mode(mode, t) {
            info!(mode = ?mode, "director mode");
            switch_error_logged = false;
        }
        apply_operator(&mut director, pick, pause, resume, t);
        director.observe_program(view.scene_id.clone(), t);
        if let Some(target) = director.evaluate(t)
            && matches!(session, SessionState::Ready | SessionState::Running)
        {
            let guard = lock(shared);
            if guard.mode == DirectorMode::Auto && !guard.failed && !guard.paused && guard.pick.is_none() {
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
        {
            // `Shared.paused` follows the director, which ends a pause by itself on another project.
            // A pick, a pause or a resume on its way is the operator's and stays as it is.
            let mut guard = lock(shared);
            if guard.pick.is_none() && !guard.resume && !guard.pause {
                guard.paused = director.paused();
            }
        }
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
    const BOARD_SCENE: &str = "00000000-0000-4000-8000-000000000005";
    const HIDDEN_CAMERA_SCENE: &str = "00000000-0000-4000-8000-000000000006";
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
        let refused = rig.handle.operator_scene(&SceneId::from(WIDE), false, || {
            Err(ErrorPayload {
                code: ErrorCode::InvalidPayload,
                message: "no such scene".to_owned(),
                details: None,
            })
        });
        assert!(refused.is_err());
        assert_eq!(lock(&rig.handle.shared).mode, DirectorMode::Auto);
        rig.handle
            .operator_scene(&SceneId::from(WIDE), false, || Ok(()))
            .expect("accepted");
        assert_eq!(lock(&rig.handle.shared).mode, DirectorMode::Manual);
        rig.state(|payload, _| payload.mode == DirectorMode::Manual);
        // Manual: the levels no longer move Program.
        assert!(!rig.pump_host(-20.0, |rig| !rig.switched().is_empty()));
    }

    impl Rig {
        /// The operator picks `scene` with `keepAuto`; the Program changes like the session does it.
        fn pick(&self, scene: &str) {
            let id = SceneId::from(scene);
            self.handle
                .operator_scene(&id, true, || {
                    self.program.send_modify(|view| view.scene_id = Some(id.clone()));
                    Ok(())
                })
                .expect("accepted");
        }
    }

    #[test]
    fn a_pick_with_keep_auto_of_a_director_scene_stays_auto() {
        let rig = rig();
        rig.handle.set_mode(DirectorMode::Auto).expect("ok");
        rig.state(|payload, _| payload.mode == DirectorMode::Auto);
        rig.pick(HOST_SCENE);
        let (payload, _) = rig.state(|payload, _| {
            payload
                .decision
                .as_ref()
                .is_some_and(|d| d.scene_id == SceneId::from(HOST_SCENE) && d.reason.code == "operator")
        });
        assert_eq!(payload.mode, DirectorMode::Auto);
        assert!(!payload.paused);
        assert_eq!(lock(&rig.handle.shared).mode, DirectorMode::Auto);
    }

    #[test]
    fn a_pick_outside_the_director_pauses_and_set_mode_auto_resumes() {
        let rig = rig();
        rig.handle.set_mode(DirectorMode::Auto).expect("ok");
        rig.state(|payload, _| payload.mode == DirectorMode::Auto);
        rig.pick(BOARD_SCENE);
        let (payload, _) = rig.state(|payload, _| payload.paused);
        assert_eq!(payload.mode, DirectorMode::Auto);
        assert_eq!(payload.decision.expect("decision").reason.code, "operator");
        assert!(rig.handle.watches_cameras());
        // The host speaks, but a paused director does not switch.
        assert!(!rig.pump_host(-20.0, |rig| !rig.switched().is_empty()));
        // `minShotMs` of the fixture is 4000: resuming does not wait for it.
        let start = Instant::now();
        rig.handle.set_mode(DirectorMode::Auto).expect("resume");
        rig.state(|payload, _| !payload.paused);
        assert!(rig.pump_host(-20.0, |rig| rig.switched() == vec![SceneId::from(HOST_SCENE)]));
        assert!(start.elapsed() < Duration::from_secs(4));
    }

    #[test]
    fn the_hidden_camera_scene_counts_as_outside() {
        let rig = rig();
        rig.handle.set_mode(DirectorMode::Auto).expect("ok");
        rig.state(|payload, _| payload.mode == DirectorMode::Auto);
        rig.pick(HIDDEN_CAMERA_SCENE);
        rig.state(|payload, _| payload.paused);
    }

    #[test]
    fn a_pick_without_keep_auto_still_turns_manual() {
        let rig = rig();
        rig.handle.set_mode(DirectorMode::Auto).expect("ok");
        rig.state(|payload, _| payload.mode == DirectorMode::Auto);
        rig.pick(BOARD_SCENE);
        rig.state(|payload, _| payload.paused);
        rig.handle
            .operator_scene(&SceneId::from(WIDE), false, || Ok(()))
            .expect("accepted");
        let (payload, _) = rig.state(|payload, _| payload.mode == DirectorMode::Manual);
        assert!(!payload.paused);
    }

    #[test]
    fn manual_and_auto_back_to_back_still_end_the_pause() {
        let rig = rig();
        rig.handle.set_mode(DirectorMode::Auto).expect("ok");
        rig.state(|payload, _| payload.mode == DirectorMode::Auto);
        rig.pick(BOARD_SCENE);
        rig.state(|payload, _| payload.paused);
        rig.handle.set_mode(DirectorMode::Manual).expect("ok");
        rig.handle.set_mode(DirectorMode::Auto).expect("ok");
        rig.state(|payload, _| payload.mode == DirectorMode::Auto && !payload.paused);
        // The pause is over: the director switches off the board at once, to what scores best.
        assert!(rig.pump_host(-20.0, |rig| !rig.switched().is_empty()));
    }

    #[test]
    fn set_mode_manual_ends_the_pause() {
        let rig = rig();
        rig.handle.set_mode(DirectorMode::Auto).expect("ok");
        rig.state(|payload, _| payload.mode == DirectorMode::Auto);
        rig.pick(BOARD_SCENE);
        rig.state(|payload, _| payload.paused);
        rig.handle.set_mode(DirectorMode::Manual).expect("ok");
        let (payload, _) = rig.state(|payload, _| payload.mode == DirectorMode::Manual);
        assert!(!payload.paused);
    }

    #[test]
    fn pause_in_manual_is_invalid_state() {
        let rig = rig();
        let error = rig.handle.pause().expect_err("manual");
        assert_eq!(error.code, ErrorCode::InvalidState);
        assert!(!lock(&rig.handle.shared).paused);
    }

    #[test]
    fn pause_in_auto_stops_switching_and_auto_resumes() {
        let rig = rig();
        rig.handle.set_mode(DirectorMode::Auto).expect("ok");
        rig.state(|payload, _| payload.mode == DirectorMode::Auto);
        rig.handle.pause().expect("pause");
        let (payload, _) = rig.state(|payload, _| payload.paused);
        assert_eq!(payload.mode, DirectorMode::Auto);
        assert_eq!(payload.decision.expect("decision").reason.code, "operator");
        assert!(rig.handle.watches_cameras());
        assert!(!rig.pump_host(-20.0, |rig| !rig.switched().is_empty()));
        rig.handle.set_mode(DirectorMode::Auto).expect("resume");
        rig.state(|payload, _| !payload.paused);
        assert!(rig.pump_host(-20.0, |rig| rig.switched() == vec![SceneId::from(HOST_SCENE)]));
    }

    #[test]
    fn a_second_pause_is_accepted() {
        let rig = rig();
        rig.handle.set_mode(DirectorMode::Auto).expect("ok");
        rig.handle.pause().expect("first");
        rig.handle.pause().expect("second");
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
        rig.handle
            .operator_scene(&SceneId::from(WIDE), false, || Ok(()))
            .expect("operator");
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
