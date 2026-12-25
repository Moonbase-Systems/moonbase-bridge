use std::sync::{Arc, Mutex};

use zbus::zvariant::{OwnedValue, Value};

use super::*;
use crate::api::{Live, Status, UpdateView};

fn view(live: bool) -> TrayView {
    TrayView {
        version: "0.2.0".to_owned(),
        portable: false,
        status: Status::Running {
            port: 9473,
            studio_connected: true,
        },
        live: Live {
            streaming: live,
            recording: false,
        },
        update: UpdateView::Idle,
        autostart: Some(true),
    }
}

struct Fixture {
    item: Item,
    commands: UnboundedReceiver<Command>,
    messages: UnboundedReceiver<Msg>,
}

fn fixture(live: bool) -> Fixture {
    let (commands, sent) = mpsc::unbounded_channel();
    let (messages, said) = mpsc::unbounded_channel();
    Fixture {
        item: Item {
            view: view(live),
            language: Language::English,
            hidden: false,
            commands,
            messages,
        },
        commands: sent,
        messages: said,
    }
}

fn text_of(item: &MenuItem<Item>) -> &str {
    match item {
        MenuItem::Standard(item) => &item.label,
        MenuItem::Checkmark(item) => &item.label,
        MenuItem::SubMenu(item) => &item.label,
        MenuItem::Separator | MenuItem::RadioGroup(_) => "-",
    }
}

fn find(menu: Vec<MenuItem<Item>>, label: &str) -> MenuItem<Item> {
    menu.into_iter()
        .find(|item| text_of(item) == label)
        .unwrap_or_else(|| panic!("no item {label:?}"))
}

#[test]
fn an_idle_menu_quits_with_one_click_and_says_no_windows() {
    let mut fixture = fixture(false);
    let menu = ksni::Tray::menu(&fixture.item);
    assert!(menu.iter().all(|item| !text_of(item).contains("Windows")));
    let MenuItem::Checkmark(autostart) = find(ksni::Tray::menu(&fixture.item), "Start at login") else {
        panic!("a check mark")
    };
    assert!(autostart.checked && autostart.enabled);
    let MenuItem::Standard(quit) = find(menu, "Quit") else {
        panic!("a plain item")
    };
    (quit.activate)(&mut fixture.item);
    assert_eq!(fixture.commands.try_recv(), Ok(Command::Quit));
}

#[test]
fn while_live_quit_and_restart_need_a_second_click() {
    for (label, confirm, command) in [
        ("Quit", "Cut it off and quit", Command::Quit),
        ("Restart", "Cut it off and restart", Command::Restart),
    ] {
        let mut fixture = fixture(true);
        let MenuItem::SubMenu(menu) = find(ksni::Tray::menu(&fixture.item), label) else {
            panic!("a submenu")
        };
        assert!(fixture.commands.try_recv().is_err());
        let MenuItem::Standard(item) = find(menu.submenu, confirm) else {
            panic!("an item")
        };
        (item.activate)(&mut fixture.item);
        assert_eq!(fixture.commands.try_recv(), Ok(command));
    }
}

#[test]
fn a_click_on_a_menu_from_before_the_stream_sends_nothing() {
    let mut fixture = fixture(false);
    let MenuItem::Standard(quit) = find(ksni::Tray::menu(&fixture.item), "Quit") else {
        panic!("a plain item")
    };
    fixture.item.view = view(true);
    (quit.activate)(&mut fixture.item);
    assert!(fixture.commands.try_recv().is_err());
    assert!(matches!(fixture.messages.try_recv(), Ok(Msg::Say(_))));
}

#[test]
fn notices_speak_of_no_tray_download() {
    let (_, text) = notice_text(
        &Notice::UpdateFound {
            version: "0.3.0".to_owned(),
        },
        Language::Polish,
    );
    assert!(text.contains("0.3.0") && text.contains("ze strony"), "{text}");
    assert_eq!(
        notice_text(&Notice::AlreadyRunning, Language::English).1,
        "Moonbase Bridge is already running."
    );
}

/// A tray host that keeps the names registered with it.
#[derive(Clone, Default)]
struct Watcher(Arc<Mutex<Vec<String>>>);

#[zbus::interface(name = "org.kde.StatusNotifierWatcher")]
impl Watcher {
    fn register_status_notifier_item(&self, service: String) {
        self.0.lock().expect("lock").push(service);
    }

    #[zbus(property)]
    #[expect(clippy::unused_self, reason = "a D-Bus property is a method")]
    fn is_status_notifier_host_registered(&self) -> bool {
        true
    }
}

type Layout = (i32, HashMap<String, OwnedValue>, Vec<OwnedValue>);

async fn layout(bus: &zbus::Connection, name: &str) -> Vec<(i32, String)> {
    let reply = bus
        .call_method(
            Some(name),
            "/MenuBar",
            Some("com.canonical.dbusmenu"),
            "GetLayout",
            &(0_i32, -1_i32, Vec::<&str>::new()),
        )
        .await
        .expect("a layout");
    let (_, root): (u32, Layout) = reply.body().deserialize().expect("shape");
    root.2
        .into_iter()
        .map(|child| {
            let Value::Structure(fields) = Value::from(child) else {
                panic!("a structure")
            };
            let fields = fields.into_fields();
            let id = i32::try_from(&fields[0]).expect("id");
            let Value::Dict(properties) = &fields[1] else {
                panic!("properties")
            };
            let label: Option<String> = properties.get(&"label").expect("a label");
            (id, label.unwrap_or_default())
        })
        .collect()
}

async fn wait_for<T>(mut check: impl FnMut() -> Option<T>) -> T {
    for _ in 0..200 {
        if let Some(value) = check() {
            return value;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("nothing happened");
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a session bus without a tray host: dbus-run-session"]
async fn the_icon_appears_when_a_host_starts_later_and_its_menu_works() {
    let (commands, mut sent) = mpsc::unbounded_channel();
    let tray = Tray::start(
        TrayConfig {
            hidden: false,
            language: Some(Language::English),
        },
        view(false),
        commands,
    );
    tokio::time::sleep(Duration::from_millis(300)).await;

    let watcher = Watcher::default();
    let bus = zbus::connection::Builder::session()
        .expect("a bus")
        .serve_at("/StatusNotifierWatcher", watcher.clone())
        .expect("served")
        .name("org.kde.StatusNotifierWatcher")
        .expect("a name")
        .build()
        .await
        .expect("connected");
    let name = wait_for(|| watcher.0.lock().expect("lock").first().cloned()).await;

    let items = layout(&bus, &name).await;
    assert!(items.iter().any(|(_, label)| label == "Start at login"), "{items:?}");
    let quit = items.iter().find(|(_, label)| label == "Quit").expect("quit").0;
    bus.call_method(
        Some(name.as_str()),
        "/MenuBar",
        Some("com.canonical.dbusmenu"),
        "Event",
        &(quit, "clicked", Value::from(0_i32), 0_u32),
    )
    .await
    .expect("clicked");
    let command = tokio::time::timeout(Duration::from_secs(5), sent.recv()).await;
    assert_eq!(command.expect("in time"), Some(Command::Quit));

    // A new view reaches the menu.
    tray.set_view(view(true));
    for _ in 0..200 {
        if layout(&bus, &name)
            .await
            .iter()
            .any(|(_, label)| label == "Stop stream")
        {
            return;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("the menu did not change");
}
