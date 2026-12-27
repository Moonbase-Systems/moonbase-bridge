//! The controller with fakes and paused tokio time.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use pretty_assertions::assert_eq;
use sha2::{Digest, Sha256};
use tokio::sync::{mpsc, watch};

use crate::api::{
    Command, Control, Exit, FailReason, Fetch, FetchError, Head, InstallKind, Live, Notice, Request, RunEntry, Status,
    System, TrayView, Ui, UpdateView,
};
use crate::controller::{Controller, ControllerConfig, ControllerHandle};
use crate::fetch::fake::{FakeFetch, Reply};
use crate::release::{self, AllowList};

const SETUP: &[u8] = b"pretend this is a 0.2.0 installer";
const NAME: &str = "moonbase-bridge-0.2.0-windows-x64-setup.exe";
const INSTALL_DIR: &str = r"C:\Users\kidi\AppData\Local\Programs\Moonbase Bridge";

fn hex(data: &[u8]) -> String {
    use std::fmt::Write as _;
    Sha256::digest(data).iter().fold(String::new(), |mut out, byte| {
        let _ = write!(out, "{byte:02x}");
        out
    })
}

fn asset_url(name: &str) -> String {
    format!(
        "https://github.com/{}/releases/download/v0.2.0/{name}",
        release::repo_path()
    )
}

fn release_json() -> Vec<u8> {
    serde_json::json!({
        "tag_name": "v0.2.0",
        "draft": false,
        "prerelease": false,
        "html_url": format!("https://github.com/{}/releases/tag/v0.2.0", release::repo_path()),
        "assets": [
            {"name": NAME, "size": SETUP.len(), "state": "uploaded", "browser_download_url": asset_url(NAME)},
            {
                "name": format!("{NAME}.sha256"),
                "size": 110,
                "state": "uploaded",
                "browser_download_url": asset_url(&format!("{NAME}.sha256")),
            },
        ],
    })
    .to_string()
    .into_bytes()
}

fn release_page() -> String {
    format!("https://github.com/{}/releases/tag/v0.2.0", release::repo_path())
}

/// A fetch that knows release 0.2.0.
fn good_fetch() -> FakeFetch {
    FakeFetch::default()
        .route(&release::latest_url(), Reply::status(200, &release_json()))
        .route(&asset_url(NAME), Reply::status(200, SETUP))
        .route(
            &asset_url(&format!("{NAME}.sha256")),
            Reply::status(200, format!("{}  {NAME}\n", hex(SETUP)).as_bytes()),
        )
}

type Hook = Arc<dyn Fn(&str) + Send + Sync>;

/// A [`FakeFetch`] that calls a hook before it answers (on the blocking thread).
#[derive(Default)]
struct HookFetch {
    inner: FakeFetch,
    hook: Mutex<Option<Hook>>,
}

impl HookFetch {
    fn set_hook(&self, hook: impl Fn(&str) + Send + Sync + 'static) {
        *self.hook.lock().expect("lock") = Some(Arc::new(hook));
    }

    fn count(&self, url: &str) -> usize {
        self.inner.urls().iter().filter(|u| *u == url).count()
    }

    fn total(&self) -> usize {
        self.inner.urls().len()
    }
}

impl Fetch for HookFetch {
    fn get(
        &self,
        req: &Request<'_>,
        body: &mut dyn io::Write,
        limit: u64,
        progress: &mut dyn FnMut(u64),
    ) -> Result<Head, FetchError> {
        let hook = self.hook.lock().expect("lock").clone();
        if let Some(hook) = hook {
            hook(req.url);
        }
        self.inner.get(req, body, limit, progress)
    }
}

/// A door that blocks a blocking thread until the test opens it.
#[derive(Default)]
struct Gate {
    open: Mutex<bool>,
    cond: Condvar,
}

impl Gate {
    fn wait(&self) {
        let mut open = self.open.lock().expect("lock");
        while !*open {
            open = self.cond.wait(open).expect("wait");
        }
    }

    fn open(&self) {
        *self.open.lock().expect("lock") = true;
        self.cond.notify_all();
    }
}

#[derive(Default)]
struct FakeUi {
    views: Mutex<Vec<TrayView>>,
    notices: Mutex<Vec<Notice>>,
}

