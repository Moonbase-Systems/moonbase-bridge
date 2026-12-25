//! The `director-modules` thread: checks the packages on disk, installs them on command, one at a
//! time, and reports their states.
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

/// What a package does while Bridge runs, as told by the part that uses it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Runtime {
    /// Not loaded.
    Idle,
    /// It runs: the model, or the browser engine that passed its check.
    Running,
    /// Loading or running it failed.
    Failed {
        /// A [`module_error`] code.
        code: &'static str,
        /// Log text.
        message: String,
    },
}

/// The state of one package.
struct Slot {
    state: ModuleState,
    progress: Option<f64>,
    error: Option<ModuleError>,
    runtime: Runtime,
    last_progress_at: Option<Instant>,
}

struct Shared {
    /// In the order of [`Inner::packages`].
    slots: Vec<Slot>,
    dead: bool,
}

/// What does not change about a package, and who waits for it.
struct Offered {
    id: &'static str,
    version: &'static str,
    size_bytes: u64,
    installed: watch::Sender<Option<Installed>>,
}

struct Inner {
    shared: Mutex<Shared>,
    jobs: Mutex<Sender<usize>>,
    publish: PublishModules,
    packages: Vec<Offered>,
    /// The packages on disk were checked.
    checked: watch::Sender<bool>,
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

    fn position(&self, id: &str) -> Option<usize> {
        self.packages.iter().position(|package| package.id == id)
    }

    fn payload(&self, s: &Shared) -> DirectorModulesStatePayload {
        let modules = self.packages.iter().zip(&s.slots);
        DirectorModulesStatePayload {
            modules: modules.map(|(package, slot)| package.module(slot)).collect(),
        }
    }

    /// Publishes the current state. Called with the lock held.
    fn send(&self, s: &Shared) {
        (self.publish)(&self.payload(s));
    }
}

impl Offered {
    fn module(&self, s: &Slot) -> DirectorModule {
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
        let runs = s.state == ModuleState::Ready && s.runtime == Runtime::Running;
        let signals = if runs && self.id == director_module::FACE {
            vec![FACE_VISIBLE.to_owned()]
        } else {
            Vec::new()
        };
        DirectorModule {
            id: self.id.to_owned(),
            version: self.version.to_owned(),
            state,
            progress,
            size_bytes: self.size_bytes,
            error,
            signals,
        }
    }
}

/// Starts the `director-modules` thread: checks the packages on disk, publishes the state, then
/// runs one install at a time.
pub fn spawn(installers: Vec<Installer>, publish: PublishModules) -> std::io::Result<ModulesHandle> {
    let (jobs, queue) = channel::<usize>();
    let slots = installers.iter().map(|_| Slot {
        state: ModuleState::Missing,
        progress: None,
        error: None,
        runtime: Runtime::Idle,
        last_progress_at: None,
    });
    let packages = installers.iter().map(|installer| Offered {
        id: installer.package().id,
        version: installer.package().version,
        size_bytes: installer.package().size_bytes(),
        installed: watch::channel(None).0,
    });
    let inner = Arc::new(Inner {
        shared: Mutex::new(Shared {
            slots: slots.collect(),
            dead: false,
        }),
        jobs: Mutex::new(jobs),
        publish,
        packages: packages.collect(),
        checked: watch::channel(false).0,
    });
    let thread_inner = Arc::clone(&inner);
    std::thread::Builder::new()
        .name("director-modules".to_owned())
        .spawn(move || {
            let outcome = catch_unwind(AssertUnwindSafe(|| run(&thread_inner, &installers, &queue)));
            if outcome.is_err() {
                error!("the director-modules thread panicked; packages are off");
                let mut s = thread_inner.lock();
                s.dead = true;
                for slot in &mut s.slots {
                    slot.state = ModuleState::Failed;
                    slot.progress = None;
                    slot.error = Some(ModuleError {
                        code: module_error::INTERNAL.to_owned(),
                        message: "the modules thread panicked".to_owned(),
                    });
                }
                thread_inner.send(&s);
                thread_inner.checked.send_replace(true);
            }
        })?;
    Ok(ModulesHandle { inner })
}

