//! The menu as data: entries, clicks, icon state, tooltip and balloon texts.

use crate::api::{Command, FailReason, IconState, Language, Notice, Status, TrayView, UpdateView};
use crate::text::{cut_utf16, fill, lookup};

/// Longest tooltip, in UTF-16 units (`NOTIFYICONDATAW::szTip` holds 128 with the terminator).
pub const TOOLTIP_MAX: usize = 127;
/// Longest balloon title, in UTF-16 units.
pub const BALLOON_TITLE_MAX: usize = 63;
/// Longest balloon text, in UTF-16 units.
pub const BALLOON_TEXT_MAX: usize = 255;

/// Menu id of "Open MoonBase Studio".
pub const ID_OPEN_STUDIO: u16 = 1;
/// Menu id of "Check for updates".
pub const ID_CHECK_FOR_UPDATES: u16 = 2;
/// Menu id of "Install update".
pub const ID_INSTALL_UPDATE: u16 = 3;
/// Menu id of "What's new" and "Get version from the website".
pub const ID_OPEN_RELEASE_PAGE: u16 = 4;
/// Menu id of "Open logs folder".
pub const ID_OPEN_LOGS: u16 = 5;
/// Menu id of "Start with Windows".
pub const ID_TOGGLE_AUTOSTART: u16 = 6;
/// Menu id of "Restart".
pub const ID_RESTART: u16 = 7;
/// Menu id of "Quit".
pub const ID_QUIT: u16 = 8;
/// Id of the logoff command; never in a menu.
pub const ID_SESSION_ENDING: u16 = 9;
/// Menu id of "Stop stream".
pub const ID_STOP_STREAM: u16 = 10;
/// Menu id of "Stop recording".
pub const ID_STOP_RECORDING: u16 = 11;

/// The stable menu id of `command`.
pub const fn id_of(command: Command) -> u16 {
    match command {
        Command::OpenStudio => ID_OPEN_STUDIO,
        Command::CheckForUpdates => ID_CHECK_FOR_UPDATES,
        Command::InstallUpdate => ID_INSTALL_UPDATE,
        Command::OpenReleasePage => ID_OPEN_RELEASE_PAGE,
        Command::OpenLogs => ID_OPEN_LOGS,
        Command::ToggleAutostart => ID_TOGGLE_AUTOSTART,
        Command::Restart => ID_RESTART,
        Command::Quit => ID_QUIT,
        Command::SessionEnding => ID_SESSION_ENDING,
        Command::StopStream => ID_STOP_STREAM,
        Command::StopRecording => ID_STOP_RECORDING,
    }
}

/// One line of the menu.
#[allow(clippy::struct_excessive_bools, reason = "flags map one to one to menu item flags")]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    /// Menu id; `None` for separators and disabled info lines.
    pub id: Option<u16>,
    /// Text.
    pub label: String,
    /// Clickable.
    pub enabled: bool,
    /// Shows a check mark.
    pub checked: bool,
    /// Bold default item.
    pub default: bool,
    /// A separator line, label ignored.
    pub separator: bool,
}

/// What the tray does with a click.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Click {
    /// Send the command.
    Send(Command),
    /// Ask Yes/No first, then send.
    Confirm {
        /// Question.
        text: String,
        /// Sent on Yes.
        then: Command,
    },
    /// Show an OK-only message and send nothing.
    Refuse {
        /// Message.
        text: String,
    },
}

/// A disabled info line.
fn info(label: String) -> Entry {
    Entry {
        id: None,
        label,
        enabled: false,
        checked: false,
        default: false,
        separator: false,
    }
}

/// A clickable item.
fn item(command: Command, label: String) -> Entry {
    Entry {
        id: Some(id_of(command)),
        label,
        enabled: true,
        checked: false,
        default: false,
        separator: false,
    }
}

fn separator() -> Entry {
    Entry {
        id: None,
        label: String::new(),
        enabled: false,
        checked: false,
        default: false,
        separator: true,
    }
}