impl FakeUi {
    fn views(&self) -> Vec<TrayView> {
        self.views.lock().expect("lock").clone()
    }

    fn last(&self) -> TrayView {
        self.views().last().cloned().expect("a view was pushed")
    }

    fn update(&self) -> UpdateView {
        self.last().update
    }

    fn notices(&self) -> Vec<Notice> {
        self.notices.lock().expect("lock").clone()
    }
}

impl Ui for FakeUi {
    fn set_view(&self, view: TrayView) {
        self.views.lock().expect("lock").push(view);
    }

    fn notify(&self, notice: Notice) {
        self.notices.lock().expect("lock").push(notice);
    }
}

struct FakeSystem {
    kind: InstallKind,
    opened: Mutex<Vec<String>>,
    folders: Mutex<Vec<PathBuf>>,
    autostart: AtomicBool,
    autostart_writes: AtomicU32,
    installers: Mutex<Vec<(PathBuf, String)>>,
    installer_fails: AtomicBool,
}

impl FakeSystem {
    fn new(kind: InstallKind) -> Self {
        Self {
            kind,
            opened: Mutex::default(),
            folders: Mutex::default(),
            autostart: AtomicBool::new(false),
            autostart_writes: AtomicU32::new(0),
            installers: Mutex::default(),
            installer_fails: AtomicBool::new(false),
        }
    }

    fn opened(&self) -> Vec<String> {
        self.opened.lock().expect("lock").clone()
    }

    fn installers(&self) -> Vec<(PathBuf, String)> {
        self.installers.lock().expect("lock").clone()
    }
}

impl System for FakeSystem {
    fn open_url(&self, url: &str) -> io::Result<()> {
        self.opened.lock().expect("lock").push(url.to_owned());
        Ok(())
    }

    fn open_folder(&self, dir: &Path) -> io::Result<()> {
        self.folders.lock().expect("lock").push(dir.to_path_buf());
        Ok(())
    }

    fn install_kind(&self) -> InstallKind {
        self.kind.clone()
    }

    fn autostart(&self, _run: &RunEntry) -> io::Result<bool> {
        Ok(self.autostart.load(Ordering::SeqCst))
    }

    fn set_autostart(&self, _run: &RunEntry, on: bool) -> io::Result<()> {
        self.autostart_writes.fetch_add(1, Ordering::SeqCst);
        self.autostart.store(on, Ordering::SeqCst);
        Ok(())
    }

    fn start_installer(&self, setup: &Path, args: &str) -> io::Result<()> {
        self.installers
            .lock()
            .expect("lock")
            .push((setup.to_path_buf(), args.to_owned()));
        if self.installer_fails.load(Ordering::SeqCst) {
            Err(io::Error::other("the installer exited at once"))
        } else {
            Ok(())
        }
    }

    fn relaunch(&self) -> io::Result<()> {
        Ok(())
    }
}

#[derive(Default)]
struct FakeControl {
    streams: AtomicU32,
    recordings: AtomicU32,
}

impl Control for FakeControl {
    fn stop_stream(&self) {
        self.streams.fetch_add(1, Ordering::SeqCst);
    }

    fn stop_recording(&self) {
        self.recordings.fetch_add(1, Ordering::SeqCst);
    }
}

fn installed() -> InstallKind {
    InstallKind::Installed {
        app_id: "MoonBaseBridge".to_owned(),
        dir: PathBuf::from(INSTALL_DIR),
        run: RunEntry {
            name: "Moonbase Bridge".to_owned(),
            command: format!("\"{INSTALL_DIR}\\moonbase-bridge.exe\" --headless"),
        },
        updatable: true,
    }
}

fn portable() -> InstallKind {
    InstallKind::Portable {
        dir: PathBuf::from(r"D:\tools\moonbase-bridge"),
    }
}

struct Options {
    kind: InstallKind,
    version: &'static str,
    auto_check: bool,
    studio_url: Option<&'static str>,
    fetch: HookFetch,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            kind: installed(),
            version: "0.1.0",
            auto_check: false,
            studio_url: Some("https://app.moonbasestudio.pl"),
            fetch: HookFetch {
                inner: good_fetch(),
                hook: Mutex::default(),
            },
        }
    }
}

