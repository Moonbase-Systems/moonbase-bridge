//! The `director-modules` thread: checks the package on disk, installs it on command and reports
//! its state.
//!
//! State and its publication happen under one lock (like `monitor.state`), so a repeat after a
//! handshake can never send an older state after a newer one.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use tokio::sync::watch;
use tracing::{error, info};

use bridge_contract::{
    DirectorModule, DirectorModulesStatePayload, ErrorCode, ErrorPayload, ModuleError, ModuleState, director_module,
    module_error,
};

use crate::install::{Installed, Installer};

/// `Signal.kind` the face package sends once it runs. Added to the contract constants in part H2.
const FACE_VISIBLE: &str = "face_visible";
/// Progress events go out at most this often.
const PROGRESS_EVERY: Duration = Duration::from_millis(500);

/// Sends a state to every connected Studio.
pub type PublishModules = Arc<dyn Fn(&DirectorModulesStatePayload) + Send + Sync>;

/// What the face package does while Bridge runs (part H2). H1 never sets it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Runtime {
    /// Not loaded.
    Idle,
    /// The model runs.
    Running,
    /// Loading or running it failed.
    Failed {
        /// A [`module_error`] code.
        code: &'static str,
        /// Log text.
        message: String,
    },
}

struct Shared {
    state: ModuleState,
    progress: Option<f64>,
    error: Option<ModuleError>,
    runtime: Runtime,
    last_progress_at: Option<Instant>,
    dead: bool,
}

struct Inner {
    shared: Mutex<Shared>,
    jobs: Mutex<Sender<()>>,
    publish: PublishModules,
    installed: watch::Sender<Option<Installed>>,
    version: &'static str,
    size_bytes: u64,
}

/// Handle to the modules thread.
#[derive(Clone)]
pub struct ModulesHandle {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for ModulesHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ModulesHandle").finish_non_exhaustive()
    }
}

impl Inner {
    fn lock(&self) -> MutexGuard<'_, Shared> {
        self.shared.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn payload(&self, s: &Shared) -> DirectorModulesStatePayload {
        let (state, progress, error) = match (&s.state, &s.runtime) {
            (ModuleState::Ready, Runtime::Failed { code, message }) => (
                ModuleState::Failed,
                None,
                Some(ModuleError {
                    code: (*code).to_owned(),
                    message: message.clone(),
                }),
            ),
            _ => (s.state, s.progress, s.error.clone()),
        };
        let signals = if s.state == ModuleState::Ready && s.runtime == Runtime::Running {
            vec![FACE_VISIBLE.to_owned()]
        } else {
            Vec::new()
        };
        DirectorModulesStatePayload {
            modules: vec![DirectorModule {
                id: director_module::FACE.to_owned(),
                version: self.version.to_owned(),
                state,
                progress,
                size_bytes: self.size_bytes,
                error,
                signals,
            }],
        }
    }

    /// Publishes the current state. Called with the lock held.
    fn send(&self, s: &Shared) {
        (self.publish)(&self.payload(s));
    }
}

/// Starts the `director-modules` thread: checks the package on disk, publishes the state, then
/// runs one install at a time.
pub fn spawn(installer: Installer, publish: PublishModules) -> std::io::Result<ModulesHandle> {
    let (jobs, queue) = channel::<()>();
    let (package_tx, _) = watch::channel(None);
    let inner = Arc::new(Inner {
        shared: Mutex::new(Shared {
            state: ModuleState::Missing,
            progress: None,
            error: None,
            runtime: Runtime::Idle,
            last_progress_at: None,
            dead: false,
        }),
        jobs: Mutex::new(jobs),
        publish,
        installed: package_tx,
        version: installer.package().version,
        size_bytes: installer.package().size_bytes(),
    });
    let thread_inner = Arc::clone(&inner);
    std::thread::Builder::new()
        .name("director-modules".to_owned())
        .spawn(move || {
            let outcome = catch_unwind(AssertUnwindSafe(|| run(&thread_inner, &installer, &queue)));
            if outcome.is_err() {
                error!("the director-modules thread panicked; packages are off");
                let mut s = thread_inner.lock();
                s.dead = true;
                s.state = ModuleState::Failed;
                s.progress = None;
                s.error = Some(ModuleError {
                    code: module_error::INTERNAL.to_owned(),
                    message: "the modules thread panicked".to_owned(),
                });
                thread_inner.send(&s);
            }
        })?;
    Ok(ModulesHandle { inner })
}

fn run(inner: &Inner, installer: &Installer, queue: &Receiver<()>) {
    let found = installer.check();
    {
        let mut s = inner.lock();
        if s.state == ModuleState::Missing
            && let Some(found) = found.clone()
        {
            info!(dir = %found.dir.display(), "the face package is installed");
            s.state = ModuleState::Ready;
        }
        inner.send(&s);
        if s.state == ModuleState::Ready {
            inner.installed.send_replace(found);
        }
    }
    while queue.recv().is_ok() {
        install_once(inner, installer);
    }
}

