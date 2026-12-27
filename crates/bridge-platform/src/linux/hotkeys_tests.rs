use std::sync::atomic::{AtomicUsize, Ordering};

use zbus::message::Header;
use zbus::{ObjectPath, OwnedObjectPath, OwnedVariant, Variant};

use super::*;
use crate::virtual_key;

fn hotkey(id: &str, code: &str) -> Hotkey {
    Hotkey {
        chord: Chord {
            ctrl: true,
            alt: true,
            shift: false,
            win: false,
            vk: virtual_key(code).expect("key"),
        },
        id: id.to_owned(),
        description: id.to_owned(),
    }
}

#[test]
fn chords_are_written_as_the_specification_says() {
    let with = |code| trigger(hotkey("a", code).chord);
    for (code, text) in [
        ("Digit1", "CTRL+ALT+1"),
        ("KeyQ", "CTRL+ALT+q"),
        ("Numpad0", "CTRL+ALT+KP_0"),
        ("F1", "CTRL+ALT+F1"),
        ("F24", "CTRL+ALT+F24"),
    ] {
        assert_eq!(with(code).as_deref(), Some(text));
    }
    let chord = Chord {
        ctrl: false,
        alt: false,
        shift: true,
        win: true,
        vk: 0x41,
    };
    assert_eq!(trigger(chord).as_deref(), Some("SHIFT+LOGO+a"));
    assert_eq!(trigger(Chord { vk: 0x0D, ..chord }), None);
}

#[test]
fn the_keys_of_gnome_are_written_as_people_write_them() {
    for (description, shown) in [
        ("Press <Control><Alt>1", "Ctrl+Alt+1"),
        ("Naciśnij <Primary><Shift>F5", "Ctrl+Shift+F5"),
        ("<Super>space", "Super+space"),
        // KDE and anything unknown stay as they are.
        ("Meta+1", "Meta+1"),
        ("Press F9", "Press F9"),
        ("Press <Control>1 or <Alt>2", "Press <Control>1 or <Alt>2"),
        ("Press <Strange>1", "Press <Strange>1"),
        ("Press <Control>", "Press <Control>"),
        ("", ""),
    ] {
        assert_eq!(readable(description), shown);
    }
}

#[test]
fn an_action_is_registered_when_the_system_names_keys_for_it() {
    let shared = Shared {
        wanted: vec![hotkey("a", "Digit1"), hotkey("b", "Digit2"), hotkey("c", "Digit3")],
        assigned: HashMap::from([
            ("a".to_owned(), "  Ctrl+\u{7}Alt+9\n".to_owned()),
            ("b".to_owned(), "\n".to_owned()),
        ]),
        on_change: None,
    };
    let all = shared.registrations();
    assert_eq!(all[0].system_keys.as_deref(), Some("Ctrl+Alt+9"));
    assert!(all[0].registered);
    assert!(!all[1].registered && all[1].system_keys.is_none());
    assert!(!all[2].registered);
    assert_eq!(clean(&"x".repeat(500)).len(), MAX_KEYS_TEXT);
}

/// A portal that binds every shortcut to the same keys, or refuses.
#[derive(Clone, Default)]
struct Portal {
    refuse: bool,
    /// How long a session takes, as on Hyprland while a screen dialog is open.
    wait: Duration,
    binds: Arc<AtomicUsize>,
    owner: Arc<Mutex<Option<String>>>,
    /// The connection whose app the portal knows.
    known: Arc<Mutex<Option<String>>>,
}

/// The part of the portal that is told the app of a connection.
struct Registry(Arc<Mutex<Option<String>>>);

#[zbus::interface(name = "org.freedesktop.host.portal.Registry")]
impl Registry {
    #[allow(unused_variables, reason = "the portal takes options")]
    #[expect(clippy::needless_pass_by_value, reason = "a D-Bus method owns its arguments")]
    fn register(&self, app: &str, options: Options, #[zbus(header)] header: Header<'_>) {
        assert_eq!(app, "pl.moonbasestudio.Bridge");
        *self.0.lock().expect("lock") = header.sender().map(ToString::to_string);
    }
}

type Options = HashMap<String, OwnedVariant>;

fn text(options: &Options, key: &str) -> String {
    let value = options.get(key).expect("the option");
    String::try_from(value.try_clone().expect("clone")).expect("a string")
}