struct Rig {
    ui: Arc<FakeUi>,
    system: Arc<FakeSystem>,
    control: Arc<FakeControl>,
    fetch: Arc<HookFetch>,
    commands: mpsc::UnboundedSender<Command>,
    live: Arc<watch::Sender<Live>>,
    _status: watch::Sender<Status>,
    handle: ControllerHandle,
    dir: tempfile::TempDir,
}

impl Rig {
    fn update_dir(&self) -> PathBuf {
        self.dir.path().join("updates")
    }

    fn send(&self, command: Command) {
        self.commands.send(command).expect("the controller listens");
    }

    fn exit(&self) -> Option<Exit> {
        *self.handle.exit().borrow()
    }

    fn set_live(&self, streaming: bool, recording: bool) {
        self.live.send_replace(Live { streaming, recording });
    }

    /// A manual check that ends with `Available`.
    async fn found(&self) {
        self.send(Command::CheckForUpdates);
        until("update found", || {
            matches!(self.ui.update(), UpdateView::Available { .. })
        })
        .await;
    }
}

async fn rig(options: Options) -> Rig {
    rig_with(options, |_| {}).await
}

async fn rig_with(options: Options, before: impl FnOnce(&Path)) -> Rig {
    let dir = tempfile::tempdir().expect("tempdir");
    let update_dir = dir.path().join("updates");
    std::fs::create_dir_all(&update_dir).expect("mkdir");
    before(&update_dir);
    let ui = Arc::new(FakeUi::default());
    let system = Arc::new(FakeSystem::new(options.kind));
    let control = Arc::new(FakeControl::default());
    let fetch = Arc::new(options.fetch);
    let (commands, rx) = mpsc::unbounded_channel();
    let (live, live_rx) = watch::channel(Live::default());
    let (status, status_rx) = watch::channel(Status::Running {
        port: 9473,
        studio_connected: false,
    });
    let handle = Controller::spawn(
        ControllerConfig {
            version: options.version.to_owned(),
            studio_url: options.studio_url.map(str::to_owned),
            log_dir: dir.path().join("logs"),
            update_dir,
            auto_check: options.auto_check,
            first_check_after: Duration::from_secs(120),
            pid: 4242,
            arch: "x64".to_owned(),
            allow: AllowList::github(),
        },
        ui.clone(),
        system.clone(),
        fetch.clone(),
        control.clone(),
        rx,
        live_rx,
        status_rx,
    );
    let rig = Rig {
        ui,
        system,
        control,
        fetch,
        commands,
        live: Arc::new(live),
        _status: status,
        handle,
        dir,
    };
    until("first view", || !rig.ui.views().is_empty()).await;
    rig
}

/// Lets the controller and its blocking threads run without moving the paused clock.
async fn until(what: &str, cond: impl Fn() -> bool) {
    let start = std::time::Instant::now();
    while !cond() {
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "timed out waiting for {what}"
        );
        tokio::task::yield_now().await;
        std::thread::sleep(Duration::from_millis(1));
    }
}

/// Gives everything a moment to (not) happen.
async fn settle() {
    for _ in 0..30 {
        tokio::task::yield_now().await;
        std::thread::sleep(Duration::from_millis(1));
    }
}

async fn advance(by: Duration) {
    tokio::time::advance(by).await;
    settle().await;
}

fn mins(n: u64) -> Duration {
    Duration::from_secs(n * 60)
}

fn available(install: bool) -> UpdateView {
    UpdateView::Available {
        version: "0.2.0".to_owned(),
        install,
    }
}

fn found_notice() -> Notice {
    Notice::UpdateFound {
        version: "0.2.0".to_owned(),
    }
}

#[tokio::test(start_paused = true)]
async fn auto_check_after_two_minutes_balloon_once_then_next_day_silent() {
    let rig = rig(Options {
        auto_check: true,
        ..Options::default()
    })
    .await;
    let latest = release::latest_url();
    advance(Duration::from_secs(119)).await;
    assert_eq!(rig.fetch.count(&latest), 0, "too early");
    advance(Duration::from_secs(2)).await;
    until("the first check", || rig.fetch.count(&latest) == 1).await;
    until("the balloon", || !rig.ui.notices().is_empty()).await;
    assert_eq!(rig.ui.notices(), [found_notice()]);
    assert_eq!(rig.ui.update(), available(true));
    advance(Duration::from_hours(25)).await;
    until("the daily check", || rig.fetch.count(&latest) == 2).await;
    settle().await;
    assert_eq!(rig.ui.notices(), [found_notice()], "the same version is announced once");
    // Nothing downloaded without a click.
    assert_eq!(rig.fetch.count(&asset_url(NAME)), 0);
}

