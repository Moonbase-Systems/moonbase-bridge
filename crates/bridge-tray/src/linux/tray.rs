//! The tray icon as a `StatusNotifierItem`, with the menu model of [`crate::menu`], and the
//! balloons as desktop notifications.
//!
//! Two things differ from Windows. A left click opens the menu too, and there are no message
//! boxes: while a stream or a recording is live, "Quit" and "Restart" are submenus, so that
//! cutting it off takes a second, deliberate click.

use std::collections::HashMap;
use std::time::Duration;

use ksni::menu::{CheckmarkItem, StandardItem, SubMenu};
use ksni::{MenuItem, OfflineReason, TrayMethods as _};
use tokio::sync::mpsc::{self, UnboundedReceiver, UnboundedSender};
use zbus::zvariant::Value;

use crate::api::{Command, Language, Notice, TrayView, Ui};
use crate::linux::{icon, language};
use crate::menu::{self, Click, Entry};
use crate::text::lookup;

/// Name of the program in menus of the tray host and in notifications.
const APP_NAME: &str = "MoonBase Bridge";
/// Longest wait for the notification service.
const NOTIFY_TIMEOUT: Duration = Duration::from_secs(5);

/// Settings of the tray.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TrayConfig {
    /// The icon is passive and no notifications are shown (smoke tests).
    pub hidden: bool,
    /// Forced language; `None` follows the locale.
    pub language: Option<Language>,
}

/// What the tray task is asked to do.
#[derive(Debug)]
enum Msg {
    View(Box<TrayView>),
    Notice(Notice),
    /// A notification with this text.
    Say(String),
    Stop,
}

/// The running tray. Dropping it takes the icon away.
#[derive(Debug)]
pub struct Tray {
    messages: UnboundedSender<Msg>,
}

impl Tray {
    /// Starts the task that owns the icon. It never waits for the desktop: without a session bus
    /// or a tray host Bridge runs on without an icon.
    ///
    /// Must be called within a tokio runtime.
    pub fn start(config: TrayConfig, initial: TrayView, commands: UnboundedSender<Command>) -> Self {
        let (messages, inbox) = mpsc::unbounded_channel();
        let item = Item {
            view: initial,
            language: config.language.unwrap_or_else(language::from_env),
            hidden: config.hidden,
            commands,
            messages: messages.clone(),
        };
        tokio::spawn(run(item, inbox));
        Self { messages }
    }
}

impl Drop for Tray {
    fn drop(&mut self) {
        let _ = self.messages.send(Msg::Stop);
    }
}

impl Ui for Tray {
    fn set_view(&self, view: TrayView) {
        let _ = self.messages.send(Msg::View(Box::new(view)));
    }

    fn notify(&self, notice: Notice) {
        let _ = self.messages.send(Msg::Notice(notice));
    }
}

async fn run(item: Item, mut inbox: UnboundedReceiver<Msg>) {
    let (language, hidden) = (item.language, item.hidden);
    // A host may start later: the icon registers then.
    let handle = match item.assume_sni_available(true).spawn().await {
        Ok(handle) => Some(handle),
        Err(error) => {
            tracing::info!(%error, "no tray icon; Bridge runs without it");
            None
        }
    };
    let mut bus = None;
    while let Some(message) = inbox.recv().await {
        let text = match message {
            Msg::View(view) => {
                if let Some(handle) = &handle {
                    handle.update(|item| item.view = *view).await;
                }
                continue;
            }
            Msg::Notice(notice) => notice_text(&notice, language),
            Msg::Say(text) => (APP_NAME.to_owned(), text),
            Msg::Stop => break,
        };
        if !hidden && let Err(error) = show(&mut bus, &text.0, &text.1).await {
            tracing::debug!(%error, "cannot show a notification");
        }
    }
    if let Some(handle) = handle {
        handle.shutdown().await;
    }
}

/// Title and text of `notice`, with the wording for Linux where Windows says something else.
fn notice_text(notice: &Notice, language: Language) -> (String, String) {
    let (title, text) = menu::notice_text(notice, language);
    let text = match notice {
        Notice::UpdateFound { version } => {
            crate::text::fill(language, "notice.update_found.linux", &[("version", version)])
        }
        Notice::AlreadyRunning => lookup(language, "notice.already_running.linux").to_owned(),
        _ => text,
    };
    (title, text)
}