fn run(inner: &Inner, installers: &[Installer], queue: &Receiver<usize>) {
    let found: Vec<_> = installers.iter().map(Installer::check).collect();
    {
        let mut s = inner.lock();
        for ((slot, package), found) in s.slots.iter_mut().zip(&inner.packages).zip(&found) {
            if slot.state == ModuleState::Missing
                && let Some(found) = found
            {
                info!(package = package.id, dir = %found.dir.display(), "the package is installed");
                slot.state = ModuleState::Ready;
            }
        }
        inner.send(&s);
        for ((slot, package), found) in s.slots.iter().zip(&inner.packages).zip(found) {
            if slot.state == ModuleState::Ready {
                package.installed.send_replace(found);
            }
        }
    }
    inner.checked.send_replace(true);
    while let Ok(index) = queue.recv() {
        if let Some(installer) = installers.get(index) {
            install_once(inner, index, installer);
        }
    }
}

fn install_once(inner: &Inner, index: usize, installer: &Installer) {
    let package = &inner.packages[index];
    package.installed.send_replace(None);
    let mut progress = |done: u64, total: u64| {
        #[allow(clippy::cast_precision_loss)]
        let fraction = if total == 0 {
            0.0
        } else {
            (done as f64 / total as f64).clamp(0.0, 1.0)
        };
        let mut s = inner.lock();
        let slot = &mut s.slots[index];
        let due = slot.last_progress_at.is_none_or(|at| at.elapsed() >= PROGRESS_EVERY);
        // The end always goes out: a large package is unpacked for a minute after it.
        let ended = done == total;
        if (due || ended) && slot.progress != Some(fraction) {
            slot.progress = Some(fraction);
            slot.last_progress_at = Some(Instant::now());
            inner.send(&s);
        }
    };
    // The files can be whole although the package did not run: a library or a permission of the system
    // was missing. Then the part that uses it tries again, and nothing is downloaded.
    let result = match installer.check() {
        Some(found) => Ok(found),
        None => installer.install(&mut progress),
    };
    let mut s = inner.lock();
    let slot = &mut s.slots[index];
    slot.progress = None;
    match result {
        Ok(done) => {
            info!(package = package.id, dir = %done.dir.display(), "the package is installed");
            slot.state = ModuleState::Ready;
            slot.error = None;
            slot.runtime = Runtime::Idle;
            package.installed.send_replace(Some(done));
        }
        Err(e) => {
            error!(package = package.id, error = %e, "the package did not install");
            slot.state = ModuleState::Failed;
            slot.error = Some(ModuleError {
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
        let inner = &self.inner;
        let Some(index) = inner.position(id) else {
            return Err(ErrorPayload {
                code: ErrorCode::InvalidPayload,
                message: format!("unknown package `{id}`"),
                details: None,
            });
        };
        let mut s = inner.lock();
        if s.dead {
            return Err(internal("the modules thread is not running"));
        }
        let repair = matches!(s.slots[index].runtime, Runtime::Failed { .. });
        match s.slots[index].state {
            ModuleState::Downloading => return Ok(()),
            ModuleState::Ready if !repair => return Ok(()),
            _ => {}
        }
        let queued = inner
            .jobs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .send(index)
            .is_ok();
        if !queued {
            s.dead = true;
            return Err(internal("the modules thread is not running"));
        }
        let slot = &mut s.slots[index];
        slot.state = ModuleState::Downloading;
        slot.progress = Some(0.0);
        slot.error = None;
        slot.last_progress_at = Some(Instant::now());
        inner.send(&s);
        Ok(())
    }

    /// After a handshake: sends the newest state again.
    pub fn repeat(&self) {
        let s = self.inner.lock();
        self.inner.send(&s);
    }

    /// The ready package `id`, for the part that uses it. `None` until it is ready. A package this
    /// Bridge does not offer never comes.
    pub fn installed(&self, id: &str) -> watch::Receiver<Option<Installed>> {
        match self.inner.position(id) {
            Some(index) => self.inner.packages[index].installed.subscribe(),
            None => watch::channel(None).1,
        }
    }

    /// Waits until the packages on disk were checked. Before that [`Self::installed`] has nothing, also for
    /// a package that is there.
    pub async fn checked(&self) {
        let mut checked = self.inner.checked.subscribe();
        // The sender is in `inner`, so it cannot go away.
        let _ = checked.wait_for(|checked| *checked).await;
    }

    /// From the part that uses the package `id`: it runs, or it failed.
    pub fn set_runtime(&self, id: &str, runtime: Runtime) {
        let Some(index) = self.inner.position(id) else {
            return;
        };
        let mut s = self.inner.lock();
        if s.slots[index].runtime != runtime {
            s.slots[index].runtime = runtime;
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
    use crate::install::testing::{Fixture, fixture, open};

    type Seen = Arc<Mutex<Vec<DirectorModulesStatePayload>>>;

    fn start(fx: &Fixture, root: &std::path::Path) -> (ModulesHandle, Seen) {
        let seen: Seen = Arc::default();
        let sink = Arc::clone(&seen);
        let publish: PublishModules = Arc::new(move |p| sink.lock().expect("lock").push(p.clone()));
        (spawn(vec![open(root, fx)], publish).expect("spawn"), seen)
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
        assert!(handle.installed("face").borrow().is_some());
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
        assert!(handle.installed("face").borrow().is_some());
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
    fn a_failed_runtime_shows_failed_and_a_repair_downloads_only_what_is_damaged() {
        let fx = fixture();
        let dir = tempfile::tempdir().expect("dir");
        let (handle, seen) = start(&fx, dir.path());
        handle.install("face").expect("install");
        wait(&seen, |m| m.state == ModuleState::Ready);
        handle.set_runtime(
            "face",
            Runtime::Failed {
                code: module_error::LOAD_FAILED,
                message: "no dll".to_owned(),
            },
        );
        wait(&seen, |m| m.state == ModuleState::Failed);
        let failed = seen.lock().expect("lock").last().cloned().expect("last");
        assert_eq!(
            failed.modules[0].error.as_ref().map(|e| e.code.as_str()),
            Some("load_failed")
        );
        // The files are whole: whoever uses them hears of them again, and nothing is downloaded.
        let mut installed = handle.installed("face");
        installed.borrow_and_update();
        handle.install("face").expect("repair");
        wait(&seen, |m| m.state == ModuleState::Ready);
        assert_eq!(fx.fetcher.calls.load(Ordering::SeqCst), 3);
        assert!(installed.has_changed().expect("the thread runs") && installed.borrow().is_some());

        let library = installed.borrow().clone().expect("installed").library;
        std::fs::write(&library, b"damaged").expect("write");
        let failed = Runtime::Failed {
            code: module_error::LOAD_FAILED,
            message: "no dll".to_owned(),
        };
        handle.set_runtime("face", failed);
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
        handle.set_runtime("face", Runtime::Running);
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
        // And the end.
        assert!(downloading <= 3, "{downloading}");
    }

    /// Bridge on Linux offers the face model and the browser engine.
    #[test]
    fn two_packages_have_their_own_states() {
        let dir = tempfile::tempdir().expect("dir");
        let (one, mut two) = (fixture(), fixture());
        two.package.id = director_module::BROWSER;
        let seen: Seen = Arc::default();
        let sink = Arc::clone(&seen);
        let publish: PublishModules = Arc::new(move |p| sink.lock().expect("lock").push(p.clone()));
        let installers = vec![open(dir.path(), &one), open(dir.path(), &two)];
        let handle = spawn(installers, publish).expect("spawn");
        handle.install("browser").expect("install");
        let last = || seen.lock().expect("lock").last().cloned();
        let state = |index: usize| last().map(|p| p.modules[index].state);
        for _ in 0..1000 {
            if state(1) == Some(ModuleState::Ready) {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(
            (state(0), state(1)),
            (Some(ModuleState::Missing), Some(ModuleState::Ready))
        );
        assert!(handle.installed("face").borrow().is_none());
        let engine = handle.installed("browser").borrow().clone().expect("installed");
        assert!(engine.dir.ends_with("browser/1.0.0"), "{}", engine.dir.display());

        // A running engine has no signal; a failed one says so on its own row.
        handle.set_runtime("browser", Runtime::Running);
        assert_eq!(last().expect("last").modules[1].signals, Vec::<String>::new());
        handle.set_runtime(
            "browser",
            Runtime::Failed {
                code: module_error::LOAD_FAILED,
                message: "no library".to_owned(),
            },
        );
        assert_eq!(
            (state(0), state(1)),
            (Some(ModuleState::Missing), Some(ModuleState::Failed))
        );
        // A package that is not offered never comes, and its state changes nothing.
        assert!(handle.installed("voice").borrow().is_none());
        handle.set_runtime("voice", Runtime::Running);
    }
}