#[tokio::test(start_paused = true)]
async fn automatic_checks_off_never_ask() {
    let rig = rig(Options::default()).await;
    advance(Duration::from_hours(72)).await;
    assert_eq!(rig.fetch.total(), 0);
}

#[tokio::test(start_paused = true)]
async fn manual_check_up_to_date_answers() {
    let rig = rig(Options {
        version: "0.2.0",
        ..Options::default()
    })
    .await;
    rig.send(Command::CheckForUpdates);
    until("the answer", || rig.ui.update() == UpdateView::UpToDate).await;
    assert_eq!(
        rig.ui.notices(),
        [Notice::UpToDate {
            version: "0.2.0".to_owned()
        }]
    );
}

#[tokio::test(start_paused = true)]
async fn manual_check_failure_answers_and_keeps_the_menu_usable() {
    let rig = rig(Options {
        fetch: HookFetch::default(),
        ..Options::default()
    })
    .await;
    rig.send(Command::CheckForUpdates);
    until("the answer", || rig.ui.update() == UpdateView::CheckFailed).await;
    assert_eq!(rig.ui.notices(), [Notice::CheckFailed]);
    rig.send(Command::CheckForUpdates);
    until("a second try", || rig.fetch.total() == 2).await;
}

#[tokio::test(start_paused = true)]
async fn clicks_during_a_check_are_ignored() {
    let rig = rig(Options::default()).await;
    let gate = Arc::new(Gate::default());
    let hook_gate = gate.clone();
    rig.fetch.set_hook(move |_| hook_gate.wait());
    rig.send(Command::CheckForUpdates);
    until("the check to be under way", || rig.ui.update() == UpdateView::Checking).await;
    rig.send(Command::CheckForUpdates);
    rig.send(Command::CheckForUpdates);
    settle().await;
    gate.open();
    until("the answer", || matches!(rig.ui.update(), UpdateView::Available { .. })).await;
    assert_eq!(rig.fetch.count(&release::latest_url()), 1);
}

#[tokio::test(start_paused = true)]
async fn offline_backoff_doubles_from_an_hour_and_stays_silent() {
    let rig = rig(Options {
        auto_check: true,
        fetch: HookFetch::default(),
        ..Options::default()
    })
    .await;
    let latest = release::latest_url();
    advance(mins(3)).await;
    until("the first try", || rig.fetch.count(&latest) == 1).await;
    advance(mins(58)).await;
    assert_eq!(rig.fetch.count(&latest), 1, "an hour after the failure, not before");
    advance(mins(3)).await;
    until("the second try", || rig.fetch.count(&latest) == 2).await;
    advance(mins(118)).await;
    assert_eq!(rig.fetch.count(&latest), 2, "two hours after the second failure");
    advance(mins(3)).await;
    until("the third try", || rig.fetch.count(&latest) == 3).await;
    assert_eq!(rig.ui.notices(), [], "automatic failures are silent");
    assert_eq!(rig.ui.update(), UpdateView::CheckFailed);
}

#[tokio::test(start_paused = true)]
async fn rate_limit_waits_for_the_reset() {
    let reset = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("after the epoch")
        .as_secs()
        + 5 * 3600;
    let fetch = HookFetch {
        inner: FakeFetch::default().route(
            &release::latest_url(),
            Reply::Ok {
                head: Head {
                    status: 403,
                    rate_limit_remaining: Some(0),
                    rate_limit_reset: Some(reset),
                    ..Head::default()
                },
                body: Vec::new(),
            },
        ),
        hook: Mutex::default(),
    };
    let rig = rig(Options {
        auto_check: true,
        fetch,
        ..Options::default()
    })
    .await;
    let latest = release::latest_url();
    advance(mins(3)).await;
    until("the limited try", || rig.fetch.count(&latest) == 1).await;
    advance(mins(4 * 60)).await;
    assert_eq!(rig.fetch.count(&latest), 1, "not before x-ratelimit-reset");
    advance(mins(65)).await;
    until("the try after the reset", || rig.fetch.count(&latest) == 2).await;
}

