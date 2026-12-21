//! Types shared by the tray, the controller and the Bridge wiring.

use std::io::{self, Write};
use std::path::{Path, PathBuf};

/// Language of the menu and the balloons.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Language {
    /// Polish.
    Polish,
    /// English.
    English,
}

/// What Bridge is doing right now, as far as quitting or installing is concerned.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Live {
    /// A session is running or stopping.
    pub streaming: bool,
    /// A recording is starting, running or stopping.
    pub recording: bool,
}

impl Live {
    /// True while a stream or a recording would be cut off by quitting.
    pub const fn any(self) -> bool {
        self.streaming || self.recording
    }
}

/// Why Bridge is not running.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailReason {
    /// The port is taken by another program.
    PortBusy {
        /// The port Bridge tried to bind.
        port: u16,
    },
    /// Any other start error.
    Other,
}

/// State of the server, shown on the second line of the menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    /// Starting up.
    Starting,
    /// Serving.
    Running {
        /// Port of the local server.
        port: u16,
        /// At least one Studio connection is open.
        studio_connected: bool,
    },
    /// Shutting down.
    Stopping,
    /// Not running.
    Failed(FailReason),
}

/// State of the update flow, as the menu shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateView {
    /// Nothing checked yet.
    Idle,
    /// A check is running.
    Checking,
    /// The last manual check found nothing newer.
    UpToDate,
    /// The last check failed.
    CheckFailed,
    /// A newer version exists.
    Available {
        /// The newer version.
        version: String,
        /// True when this copy can install it in place; false opens the release page.
        install: bool,
    },
    /// The installer is downloading.
    Downloading {
        /// Version being downloaded.
        version: String,
        /// Progress, 0 to 100.
        percent: u8,
    },
    /// The installer is downloaded and verified, waiting for the end of a stream.
    Downloaded {
        /// Downloaded version.
        version: String,
    },
    /// The installer is starting.
    Installing {
        /// Version being installed.
        version: String,
    },
}

/// Everything the menu, the tooltip and the icon are made from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrayView {
    /// Running version of Bridge.
    pub version: String,
    /// A copy that cannot update in place (zip or dev).
    pub portable: bool,
    /// State of the server.
    pub status: Status,
    /// Stream and recording.
    pub live: Live,
    /// State of the update flow.
    pub update: UpdateView,
    /// Start with Windows: `None` when not available for this copy, else the current value.
    pub autostart: Option<bool>,
}

/// What a menu click asks the controller to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Command {
    /// Open MoonBase Studio in the browser.
    OpenStudio,
    /// Check for updates now.
    CheckForUpdates,
    /// Download and install the update.
    InstallUpdate,
    /// Open the release page.
    OpenReleasePage,
    /// Open the logs folder.
    OpenLogs,
    /// Switch "Start with Windows".
    ToggleAutostart,
    /// Quit and start again (already confirmed).
    Restart,
    /// Quit (already confirmed).
    Quit,
    /// Windows is logging off or shutting down.
    SessionEnding,
    /// Stop the running stream (no confirmation).
    StopStream,
    /// Stop the running recording (no confirmation).
    StopRecording,
}

/// A balloon notification, without text: the tray writes it in the user's language.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Notice {
    /// A newer version exists.
    UpdateFound {
        /// The newer version.
        version: String,
    },
    /// Manual check: nothing newer.
    UpToDate {
        /// The running version.
        version: String,
    },
    /// Manual check failed.
    CheckFailed,
    /// The download failed.
    DownloadFailed {
        /// Version being downloaded.
        version: String,
    },
    /// The downloaded file did not match its checksum.
    VerifyFailed {
        /// Version being downloaded.
        version: String,
    },
    /// Downloaded, install after the stream.
    Deferred {
        /// Downloaded version.
        version: String,
    },
    /// The installer could not start or exited at once.
    InstallFailed,
    /// A second start found this Bridge.
    AlreadyRunning,
    /// Bridge did not start.
    StartFailed(FailReason),
}

/// Which icon the tray shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IconState {
    /// Plain.
    Normal,
    /// An update is available.
    Update,
    /// Streaming or recording.
    Live,
    /// Bridge is not running.
    Error,
}