/// Text of the status line.
fn status_line(view: &TrayView, language: Language) -> String {
    let key = match view.status {
        Status::Starting => "status.starting",
        Status::Stopping => "status.stopping",
        Status::Running { .. } if view.live.any() => match (view.live.streaming, view.live.recording) {
            (true, true) => "status.live.both",
            (true, false) => "status.live.stream",
            _ => "status.live.record",
        },
        Status::Running {
            studio_connected: true, ..
        } => "status.running.connected",
        Status::Running {
            studio_connected: false,
            ..
        } => "status.running.disconnected",
        Status::Failed(FailReason::PortBusy { .. }) => "status.failed.port",
        Status::Failed(FailReason::Other) => "status.failed.other",
    };
    let port = match view.status {
        Status::Running { port, .. } | Status::Failed(FailReason::PortBusy { port }) => port,
        _ => 0,
    };
    fill(language, key, &[("port", &port.to_string())])
}

/// The update items of the menu, between "Open MoonBase Studio" and the logs.
fn update_entries(view: &TrayView, language: Language) -> Vec<Entry> {
    let text = |key: &str, version: &str| fill(language, key, &[("version", version)]);
    let default = |mut entry: Entry| {
        entry.default = true;
        entry
    };
    let check = || item(Command::CheckForUpdates, lookup(language, "check").to_owned());
    match &view.update {
        UpdateView::Idle => vec![check()],
        UpdateView::Checking => vec![info(lookup(language, "checking").to_owned())],
        UpdateView::UpToDate => {
            vec![info(lookup(language, "up_to_date").to_owned()), check()]
        }
        UpdateView::CheckFailed => {
            vec![info(lookup(language, "check_failed").to_owned()), check()]
        }
        UpdateView::Available { version, install: true } => vec![
            default(item(Command::InstallUpdate, text("install", version))),
            item(Command::OpenReleasePage, text("whats_new", version)),
        ],
        UpdateView::Available {
            version,
            install: false,
        } => {
            vec![default(item(Command::OpenReleasePage, text("get_from_site", version)))]
        }
        UpdateView::Downloading { version, percent } => vec![info(fill(
            language,
            "downloading",
            &[("version", version), ("percent", &percent.min(&100).to_string())],
        ))],
        UpdateView::Downloaded { version } => vec![
            default(item(Command::InstallUpdate, text("install_downloaded", version))),
            item(Command::OpenReleasePage, text("whats_new", version)),
        ],
        UpdateView::Installing { version } => vec![info(text("installing", version))],
    }
}

/// The menu for a view.
///
/// Header, status, "Stop stream" and "Stop recording" while live, separator, Open Studio, the
/// update items, separator, logs, autostart, separator, Restart, Quit. Disabled lines have no id.
/// At most one item is bold: the first stop item while live, else the update action when there is
/// one, else "Open MoonBase Studio" (when it works; none while Bridge is not running).
pub fn entries(view: &TrayView, language: Language) -> Vec<Entry> {
    let header_key = if view.portable { "header.zip" } else { "header" };
    let mut out = vec![
        info(fill(language, header_key, &[("version", &view.version)])),
        info(status_line(view, language)),
    ];
    if view.live.streaming {
        out.push(item(Command::StopStream, lookup(language, "stop_stream").to_owned()));
    }
    if view.live.recording {
        out.push(item(
            Command::StopRecording,
            lookup(language, "stop_recording").to_owned(),
        ));
    }
    // The first stop item is the bold default while live.
    if view.live.any() {
        out[2].default = true;
    }
    out.push(separator());
    let mut studio = item(Command::OpenStudio, lookup(language, "open_studio").to_owned());
    studio.enabled = !matches!(view.status, Status::Failed(_));
    out.push(studio);
    out.extend(update_entries(view, language));
    out.push(separator());
    out.push(item(Command::OpenLogs, lookup(language, "open_logs").to_owned()));
    let mut autostart = item(Command::ToggleAutostart, lookup(language, "autostart").to_owned());
    let available = view.autostart.is_some() && !view.portable;
    autostart.enabled = available;
    autostart.checked = available && view.autostart == Some(true);
    out.push(autostart);
    out.push(separator());
    out.push(item(Command::Restart, lookup(language, "restart").to_owned()));
    out.push(item(Command::Quit, lookup(language, "quit").to_owned()));
    if view.live.any() {
        for entry in out.iter_mut().skip(3) {
            entry.default = false;
        }
    }
    if !out.iter().any(|entry| entry.default)
        && let Some(entry) = out.iter_mut().find(|e| e.id == Some(ID_OPEN_STUDIO) && e.enabled)
    {
        entry.default = true;
    }
    out
}

