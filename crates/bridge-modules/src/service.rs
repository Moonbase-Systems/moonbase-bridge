//! The `director-modules` thread: checks the packages on disk, installs them on command, one at a
//! time, and reports their states.
//!
//! State and its publication happen under one lock (like `monitor.state`), so a repeat after a
//! handshake can never send an older state after a newer one.
//!
//! The browser engine has several versions ([`Versions`]). Once it is installed, the thread looks for a
//! new list of them once a day, downloads the version this machine should use while the old one goes
//! on, tries it, and only then changes to it. All of that waits while Bridge streams or records; only
//! the download of a version the operator chose does not.

use std::ops::ControlFlow;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use tokio::sync::watch;
use tracing::{error, info, warn};

use bridge_contract::{
    DirectorModule, DirectorModulesStatePayload, ErrorCode, ErrorPayload, ModuleError, ModuleNextVersion, ModuleState,
    NextVersionState, director_module, module_error,
};

use crate::engines::{MOST_LIST_BYTES, Versions};
use crate::install::{InstallError, Installed, Installer};

/// `Signal.kind` the face package sends once it runs. Added to the contract constants in part H2.
const FACE_VISIBLE: &str = "face_visible";
/// Progress events go out at most this often.
const PROGRESS_EVERY: Duration = Duration::from_millis(500);

/// Sends a state to every connected Studio.
pub type PublishModules = Arc<dyn Fn(&DirectorModulesStatePayload) + Send + Sync>;

/// Starts an engine beside the one in use and says why it does not work. It may take a minute.
pub type EngineTrial = Arc<dyn Fn(&Installed) -> Result<(), String> + Send + Sync>;

/// How the browser engine updates.
#[derive(Clone)]
pub struct EngineUpdates {
    /// Address of the signed list.
    pub list_url: String,
    /// Whether Bridge looks for a new list and updates by itself. Without it only commands do, and a
    /// chosen version still comes.
    pub automatic: bool,
    /// Whether a stream or a recording runs.
    pub busy: Arc<dyn Fn() -> bool + Send + Sync>,
    /// Asked before Bridge changes to another version.
    pub trial: EngineTrial,
    /// Time between two looks at the list.
    pub every: Duration,
    /// Time until a failed look or download is tried again. It doubles with every failed download, up
    /// to `every`.
    pub retry: Duration,
    /// Time from the start to the first look.
    pub first: Duration,
    /// How often the thread looks whether something waits.
    pub poll: Duration,
}

impl EngineUpdates {
    /// The times of a release.
    pub fn new(automatic: bool, busy: Arc<dyn Fn() -> bool + Send + Sync>, trial: EngineTrial) -> Self {
        Self {
            list_url: crate::engines::LIST_URL.to_owned(),
            automatic,
            busy,
            trial,
            every: Duration::from_hours(24),
            retry: Duration::from_hours(1),
            first: Duration::from_mins(1),
            poll: Duration::from_secs(2),
        }
    }
}

impl std::fmt::Debug for EngineUpdates {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EngineUpdates")
            .field("automatic", &self.automatic)
            .finish_non_exhaustive()
    }
}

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
    /// The version in use, or the one an install brings.
    version: String,
    size_bytes: u64,
    state: ModuleState,
    progress: Option<f64>,
    error: Option<ModuleError>,
    runtime: Runtime,
    last_progress_at: Option<Instant>,
}

struct Shared {
    /// In the order of [`Inner::packages`].
    slots: Vec<Slot>,
    /// Of the browser engine, where it is offered.
    versions: Option<Versions>,
    dead: bool,
}

/// What does not change about a package, and who waits for it.
struct Offered {
    id: &'static str,
    installed: watch::Sender<Option<Installed>>,
}

/// What Studio asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Job {
    /// Install the package with this index.
    Install(usize),
    /// Another version of the browser engine was chosen.
    Change,
}

struct Inner {
    shared: Mutex<Shared>,
    jobs: Mutex<Sender<Job>>,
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
            modules: modules
                .map(|(package, slot)| {
                    let versions = s.versions.as_ref().filter(|_| package.id == director_module::BROWSER);
                    package.module(slot, versions)
                })
                .collect(),
        }
    }

    /// Publishes the current state. Called with the lock held.
    fn send(&self, s: &Shared) {
        (self.publish)(&self.payload(s));
    }
}