#[tokio::test(start_paused = true)]
async fn install_while_live_is_refused_and_downloads_nothing() {
    let rig = rig(Options::default()).await;
    rig.found().await;
    rig.set_live(true, false);
    rig.send(Command::InstallUpdate);
    settle().await;
    assert_eq!(rig.fetch.count(&asset_url(NAME)), 0);
    assert_eq!(rig.system.installers(), []);
    assert_eq!(rig.ui.update(), available(true));
    assert_eq!(rig.exit(), None);
}

#[tokio::test(start_paused = true)]
async fn install_when_idle_downloads_verifies_starts_the_installer_and_exits_for_update() {
    let rig = rig(Options::default()).await;
    rig.found().await;
    rig.send(Command::InstallUpdate);
    until("the exit", || rig.exit().is_some()).await;
    assert_eq!(rig.exit(), Some(Exit::Update));
    assert_eq!(
        rig.system.installers(),
        [(
            rig.update_dir().join(NAME),
            format!("/S /LAUNCH=1 /WAITPID=4242 /D={INSTALL_DIR}")
        )]
    );
    assert_eq!(std::fs::read(rig.update_dir().join(NAME)).expect("file"), SETUP);
    assert!(!rig.update_dir().join(format!("{NAME}.part")).exists());
    let updates: Vec<UpdateView> = rig.ui.views().into_iter().map(|view| view.update).collect();
    for expected in [
        UpdateView::Downloading {
            version: "0.2.0".to_owned(),
            percent: 0,
        },
        UpdateView::Installing {
            version: "0.2.0".to_owned(),
        },
    ] {
        assert!(updates.contains(&expected), "{expected:?} was shown");
    }
    assert_eq!(rig.ui.notices(), [found_notice()]);
}

#[tokio::test(start_paused = true)]
async fn clicks_during_the_download_are_ignored() {
    let rig = rig(Options::default()).await;
    rig.found().await;
    let gate = Arc::new(Gate::default());
    let hook_gate = gate.clone();
    let asset = asset_url(NAME);
    rig.fetch.set_hook(move |url| {
        if url == asset {
            hook_gate.wait();
        }
    });
    rig.send(Command::InstallUpdate);
    until("the download", || {
        matches!(rig.ui.update(), UpdateView::Downloading { .. })
    })
    .await;
    rig.send(Command::InstallUpdate);
    rig.send(Command::CheckForUpdates);
    settle().await;
    gate.open();
    until("the exit", || rig.exit().is_some()).await;
    assert_eq!(
        rig.fetch.count(&release::latest_url()),
        1,
        "no check during the download"
    );
    assert_eq!(rig.fetch.count(&asset_url(NAME)), 1, "one download");
    assert_eq!(rig.system.installers().len(), 1);
}

#[tokio::test(start_paused = true)]
async fn a_stream_during_the_download_keeps_it_downloaded_and_installs_after() {
    let rig = rig(Options::default()).await;
    rig.found().await;
    let live = rig.live.clone();
    let asset = asset_url(NAME);
    rig.fetch.set_hook(move |url| {
        if url == asset {
            live.send_replace(Live {
                streaming: true,
                recording: false,
            });
        }
    });
    rig.send(Command::InstallUpdate);
    until("the deferred balloon", || {
        rig.ui.notices().contains(&Notice::Deferred {
            version: "0.2.0".to_owned(),
        })
    })
    .await;
    settle().await;
    assert_eq!(
        rig.ui.update(),
        UpdateView::Downloaded {
            version: "0.2.0".to_owned()
        }
    );
    assert_eq!(rig.system.installers(), []);
    assert_eq!(rig.exit(), None);
    // Still live: the click is refused.
    rig.send(Command::InstallUpdate);
    settle().await;
    assert_eq!(rig.system.installers(), []);
    // After the stream: one click installs the file that is already there.
    rig.set_live(false, false);
    rig.send(Command::InstallUpdate);
    until("the exit", || rig.exit().is_some()).await;
    assert_eq!(rig.exit(), Some(Exit::Update));
    assert_eq!(rig.system.installers().len(), 1);
    assert_eq!(rig.fetch.count(&asset_url(NAME)), 1, "not downloaded twice");
}

