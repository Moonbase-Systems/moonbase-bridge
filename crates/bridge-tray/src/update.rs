//! The update check and the state machine behind the menu.

use std::time::Duration;

use crate::api::{Fetch, Live, Notice, UpdateView};
use crate::fetch::get_following;
use crate::release::{self, AllowList, AssetPlan, MAX_JSON_BYTES, Release};
use crate::version;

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
///
/// Drafts, pre-releases and tags that are not versions are ignored (nothing newer).
pub fn check(fetch: &dyn Fetch, allow: &AllowList, current: &str, arch: &str) -> Result<CheckOutcome, UpdateError> {
    let running = version::parse(current, false)
        .ok_or_else(|| UpdateError::BadResponse(format!("running version {current:?} is not valid")))?;
    let headers = [
        ("User-Agent", format!("Moonbase-Bridge/{current}")),
        ("Accept", "application/vnd.github+json".to_owned()),
        ("X-GitHub-Api-Version", "2022-11-28".to_owned()),
    ];
    let mut body = Vec::new();
    get_following(
        fetch,
        allow,
        &release::latest_url(),
        &headers,
        &mut body,
        MAX_JSON_BYTES,
        &mut |_| {},
    )?;
    let release: Release =
        serde_json::from_slice(&body).map_err(|err| UpdateError::BadResponse(format!("release JSON: {err}")))?;
    if release.draft || release.prerelease {
        return Ok(CheckOutcome::UpToDate);
    }
    let Some(candidate) = version::parse(&release.tag_name, true) else {
        return Ok(CheckOutcome::UpToDate);
    };
    if !candidate.pre.is_empty() || !version::is_newer(&candidate, &running) {
        return Ok(CheckOutcome::UpToDate);
    }
    Ok(CheckOutcome::Available(release::plan(&release, arch)))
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
    InstallFailed(InstallFailure),
}

/// Which step of an installation failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InstallFailure {
    /// The download failed.
    Download,
    /// The file did not match its size or checksum.
    Verify,
    /// The installer could not start or exited at once.
    Installer,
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
    /// A check is running; a new one must not start.
    pub checking: bool,
}

impl UpdateState {
    /// A state with nothing checked.
    pub fn new(current: &str) -> Self {
        Self {
            current: current.to_owned(),
            view: UpdateView::Idle,
            plan: None,
            announced: Vec::new(),
            checking: false,
        }
    }

    /// True while a download, a finished download or an installer is in the way of a check.
    pub fn busy(&self) -> bool {
        matches!(
            self.view,
            UpdateView::Downloading { .. } | UpdateView::Downloaded { .. } | UpdateView::Installing { .. }
        )
    }

    /// True when a check may start now: none is running and no install is under way.
    pub fn can_check(&self) -> bool {
        !self.checking && !self.busy()
    }

    /// Version of the newest release found.
    pub fn version(&self) -> Option<&str> {
        self.plan.as_ref().map(|plan| plan.version.as_str())
    }

    /// Applies an event and returns the balloon it calls for, if any.
    ///
    /// Balloons: a found update once per version and run, and never while `live` (automatic
    /// checks); a manual check always answers; a deferred install while live; failures of the
    /// download and the installer.
    pub fn apply(&mut self, event: UpdateEvent, live: Live) -> Option<Notice> {
        match event {
            UpdateEvent::CheckStarted { manual } => {
                if self.busy() {
                    return None;
                }
                self.checking = true;
                if manual {
                    self.view = UpdateView::Checking;
                }
                None
            }
            UpdateEvent::CheckFinished { manual, result } => {
                self.checking = false;
                if self.busy() {
                    return None;
                }
                match result {
                    Ok(outcome) => self.check_ok(outcome, manual, live),
                    Err(_) => self.check_failed(manual),
                }
            }
            UpdateEvent::Progress(percent) => {
                let version = match &self.view {
                    UpdateView::Available { version, .. } | UpdateView::Downloading { version, .. } => version.clone(),
                    _ => return None,
                };
                let percent = percent.min(100) / 2 * 2;
                self.view = UpdateView::Downloading { version, percent };
                None
            }
            UpdateEvent::Downloaded => {
                let version = self.version()?.to_owned();
                self.view = UpdateView::Downloaded {
                    version: version.clone(),
                };
                live.any().then_some(Notice::Deferred { version })
            }
            UpdateEvent::InstallStarted => {
                let version = self.version()?.to_owned();
                self.view = UpdateView::Installing { version };
                None
            }
            UpdateEvent::InstallFailed(failure) => {
                let version = self.version()?.to_owned();
                self.view = UpdateView::Available {
                    version: version.clone(),
                    install: self.plan.as_ref().is_some_and(|plan| plan.setup.is_some()),
                };
                Some(match failure {
                    InstallFailure::Download => Notice::DownloadFailed { version },
                    InstallFailure::Verify => Notice::VerifyFailed { version },
                    InstallFailure::Installer => Notice::InstallFailed,
                })
            }
        }
    }