impl Offered {
    fn module(&self, s: &Slot, versions: Option<&Versions>) -> DirectorModule {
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
            version: s.version.clone(),
            state,
            progress,
            size_bytes: s.size_bytes,
            error,
            signals,
            versions: versions.map(Versions::report),
        }
    }
}

/// Starts the `director-modules` thread: checks the packages on disk, publishes the state, then
/// runs one install at a time.
pub fn spawn(installers: Vec<Installer>, publish: PublishModules) -> std::io::Result<ModulesHandle> {
    spawn_with(installers, None, publish)
}

/// Like [`spawn`], with the versions of the browser engine ([`open_packages`](crate::open_packages)).
pub fn spawn_with(
    installers: Vec<Installer>,
    engine: Option<(Versions, EngineUpdates)>,
    publish: PublishModules,
) -> std::io::Result<ModulesHandle> {
    let (jobs, queue) = channel::<Job>();
    let (versions, updates) = engine.unzip();
    let slots = installers.iter().map(|installer| Slot {
        version: installer.package().version.to_string(),
        size_bytes: installer.package().size_bytes(),
        state: ModuleState::Missing,
        progress: None,
        error: None,
        runtime: Runtime::Idle,
        last_progress_at: None,
    });
    let packages = installers.iter().map(|installer| Offered {
        id: installer.package().id,
        installed: watch::channel(None).0,
    });
    let inner = Arc::new(Inner {
        shared: Mutex::new(Shared {
            slots: slots.collect(),
            versions,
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
            let outcome = catch_unwind(AssertUnwindSafe(|| run(&thread_inner, installers, updates, &queue)));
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

fn run(inner: &Inner, mut installers: Vec<Installer>, updates: Option<EngineUpdates>, queue: &Receiver<Job>) {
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
    let mut engine = updates
        .zip(inner.position(director_module::BROWSER))
        .map(|(updates, index)| Engine::new(inner, index, updates));
    loop {
        let job = match &engine {
            Some(engine) => queue.recv_timeout(engine.updates.poll),
            None => queue.recv().map_err(|_| RecvTimeoutError::Disconnected),
        };
        match (job, &mut engine) {
            (Ok(Job::Install(index)), Some(engine)) if index == engine.index => engine.install(&mut installers[index]),
            (Ok(Job::Install(index)), _) => {
                install_once(inner, index, &installers[index]);
            }
            (Ok(Job::Change), Some(engine)) => engine.change(&mut installers[engine.index]),
            (Err(RecvTimeoutError::Timeout), Some(engine)) => engine.tick(&mut installers[engine.index]),
            (Ok(Job::Change) | Err(RecvTimeoutError::Timeout), None) => {}
            (Err(RecvTimeoutError::Disconnected), _) => return,
        }
    }
}

#[allow(clippy::cast_precision_loss)]
fn fraction(done: u64, total: u64) -> f64 {
    if total == 0 {
        0.0
    } else {
        (done as f64 / total as f64).clamp(0.0, 1.0)
    }
}

/// A version that is on the disk and waits for its trial.
struct Pending {
    installer: Installer,
    installed: Installed,
    /// It passed its trial, and a stream or a recording began meanwhile.
    works: bool,
}

/// The versions of the browser engine, on the modules thread.
struct Engine<'a> {
    inner: &'a Inner,
    index: usize,
    updates: EngineUpdates,
    /// When the list is looked at next.
    look_at: Instant,
    /// When Bridge may next begin an update by itself.
    update_at: Instant,
    /// Downloads that failed one after the other.
    failures: u32,
    /// The operator chose, and that is not done yet.
    asked: bool,
    pending: Option<Pending>,
}

impl<'a> Engine<'a> {
    fn new(inner: &'a Inner, index: usize, updates: EngineUpdates) -> Self {
        let look_at = Instant::now() + updates.first;
        Self {
            inner,
            index,
            updates,
            look_at,
            update_at: look_at,
            failures: 0,
            asked: false,
            pending: None,
        }
    }

    fn is_installed(&self) -> bool {
        self.inner.lock().slots[self.index].state == ModuleState::Ready
    }

    /// The version to move to, as an installer. `None` when the wanted one is in use.
    fn upcoming(&self, installer: &Installer) -> Option<Installer> {
        let s = self.inner.lock();
        let entry = s.versions.as_ref()?.upcoming()?;
        Some(installer.with(entry.package()))
    }

    fn is_upcoming(&self, version: &str) -> bool {
        let s = self.inner.lock();
        let upcoming = s.versions.as_ref().and_then(Versions::upcoming);
        upcoming.is_some_and(|entry| entry.version == version)
    }

    /// Writes down that a trial begins, unless the ones before took Bridge down.
    fn may_try(&self, version: &str) -> bool {
        let mut s = self.inner.lock();
        s.versions
            .as_mut()
            .is_some_and(|versions| versions.begin_trial(version))
    }

    /// Changes what is known about the versions and tells Studio.
    fn tell(&self, change: impl FnOnce(&mut Versions)) {
        let mut s = self.inner.lock();
        if let Some(versions) = &mut s.versions {
            change(versions);
        }
        self.inner.send(&s);
    }

    /// Gets the newest list. Without it the known one goes on.
    fn look(&mut self, installer: &Installer) {
        let mut body = Vec::new();
        let fetched = installer
            .fetcher()
            .fetch(&self.updates.list_url, MOST_LIST_BYTES, &mut |chunk| {
                body.extend_from_slice(chunk);
                Ok(())
            });
        let accepted = fetched.map_err(|error| error.to_string()).and_then(|()| {
            let mut s = self.inner.lock();
            let Some(versions) = &mut s.versions else {
                return Ok(false);
            };
            let changed = versions
                .accept(&String::from_utf8_lossy(&body))
                .map_err(|error| error.to_string())?;
            if changed {
                self.inner.send(&s);
            }
            Ok(changed)
        });
        let wait = match accepted {
            Ok(changed) => {
                if changed {
                    self.failures = 0;
                    self.update_at = Instant::now();
                }
                self.updates.every
            }
            Err(why) => {
                warn!("no new list of browser engines: {why}");
                self.updates.retry
            }
        };
        self.look_at = Instant::now() + wait;
    }

    /// The operator asked for the engine, which is not there or does not run.
    fn install(&mut self, installer: &mut Installer) {
        self.pending = None;
        self.look(installer);
        {
            let mut s = self.inner.lock();
            if let Some(entry) = s.versions.as_ref().and_then(Versions::wanted) {
                *installer = installer.with(entry.package());
            }
            let slot = &mut s.slots[self.index];
            slot.version = installer.package().version.to_string();
            slot.size_bytes = installer.package().size_bytes();
            self.inner.send(&s);
        }
        if install_once(self.inner, self.index, installer) {
            self.tell(|versions| versions.activate(&installer.package().version));
        }
    }

    /// The operator chose. What waited for another version is dropped.
    fn change(&mut self, installer: &mut Installer) {
        self.pending = None;
        self.failures = 0;
        self.asked = true;
        self.update_at = Instant::now();
        self.tick(installer);
    }

    fn tick(&mut self, installer: &mut Installer) {
        if !self.is_installed() {
            return;
        }
        let now = Instant::now();
        if self.updates.automatic && now >= self.look_at && !self.know(Versions::owned_elsewhere) {
            self.look(installer);
        }
        let by_hand = self.asked || self.know(Versions::has_choice);
        let moves = self.asked || self.know(|versions| versions.moves(self.updates.automatic));
        if moves && self.pending.is_none() && now >= self.update_at && (by_hand || !(self.updates.busy)()) {
            self.update_at = now + self.updates.every;
            self.bring(installer, by_hand);
        }
        self.settle(installer);
    }

    /// Asks the versions.
    fn know(&self, question: impl FnOnce(&Versions) -> bool) -> bool {
        self.inner.lock().versions.as_ref().is_some_and(question)
    }

    /// Downloads the version to move to, if there is one. The engine in use goes on. An update Bridge
    /// began by itself stops for a stream or a recording and begins again after it.
    fn bring(&mut self, installer: &Installer, by_hand: bool) {
        let Some(next) = self.upcoming(installer) else {
            self.asked = false;
            if self.know(|versions| versions.next.is_some()) {
                self.tell(|versions| versions.next = None);
            }
            return;
        };
        let version = next.package().version.to_string();
        let report = |state, progress, error| {
            let next = ModuleNextVersion {
                version: version.clone(),
                state,
                progress,
                error,
            };
            self.tell(|versions| versions.next = Some(next));
        };
        info!(%version, by_hand, "the browser engine changes its version");
        report(NextVersionState::Downloading, Some(0.0), None);
        let mut told = Instant::now();
        let mut progress = |done: u64, total: u64| {
            if !self.is_upcoming(&version) || (!by_hand && (self.updates.busy)()) {
                return ControlFlow::Break(());
            }
            if told.elapsed() >= PROGRESS_EVERY || done == total {
                told = Instant::now();
                report(NextVersionState::Downloading, Some(fraction(done, total)), None);
            }
            ControlFlow::Continue(())
        };
        let result = match next.check() {
            Some(found) => Ok(found),
            None => next.install(&mut progress),
        };
        match result {
            Ok(files) => {
                self.tell(|versions| versions.arrived(&version));
                // Chosen away from while it was unpacked: the next job says what to do.
                if self.is_upcoming(&version) {
                    report(NextVersionState::Waiting, None, None);
                    self.pending = Some(Pending {
                        installer: next,
                        installed: files,
                        works: false,
                    });
                }
                self.failures = 0;
            }
            Err(InstallError::Stopped) => {
                info!(%version, "the download of the browser engine stopped; it begins again later");
                self.tell(|versions| versions.next = None);
                self.update_at = Instant::now();
            }
            Err(error) => {
                error!(%version, %error, "the new browser engine did not install; the old one stays");
                let error = ModuleError {
                    code: error.code().to_owned(),
                    message: error.to_string(),
                };
                report(NextVersionState::Failed, None, Some(error.clone()));
                self.update_at = Instant::now() + self.wait_after(&error);
            }
        }
    }

    /// How long to wait after a failed download of 340 MB. Only a broken connection is likely to be
    /// better soon. For the rest somebody has to do something: publish a new list, or free the disk.
    fn wait_after(&mut self, error: &ModuleError) -> Duration {
        let doubled = self.updates.retry.saturating_mul(1 << self.failures.min(16));
        self.failures += 1;
        if error.code == module_error::NETWORK {
            doubled.min(self.updates.every)
        } else {
            self.updates.every
        }
    }

    /// Tries the version that waits and changes to it, unless Bridge streams or records.
    fn settle(&mut self, installer: &mut Installer) {
        if let Some(pending) = &self.pending
            && !self.is_upcoming(&pending.installer.package().version)
        {
            self.pending = None;
            self.update_at = Instant::now();
        }
        if self.pending.is_none() || (self.updates.busy)() {
            return;
        }
        let Some(Pending {
            installer: next,
            installed,
            works,
        }) = self.pending.take()
        else {
            return;
        };
        let version = next.package().version.to_string();
        let outcome = if works {
            Ok(())
        } else if self.may_try(&version) {
            (self.updates.trial)(&installed)
        } else {
            Err("Bridge ended during its trials".to_owned())
        };
        if !self.is_upcoming(&version) {
            return;
        }
        if outcome.is_ok() && (self.updates.busy)() {
            self.tell(Versions::passed);
            self.pending = Some(Pending {
                installer: next,
                installed,
                works: true,
            });
            return;
        }
        self.asked = false;
        if let Err(why) = outcome {
            error!(%version, "the new browser engine does not start; the old one stays: {why}");
            self.tell(|versions| versions.refuse(&version));
            // The one before may be wanted now.
            self.update_at = Instant::now();
            return;
        }
        info!(%version, "the browser engine has a new version");
        *installer = next;
        let mut s = self.inner.lock();
        if let Some(versions) = &mut s.versions {
            versions.activate(&version);
        }
        let slot = &mut s.slots[self.index];
        slot.version = version;
        slot.size_bytes = installer.package().size_bytes();
        slot.runtime = Runtime::Idle;
        slot.error = None;
        self.inner.packages[self.index].installed.send_replace(Some(installed));
        self.inner.send(&s);
    }
}

/// Says whether the package is there now.
fn install_once(inner: &Inner, index: usize, installer: &Installer) -> bool {
    let package = &inner.packages[index];
    package.installed.send_replace(None);
    let mut progress = |done: u64, total: u64| {
        let fraction = fraction(done, total);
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
        ControlFlow::Continue(())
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
    let there = result.is_ok();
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
    there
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
            .send(Job::Install(index))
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

    /// `director.modules.choose`: a version of the package, or `None` for automatic updates. An unknown
    /// id, one without versions, or a version that is not offered: `invalid_payload`.
    pub fn choose(&self, id: &str, version: Option<&str>) -> Result<(), ErrorPayload> {
        let inner = &self.inner;
        let invalid = |message: String| ErrorPayload {
            code: ErrorCode::InvalidPayload,
            message,
            details: None,
        };
        let mut s = inner.lock();
        if s.dead {
            return Err(internal("the modules thread is not running"));
        }
        let versions = s.versions.as_mut().filter(|_| id == director_module::BROWSER);
        let Some((versions, index)) = versions.zip(inner.position(id)) else {
            return Err(invalid(format!("the package `{id}` has no versions to choose from")));
        };
        if !versions.choose(version.map(str::to_owned)) {
            return Err(invalid(format!("the version {version:?} of `{id}` is not offered")));
        }
        // Before the engine is there, the choice is what an install brings.
        let wanted = versions
            .wanted()
            .map(|entry| (entry.version.clone(), entry.archive.size));
        let slot = &mut s.slots[index];
        if let (ModuleState::Missing | ModuleState::Failed, Some((version, size))) = (slot.state, wanted) {
            slot.version = version;
            slot.size_bytes = size;
        }
        let jobs = inner.jobs.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if jobs.send(Job::Change).is_err() {
            return Err(internal("the modules thread is not running"));
        }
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

    /// The browser engine with several versions.
    mod versions {
        use std::sync::atomic::{AtomicBool, AtomicUsize};

        use pretty_assertions::assert_eq;

        use super::*;
        use crate::engines::testing::{key, list, publish, version};
        use crate::fetch::Fetcher;
        use crate::install::testing::FakeFetcher;

        const LIST: &str = "https://raw.githubusercontent.com/test/list.json";

        struct Rig {
            handle: ModulesHandle,
            seen: Seen,
            fetcher: Arc<FakeFetcher>,
            busy: Arc<AtomicBool>,
            /// Versions that do not start.
            broken: Arc<Mutex<Vec<String>>>,
            /// A stream starts while an engine is on trial.
            air_in_trial: Arc<AtomicBool>,
            trials: Arc<AtomicUsize>,
            dir: tempfile::TempDir,
        }

        /// A Bridge that knows `known`, with the archives of `there` on the server.
        fn rig(known: &[&str], there: &[&str], automatic: bool) -> Rig {
            rig_in(tempfile::tempdir().expect("dir"), known, there, automatic)
        }

        fn rig_in(dir: tempfile::TempDir, known: &[&str], there: &[&str], automatic: bool) -> Rig {
            let fetcher = Arc::new(FakeFetcher::default());
            for name in there {
                let (entry, archive) = version(name);
                fetcher.put(&entry.archive.url, archive);
            }
            let versions = Versions::open_with(dir.path(), "1.0.0", list(1, known), key().1);
            let package = versions.current().expect("one").package();
            let dynamic: Arc<dyn Fetcher> = fetcher.clone();
            let installers =
                Installer::open_keeping(dir.path(), vec![package], &versions.kept(), &dynamic).expect("open");
            let (busy, broken) = (
                Arc::new(AtomicBool::new(false)),
                Arc::new(Mutex::new(Vec::<String>::new())),
            );
            let (is_busy, is_broken) = (Arc::clone(&busy), Arc::clone(&broken));
            let air_in_trial = Arc::new(AtomicBool::new(false));
            let trials = Arc::new(AtomicUsize::new(0));
            let (goes_on_air, on_air, tried) = (Arc::clone(&air_in_trial), Arc::clone(&busy), Arc::clone(&trials));
            let updates = EngineUpdates {
                list_url: LIST.to_owned(),
                automatic,
                busy: Arc::new(move || is_busy.load(Ordering::SeqCst)),
                trial: Arc::new(move |installed| {
                    tried.fetch_add(1, Ordering::SeqCst);
                    if goes_on_air.load(Ordering::SeqCst) {
                        on_air.store(true, Ordering::SeqCst);
                    }
                    let broken = is_broken.lock().expect("lock");
                    let version = installed.dir.file_name().expect("version").to_string_lossy();
                    assert!(installed.library.is_file());
                    if broken.iter().any(|name| *name == version) {
                        return Err("it does not start".to_owned());
                    }
                    Ok(())
                }),
                every: Duration::from_millis(100),
                retry: Duration::from_millis(100),
                first: Duration::from_millis(20),
                poll: Duration::from_millis(5),
            };
            let seen: Seen = Arc::default();
            let sink = Arc::clone(&seen);
            let publish: PublishModules = Arc::new(move |p| sink.lock().expect("lock").push(p.clone()));
            let handle = spawn_with(installers, Some((versions, updates)), publish).expect("spawn");
            Rig {
                handle,
                seen,
                fetcher,
                busy,
                broken,
                air_in_trial,
                trials,
                dir,
            }
        }

        impl Rig {
            fn last(&self) -> DirectorModule {
                self.seen.lock().expect("lock").last().expect("a state").modules[0].clone()
            }

            fn wait(&self, done: impl Fn(&DirectorModule) -> bool) -> DirectorModule {
                super::wait(&self.seen, &done);
                self.last()
            }

            fn install(&self, version: &str) {
                self.handle.install("browser").expect("install");
                self.wait(|m| m.state == ModuleState::Ready && m.version == version);
            }

            fn choose(&self, version: Option<&str>) {
                self.handle.choose("browser", version).expect("choose");
            }

            /// How often an address was asked for.
            fn asked(&self, url: &str) -> usize {
                let asked = self.fetcher.asked.lock().expect("lock");
                asked.iter().filter(|a| *a == url).count()
            }

            /// The folder as the next Bridge finds it. The thread of this one never ends in a test and
            /// holds its folder, so this is a copy.
            fn end(self) -> tempfile::TempDir {
                let copy = tempfile::tempdir().expect("dir");
                copy_folder(self.dir.path(), copy.path());
                copy
            }

            fn library(&self) -> String {
                let installed = self.handle.installed("browser").borrow().clone().expect("installed");
                std::fs::read_to_string(installed.library).expect("library")
            }
        }

        fn copy_folder(from: &std::path::Path, to: &std::path::Path) {
            std::fs::create_dir_all(to).expect("folder");
            for entry in std::fs::read_dir(from).expect("read") {
                let entry = entry.expect("entry");
                let target = to.join(entry.file_name());
                if entry.path().is_dir() {
                    copy_folder(&entry.path(), &target);
                } else {
                    std::fs::copy(entry.path(), target).expect("copy");
                }
            }
        }

        fn versions(module: &DirectorModule) -> &bridge_contract::ModuleVersions {
            module.versions.as_ref().expect("versions")
        }

        #[test]
        fn an_installed_engine_updates_by_itself_and_stays_ready() {
            let rig = rig(&["1.0.0"], &["1.0.0", "2.0.0"], true);
            // Nobody asked for the engine: Bridge does not even look for a list.
            std::thread::sleep(Duration::from_millis(100));
            assert_eq!(rig.fetcher.calls.load(Ordering::SeqCst), 0);
            rig.install("1.0.0");

            rig.fetcher
                .put(LIST, publish(&list(2, &["2.0.0", "1.0.0"])).into_bytes());
            let ready = rig.wait(|m| m.version == "2.0.0");
            assert_eq!(ready.state, ModuleState::Ready);
            assert_eq!(versions(&ready).next, None);
            assert!(versions(&ready).offered.iter().all(|entry| entry.installed));
            assert_eq!(rig.library(), "engine 2.0.0");
            let seen = rig.seen.lock().expect("lock");
            let first_ready = seen
                .iter()
                .position(|p| p.modules[0].state == ModuleState::Ready)
                .expect("ready");
            assert!(
                seen[first_ready..]
                    .iter()
                    .all(|p| p.modules[0].state == ModuleState::Ready)
            );
            let next = |state| {
                seen.iter().any(|p| {
                    versions(&p.modules[0])
                        .next
                        .as_ref()
                        .is_some_and(|next| next.state == state)
                })
            };
            assert!(next(NextVersionState::Downloading) && next(NextVersionState::Waiting));
        }

        #[test]
        fn nothing_updates_while_bridge_is_on_air() {
            let rig = rig(&["1.0.0"], &["1.0.0", "2.0.0"], true);
            rig.install("1.0.0");
            rig.busy.store(true, Ordering::SeqCst);
            rig.fetcher
                .put(LIST, publish(&list(2, &["2.0.0", "1.0.0"])).into_bytes());
            rig.wait(|m| versions(m).offered.len() == 2);
            std::thread::sleep(Duration::from_millis(150));
            assert_eq!(
                (rig.last().version.as_str(), &versions(&rig.last()).next),
                ("1.0.0", &None)
            );

            // One chosen by hand is downloaded, but not used yet.
            rig.choose(Some("2.0.0"));
            rig.wait(|m| {
                let next = versions(m).next.as_ref();
                next.is_some_and(|next| next.state == NextVersionState::Waiting)
            });
            std::thread::sleep(Duration::from_millis(50));
            assert_eq!(rig.library(), "engine 1.0.0");
            rig.busy.store(false, Ordering::SeqCst);
            rig.wait(|m| m.version == "2.0.0");
        }

        #[test]
        fn a_stream_that_starts_during_the_trial_keeps_its_engine() {
            let rig = rig(&["2.0.0", "1.0.0"], &["1.0.0", "2.0.0"], true);
            rig.choose(Some("1.0.0"));
            rig.install("1.0.0");
            rig.air_in_trial.store(true, Ordering::SeqCst);
            rig.choose(None);
            rig.wait(|_| rig.busy.load(Ordering::SeqCst));
            std::thread::sleep(Duration::from_millis(100));
            assert_eq!(
                (rig.last().version.as_str(), rig.library().as_str()),
                ("1.0.0", "engine 1.0.0")
            );
            let next = versions(&rig.last()).next.clone().expect("next");
            assert_eq!(next.state, NextVersionState::Waiting);
            rig.busy.store(false, Ordering::SeqCst);
            rig.wait(|m| m.version == "2.0.0");
            assert_eq!(rig.trials.load(Ordering::SeqCst), 1, "it passed already");
        }

        #[test]
        fn a_download_that_cannot_work_is_not_repeated_every_time() {
            let rig = rig(&["2.0.0", "1.0.0"], &["1.0.0"], true);
            rig.choose(Some("1.0.0"));
            rig.install("1.0.0");
            let (entry, _) = version("2.0.0");
            rig.fetcher.put(&entry.archive.url, b"another file".to_vec());
            rig.choose(None);
            let failed = rig.wait(|m| {
                let next = versions(m).next.as_ref();
                next.is_some_and(|next| next.state == NextVersionState::Failed)
            });
            let error = versions(&failed).next.as_ref().and_then(|next| next.error.clone());
            assert_eq!(error.expect("why").code, "checksum_mismatch");
            // A new list, and it is tried at once.
            let before = rig.asked(&entry.archive.url);
            rig.fetcher
                .put(LIST, publish(&list(2, &["2.0.0", "1.0.0"])).into_bytes());
            let asked = || rig.asked(&entry.archive.url) > before;
            for _ in 0..1000 {
                if asked() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            assert!(asked());
            rig.fetcher.bodies.lock().expect("lock").clear();
        }

        #[test]
        fn a_choice_comes_after_a_restart_without_automatic_updates() {
            let rig = rig(&["2.0.0", "1.0.0"], &["1.0.0", "2.0.0"], false);
            rig.choose(Some("1.0.0"));
            rig.install("1.0.0");
            rig.busy.store(true, Ordering::SeqCst);
            rig.choose(Some("2.0.0"));
            rig.wait(|m| {
                let next = versions(m).next.as_ref();
                next.is_some_and(|next| next.state == NextVersionState::Waiting)
            });
            let dir = rig.end();
            // Nothing is on the server: the files from before are used.
            let rig = rig_in(dir, &["2.0.0", "1.0.0"], &[], false);
            rig.wait(|m| m.version == "2.0.0");
        }

        #[test]
        fn an_engine_that_does_not_start_is_not_used() {
            let rig = rig(&["1.0.0"], &["1.0.0", "2.0.0", "3.0.0"], true);
            rig.install("1.0.0");
            rig.broken.lock().expect("lock").push("2.0.0".to_owned());
            rig.fetcher
                .put(LIST, publish(&list(2, &["2.0.0", "1.0.0"])).into_bytes());
            let after = rig.wait(|m| versions(m).notice.is_some());
            assert_eq!((after.version.as_str(), after.state), ("1.0.0", ModuleState::Ready));
            assert_eq!(versions(&after).notice.as_ref().expect("notice").code, "did_not_start");
            assert_eq!(rig.library(), "engine 1.0.0");
            // The next version comes as usual.
            rig.fetcher
                .put(LIST, publish(&list(3, &["3.0.0", "2.0.0", "1.0.0"])).into_bytes());
            rig.wait(|m| m.version == "3.0.0");
        }

        #[test]
        fn a_chosen_version_stays_until_updates_are_on_again() {
            let rig = rig(&["2.0.0", "1.0.0"], &["1.0.0", "2.0.0", "3.0.0"], true);
            // Chosen before the engine is there: that one is installed.
            rig.choose(Some("1.0.0"));
            assert_eq!(rig.last().version, "1.0.0");
            rig.install("1.0.0");
            rig.fetcher
                .put(LIST, publish(&list(2, &["3.0.0", "2.0.0", "1.0.0"])).into_bytes());
            rig.wait(|m| versions(m).offered.len() == 3);
            std::thread::sleep(Duration::from_millis(150));
            assert_eq!(rig.last().version, "1.0.0");
            rig.choose(None);
            rig.wait(|m| m.version == "3.0.0");
            assert_eq!(versions(&rig.last()).chosen, None);

            // Back to the one that is still here, without a download.
            let url = version("1.0.0").0.archive.url;
            assert_eq!(rig.asked(&url), 1);
            rig.choose(Some("1.0.0"));
            rig.wait(|m| m.version == "1.0.0");
            assert_eq!(rig.asked(&url), 1);

            // After a restart too.
            let rig = rig_in(rig.end(), &["2.0.0", "1.0.0"], &[], false);
            let there = rig.wait(|m| m.state == ModuleState::Ready);
            assert_eq!(there.version, "1.0.0");
            assert_eq!(versions(&there).chosen.as_deref(), Some("1.0.0"));
        }

        #[test]
        fn a_failed_download_leaves_the_engine_and_is_tried_again() {
            let rig = rig(&["2.0.0", "1.0.0"], &["1.0.0"], true);
            rig.choose(Some("1.0.0"));
            rig.install("1.0.0");
            rig.choose(None);
            let failed = rig.wait(|m| {
                let next = versions(m).next.as_ref();
                next.is_some_and(|next| next.state == NextVersionState::Failed)
            });
            assert_eq!((failed.version.as_str(), failed.state), ("1.0.0", ModuleState::Ready));
            let error = versions(&failed).next.as_ref().and_then(|next| next.error.clone());
            assert_eq!(error.expect("why").code, "network");
            let (entry, archive) = version("2.0.0");
            rig.fetcher.put(&entry.archive.url, archive);
            rig.wait(|m| m.version == "2.0.0");
        }

        #[test]
        fn without_automatic_updates_only_commands_change_the_engine() {
            let rig = rig(&["2.0.0", "1.0.0"], &["1.0.0", "2.0.0"], false);
            rig.choose(Some("1.0.0"));
            rig.install("1.0.0");
            let calls = rig.fetcher.calls.load(Ordering::SeqCst);
            std::thread::sleep(Duration::from_millis(250));
            assert_eq!(rig.fetcher.calls.load(Ordering::SeqCst), calls);
            rig.choose(Some("2.0.0"));
            rig.wait(|m| m.version == "2.0.0");
        }

        #[test]
        fn a_wrong_choice_is_refused() {
            let rig = rig(&["1.0.0"], &["1.0.0"], false);
            rig.wait(|_| true);
            for (id, version) in [("browser", "2.0.0"), ("face", "1.0.0"), ("voice", "1.0.0")] {
                let error = rig.handle.choose(id, Some(version)).expect_err("refused");
                assert_eq!(error.code, ErrorCode::InvalidPayload);
            }
        }
    }
}