#[tokio::test(start_paused = true)]
async fn a_recording_alone_also_defers() {
    let rig = rig(Options::default()).await;
    rig.found().await;
    let live = rig.live.clone();
    let asset = asset_url(NAME);
    rig.fetch.set_hook(move |url| {
        if url == asset {
            live.send_replace(Live {
                streaming: false,
                recording: true,
            });
        }
    });
    rig.send(Command::InstallUpdate);
    until("downloaded", || {
        matches!(rig.ui.update(), UpdateView::Downloaded { .. })
    })
    .await;
    settle().await;
    assert_eq!(rig.system.installers(), []);
}

#[tokio::test(start_paused = true)]
async fn a_portable_copy_opens_the_release_page_instead_of_installing() {
    let rig = rig(Options {
        kind: portable(),
        ..Options::default()
    })
    .await;
    assert!(rig.ui.last().portable);
    assert_eq!(rig.ui.last().autostart, None);
    rig.found().await;
    assert_eq!(rig.ui.update(), available(false));
    rig.send(Command::InstallUpdate);
    rig.send(Command::OpenReleasePage);
    until("both pages", || rig.system.opened().len() == 2).await;
    assert_eq!(rig.system.opened(), [release_page(), release_page()]);
    assert_eq!(rig.fetch.count(&asset_url(NAME)), 0);
    assert_eq!(rig.system.installers(), []);
}

#[tokio::test(start_paused = true)]
async fn a_dev_install_gets_the_release_page_too() {
    let InstallKind::Installed {
        app_id: _, dir, run, ..
    } = installed()
    else {
        unreachable!("installed() is installed");
    };
    let rig = rig(Options {
        kind: InstallKind::Installed {
            app_id: "MoonbaseBridgeDev".to_owned(),
            dir,
            run,
            updatable: false,
        },
        ..Options::default()
    })
    .await;
    rig.found().await;
    assert_eq!(rig.ui.update(), available(false));
    rig.send(Command::InstallUpdate);
    until("the page", || rig.system.opened().len() == 1).await;
    assert_eq!(rig.fetch.count(&asset_url(NAME)), 0);
}

#[tokio::test(start_paused = true)]
async fn a_download_redirected_off_the_allow_list_fails() {
    let fetch = FakeFetch::default()
        .route(&release::latest_url(), Reply::status(200, &release_json()))
        .route(
            &asset_url(NAME),
            Reply::redirect(302, "http://evil.example/moonbase.exe"),
        )
        .route(
            &asset_url(&format!("{NAME}.sha256")),
            Reply::status(200, format!("{}  {NAME}\n", hex(SETUP)).as_bytes()),
        );
    let rig = rig(Options {
        fetch: HookFetch {
            inner: fetch,
            hook: Mutex::default(),
        },
        ..Options::default()
    })
    .await;
    rig.found().await;
    rig.send(Command::InstallUpdate);
    until("the failure", || {
        rig.ui.notices().contains(&Notice::DownloadFailed {
            version: "0.2.0".to_owned(),
        })
    })
    .await;
    assert_eq!(rig.ui.update(), available(true));
    assert_eq!(rig.system.installers(), []);
    assert_eq!(rig.exit(), None);
    assert!(!rig.fetch.inner.urls().iter().any(|url| url.contains("evil")));
    assert_eq!(std::fs::read_dir(rig.update_dir()).expect("dir").count(), 0);
}

#[tokio::test(start_paused = true)]
async fn a_wrong_checksum_is_a_damaged_file() {
    let fetch = FakeFetch::default()
        .route(&release::latest_url(), Reply::status(200, &release_json()))
        .route(&asset_url(NAME), Reply::status(200, SETUP))
        .route(
            &asset_url(&format!("{NAME}.sha256")),
            Reply::status(200, format!("{}  {NAME}\n", hex(b"something else")).as_bytes()),
        );
    let rig = rig(Options {
        fetch: HookFetch {
            inner: fetch,
            hook: Mutex::default(),
        },
        ..Options::default()
    })
    .await;
    rig.found().await;
    rig.send(Command::InstallUpdate);
    until("the failure", || {
        rig.ui.notices().contains(&Notice::VerifyFailed {
            version: "0.2.0".to_owned(),
        })
    })
    .await;
    assert_eq!(rig.system.installers(), []);
    assert_eq!(rig.ui.update(), available(true));
    assert_eq!(std::fs::read_dir(rig.update_dir()).expect("dir").count(), 0);
}