    fn check_ok(&mut self, outcome: CheckOutcome, manual: bool, live: Live) -> Option<Notice> {
        match outcome {
            CheckOutcome::UpToDate => {
                self.plan = None;
                if manual {
                    self.view = UpdateView::UpToDate;
                    Some(Notice::UpToDate {
                        version: self.current.clone(),
                    })
                } else {
                    if self.view != UpdateView::UpToDate {
                        self.view = UpdateView::Idle;
                    }
                    None
                }
            }
            CheckOutcome::Available(plan) => {
                let version = plan.version.clone();
                self.view = UpdateView::Available {
                    version: version.clone(),
                    install: plan.setup.is_some(),
                };
                self.plan = Some(plan);
                let announce = if manual {
                    true
                } else {
                    !live.any() && !self.announced.contains(&version)
                };
                if announce {
                    if !self.announced.contains(&version) {
                        self.announced.push(version.clone());
                    }
                    Some(Notice::UpdateFound { version })
                } else {
                    None
                }
            }
        }
    }

    fn check_failed(&mut self, manual: bool) -> Option<Notice> {
        let keeps_offer = matches!(self.view, UpdateView::Available { .. });
        if manual || !keeps_offer {
            self.view = UpdateView::CheckFailed;
        }
        manual.then_some(Notice::CheckFailed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fetch::fake::{FakeFetch, Reply};
    use pretty_assertions::assert_eq;

    const REAL: &[u8] = include_bytes!("../tests/fixtures/release-0.1.1.json");

    fn latest() -> String {
        release::latest_url()
    }

    fn json_with_tag(tag: &str) -> Vec<u8> {
        String::from_utf8(REAL.to_vec())
            .expect("utf8")
            .replace("\"v0.1.1\"", &format!("\"{tag}\""))
            .into_bytes()
    }

    fn fetch_json(body: &[u8]) -> FakeFetch {
        FakeFetch::default().route(&latest(), Reply::status(200, body))
    }

    #[test]
    fn check_finds_a_newer_release() {
        let fetch = fetch_json(REAL);
        let outcome = check(&fetch, &AllowList::github(), "0.1.0", "x64").expect("check");
        let CheckOutcome::Available(plan) = outcome else {
            panic!("expected an update");
        };
        assert_eq!(plan.version, "0.1.1");
        assert!(plan.setup.is_some());
    }

    #[test]
    fn check_sends_the_agreed_headers_only() {
        let fetch = fetch_json(REAL);
        check(&fetch, &AllowList::github(), "0.1.0", "x64").expect("check");
        let log = fetch.log.lock().expect("lock");
        assert_eq!(log.len(), 1);
        assert_eq!(log[0].0, latest());
        assert_eq!(
            log[0].1,
            [
                ("User-Agent".to_owned(), "Moonbase-Bridge/0.1.0".to_owned()),
                ("Accept".to_owned(), "application/vnd.github+json".to_owned()),
                ("X-GitHub-Api-Version".to_owned(), "2022-11-28".to_owned()),
            ]
        );
    }

    #[test]
    fn check_same_older_and_bad_tags_are_up_to_date() {
        for (current, tag) in [
            ("0.1.1", "v0.1.1"),
            ("0.2.0", "v0.1.1"),
            ("0.1.0", "latest"),
            ("0.1.0", "v01.1.1"),
            ("0.1.0", "v0.2.0-rc.1"),
        ] {
            let fetch = fetch_json(&json_with_tag(tag));
            assert_eq!(
                check(&fetch, &AllowList::github(), current, "x64"),
                Ok(CheckOutcome::UpToDate),
                "{current} vs {tag}"
            );
        }
    }

    #[test]
    fn check_ignores_drafts_and_prereleases() {
        for field in ["draft", "prerelease"] {
            let json = String::from_utf8(REAL.to_vec())
                .expect("utf8")
                .replace(&format!("\"{field}\": false"), &format!("\"{field}\": true"));
            let fetch = fetch_json(json.as_bytes());
            assert_eq!(
                check(&fetch, &AllowList::github(), "0.1.0", "x64"),
                Ok(CheckOutcome::UpToDate)
            );
        }
    }

    #[test]
    fn a_running_prerelease_is_offered_the_stable() {
        let fetch = fetch_json(REAL);
        assert!(matches!(
            check(&fetch, &AllowList::github(), "0.1.1-rc.1", "x64"),
            Ok(CheckOutcome::Available(_))
        ));
    }

    #[test]
    fn check_without_setup_still_reports_the_release() {
        let fetch = fetch_json(REAL);
        let Ok(CheckOutcome::Available(plan)) = check(&fetch, &AllowList::github(), "0.1.0", "arm64") else {
            panic!("expected an update");
        };
        assert!(plan.setup.is_none());
    }

    #[test]
    fn check_errors() {
        let fetch = FakeFetch::default().route(&latest(), Reply::Network);
        assert!(matches!(
            check(&fetch, &AllowList::github(), "0.1.0", "x64"),
            Err(UpdateError::Network(_))
        ));
        let fetch = fetch_json(b"{not json");
        assert!(matches!(
            check(&fetch, &AllowList::github(), "0.1.0", "x64"),
            Err(UpdateError::BadResponse(_))
        ));
        let fetch = fetch_json(REAL);
        assert!(check(&fetch, &AllowList::github(), "dev", "x64").is_err());
        let fetch = FakeFetch::default().route(&latest(), Reply::status(404, b""));
        assert!(check(&fetch, &AllowList::github(), "0.1.0", "x64").is_err());
    }

    #[test]
    fn check_refuses_a_redirect_out_of_the_list() {
        let fetch = FakeFetch::default()
            .route(&latest(), Reply::redirect(302, "https://evil.example/x"))
            .route("https://evil.example/x", Reply::status(200, REAL));
        assert!(matches!(
            check(&fetch, &AllowList::github(), "0.1.0", "x64"),
            Err(UpdateError::NotAllowed(_))
        ));
    }

    #[test]
    fn check_refuses_a_big_json() {
        let big = vec![b' '; usize::try_from(MAX_JSON_BYTES).expect("fits") + 1];
        let fetch = fetch_json(&big);
        assert!(check(&fetch, &AllowList::github(), "0.1.0", "x64").is_err());
    }

    fn plan_for(version: &str, with_setup: bool) -> AssetPlan {
        let mut plan = release::plan(&serde_json::from_slice(REAL).expect("fixture"), "x64");
        plan.version = version.to_owned();
        if !with_setup {
            plan.setup = None;
        }
        plan
    }

    fn found(version: &str) -> UpdateEvent {
        UpdateEvent::CheckFinished {
            manual: false,
            result: Ok(CheckOutcome::Available(plan_for(version, true))),
        }
    }

    const IDLE: Live = Live {
        streaming: false,
        recording: false,
    };
    const STREAMING: Live = Live {
        streaming: true,
        recording: false,
    };

    #[test]
    fn found_update_is_announced_once_per_version() {
        let mut state = UpdateState::new("0.1.0");
        state.apply(UpdateEvent::CheckStarted { manual: false }, IDLE);
        assert!(state.checking);
        assert_eq!(state.view, UpdateView::Idle, "automatic checks do not flicker the menu");
        let notice = state.apply(found("0.1.1"), IDLE);
        assert_eq!(
            notice,
            Some(Notice::UpdateFound {
                version: "0.1.1".to_owned()
            })
        );
        assert_eq!(
            state.view,
            UpdateView::Available {
                version: "0.1.1".to_owned(),
                install: true
            }
        );
        assert!(!state.checking);
        assert_eq!(state.apply(found("0.1.1"), IDLE), None);
        assert!(matches!(
            state.apply(found("0.1.2"), IDLE),
            Some(Notice::UpdateFound { .. })
        ));
        assert_eq!(state.announced, ["0.1.1", "0.1.2"]);
    }

    #[test]
    fn no_automatic_balloon_while_live_but_later_yes() {
        let mut state = UpdateState::new("0.1.0");
        assert_eq!(state.apply(found("0.1.1"), STREAMING), None);
        assert!(
            matches!(state.view, UpdateView::Available { .. }),
            "the menu still shows it"
        );
        let recording = Live {
            streaming: false,
            recording: true,
        };
        assert_eq!(state.apply(found("0.1.1"), recording), None);
        assert!(matches!(
            state.apply(found("0.1.1"), IDLE),
            Some(Notice::UpdateFound { .. })
        ));
    }

    #[test]
    fn manual_check_always_answers() {
        let mut state = UpdateState::new("0.1.0");
        state.apply(UpdateEvent::CheckStarted { manual: true }, IDLE);
        assert_eq!(state.view, UpdateView::Checking);
        let manual_found = |v: &str| UpdateEvent::CheckFinished {
            manual: true,
            result: Ok(CheckOutcome::Available(plan_for(v, true))),
        };
        assert!(matches!(
            state.apply(manual_found("0.1.1"), STREAMING),
            Some(Notice::UpdateFound { .. })
        ));
        assert!(matches!(
            state.apply(manual_found("0.1.1"), IDLE),
            Some(Notice::UpdateFound { .. })
        ));
        let up_to_date = UpdateEvent::CheckFinished {
            manual: true,
            result: Ok(CheckOutcome::UpToDate),
        };
        assert_eq!(
            state.apply(up_to_date, IDLE),
            Some(Notice::UpToDate {
                version: "0.1.0".to_owned()
            })
        );
        assert_eq!(state.view, UpdateView::UpToDate);
        assert_eq!(state.plan, None);
    }

    #[test]
    fn automatic_up_to_date_is_quiet() {
        let mut state = UpdateState::new("0.1.0");
        let event = UpdateEvent::CheckFinished {
            manual: false,
            result: Ok(CheckOutcome::UpToDate),
        };
        assert_eq!(state.apply(event, IDLE), None);
        assert_eq!(state.view, UpdateView::Idle);
    }

    #[test]
    fn failures_balloon_only_when_manual() {
        let failed = |manual| UpdateEvent::CheckFinished {
            manual,
            result: Err(UpdateError::Network("offline".to_owned())),
        };
        let mut state = UpdateState::new("0.1.0");
        assert_eq!(state.apply(failed(false), IDLE), None);
        assert_eq!(state.view, UpdateView::CheckFailed);
        state.apply(UpdateEvent::CheckStarted { manual: true }, IDLE);
        assert_eq!(state.apply(failed(true), IDLE), Some(Notice::CheckFailed));
        assert_eq!(state.view, UpdateView::CheckFailed);
        assert!(!state.checking);
    }

    #[test]
    fn automatic_failure_keeps_a_known_offer() {
        let mut state = UpdateState::new("0.1.0");
        state.apply(found("0.1.1"), IDLE);
        let failed = UpdateEvent::CheckFinished {
            manual: false,
            result: Err(UpdateError::Network("offline".to_owned())),
        };
        assert_eq!(state.apply(failed, IDLE), None);
        assert!(matches!(state.view, UpdateView::Available { .. }));
    }

    #[test]
    fn release_without_setup_is_not_installable() {
        let mut state = UpdateState::new("0.1.0");
        let event = UpdateEvent::CheckFinished {
            manual: false,
            result: Ok(CheckOutcome::Available(plan_for("0.1.1", false))),
        };
        state.apply(event, IDLE);
        assert_eq!(
            state.view,
            UpdateView::Available {
                version: "0.1.1".to_owned(),
                install: false
            }
        );
    }

    #[test]
    fn download_flow_in_two_percent_steps() {
        let mut state = UpdateState::new("0.1.0");
        state.apply(found("0.1.1"), IDLE);
        state.apply(UpdateEvent::Progress(0), IDLE);
        assert_eq!(
            state.view,
            UpdateView::Downloading {
                version: "0.1.1".to_owned(),
                percent: 0
            }
        );
        state.apply(UpdateEvent::Progress(45), IDLE);
        assert_eq!(
            state.view,
            UpdateView::Downloading {
                version: "0.1.1".to_owned(),
                percent: 44
            }
        );
        state.apply(UpdateEvent::Progress(250), IDLE);
        assert_eq!(
            state.view,
            UpdateView::Downloading {
                version: "0.1.1".to_owned(),
                percent: 100
            }
        );
        assert_eq!(state.apply(UpdateEvent::Downloaded, IDLE), None);
        assert_eq!(
            state.view,
            UpdateView::Downloaded {
                version: "0.1.1".to_owned()
            }
        );
        assert_eq!(state.apply(UpdateEvent::InstallStarted, IDLE), None);
        assert_eq!(
            state.view,
            UpdateView::Installing {
                version: "0.1.1".to_owned()
            }
        );
    }

    #[test]
    fn stream_during_download_defers_the_install() {
        let mut state = UpdateState::new("0.1.0");
        state.apply(found("0.1.1"), IDLE);
        state.apply(UpdateEvent::Progress(10), IDLE);
        assert_eq!(
            state.apply(UpdateEvent::Downloaded, STREAMING),
            Some(Notice::Deferred {
                version: "0.1.1".to_owned()
            })
        );
        assert!(matches!(state.view, UpdateView::Downloaded { .. }));
    }

    #[test]
    fn progress_is_ignored_outside_a_download() {
        let mut state = UpdateState::new("0.1.0");
        assert_eq!(state.apply(UpdateEvent::Progress(50), IDLE), None);
        assert_eq!(state.view, UpdateView::Idle);
        assert_eq!(state.apply(UpdateEvent::Downloaded, IDLE), None);
        assert_eq!(state.view, UpdateView::Idle);
    }

    #[test]
    fn failures_return_to_the_offer_with_the_right_balloon() {
        for (failure, expected) in [
            (
                InstallFailure::Download,
                Notice::DownloadFailed {
                    version: "0.1.1".to_owned(),
                },
            ),
            (
                InstallFailure::Verify,
                Notice::VerifyFailed {
                    version: "0.1.1".to_owned(),
                },
            ),
            (InstallFailure::Installer, Notice::InstallFailed),
        ] {
            let mut state = UpdateState::new("0.1.0");
            state.apply(found("0.1.1"), IDLE);
            state.apply(UpdateEvent::Progress(30), IDLE);
            assert_eq!(state.apply(UpdateEvent::InstallFailed(failure), IDLE), Some(expected));
            assert_eq!(
                state.view,
                UpdateView::Available {
                    version: "0.1.1".to_owned(),
                    install: true
                }
            );
        }
    }

    #[test]
    fn checks_do_not_disturb_a_download() {
        let mut state = UpdateState::new("0.1.0");
        state.apply(found("0.1.1"), IDLE);
        state.apply(UpdateEvent::Progress(30), IDLE);
        let before = state.clone();
        assert!(!state.can_check());
        assert_eq!(state.apply(UpdateEvent::CheckStarted { manual: true }, IDLE), None);
        assert_eq!(state, before);
        let event = UpdateEvent::CheckFinished {
            manual: true,
            result: Ok(CheckOutcome::UpToDate),
        };
        assert_eq!(state.apply(event, IDLE), None);
        assert_eq!(state.view, before.view);
    }

    #[test]
    fn clicks_during_a_check_are_ignored() {
        let mut state = UpdateState::new("0.1.0");
        assert!(state.can_check());
        state.apply(UpdateEvent::CheckStarted { manual: true }, IDLE);
        assert!(!state.can_check());
    }
}
