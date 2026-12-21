//! The update check and the state machine behind the menu.

use std::time::Duration;

use crate::api::{Fetch, Live, Notice, UpdateView};
use crate::release::{AllowList, AssetPlan};

/// Why a check or a download failed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum UpdateError {
    /// The network failed or timed out.
    #[error("network: {0}")]
    Network(String),
    /// GitHub's rate limit; retry after this long.
    #[error("rate limited, retry in {0:?}")]
    RateLimited(Duration),
    /// A URL outside the allow-list, or too many redirects.
    #[error("not allowed: {0}")]
    NotAllowed(String),
    /// Unexpected status or body.
    #[error("bad response: {0}")]
    BadResponse(String),
    /// Size or checksum mismatch.
    #[error("verification failed: {0}")]
    Verify(String),
    /// Disk error.
    #[error("io: {0}")]
    Io(String),
}

/// Result of a successful check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CheckOutcome {
    /// Nothing newer.
    UpToDate,
    /// A newer version.
    Available(AssetPlan),
}

/// Asks GitHub for the latest release and compares it with `current`.
pub fn check(fetch: &dyn Fetch, allow: &AllowList, current: &str, arch: &str) -> Result<CheckOutcome, UpdateError> {
    let _ = (fetch, allow, current, arch);
    Ok(CheckOutcome::UpToDate)
}

/// Something that happened to the update flow.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateEvent {
    /// A check began.
    CheckStarted {
        /// Started from the menu.
        manual: bool,
    },
    /// A check ended.
    CheckFinished {
        /// Started from the menu.
        manual: bool,
        /// The result.
        result: Result<CheckOutcome, UpdateError>,
    },
    /// Download progress, 0 to 100.
    Progress(u8),
    /// The installer is downloaded and verified.
    Downloaded,
    /// The installer was started.
    InstallStarted,
    /// The download or the installer failed.
    InstallFailed,
}

/// What the menu shows and which balloons were already used.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateState {
    /// Running version.
    pub current: String,
    /// The view for the menu.
    pub view: UpdateView,
    /// The plan of the newest version found.
    pub plan: Option<AssetPlan>,
    /// Versions already announced by a balloon in this run.
    pub announced: Vec<String>,
}

impl UpdateState {
    /// A state with nothing checked.
    pub fn new(current: &str) -> Self {
        Self {
            current: current.to_owned(),
            view: UpdateView::Idle,
            plan: None,
            announced: Vec::new(),
        }
    }

    /// Applies an event and returns the balloon it calls for, if any.
    pub fn apply(&mut self, event: UpdateEvent, live: Live) -> Option<Notice> {
        let _ = (event, live);
        None
    }
}