#[tokio::test(start_paused = true)]
async fn an_installer_that_exits_at_once_keeps_bridge_running() {
    let rig = rig(Options::default()).await;
    rig.system.installer_fails.store(true, Ordering::SeqCst);
    rig.found().await;
    rig.send(Command::InstallUpdate);
    until("the notice", || rig.ui.notices().contains(&Notice::InstallFailed)).await;
    assert_eq!(rig.ui.update(), available(true));
    assert_eq!(rig.exit(), None);
    assert_eq!(rig.system.installers().len(), 1);
    // A second click tries again, from a fresh download.
    rig.system.installer_fails.store(false, Ordering::SeqCst);
    rig.send(Command::InstallUpdate);
    until("the exit", || rig.exit().is_some()).await;
    assert_eq!(rig.exit(), Some(Exit::Update));
}

#[tokio::test(start_paused = true)]
async fn open_studio_only_for_a_safe_address() {
    for (url, opened) in [
        ("https://app.moonbasestudio.pl", true),
        ("http://localhost:5173", true),
        ("javascript:alert(1)", false),
        ("file:///C:/Windows/System32/calc.exe", false),
        ("http://example.com", false),
    ] {
        let rig = rig(Options {
            studio_url: Some(url),
            ..Options::default()
        })
        .await;
        rig.send(Command::OpenStudio);
        settle().await;
        assert_eq!(
            rig.system.opened(),
            if opened { vec![url.to_owned()] } else { vec![] },
            "{url}"
        );
    }
    let rig = rig(Options {
        studio_url: None,
        ..Options::default()
    })
    .await;
    rig.send(Command::OpenStudio);
    settle().await;
    assert_eq!(rig.system.opened(), Vec::<String>::new());
}

#[tokio::test(start_paused = true)]
async fn open_logs_opens_the_log_folder() {
    let rig = rig(Options::default()).await;
    rig.send(Command::OpenLogs);
    until("the folder", || !rig.system.folders.lock().expect("lock").is_empty()).await;
    assert_eq!(*rig.system.folders.lock().expect("lock"), [rig.dir.path().join("logs")]);
}

#[tokio::test(start_paused = true)]
async fn autostart_toggle_sets_the_view_afterwards() {
    let rig = rig(Options::default()).await;
    assert_eq!(rig.ui.last().autostart, Some(false));
    rig.send(Command::ToggleAutostart);
    until("on", || rig.ui.last().autostart == Some(true)).await;
    assert!(rig.system.autostart.load(Ordering::SeqCst));
    rig.send(Command::ToggleAutostart);
    until("off", || rig.ui.last().autostart == Some(false)).await;
    assert!(!rig.system.autostart.load(Ordering::SeqCst));
    assert_eq!(rig.system.autostart_writes.load(Ordering::SeqCst), 2);
}

#[tokio::test(start_paused = true)]
async fn autostart_is_not_touched_for_a_portable_copy() {
    let rig = rig(Options {
        kind: portable(),
        ..Options::default()
    })
    .await;
    rig.send(Command::ToggleAutostart);
    settle().await;
    assert_eq!(rig.system.autostart_writes.load(Ordering::SeqCst), 0);
    assert_eq!(rig.ui.last().autostart, None);
}

#[tokio::test(start_paused = true)]
async fn quit_restart_and_session_ending_become_exit_values() {
    for (command, exit) in [
        (Command::Quit, Exit::Quit),
        (Command::Restart, Exit::Restart),
        (Command::SessionEnding, Exit::Quit),
    ] {
        let rig = rig(Options::default()).await;
        rig.send(command);
        until("the exit", || rig.exit().is_some()).await;
        assert_eq!(rig.exit(), Some(exit), "{command:?}");
    }
}

#[tokio::test(start_paused = true)]
async fn a_closed_command_channel_ends_the_controller_quietly() {
    let rig = rig(Options::default()).await;
    let mut exit = rig.handle.exit();
    drop(rig.commands);
    assert!(exit.changed().await.is_err(), "the task ended and dropped its sender");
    assert_eq!(*exit.borrow(), None);
    assert_eq!(rig.ui.notices(), []);
}