async fn respond(
    connection: &zbus::Connection,
    sender: &str,
    options: &Options,
    code: u32,
    results: HashMap<&str, Variant<'_>>,
) -> OwnedObjectPath {
    let caller = sender.trim_start_matches(':').replace('.', "_");
    let path = format!(
        "/org/freedesktop/portal/desktop/request/{caller}/{}",
        text(options, "handle_token")
    );
    connection
        .emit_signal(
            Some(sender),
            path.as_str(),
            "org.freedesktop.portal.Request",
            "Response",
            &(code, results),
        )
        .await
        .expect("a response");
    ObjectPath::try_from(path).expect("a path").into()
}

#[zbus::interface(name = "org.freedesktop.portal.GlobalShortcuts")]
impl Portal {
    #[zbus(property, name = "version")]
    #[expect(clippy::unused_self, reason = "a D-Bus property is a method")]
    fn version(&self) -> u32 {
        1
    }

    async fn create_session(
        &self,
        options: Options,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] connection: &zbus::Connection,
    ) -> zbus::fdo::Result<OwnedObjectPath> {
        tokio::time::sleep(self.wait).await;
        let sender = header.sender().expect("a sender").to_string();
        if self.known.lock().expect("lock").as_ref() != Some(&sender) {
            return Err(zbus::fdo::Error::AccessDenied("An app id is required".to_owned()));
        }
        *self.owner.lock().expect("lock") = Some(sender.clone());
        let caller = sender.trim_start_matches(':').replace('.', "_");
        let session = format!(
            "/org/freedesktop/portal/desktop/session/{caller}/{}",
            text(&options, "session_handle_token")
        );
        let results = HashMap::from([("session_handle", Variant::from(session))]);
        Ok(respond(connection, &sender, &options, 0, results).await)
    }

    #[allow(unused_variables, reason = "the portal takes a session and a parent window")]
    async fn bind_shortcuts(
        &self,
        session: ObjectPath<'_>,
        shortcuts: Vec<(String, Options)>,
        parent: String,
        options: Options,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] connection: &zbus::Connection,
    ) -> OwnedObjectPath {
        self.binds.fetch_add(1, Ordering::SeqCst);
        let sender = header.sender().expect("a sender").to_string();
        let bound: Vec<(String, HashMap<&str, Variant<'_>>)> = shortcuts
            .into_iter()
            .map(|(id, _)| {
                let info = HashMap::from([
                    ("description", Variant::from("x")),
                    ("trigger_description", Variant::from(format!("Super+{id}"))),
                ]);
                (id, info)
            })
            .collect();
        let results = HashMap::from([("shortcuts", Variant::from(bound))]);
        respond(connection, &sender, &options, u32::from(self.refuse), results).await
    }
}

async fn serve(portal: Portal) -> zbus::Connection {
    let registry = Registry(Arc::clone(&portal.known));
    zbus::connection::Builder::session()
        .serve_at("/org/freedesktop/portal/desktop", registry)
        .serve_at("/org/freedesktop/portal/desktop", portal)
        .name("org.freedesktop.portal.Desktop")
        .build()
        .await
        .expect("connected")
}