/// Why the process leaves.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Exit {
    /// The user quit.
    Quit,
    /// The user restarted.
    Restart,
    /// The installer is taking over.
    Update,
}

/// One entry of the uninstall list in the registry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UninstallEntry {
    /// Name of the subkey.
    pub key: String,
    /// `InstallLocation` value.
    pub install_location: PathBuf,
    /// `DisplayName` value.
    pub display_name: String,
    /// `BridgeRunCommand` value, written by the installer.
    pub run_command: Option<String>,
}

/// A value of the `Run` key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunEntry {
    /// Value name.
    pub name: String,
    /// Command line.
    pub command: String,
}

/// What kind of copy is running.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InstallKind {
    /// Installed by the installer.
    Installed {
        /// Name of the uninstall subkey.
        app_id: String,
        /// Install folder.
        dir: PathBuf,
        /// What autostart writes.
        run: RunEntry,
        /// This copy may be replaced by the installer.
        updatable: bool,
    },
    /// Zip or dev copy.
    Portable {
        /// Folder of the executable.
        dir: PathBuf,
    },
}

/// One HTTP GET.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Request<'a> {
    /// Absolute URL.
    pub url: &'a str,
    /// Extra headers, name and value.
    pub headers: &'a [(&'a str, String)],
}

/// Status line and the headers Bridge reads.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Head {
    /// HTTP status.
    pub status: u16,
    /// `Location` of a redirect.
    pub location: Option<String>,
    /// `ETag`.
    pub etag: Option<String>,
    /// `Content-Length`.
    pub content_length: Option<u64>,
    /// `x-ratelimit-remaining`.
    pub rate_limit_remaining: Option<u64>,
    /// `x-ratelimit-reset`, seconds since the epoch.
    pub rate_limit_reset: Option<u64>,
}

/// Why a request failed.
#[derive(Debug, thiserror::Error)]
pub enum FetchError {
    /// No answer: offline, DNS, TLS, reset.
    #[error("network error: {0}")]
    Network(String),
    /// The server stalled or took too long.
    #[error("timed out")]
    Timeout,
    /// The body is larger than the limit.
    #[error("response too large")]
    TooLarge,
    /// The sink failed.
    #[error("io error: {0}")]
    Io(#[from] io::Error),
}

/// One HTTP GET without redirects.
pub trait Fetch: Send + Sync {
    /// Sends `req`, does not follow redirects, writes the body of a 2xx answer to `body`
    /// (at most `limit` bytes) and reports the bytes written so far to `progress`.
    fn get(
        &self,
        req: &Request<'_>,
        body: &mut dyn Write,
        limit: u64,
        progress: &mut dyn FnMut(u64),
    ) -> Result<Head, FetchError>;
}

/// The tray as the controller sees it.
pub trait Ui: Send + Sync {
    /// Shows a new state.
    fn set_view(&self, view: TrayView);
    /// Shows a balloon.
    fn notify(&self, notice: Notice);
}

/// Stops what Studio started, without going through a Studio page.
pub trait Control: Send + Sync {
    /// Stops the stream; fire and forget, errors are logged by the implementation.
    fn stop_stream(&self);
    /// Stops the recording; fire and forget, errors are logged by the implementation.
    fn stop_recording(&self);
}

/// The operating system as the controller sees it.
pub trait System: Send + Sync {
    /// Opens a checked URL in the default browser.
    fn open_url(&self, url: &str) -> io::Result<()>;
    /// Opens a folder in the file manager.
    fn open_folder(&self, dir: &Path) -> io::Result<()>;
    /// Which copy is running.
    fn install_kind(&self) -> InstallKind;
    /// Whether `run` is in the autostart list and enabled.
    fn autostart(&self, run: &RunEntry) -> io::Result<bool>;
    /// Adds or removes `run` from the autostart list.
    fn set_autostart(&self, run: &RunEntry, on: bool) -> io::Result<()>;
    /// Starts the installer detached; `Err` when it exited within 2 s.
    fn start_installer(&self, setup: &Path, args: &str) -> io::Result<()>;
    /// Starts this executable again with the same arguments, detached.
    fn relaunch(&self) -> io::Result<()>;
}