/// The command behind a menu id.
pub fn command_for(id: u16) -> Option<Command> {
    [
        Command::OpenStudio,
        Command::CheckForUpdates,
        Command::InstallUpdate,
        Command::OpenReleasePage,
        Command::OpenLogs,
        Command::ToggleAutostart,
        Command::Restart,
        Command::Quit,
        Command::SessionEnding,
        Command::StopStream,
        Command::StopRecording,
    ]
    .into_iter()
    .find(|command| id_of(*command) == id)
}

/// What a click on `command` does in `view`.
///
/// Quit and Restart ask first while a stream or recording is live; installing is refused then.
pub fn click(command: Command, view: &TrayView, language: Language) -> Click {
    match command {
        Command::Quit | Command::Restart if view.live.any() => Click::Confirm {
            text: lookup(language, "confirm.live").to_owned(),
            then: command,
        },
        Command::InstallUpdate if view.live.any() => Click::Refuse {
            text: lookup(language, "refuse.install").to_owned(),
        },
        _ => Click::Send(command),
    }
}

/// Icon for a view: error, then live, then update, then normal.
pub fn icon_state(view: &TrayView) -> IconState {
    if matches!(view.status, Status::Failed(_)) {
        IconState::Error
    } else if view.live.any() {
        IconState::Live
    } else if matches!(
        view.update,
        UpdateView::Available { .. }
            | UpdateView::Downloading { .. }
            | UpdateView::Downloaded { .. }
            | UpdateView::Installing { .. }
    ) {
        IconState::Update
    } else {
        IconState::Normal
    }
}

/// Tooltip: version line and status line, cut to 127 UTF-16 units.
pub fn tooltip(view: &TrayView, language: Language) -> String {
    let text = format!("MoonBase Bridge {}\n{}", view.version, status_line(view, language));
    cut_utf16(&text, TOOLTIP_MAX)
}