async fn until(what: &str, mut check: impl FnMut() -> bool) {
    for _ in 0..300 {
        if check() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("never: {what}");
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a session bus without a portal: just dbus-test"]
async fn the_portal_is_asked_once_per_new_action_and_presses_arrive() {
    let portal = Portal::default();
    let server = serve(portal.clone()).await;
    let (press, presses) = std_mpsc::channel();
    let thread = tokio::task::spawn_blocking(move || {
        PortalThread::start(Box::new(move |index| {
            let _ = press.send(index);
        }))
    })
    .await
    .expect("joined")
    .expect("a portal");

    let list = [hotkey("scene.1", "Digit1"), hotkey("scene.2", "Digit2")];
    let at_once = thread.set(&list);
    assert!(at_once.iter().all(|one| !one.registered), "the answer does not wait");
    until("bound", || thread.current().iter().all(|one| one.registered)).await;
    assert_eq!(thread.current()[1].system_keys.as_deref(), Some("Super+scene.2"));

    // Other keys, another order and fewer actions: no new dialog.
    thread.set(&[hotkey("scene.2", "Digit5")]);
    thread.set(&[hotkey("scene.2", "Digit5"), hotkey("scene.1", "Digit6")]);
    tokio::time::sleep(SETTLE * 2).await;
    assert_eq!(portal.binds.load(Ordering::SeqCst), 1);

    let owner = portal.owner.lock().expect("lock").clone().expect("an owner");
    server
        .emit_signal(
            Some(owner.as_str()),
            "/org/freedesktop/portal/desktop",
            "org.freedesktop.portal.GlobalShortcuts",
            "Activated",
            &(
                ObjectPath::try_from("/a").expect("path"),
                "scene.1",
                1_u64,
                Options::new(),
            ),
        )
        .await
        .expect("pressed");
    let index = tokio::task::spawn_blocking(move || presses.recv_timeout(Duration::from_secs(5)))
        .await
        .expect("joined");
    assert_eq!(index, Ok(1), "the place in the newest list");

    thread.set(&[hotkey("scene.1", "Digit1"), hotkey("orbit.1", "Digit3")]);
    until("asked again", || portal.binds.load(Ordering::SeqCst) == 2).await;
    thread.set(&[]);
    tokio::task::spawn_blocking(move || drop(thread)).await.expect("ended");
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a session bus without a portal: just dbus-test"]
async fn a_refusal_is_not_asked_about_again_until_switched_off_and_on() {
    let portal = Portal {
        refuse: true,
        ..Portal::default()
    };
    let _server = serve(portal.clone()).await;
    let thread = tokio::task::spawn_blocking(|| PortalThread::start(Box::new(|_| {})))
        .await
        .expect("joined")
        .expect("a portal");
    let list = [hotkey("scene.1", "Digit1")];
    thread.set(&list);
    until("asked", || portal.binds.load(Ordering::SeqCst) == 1).await;
    for _ in 0..3 {
        thread.set(&list);
    }
    tokio::time::sleep(SETTLE * 2).await;
    assert_eq!(portal.binds.load(Ordering::SeqCst), 1);
    assert!(!thread.current()[0].registered);
    thread.set(&[]);
    tokio::time::sleep(Duration::from_millis(200)).await;
    thread.set(&list);
    until("asked anew", || portal.binds.load(Ordering::SeqCst) == 2).await;
    tokio::task::spawn_blocking(move || drop(thread)).await.expect("ended");
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a session bus without a portal: just dbus-test"]
async fn a_portal_that_is_busy_with_a_dialog_binds_the_shortcuts_later() {
    let portal = Portal {
        wait: ANSWER_TIMEOUT + Duration::from_secs(1),
        ..Portal::default()
    };
    let _server = serve(portal.clone()).await;
    let thread = tokio::task::spawn_blocking(|| PortalThread::start(Box::new(|_| {})))
        .await
        .expect("joined")
        .expect("a portal");
    thread.set(&[hotkey("scene.1", "Digit1")]);
    tokio::time::sleep(SETTLE + ANSWER_TIMEOUT).await;
    until("bound", || thread.current()[0].registered).await;
    // Switched off while the next session waits: nothing is bound.
    thread.set(&[]);
    tokio::time::sleep(Duration::from_millis(200)).await;
    thread.set(&[hotkey("scene.1", "Digit1")]);
    tokio::time::sleep(SETTLE + Duration::from_millis(500)).await;
    thread.set(&[]);
    tokio::time::sleep(portal.wait).await;
    assert_eq!(portal.binds.load(Ordering::SeqCst), 1);
    tokio::task::spawn_blocking(move || drop(thread)).await.expect("ended");
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a session bus without a portal: just dbus-test"]
async fn a_portal_that_starts_again_gets_the_shortcuts_again_but_not_refused_ones() {
    let first = Portal::default();
    let server = serve(first.clone()).await;
    let thread = tokio::task::spawn_blocking(|| PortalThread::start(Box::new(|_| {})))
        .await
        .expect("joined")
        .expect("a portal");
    thread.set(&[hotkey("scene.1", "Digit1")]);
    until("bound", || thread.current()[0].registered).await;
    server.close().await.expect("the portal ends");

    // The new portal knows no connection, and the user says no this time.
    let second = Portal {
        refuse: true,
        ..Portal::default()
    };
    let server = serve(second.clone()).await;
    until("bound anew", || second.binds.load(Ordering::SeqCst) == 1).await;
    until("refused", || !thread.current()[0].registered).await;
    server.close().await.expect("the portal ends");

    let third = Portal::default();
    let _server = serve(third.clone()).await;
    tokio::time::sleep(SETTLE * 2).await;
    assert_eq!(third.binds.load(Ordering::SeqCst), 0, "a no stays a no");
    assert_eq!(first.binds.load(Ordering::SeqCst), 1);
    tokio::task::spawn_blocking(move || drop(thread)).await.expect("ended");
}