fn install_once(inner: &Inner, installer: &Installer) {
    inner.installed.send_replace(None);
    let mut progress = |done: u64, total: u64| {
        #[allow(clippy::cast_precision_loss)]
        let fraction = if total == 0 {
            0.0
        } else {
            (done as f64 / total as f64).clamp(0.0, 1.0)
        };
        let mut s = inner.lock();
        let due = s.last_progress_at.is_none_or(|at| at.elapsed() >= PROGRESS_EVERY);
        if due && s.progress != Some(fraction) {
            s.progress = Some(fraction);
            s.last_progress_at = Some(Instant::now());
            inner.send(&s);
        }
    };
    let result = installer.install(&mut progress);
    let mut s = inner.lock();
    s.progress = None;
    match result {
        Ok(done) => {
            info!(dir = %done.dir.display(), "the face package is installed");
            s.state = ModuleState::Ready;
            s.error = None;
            s.runtime = Runtime::Idle;
            inner.installed.send_replace(Some(done));
        }
        Err(e) => {
            error!(error = %e, "the face package did not install");
            s.state = ModuleState::Failed;
            s.error = Some(ModuleError {
                code: e.code().to_owned(),
                message: e.to_string(),
            });
        }
    }
    inner.send(&s);
}

impl ModulesHandle {
    /// `director.modules.install`. Unknown id: `invalid_payload`. Downloading or ready: Ok,
    /// nothing to do.
    pub fn install(&self, id: &str) -> Result<(), ErrorPayload> {
        if id != director_module::FACE {
            return Err(ErrorPayload {
                code: ErrorCode::InvalidPayload,
                message: format!("unknown package `{id}`"),
                details: None,
            });
        }
        let inner = &self.inner;
        let mut s = inner.lock();
        if s.dead {
            return Err(internal("the modules thread is not running"));
        }
        let repair = matches!(s.runtime, Runtime::Failed { .. });
        match s.state {
            ModuleState::Downloading => return Ok(()),
            ModuleState::Ready if !repair => return Ok(()),
            _ => {}
        }
        let queued = inner
            .jobs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .send(())
            .is_ok();
        if !queued {
            s.dead = true;
            return Err(internal("the modules thread is not running"));
        }
        s.state = ModuleState::Downloading;
        s.progress = Some(0.0);
        s.error = None;
        s.last_progress_at = Some(Instant::now());
        inner.send(&s);
        Ok(())
    }

    /// After a handshake: sends the newest state again.
    pub fn repeat(&self) {
        let s = self.inner.lock();
        self.inner.send(&s);
    }

    /// The ready package, for the face thread. `None` until it is ready.
    pub fn installed(&self) -> watch::Receiver<Option<Installed>> {
        self.inner.installed.subscribe()
    }

    /// From the face thread (part H2): the model runs, or it failed.
    pub fn set_runtime(&self, runtime: Runtime) {
        let mut s = self.inner.lock();
        if s.runtime != runtime {
            s.runtime = runtime;
            self.inner.send(&s);
        }
    }
}