/// Title and text of the balloon for `notice`, cut to 63 and 255 UTF-16 units.
///
/// The tray (step 4) calls this with the language of the menu; the controller only sends the
/// typed [`Notice`].
pub fn notice_text(notice: &Notice, language: Language) -> (String, String) {
    let (title_key, text_key, version, port) = match notice {
        Notice::UpdateFound { version } => (
            "notice.update_found.title",
            "notice.update_found.text",
            version.as_str(),
            0,
        ),
        Notice::UpToDate { version } => ("up_to_date", "notice.up_to_date.text", version.as_str(), 0),
        Notice::CheckFailed => ("check_failed", "notice.check_failed.text", "", 0),
        Notice::DownloadFailed { version } => (
            "notice.download_failed.title",
            "notice.download_failed.text",
            version.as_str(),
            0,
        ),
        Notice::VerifyFailed { version } => (
            "notice.verify_failed.title",
            "notice.verify_failed.text",
            version.as_str(),
            0,
        ),
        Notice::Deferred { version } => ("notice.deferred.title", "notice.deferred.text", version.as_str(), 0),
        Notice::InstallFailed => ("notice.install_failed.title", "notice.install_failed.text", "", 0),
        Notice::AlreadyRunning => ("notice.already_running.title", "notice.already_running.text", "", 0),
        Notice::StartFailed(FailReason::PortBusy { port }) => {
            ("notice.start_failed.title", "notice.start_failed.port", "", *port)
        }
        Notice::StartFailed(FailReason::Other) => ("notice.start_failed.title", "notice.start_failed.other", "", 0),
    };
    let values = [("version", version), ("port", &port.to_string())];
    (
        cut_utf16(&fill(language, title_key, &values), BALLOON_TITLE_MAX),
        cut_utf16(&fill(language, text_key, &values), BALLOON_TEXT_MAX),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::Live;

    fn view() -> TrayView {
        TrayView {
            version: "0.1.1".into(),
            portable: false,
            status: Status::Running {
                port: 9473,
                studio_connected: true,
            },
            live: Live::default(),
            update: UpdateView::Idle,
            autostart: Some(false),
        }
    }

    fn labels(view: &TrayView, language: Language) -> Vec<String> {
        entries(view, language)
            .into_iter()
            .map(|e| if e.separator { "-".into() } else { e.label })
            .collect()
    }

    fn all_statuses() -> Vec<Status> {
        vec![
            Status::Starting,
            Status::Running {
                port: 9473,
                studio_connected: true,
            },
            Status::Running {
                port: 9473,
                studio_connected: false,
            },
            Status::Stopping,
            Status::Failed(FailReason::PortBusy { port: 9473 }),
            Status::Failed(FailReason::Other),
        ]
    }

    fn all_updates() -> Vec<UpdateView> {
        let v = || "0.1.2".to_owned();
        vec![
            UpdateView::Idle,
            UpdateView::Checking,
            UpdateView::UpToDate,
            UpdateView::CheckFailed,
            UpdateView::Available {
                version: v(),
                install: true,
            },
            UpdateView::Available {
                version: v(),
                install: false,
            },
            UpdateView::Downloading {
                version: v(),
                percent: 45,
            },
            UpdateView::Downloaded { version: v() },
            UpdateView::Installing { version: v() },
        ]
    }

    #[test]
    fn every_state_has_a_well_formed_menu_in_both_languages() {
        for language in [Language::Polish, Language::English] {
            for status in all_statuses() {
                for update in all_updates() {
                    let v = TrayView {
                        status,
                        update,
                        ..view()
                    };
                    let list = entries(&v, language);
                    let n = list.len();
                    assert!(list.len() >= 10, "{v:?}");
                    // Layout: header, status, separator ... separator, logs, autostart, separator,
                    // restart, quit.
                    assert!(!list[0].enabled && list[0].id.is_none());
                    assert!(!list[1].enabled && list[1].id.is_none());
                    assert!(list[2].separator);
                    assert!(list[n - 3].separator);
                    assert_eq!(list[n - 2].id, Some(ID_RESTART));
                    assert_eq!(list[n - 1].id, Some(ID_QUIT));
                    assert!(list[n - 2].enabled && list[n - 1].enabled);
                    assert!(list[n - 6].separator);
                    assert_eq!(list[n - 5].id, Some(ID_OPEN_LOGS));
                    assert_eq!(list[n - 4].id, Some(ID_TOGGLE_AUTOSTART));
                    for e in &list {
                        if e.separator {
                            assert!(e.id.is_none() && !e.enabled && !e.default);
                        } else {
                            assert!(!e.label.is_empty(), "{v:?}");
                            assert!(!e.label.contains('{'), "{}", e.label);
                            if let Some(id) = e.id {
                                assert!(command_for(id).is_some());
                            }
                        }
                    }
                    let bold = list.iter().filter(|e| e.default).count();
                    if matches!(v.status, Status::Failed(_)) {
                        assert!(bold <= 1, "{v:?}");
                    } else {
                        assert_eq!(bold, 1, "{v:?}");
                    }
                    assert_eq!(list.iter().filter(|e| e.checked).count(), 0);
                }
            }
        }
    }

    #[test]
    fn menu_running_idle_polish() {
        assert_eq!(
            labels(&view(), Language::Polish),
            [
                "MoonBase Bridge 0.1.1",
                "Działa na porcie 9473 · Studio połączone",
                "-",
                "Otwórz MoonBase Studio",
                "Sprawdź aktualizacje",
                "-",
                "Otwórz folder z logami",
                "Uruchamiaj razem z Windows",
                "-",
                "Uruchom ponownie",
                "Zakończ",
            ]
        );
    }

    #[test]
    fn menu_update_available_polish() {
        let v = TrayView {
            update: UpdateView::Available {
                version: "0.1.2".into(),
                install: true,
            },
            ..view()
        };
        let list = entries(&v, Language::Polish);
        assert_eq!(list[3].label, "Otwórz MoonBase Studio");
        assert!(!list[3].default);
        assert_eq!(list[4].label, "Zainstaluj aktualizację 0.1.2");
        assert!(list[4].default && list[4].enabled);
        assert_eq!(command_for(list[4].id.unwrap()), Some(Command::InstallUpdate));
        assert_eq!(list[5].label, "Co nowego w 0.1.2");
        assert_eq!(command_for(list[5].id.unwrap()), Some(Command::OpenReleasePage));
    }

    #[test]
    fn menu_live_english_and_polish() {
        let v = TrayView {
            live: Live {
                streaming: true,
                recording: true,
            },
            ..view()
        };
        assert_eq!(
            entries(&v, Language::Polish)[1].label,
            "Na żywo: transmisja i nagrywanie"
        );
        assert_eq!(entries(&v, Language::English)[1].label, "Live: streaming and recording");
        let v = TrayView {
            live: Live {
                streaming: true,
                recording: false,
            },
            ..view()
        };
        assert_eq!(entries(&v, Language::Polish)[1].label, "Na żywo: transmisja");
        let v = TrayView {
            live: Live {
                streaming: false,
                recording: true,
            },
            ..view()
        };
        assert_eq!(entries(&v, Language::English)[1].label, "Live: recording");
    }

    #[test]
    fn update_items_by_state() {
        let upd = |update| labels(&TrayView { update, ..view() }, Language::English)[4..6].to_vec();
        assert_eq!(upd(UpdateView::Checking)[0], "Checking for updates…");
        assert_eq!(
            upd(UpdateView::UpToDate),
            ["You have the latest version", "Check for updates"]
        );
        assert_eq!(upd(UpdateView::CheckFailed)[0], "Could not check for updates");
        assert_eq!(
            upd(UpdateView::Downloading {
                version: "0.1.2".into(),
                percent: 45
            })[0],
            "Downloading 0.1.2… 45%"
        );
        assert_eq!(
            upd(UpdateView::Downloaded {
                version: "0.1.2".into()
            })[0],
            "Install downloaded update 0.1.2"
        );
        assert_eq!(
            upd(UpdateView::Installing {
                version: "0.1.2".into()
            })[0],
            "Installing 0.1.2…"
        );
        assert_eq!(
            upd(UpdateView::Available {
                version: "0.1.2".into(),
                install: false
            })[0],
            "Get version 0.1.2 from the website"
        );
        let list = entries(
            &TrayView {
                update: UpdateView::Available {
                    version: "0.1.2".into(),
                    install: false,
                },
                ..view()
            },
            Language::English,
        );
        assert_eq!(command_for(list[4].id.unwrap()), Some(Command::OpenReleasePage));
        assert!(list[4].default);
        assert_eq!(list[5].id, None, "separator follows");
    }

    #[test]
    fn disabled_update_lines_and_default() {
        for update in [
            UpdateView::Checking,
            UpdateView::Downloading {
                version: "0.1.2".into(),
                percent: 1,
            },
            UpdateView::Installing {
                version: "0.1.2".into(),
            },
        ] {
            let list = entries(&TrayView { update, ..view() }, Language::English);
            assert!(!list[4].enabled && list[4].id.is_none());
            assert!(list[3].default, "Open Studio is the default");
        }
    }

    #[test]
    fn failed_status_disables_open_studio() {
        let v = TrayView {
            status: Status::Failed(FailReason::PortBusy { port: 9473 }),
            ..view()
        };
        let list = entries(&v, Language::Polish);
        assert_eq!(list[1].label, "Nie działa: port 9473 jest zajęty");
        assert!(!list[3].enabled);
        assert!(!list[3].default);
        let v = TrayView {
            status: Status::Failed(FailReason::Other),
            ..view()
        };
        assert_eq!(entries(&v, Language::English)[1].label, "Not running: start failed");
    }

    #[test]
    fn portable_header_and_disabled_autostart() {
        let v = TrayView {
            portable: true,
            autostart: None,
            ..view()
        };
        assert_eq!(
            entries(&v, Language::Polish)[0].label,
            "MoonBase Bridge 0.1.1 (wersja z zipa)"
        );
        assert_eq!(
            entries(&v, Language::English)[0].label,
            "MoonBase Bridge 0.1.1 (zip version)"
        );
        let list = entries(&v, Language::English);
        let auto = list.iter().find(|e| e.label == "Start with Windows").unwrap();
        assert!(!auto.enabled && !auto.checked);
        // Even a stray value does not enable it for a portable copy.
        let v = TrayView {
            portable: true,
            autostart: Some(true),
            ..view()
        };
        let list = entries(&v, Language::English);
        let auto = list.iter().find(|e| e.label == "Start with Windows").unwrap();
        assert!(!auto.enabled && !auto.checked);
    }

    #[test]
    fn autostart_checkbox_follows_the_value() {
        for (value, checked) in [(Some(true), true), (Some(false), false)] {
            let list = entries(
                &TrayView {
                    autostart: value,
                    ..view()
                },
                Language::English,
            );
            let auto = list.iter().find(|e| e.label == "Start with Windows").unwrap();
            assert!(auto.enabled);
            assert_eq!(auto.checked, checked);
        }
        let list = entries(
            &TrayView {
                autostart: None,
                ..view()
            },
            Language::English,
        );
        let auto = list.iter().find(|e| e.label == "Start with Windows").unwrap();
        assert!(!auto.enabled && !auto.checked);
    }

    #[test]
    fn command_for_round_trip() {
        let all = [
            Command::OpenStudio,
            Command::CheckForUpdates,
            Command::InstallUpdate,
            Command::OpenReleasePage,
            Command::OpenLogs,
            Command::ToggleAutostart,
            Command::Restart,
            Command::Quit,
            Command::SessionEnding,
            Command::StopStream,
            Command::StopRecording,
        ];
        let mut ids = std::collections::HashSet::new();
        for command in all {
            assert!(ids.insert(id_of(command)), "ids are unique");
            assert_eq!(command_for(id_of(command)), Some(command));
        }
        assert_eq!(command_for(0), None);
        assert_eq!(command_for(1000), None);
        assert_eq!(ID_OPEN_STUDIO, 1);
        assert_eq!(ID_QUIT, 8);
        assert_eq!(ID_STOP_STREAM, 10);
        assert_eq!(ID_STOP_RECORDING, 11);
    }

    #[test]
    fn click_idle_sends() {
        for command in [
            Command::Quit,
            Command::Restart,
            Command::InstallUpdate,
            Command::OpenLogs,
        ] {
            assert_eq!(click(command, &view(), Language::English), Click::Send(command));
        }
    }

    #[test]
    fn click_live_confirms_or_refuses() {
        let v = TrayView {
            live: Live {
                streaming: false,
                recording: true,
            },
            ..view()
        };
        let Click::Confirm { text, then } = click(Command::Quit, &v, Language::Polish) else {
            panic!("expected a confirmation");
        };
        assert_eq!(then, Command::Quit);
        assert_eq!(
            text,
            "Trwa transmisja lub nagranie. Zamknięcie Bridge przerwie je od razu.\n\nZakończyć mimo to?"
        );
        let Click::Confirm { then, text } = click(Command::Restart, &v, Language::English) else {
            panic!("expected a confirmation");
        };
        assert_eq!(then, Command::Restart);
        assert!(text.ends_with("Quit anyway?"));
        let Click::Refuse { text } = click(Command::InstallUpdate, &v, Language::English) else {
            panic!("expected a refusal");
        };
        assert!(text.contains("Stop it in MoonBase Studio"));
        // Other commands are never held back.
        assert_eq!(
            click(Command::OpenLogs, &v, Language::English),
            Click::Send(Command::OpenLogs)
        );
        assert_eq!(
            click(Command::SessionEnding, &v, Language::English),
            Click::Send(Command::SessionEnding)
        );
    }

    #[test]
    fn icon_priority() {
        let avail = UpdateView::Available {
            version: "0.1.2".into(),
            install: true,
        };
        let live = Live {
            streaming: true,
            recording: false,
        };
        assert_eq!(icon_state(&view()), IconState::Normal);
        assert_eq!(
            icon_state(&TrayView {
                update: avail.clone(),
                ..view()
            }),
            IconState::Update
        );
        assert_eq!(
            icon_state(&TrayView {
                update: avail.clone(),
                live,
                ..view()
            }),
            IconState::Live
        );
        let failed = Status::Failed(FailReason::Other);
        assert_eq!(
            icon_state(&TrayView {
                status: failed,
                update: avail,
                live,
                ..view()
            }),
            IconState::Error
        );
        for update in [
            UpdateView::Downloading {
                version: "1".into(),
                percent: 3,
            },
            UpdateView::Downloaded { version: "1".into() },
            UpdateView::Installing { version: "1".into() },
        ] {
            assert_eq!(icon_state(&TrayView { update, ..view() }), IconState::Update);
        }
        for update in [UpdateView::Checking, UpdateView::UpToDate, UpdateView::CheckFailed] {
            assert_eq!(icon_state(&TrayView { update, ..view() }), IconState::Normal);
        }
    }

    #[test]
    fn tooltip_has_two_lines() {
        assert_eq!(
            tooltip(&view(), Language::English),
            "MoonBase Bridge 0.1.1\nRunning on port 9473 · Studio connected"
        );
    }

    fn units(text: &str) -> usize {
        text.encode_utf16().count()
    }

    #[test]
    fn tooltip_is_cut_to_127_units() {
        let long = TrayView {
            version: "x".repeat(300),
            ..view()
        };
        assert_eq!(units(&tooltip(&long, Language::Polish)), 127);
    }

    #[test]
    fn tooltip_cut_keeps_surrogate_pairs_whole() {
        // "MoonBase Bridge " is 16 units; the version fills up to unit 126, then a 2-unit emoji
        // would end at 128 and must go.
        let version = format!("{}😀", "v".repeat(126 - 16));
        let tip = tooltip(&TrayView { version, ..view() }, Language::English);
        assert_eq!(units(&tip), 126);
        assert!(!tip.contains('😀'));
        // One unit less: the emoji fits exactly.
        let version = format!("{}😀", "v".repeat(125 - 16));
        let tip = tooltip(&TrayView { version, ..view() }, Language::English);
        assert_eq!(units(&tip), 127);
        assert!(tip.ends_with('😀'));
    }

    #[test]
    fn notice_texts_for_every_notice_fit_the_balloon() {
        let v = || "0.1.2".to_owned();
        let notices = [
            Notice::UpdateFound { version: v() },
            Notice::UpToDate { version: v() },
            Notice::CheckFailed,
            Notice::DownloadFailed { version: v() },
            Notice::VerifyFailed { version: v() },
            Notice::Deferred { version: v() },
            Notice::InstallFailed,
            Notice::AlreadyRunning,
            Notice::StartFailed(FailReason::PortBusy { port: 9473 }),
            Notice::StartFailed(FailReason::Other),
        ];
        for language in [Language::Polish, Language::English] {
            for notice in &notices {
                let (title, text) = notice_text(notice, language);
                assert!(!title.is_empty() && !text.is_empty(), "{notice:?}");
                assert!(units(&title) <= 63 && units(&text) <= 255, "{notice:?}");
                assert!(!title.contains('{') && !text.contains('{'), "{notice:?}");
            }
        }
    }

    #[test]
    fn notice_texts_carry_version_and_port() {
        let (title, text) = notice_text(
            &Notice::UpdateFound {
                version: "0.1.2".into(),
            },
            Language::Polish,
        );
        assert_eq!(title, "Dostępna aktualizacja Bridge");
        assert!(text.contains("0.1.2"));
        let (_, text) = notice_text(
            &Notice::StartFailed(FailReason::PortBusy { port: 9473 }),
            Language::English,
        );
        assert!(text.contains("9473"));
        let (title, text) = notice_text(&Notice::AlreadyRunning, Language::Polish);
        assert_eq!(title, "MoonBase Bridge już działa");
        assert_eq!(text, "MoonBase Bridge już działa — ikona jest tutaj, w zasobniku.");
        let (title, _) = notice_text(
            &Notice::UpToDate {
                version: "0.1.1".into(),
            },
            Language::English,
        );
        assert_eq!(title, "You have the latest version");
    }

    fn live_view(streaming: bool, recording: bool) -> TrayView {
        TrayView {
            live: Live { streaming, recording },
            ..view()
        }
    }

    fn stop_items(list: &[Entry]) -> Vec<(Command, bool)> {
        list.iter()
            .filter_map(|e| {
                let command = command_for(e.id?)?;
                matches!(command, Command::StopStream | Command::StopRecording).then_some((command, e.default))
            })
            .collect()
    }

    #[test]
    fn stop_items_streaming_only() {
        let list = entries(&live_view(true, false), Language::Polish);
        assert_eq!(list[2].label, "Zatrzymaj transmisję");
        assert!(list[2].enabled && list[2].default);
        assert!(list[3].separator);
        assert_eq!(list[4].label, "Otwórz MoonBase Studio");
        assert!(!list[4].default);
        assert_eq!(stop_items(&list), [(Command::StopStream, true)]);
    }

    #[test]
    fn stop_items_recording_only() {
        let list = entries(&live_view(false, true), Language::English);
        assert_eq!(list[2].label, "Stop recording");
        assert!(list[2].default);
        assert!(list[3].separator);
        assert_eq!(stop_items(&list), [(Command::StopRecording, true)]);
    }

    #[test]
    fn stop_items_both() {
        let list = entries(&live_view(true, true), Language::Polish);
        assert_eq!(list[2].label, "Zatrzymaj transmisję");
        assert_eq!(list[3].label, "Zatrzymaj nagrywanie");
        assert!(list[4].separator);
        assert_eq!(
            stop_items(&list),
            [(Command::StopStream, true), (Command::StopRecording, false)]
        );
        assert_eq!(list.iter().filter(|e| e.default).count(), 1);
    }

    #[test]
    fn stop_items_with_an_update_available() {
        for install in [true, false] {
            let v = TrayView {
                update: UpdateView::Available {
                    version: "0.1.2".into(),
                    install,
                },
                ..live_view(true, true)
            };
            let list = entries(&v, Language::Polish);
            assert_eq!(list.iter().filter(|e| e.default).count(), 1);
            assert!(list[2].default);
            assert_eq!(stop_items(&list).len(), 2);
            assert!(list.iter().any(|e| e.label.contains("0.1.2")));
        }
    }

    #[test]
    fn stop_items_in_every_state_while_live_and_never_when_idle() {
        for status in all_statuses() {
            for update in all_updates() {
                let v = TrayView {
                    status,
                    update,
                    ..view()
                };
                assert!(stop_items(&entries(&v, Language::English)).is_empty());
                let v = TrayView {
                    live: Live {
                        streaming: true,
                        recording: true,
                    },
                    ..v
                };
                let list = entries(&v, Language::English);
                assert_eq!(stop_items(&list).len(), 2, "{v:?}");
                assert_eq!(list.iter().filter(|e| e.default).count(), 1, "{v:?}");
                assert!(list[2].default && list[4].separator);
            }
        }
    }

    #[test]
    fn stop_clicks_send_without_confirmation() {
        let v = live_view(true, true);
        for command in [Command::StopStream, Command::StopRecording] {
            assert_eq!(click(command, &v, Language::Polish), Click::Send(command));
        }
    }
}