async fn show(bus: &mut Option<zbus::Connection>, title: &str, text: &str) -> Result<(), String> {
    let send = async {
        if bus.is_none() {
            *bus = Some(zbus::Connection::session().await?);
        }
        let Some(connection) = bus.as_ref() else {
            return Ok(());
        };
        connection
            .call_method(
                Some("org.freedesktop.Notifications"),
                "/org/freedesktop/Notifications",
                Some("org.freedesktop.Notifications"),
                "Notify",
                &(
                    APP_NAME,
                    0_u32,
                    "",
                    title,
                    text,
                    Vec::<&str>::new(),
                    HashMap::<&str, Value<'_>>::new(),
                    -1_i32,
                ),
            )
            .await
            .map(drop)
    };
    match tokio::time::timeout(NOTIFY_TIMEOUT, send).await {
        Ok(result) => result.map_err(|error: zbus::Error| error.to_string()),
        Err(_) => Err("no answer".to_owned()),
    }
}

/// What `ksni` draws.
struct Item {
    view: TrayView,
    language: Language,
    hidden: bool,
    commands: UnboundedSender<Command>,
    messages: UnboundedSender<Msg>,
}

impl Item {
    fn send(&self, command: Command) {
        let _ = self.commands.send(command);
    }

    /// A click on a plain item. The host may show a menu that is older than the view, so the
    /// rules are applied to the view as it is now.
    fn click(&mut self, command: Command) {
        let text = match menu::click(command, &self.view, self.language) {
            Click::Send(command) => return self.send(command),
            Click::Confirm { .. } => lookup(self.language, "confirm.menu.notice").to_owned(),
            Click::Refuse { text } => text,
        };
        let _ = self.messages.send(Msg::Say(text));
    }

    fn entry(&self, entry: &Entry) -> MenuItem<Self> {
        if entry.separator {
            return MenuItem::Separator;
        }
        let command = entry.id.and_then(menu::command_for);
        if command == Some(Command::ToggleAutostart) {
            return CheckmarkItem {
                label: label(lookup(self.language, "autostart.linux")),
                enabled: entry.enabled,
                checked: entry.checked,
                activate: Box::new(|item: &mut Self| item.click(Command::ToggleAutostart)),
                ..Default::default()
            }
            .into();
        }
        let Some(command) = command else {
            return StandardItem {
                label: label(&entry.label),
                enabled: false,
                ..Default::default()
            }
            .into();
        };
        if matches!(menu::click(command, &self.view, self.language), Click::Confirm { .. }) {
            return self.confirm(command, &entry.label);
        }
        StandardItem {
            label: label(&entry.label),
            enabled: entry.enabled,
            activate: Box::new(move |item: &mut Self| item.click(command)),
            ..Default::default()
        }
        .into()
    }

    /// The submenu that stands for the question Windows asks before it quits.
    fn confirm(&self, command: Command, title: &str) -> MenuItem<Self> {
        let key = if command == Command::Restart {
            "confirm.menu.restart"
        } else {
            "confirm.menu.quit"
        };
        SubMenu {
            label: label(title),
            submenu: vec![
                StandardItem {
                    label: label(lookup(self.language, "confirm.menu.info")),
                    enabled: false,
                    ..Default::default()
                }
                .into(),
                StandardItem {
                    label: label(lookup(self.language, key)),
                    activate: Box::new(move |item: &mut Self| item.send(command)),
                    ..Default::default()
                }
                .into(),
            ],
            ..Default::default()
        }
        .into()
    }
}

/// An underscore marks a mnemonic in a `dbusmenu` label.
fn label(text: &str) -> String {
    text.replace('_', "__")
}

impl ksni::Tray for Item {
    const MENU_ON_ACTIVATE: bool = true;

    fn id(&self) -> String {
        "moonbase-bridge".to_owned()
    }

    fn title(&self) -> String {
        APP_NAME.to_owned()
    }

    fn status(&self) -> ksni::Status {
        if self.hidden {
            ksni::Status::Passive
        } else {
            ksni::Status::Active
        }
    }

    fn icon_pixmap(&self) -> Vec<ksni::Icon> {
        icon::pixmaps(menu::icon_state(&self.view))
            .into_iter()
            .map(|pixmap| ksni::Icon {
                width: pixmap.width,
                height: pixmap.height,
                data: pixmap.data,
            })
            .collect()
    }

    fn tool_tip(&self) -> ksni::ToolTip {
        let text = menu::tooltip(&self.view, self.language);
        let (title, description) = text.split_once('\n').unwrap_or((&text, ""));
        ksni::ToolTip {
            title: title.to_owned(),
            description: description.to_owned(),
            ..Default::default()
        }
    }

    fn menu(&self) -> Vec<MenuItem<Self>> {
        menu::entries(&self.view, self.language)
            .into_iter()
            .map(|entry| self.entry(&entry))
            .collect()
    }

    fn watcher_online(&self) {
        tracing::debug!("a tray host started");
    }

    fn watcher_offline(&self, reason: OfflineReason) -> bool {
        tracing::info!(?reason, "no tray host; the icon appears when one starts");
        // Keep waiting for one.
        true
    }
}

#[cfg(test)]
#[path = "tray_tests.rs"]
mod tests;