fn internal(message: &str) -> ErrorPayload {
    ErrorPayload {
        code: ErrorCode::Internal,
        message: message.to_owned(),
        details: None,
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::Ordering;

    use super::*;
    use crate::install::testing::{Fixture, fixture};

    type Seen = Arc<Mutex<Vec<DirectorModulesStatePayload>>>;

    fn start(fx: &Fixture, root: &std::path::Path) -> (ModulesHandle, Seen) {
        let seen: Seen = Arc::default();
        let sink = Arc::clone(&seen);
        let publish: PublishModules = Arc::new(move |p| sink.lock().expect("lock").push(p.clone()));
        let installer = Installer::open(root.to_path_buf(), fx.package.clone(), fx.fetcher.clone()).expect("open");
        (spawn(installer, publish).expect("spawn"), seen)
    }

    fn states(seen: &Seen) -> Vec<(ModuleState, Option<f64>)> {
        seen.lock()
            .expect("lock")
            .iter()
            .map(|p| (p.modules[0].state, p.modules[0].progress))
            .collect()
    }

    fn wait(seen: &Seen, done: impl Fn(&DirectorModule) -> bool) {
        for _ in 0..1000 {
            if seen.lock().expect("lock").last().is_some_and(|p| done(&p.modules[0])) {
                return;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        panic!("timed out; states: {:?}", states(seen));
    }

    #[test]
    fn service_reports_missing_downloading_ready() {
        let fx = fixture();
        let dir = tempfile::tempdir().expect("dir");
        let (handle, seen) = start(&fx, dir.path());
        wait(&seen, |m| m.state == ModuleState::Missing);
        handle.install("face").expect("install");
        wait(&seen, |m| m.state == ModuleState::Ready);
        let all = states(&seen);
        assert_eq!(all.first(), Some(&(ModuleState::Missing, None)));
        assert!(all.contains(&(ModuleState::Downloading, Some(0.0))));
        assert_eq!(all.last(), Some(&(ModuleState::Ready, None)));
        let last = seen.lock().expect("lock").last().cloned().expect("last");
        assert_eq!(last.modules[0].signals, Vec::<String>::new());
        assert_eq!(last.modules[0].size_bytes, fx.package.size_bytes());
        assert!(handle.installed().borrow().is_some());
    }

    #[test]
    fn a_package_on_disk_is_ready_at_start() {
        let fx = fixture();
        let dir = tempfile::tempdir().expect("dir");
        {
            let (handle, seen) = start(&fx, dir.path());
            handle.install("face").expect("install");
            wait(&seen, |m| m.state == ModuleState::Ready);
        }
        let (handle, seen) = start(&fx, dir.path());
        wait(&seen, |m| m.state == ModuleState::Ready);
        assert!(handle.installed().borrow().is_some());
        assert_eq!(fx.fetcher.calls.load(Ordering::SeqCst), 3);
    }

    #[test]
    fn install_while_downloading_or_ready_does_nothing() {
        let fx = fixture();
        let dir = tempfile::tempdir().expect("dir");
        let (handle, seen) = start(&fx, dir.path());
        handle.install("face").expect("first");
        handle.install("face").expect("second, maybe downloading");
        wait(&seen, |m| m.state == ModuleState::Ready);
        handle.install("face").expect("third, ready");
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(fx.fetcher.calls.load(Ordering::SeqCst), 3);
    }

    #[test]
    fn an_unknown_id_is_invalid_payload() {
        let fx = fixture();
        let dir = tempfile::tempdir().expect("dir");
        let (handle, _seen) = start(&fx, dir.path());
        let error = handle.install("voice").expect_err("unknown");
        assert_eq!(error.code, ErrorCode::InvalidPayload);
    }

    #[test]
    fn a_failed_install_reports_the_code_and_a_retry_works() {
        let fx = fixture();
        let dir = tempfile::tempdir().expect("dir");
        fx.fetcher.fail_first.store(1, Ordering::SeqCst);
        let (handle, seen) = start(&fx, dir.path());
        handle.install("face").expect("install");
        wait(&seen, |m| m.state == ModuleState::Failed);
        let failed = seen.lock().expect("lock").last().cloned().expect("last");
        assert_eq!(
            failed.modules[0].error.as_ref().map(|e| e.code.as_str()),
            Some("network")
        );
        handle.install("face").expect("retry");
        wait(&seen, |m| m.state == ModuleState::Ready);
    }

    #[test]
    fn a_failed_runtime_shows_failed_and_allows_a_repair() {
        let fx = fixture();
        let dir = tempfile::tempdir().expect("dir");
        let (handle, seen) = start(&fx, dir.path());
        handle.install("face").expect("install");
        wait(&seen, |m| m.state == ModuleState::Ready);
        handle.set_runtime(Runtime::Failed {
            code: module_error::LOAD_FAILED,
            message: "no dll".to_owned(),
        });
        wait(&seen, |m| m.state == ModuleState::Failed);
        let failed = seen.lock().expect("lock").last().cloned().expect("last");
        assert_eq!(
            failed.modules[0].error.as_ref().map(|e| e.code.as_str()),
            Some("load_failed")
        );
        handle.install("face").expect("repair");
        wait(&seen, |m| m.state == ModuleState::Ready);
        assert_eq!(fx.fetcher.calls.load(Ordering::SeqCst), 6);
    }

    #[test]
    fn running_models_list_their_signal() {
        let fx = fixture();
        let dir = tempfile::tempdir().expect("dir");
        let (handle, seen) = start(&fx, dir.path());
        handle.install("face").expect("install");
        wait(&seen, |m| m.state == ModuleState::Ready);
        handle.set_runtime(Runtime::Running);
        wait(&seen, |m| !m.signals.is_empty());
        let last = seen.lock().expect("lock").last().cloned().expect("last");
        assert_eq!(last.modules[0].signals, vec!["face_visible".to_owned()]);
    }

    #[test]
    fn repeat_sends_the_newest_state() {
        let fx = fixture();
        let dir = tempfile::tempdir().expect("dir");
        let (handle, seen) = start(&fx, dir.path());
        handle.install("face").expect("install");
        wait(&seen, |m| m.state == ModuleState::Ready);
        let before = seen.lock().expect("lock").len();
        handle.repeat();
        let after = seen.lock().expect("lock").clone();
        assert_eq!(after.len(), before + 1);
        assert_eq!(after[before], after[before - 1]);
    }

    #[test]
    fn progress_is_sent_at_most_twice_a_second() {
        let fx = fixture();
        let dir = tempfile::tempdir().expect("dir");
        let (handle, seen) = start(&fx, dir.path());
        handle.install("face").expect("install");
        wait(&seen, |m| m.state == ModuleState::Ready);
        // About 10 chunks arrive within a few milliseconds: only the first state (0.0) goes out.
        let downloading = states(&seen)
            .into_iter()
            .filter(|(s, _)| *s == ModuleState::Downloading)
            .count();
        assert!(downloading <= 2, "{downloading}");
    }
}