#[tokio::test(start_paused = true)]
async fn stop_commands_reach_control_once_per_click() {
    let rig = rig(Options::default()).await;
    rig.set_live(true, true);
    rig.send(Command::StopStream);
    until("the stream stop", || rig.control.streams.load(Ordering::SeqCst) == 1).await;
    assert_eq!(rig.control.recordings.load(Ordering::SeqCst), 0);
    rig.send(Command::StopRecording);
    until("the recording stop", || {
        rig.control.recordings.load(Ordering::SeqCst) == 1
    })
    .await;
    settle().await;
    assert_eq!(rig.control.streams.load(Ordering::SeqCst), 1);
    assert_eq!(rig.control.recordings.load(Ordering::SeqCst), 1);
    assert_eq!(rig.exit(), None);
    // The controller does not guess the result: the view follows the live watch only.
    assert_eq!(
        rig.ui.last().live,
        Live {
            streaming: true,
            recording: true
        }
    );
    rig.set_live(false, false);
    until("idle", || !rig.ui.last().live.any()).await;
}

#[tokio::test(start_paused = true)]
async fn the_view_is_pushed_only_when_it_changes() {
    let rig = rig(Options::default()).await;
    let before = rig.ui.views().len();
    rig.send(Command::OpenLogs);
    rig.set_live(false, false);
    rig.send(Command::OpenStudio);
    advance(mins(25)).await;
    assert_eq!(rig.ui.views().len(), before);
    rig.set_live(true, false);
    until("a new view", || rig.ui.views().len() == before + 1).await;
    assert!(rig.ui.last().live.streaming);
}

#[tokio::test(start_paused = true)]
async fn status_changes_reach_the_view() {
    let dir = tempfile::tempdir().expect("tempdir");
    let ui = Arc::new(FakeUi::default());
    let (commands, rx) = mpsc::unbounded_channel();
    let (_live_tx, live_rx) = watch::channel(Live::default());
    let (status_tx, status_rx) = watch::channel(Status::Starting);
    let _handle = Controller::spawn(
        ControllerConfig {
            version: "0.1.0".to_owned(),
            studio_url: None,
            log_dir: dir.path().join("logs"),
            update_dir: dir.path().join("updates"),
            auto_check: false,
            first_check_after: Duration::from_secs(120),
            pid: 1,
            arch: "x64".to_owned(),
            allow: AllowList::github(),
        },
        ui.clone(),
        Arc::new(FakeSystem::new(portable())),
        Arc::new(FakeFetch::default()),
        Arc::new(FakeControl::default()),
        rx,
        live_rx,
        status_rx,
    );
    until("the first view", || !ui.views().is_empty()).await;
    assert_eq!(ui.last().status, Status::Starting);
    status_tx.send_replace(Status::Running {
        port: 9473,
        studio_connected: true,
    });
    until("running", || {
        ui.last().status
            == Status::Running {
                port: 9473,
                studio_connected: true,
            }
    })
    .await;
    drop(commands);
}

#[tokio::test(start_paused = true)]
async fn fail_shows_the_error_and_quit_still_works() {
    let rig = rig(Options::default()).await;
    rig.handle.fail(FailReason::PortBusy { port: 9473 });
    until("the error", || {
        rig.ui.last().status == Status::Failed(FailReason::PortBusy { port: 9473 })
    })
    .await;
    assert_eq!(
        rig.ui.notices(),
        [Notice::StartFailed(FailReason::PortBusy { port: 9473 })]
    );
    rig.send(Command::Restart);
    until("the exit", || rig.exit().is_some()).await;
    assert_eq!(rig.exit(), Some(Exit::Restart));
}

#[tokio::test(start_paused = true)]
async fn old_installers_and_part_files_are_deleted_at_start() {
    let rig = rig_with(Options::default(), |dir| {
        for name in [
            "moonbase-bridge-0.0.9-windows-x64-setup.exe",
            "moonbase-bridge-0.0.9-windows-x64-setup.exe.part",
            "notes.txt",
        ] {
            std::fs::write(dir.join(name), b"x").expect("write");
        }
    })
    .await;
    let dir = rig.update_dir();
    until("the cleanup", || {
        !dir.join("moonbase-bridge-0.0.9-windows-x64-setup.exe").exists()
    })
    .await;
    assert!(!dir.join("moonbase-bridge-0.0.9-windows-x64-setup.exe.part").exists());
    assert!(dir.join("notes.txt").exists());
}
