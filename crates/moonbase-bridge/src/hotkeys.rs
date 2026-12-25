//! The global hotkeys for the scenes (`hotkeys.set`, `hotkeys.state`).
//!
//! Bridge is the source of truth: the list lives in a file of its own, so the keys work after a
//! restart and without Studio. A binding names an action (`scene.3`, `orbit.1`), never a scene: the
//! number is counted in the loaded project at the moment of the press.
//!
//! The hotkey thread only sends the index of the pressed key over a channel. The `hotkey-press`
//! thread does the rest, so the message loop never waits for a lock of the session or the director.

use std::io::Write as _;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};

use bridge_contract::{
    ErrorCode, ErrorPayload, HotkeyBinding, HotkeyBindingState, HotkeyKeys, HotkeyModifier, HotkeysSet,
    HotkeysStatePayload, SceneId,
};
use bridge_director::SceneKeys;
use bridge_platform::{Chord, Hotkey, OnChange, Registration};
use bridge_project::Project;
use bridge_session::ProgramView;
use tokio::sync::watch;

/// What registers the keys: the hotkey thread of the system, or a fake in tests.
pub(crate) trait Registrar: Send + Sync {
    /// Replaces the registered hotkeys. One answer per hotkey, as far as it is known now.
    fn set(&self, hotkeys: &[Hotkey]) -> Vec<Registration>;

    /// The newest answers for the last list.
    fn current(&self) -> Vec<Registration> {
        Vec::new()
    }

    /// Calls `on_change` when [`Registrar::current`] changes by itself, where that can happen.
    fn watch(&self, _on_change: OnChange) {}
}

impl Registrar for bridge_platform::Hotkeys {
    fn set(&self, hotkeys: &[Hotkey]) -> Vec<Registration> {
        Self::set(self, hotkeys)
    }

    fn current(&self) -> Vec<Registration> {
        Self::current(self)
    }

    fn watch(&self, on_change: OnChange) {
        Self::watch(self, on_change);
    }
}

/// What the user reads where the system lets them assign keys (Linux).
fn description(action: &str) -> String {
    #[cfg(target_os = "linux")]
    let polish = bridge_tray::linux::language::from_env() == bridge_tray::api::Language::Polish;
    #[cfg(not(target_os = "linux"))]
    let polish = false;
    match (action.split_once('.'), polish) {
        (Some(("scene", n)), true) => format!("Scena reżysera {n}"),
        (Some(("scene", n)), false) => format!("Director scene {n}"),
        (Some((_, n)), true) => format!("Scena orbity {n}"),
        (Some((_, n)), false) => format!("Orbit scene {n}"),
        (None, _) => action.to_owned(),
    }
}

/// Sends `hotkeys.state` to every Studio connection.
pub(crate) type Publish = Arc<dyn Fn(HotkeysStatePayload) + Send + Sync>;

/// What one hotkey does: a scene of the director or of the orbit, counted from 1.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct Action {
    pub(crate) orbit: bool,
    pub(crate) n: usize,
}

impl Action {
    /// `scene.1`…`scene.9` and `orbit.1`…`orbit.9`.
    fn parse(name: &str) -> Option<Self> {
        let (group, number) = name.split_once('.')?;
        let orbit = match group {
            "scene" => false,
            "orbit" => true,
            _ => return None,
        };
        match number.as_bytes() {
            &[digit @ b'1'..=b'9'] => Some(Self {
                orbit,
                n: usize::from(digit - b'0'),
            }),
            _ => None,
        }
    }
}

/// The list before the first `hotkeys.set`: `Ctrl+Alt+1…9` for the director's scenes and
/// `Ctrl+Alt+Shift+1…9` for the others.
pub(crate) fn default_bindings() -> Vec<HotkeyBinding> {
    use HotkeyModifier::{Alt, Ctrl, Shift};
    [("scene", vec![Ctrl, Alt]), ("orbit", vec![Ctrl, Alt, Shift])]
        .into_iter()
        .flat_map(|(group, modifiers)| {
            (1..=9).map(move |n| HotkeyBinding {
                action: format!("{group}.{n}"),
                keys: HotkeyKeys {
                    modifiers: modifiers.clone(),
                    code: format!("Digit{n}"),
                },
            })
        })
        .collect()
}

fn invalid(reason: &str, message: String) -> ErrorPayload {
    failure(ErrorCode::InvalidPayload, reason, message)
}

fn failure(code: ErrorCode, reason: &str, message: String) -> ErrorPayload {
    ErrorPayload {
        code,
        message,
        details: Some([("reason".to_owned(), reason.into())].into_iter().collect()),
    }
}

/// Checks a list and turns it into what the system registers, in the same order.
pub(crate) fn validate(set: &HotkeysSet) -> Result<Vec<(Action, Chord)>, ErrorPayload> {
    let mut checked: Vec<(Action, Chord)> = Vec::with_capacity(set.bindings.len());
    for HotkeyBinding { action: name, keys } in &set.bindings {
        let action =
            Action::parse(name).ok_or_else(|| invalid("unknown_action", format!("unknown action '{name}'")))?;
        if checked.iter().any(|(seen, _)| *seen == action) {
            return Err(invalid("duplicate_action", format!("'{name}' is listed twice")));
        }
        let vk = bridge_platform::virtual_key(&keys.code)
            .ok_or_else(|| invalid("unknown_key", format!("'{name}': unknown key '{}'", keys.code)))?;
        let has = |modifier| keys.modifiers.contains(&modifier);
        let chord = Chord {
            ctrl: has(HotkeyModifier::Ctrl),
            alt: has(HotkeyModifier::Alt),
            shift: has(HotkeyModifier::Shift),
            win: has(HotkeyModifier::Win),
            vk,
        };
        // A bare key or Shift alone would take typing away from the whole computer.
        if !(chord.ctrl || chord.alt || chord.win || bridge_platform::is_bare_function_key(vk)) {
            return Err(invalid(
                "needs_modifier",
                format!("'{name}' needs ctrl, alt or win with '{}'", keys.code),
            ));
        }
        if checked.iter().any(|(_, seen)| *seen == chord) {
            return Err(invalid(
                "duplicate_keys",
                format!("'{name}' has the keys of another action"),
            ));
        }
        checked.push((action, chord));
    }
    Ok(checked)
}

fn disabled_defaults() -> HotkeysSet {
    HotkeysSet {
        enabled: false,
        bindings: default_bindings(),
    }
}

/// The stored list. Without a file, or with one that cannot be used, the default one, off.
pub(crate) fn load(path: &Path) -> HotkeysSet {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return disabled_defaults(),
        Err(error) => {
            tracing::warn!(%error, file = %path.display(), "cannot read the hotkeys; they are off");
            return disabled_defaults();
        }
    };
    let stored: Result<HotkeysSet, String> = serde_json::from_str(&text)
        .map_err(|error| error.to_string())
        .and_then(|stored| validate(&stored).map_err(|error| error.message).map(|_| stored));
    stored.unwrap_or_else(|error| {
        tracing::warn!(error, file = %path.display(), "the hotkeys file is not usable; the hotkeys are off");
        disabled_defaults()
    })
}

/// Writes the list: a `.part` file first, so a crash leaves the old one whole.
pub(crate) fn save(path: &Path, stored: &HotkeysSet) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut part = path.as_os_str().to_owned();
    part.push(".part");
    let part = PathBuf::from(part);
    let mut file = std::fs::File::create(&part)?;
    file.write_all(&serde_json::to_vec_pretty(stored)?)?;
    file.sync_all()?;
    drop(file);
    std::fs::rename(&part, path)
}

struct State {
    stored: HotkeysSet,
    /// One per stored binding.
    registrations: Vec<Registration>,
    /// Bridge is exiting: nothing is registered any more.
    closed: bool,
}

struct Inner {
    state: Mutex<State>,
    registrar: Arc<dyn Registrar>,
    publish: Publish,
    path: PathBuf,
}

/// The hotkeys of this Bridge. A cheap handle.
#[derive(Clone)]
pub(crate) struct HotkeysService {
    inner: Arc<Inner>,
}

impl HotkeysService {
    /// Reads the file and registers the keys when they are on.
    pub(crate) fn start(path: PathBuf, registrar: Arc<dyn Registrar>, publish: Publish) -> Self {
        let service = Self {
            inner: Arc::new(Inner {
                state: Mutex::new(State {
                    stored: load(&path),
                    registrations: Vec::new(),
                    closed: false,
                }),
                registrar,
                publish,
                path,
            }),
        };
        service.register(&mut service.lock());
        // Held weakly: the service owns the registrar, which keeps this.
        let weak = Arc::downgrade(&service.inner);
        service.inner.registrar.watch(Box::new(move || {
            if let Some(inner) = weak.upgrade() {
                (HotkeysService { inner }).refresh();
            }
        }));
        service
    }

    /// Takes what the system says now and tells Studio when that is news.
    fn refresh(&self) {
        let mut state = self.lock();
        if state.closed {
            return;
        }
        let mut registrations = self.inner.registrar.current();
        registrations.resize(state.stored.bindings.len(), Registration::default());
        if registrations != state.registrations {
            state.registrations = registrations;
            self.publish(&state);
        }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.inner.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn register(&self, state: &mut State) {
        let hotkeys: Vec<Hotkey> = if state.stored.enabled && !state.closed {
            // The list was checked when it came in.
            validate(&state.stored)
                .map(|checked| {
                    checked
                        .into_iter()
                        .zip(&state.stored.bindings)
                        .map(|((_, chord), binding)| Hotkey {
                            chord,
                            id: binding.action.clone(),
                            description: description(&binding.action),
                        })
                        .collect()
                })
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        let mut registrations = self.inner.registrar.set(&hotkeys);
        let registered = registrations.iter().filter(|one| one.registered).count();
        if !hotkeys.is_empty() {
            tracing::info!(hotkeys = hotkeys.len(), registered, "global hotkeys set");
        }
        registrations.resize(state.stored.bindings.len(), Registration::default());
        state.registrations = registrations;
    }

    /// Published under the lock, so an older state is never sent after a newer one.
    fn publish(&self, state: &State) {
        let bindings = state
            .stored
            .bindings
            .iter()
            .zip(&state.registrations)
            .map(|(binding, registration)| HotkeyBindingState {
                action: binding.action.clone(),
                keys: binding.keys.clone(),
                registered: registration.registered,
                system_keys: registration.system_keys.clone(),
            })
            .collect();
        (self.inner.publish)(HotkeysStatePayload {
            enabled: state.stored.enabled,
            bindings,
        });
    }

    /// `hotkeys.set`: checks, registers, stores and tells Studio.
    pub(crate) fn set(&self, payload: &HotkeysSet) -> Result<(), ErrorPayload> {
        validate(payload)?;
        let mut state = self.lock();
        state.stored = payload.clone();
        self.register(&mut state);
        let saved = save(&self.inner.path, &state.stored);
        self.publish(&state);
        saved.map_err(|error| {
            tracing::error!(%error, file = %self.inner.path.display(), "cannot store the hotkeys");
            failure(
                ErrorCode::Internal,
                "hotkeys_not_saved",
                format!("the hotkeys work until Bridge stops, but cannot be stored: {error}"),
            )
        })
    }

    /// The newest state again, after a handshake.
    pub(crate) fn repeat(&self) {
        self.publish(&self.lock());
    }

    /// What the key at `index` of the registered list does. `None` while the hotkeys are off.
    pub(crate) fn action_at(&self, index: usize) -> Option<Action> {
        let state = self.lock();
        if !state.stored.enabled || state.closed {
            return None;
        }
        Action::parse(&state.stored.bindings.get(index)?.action)
    }

    /// Gives the keys back to the system, so a Bridge started next can take them.
    pub(crate) fn close(&self) {
        let mut state = self.lock();
        state.closed = true;
        self.register(&mut state);
    }
}

/// What one press does: switches to the scene behind the number in the loaded project. Without a
/// project or such a scene, nothing.
pub(crate) fn press(
    action: Action,
    project: Option<&Project>,
    switch: impl FnOnce(&SceneId) -> Result<(), ErrorPayload>,
) {
    let scene = project.and_then(|project| SceneKeys::from_project(project).scene(action.orbit, action.n).cloned());
    let Some(scene) = scene else {
        tracing::debug!(
            orbit = action.orbit,
            n = action.n,
            "a global hotkey without a scene behind it"
        );
        return;
    };
    match switch(&scene) {
        Ok(()) => tracing::info!(scene = %scene, "a global hotkey switches Program"),
        Err(error) => tracing::info!(scene = %scene, ?error, "a global hotkey could not switch Program"),
    }
}

/// Starts the thread that acts on the presses. It ends when the hotkey thread does: it holds the
/// service only weakly, so it does not keep that thread alive.
pub(crate) fn listen(
    presses: Receiver<usize>,
    service: &HotkeysService,
    program: watch::Receiver<ProgramView>,
    switch: impl Fn(&SceneId) -> Result<(), ErrorPayload> + Send + 'static,
) -> std::io::Result<()> {
    let service: Weak<Inner> = Arc::downgrade(&service.inner);
    std::thread::Builder::new()
        .name("hotkey-press".to_owned())
        .spawn(move || {
            while let Ok(index) = presses.recv() {
                let Some(inner) = service.upgrade() else {
                    break;
                };
                let Some(action) = (HotkeysService { inner }).action_at(index) else {
                    continue;
                };
                // Released before the switch: the renderer must not wait for this thread.
                let project = program.borrow().project.clone();
                let handled = catch_unwind(AssertUnwindSafe(|| {
                    press(action, project.as_ref().map(|loaded| &loaded.project), &switch);
                }));
                if handled.is_err() {
                    tracing::error!("handling a global hotkey failed");
                }
            }
        })
        .map(drop)
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;
    use std::time::Duration;

    use bridge_contract::ProjectBlob;
    use bridge_session::{LoadedProject, ProgramView};
    use serde_json::Value;

    use super::*;

    /// Takes every chord except the ones at `refuse`, and keeps what it was asked.
    #[derive(Default)]
    struct Fake {
        refuse: Vec<usize>,
        calls: Mutex<Vec<Vec<Chord>>>,
        later: Mutex<Vec<Registration>>,
        watcher: Mutex<Option<OnChange>>,
    }

    impl Registrar for Fake {
        fn set(&self, hotkeys: &[Hotkey]) -> Vec<Registration> {
            let chords = hotkeys.iter().map(|hotkey| hotkey.chord).collect();
            self.calls.lock().unwrap().push(chords);
            (0..hotkeys.len())
                .map(|at| Registration {
                    registered: !self.refuse.contains(&at),
                    system_keys: None,
                })
                .collect()
        }

        fn current(&self) -> Vec<Registration> {
            self.later.lock().unwrap().clone()
        }

        fn watch(&self, on_change: OnChange) {
            *self.watcher.lock().unwrap() = Some(on_change);
        }
    }

    type Published = Arc<Mutex<Vec<HotkeysStatePayload>>>;

    fn start(path: &Path, fake: &Arc<Fake>) -> (HotkeysService, Published) {
        let published = Published::default();
        let seen = Arc::clone(&published);
        let publish: Publish = Arc::new(move |payload| seen.lock().unwrap().push(payload));
        let service = HotkeysService::start(path.to_owned(), Arc::clone(fake) as Arc<dyn Registrar>, publish);
        (service, published)
    }

    fn binding(action: &str, modifiers: &[HotkeyModifier], code: &str) -> HotkeyBinding {
        HotkeyBinding {
            action: action.to_owned(),
            keys: HotkeyKeys {
                modifiers: modifiers.to_vec(),
                code: code.to_owned(),
            },
        }
    }

    fn list(enabled: bool, bindings: Vec<HotkeyBinding>) -> HotkeysSet {
        HotkeysSet { enabled, bindings }
    }

    fn reason(set: &HotkeysSet) -> Value {
        let error = validate(set).expect_err("refused");
        assert_eq!(error.code, ErrorCode::InvalidPayload);
        error.details.expect("details")["reason"].clone()
    }

    #[test]
    fn each_reason_to_refuse_a_list() {
        use HotkeyModifier::{Alt, Ctrl, Shift, Win};
        for action in ["scene.0", "scene.10", "orbit", "scene.01", "program.1", ""] {
            let set = list(true, vec![binding(action, &[Ctrl], "Digit1")]);
            assert_eq!(reason(&set), "unknown_action", "{action}");
        }
        let set = list(true, vec![binding("scene.1", &[Ctrl], "Enter")]);
        assert_eq!(reason(&set), "unknown_key");
        let set = list(
            true,
            vec![
                binding("scene.1", &[Ctrl], "Digit1"),
                binding("scene.1", &[Ctrl], "Digit2"),
            ],
        );
        assert_eq!(reason(&set), "duplicate_action");
        // The order of the modifiers and a repeated one make no other chord.
        let set = list(
            true,
            vec![
                binding("scene.1", &[Ctrl, Alt], "Digit1"),
                binding("orbit.1", &[Alt, Ctrl, Alt], "Digit1"),
            ],
        );
        assert_eq!(reason(&set), "duplicate_keys");
        for modifiers in [&[][..], &[Shift][..]] {
            for code in ["Digit1", "KeyA", "F12", "Numpad1"] {
                let set = list(false, vec![binding("scene.1", modifiers, code)]);
                assert_eq!(reason(&set), "needs_modifier", "{modifiers:?} {code}");
            }
        }
        for good in [
            binding("scene.1", &[], "F13"),
            binding("scene.1", &[Shift], "F24"),
            binding("scene.1", &[Win], "KeyA"),
            binding("scene.1", &[Alt], "Numpad0"),
        ] {
            assert!(validate(&list(true, vec![good.clone()])).is_ok(), "{good:?}");
        }
        assert!(validate(&list(true, Vec::new())).is_ok());
    }

    #[test]
    fn the_default_list_is_valid_and_has_both_groups() {
        let checked = validate(&disabled_defaults()).expect("valid");
        assert_eq!(checked.len(), 18);
        assert_eq!(checked[0].0, Action { orbit: false, n: 1 });
        assert_eq!(checked[17].0, Action { orbit: true, n: 9 });
        assert!(checked[0].1.ctrl && checked[0].1.alt && !checked[0].1.shift);
        assert!(checked[9].1.shift);
    }

    /// Studio reads this example to check its own copy of the defaults.
    #[test]
    fn the_default_list_is_the_one_of_the_contract_example() {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../bridge-contract/tests/examples/hotkeys-state-default.json");
        let example: Value = serde_json::from_str(&std::fs::read_to_string(path).expect("example")).expect("json");
        let dir = tempfile::tempdir().expect("temp dir");
        let fake = Arc::new(Fake::default());
        let (service, published) = start(&dir.path().join("hotkeys.json"), &fake);
        service.repeat();
        let frame = bridge_contract::ServerFrame::HotkeysState {
            payload: published.lock().unwrap()[0].clone(),
        };
        assert_eq!(serde_json::to_value(frame).expect("frame"), example);
    }

    #[test]
    fn a_missing_or_broken_file_gives_the_defaults_off() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("hotkeys.json");
        assert_eq!(load(&path), disabled_defaults());
        for text in [
            "not json",
            "{}",
            r#"{"enabled":true,"bindings":[{"action":"scene.1","keys":{"modifiers":[],"code":"Digit1"}}]}"#,
        ] {
            std::fs::write(&path, text).expect("write");
            assert_eq!(load(&path), disabled_defaults(), "{text}");
        }
    }

    #[test]
    fn a_saved_list_reads_back() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("new").join("hotkeys.json");
        let stored = list(true, vec![binding("orbit.2", &[HotkeyModifier::Win], "KeyQ")]);
        save(&path, &stored).expect("saved");
        assert_eq!(load(&path), stored);
        // Over an existing file, and without the part file left behind.
        save(&path, &disabled_defaults()).expect("saved again");
        assert_eq!(load(&path), disabled_defaults());
        assert_eq!(
            std::fs::read_dir(path.parent().expect("parent")).expect("dir").count(),
            1
        );
    }

    #[test]
    fn set_registers_stores_and_publishes() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("hotkeys.json");
        let fake = Arc::new(Fake {
            refuse: vec![1],
            ..Fake::default()
        });
        let (service, published) = start(&path, &fake);
        // Off at start: nothing is taken from the system.
        assert_eq!(*fake.calls.lock().unwrap(), [Vec::new()]);

        let all = list(true, default_bindings());
        service.set(&all).expect("accepted");
        let state = published.lock().unwrap().last().cloned().expect("published");
        assert!(state.enabled);
        let registered: Vec<bool> = state.bindings.iter().map(|binding| binding.registered).collect();
        assert_eq!(registered[..3], [true, false, true]);
        assert_eq!(registered.len(), 18);
        assert_eq!(load(&path), all);
        service.repeat();
        assert_eq!(published.lock().unwrap().last(), Some(&state));

        // Off: an empty list to the system, and nothing registered.
        service.set(&list(false, default_bindings())).expect("accepted");
        assert_eq!(fake.calls.lock().unwrap().last(), Some(&Vec::new()));
        let state = published.lock().unwrap().last().cloned().expect("published");
        assert!(!state.enabled && state.bindings.iter().all(|binding| !binding.registered));
    }

    #[test]
    fn a_stored_list_that_is_on_is_registered_at_start() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("hotkeys.json");
        save(&path, &list(true, default_bindings())).expect("saved");
        let fake = Arc::new(Fake::default());
        let (service, _) = start(&path, &fake);
        assert_eq!(fake.calls.lock().unwrap()[0].len(), 18);
        assert_eq!(service.action_at(9), Some(Action { orbit: true, n: 1 }));
        assert_eq!(service.action_at(18), None);
    }

    #[test]
    fn a_refused_list_changes_nothing() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("hotkeys.json");
        let fake = Arc::new(Fake::default());
        let (service, published) = start(&path, &fake);
        assert!(
            service
                .set(&list(true, vec![binding("scene.1", &[], "Digit1")]))
                .is_err()
        );
        assert_eq!(fake.calls.lock().unwrap().len(), 1);
        assert!(published.lock().unwrap().is_empty());
        assert!(!path.exists());
    }

    #[test]
    fn a_file_that_cannot_be_written_keeps_the_hotkeys_until_the_exit() {
        let dir = tempfile::tempdir().expect("temp dir");
        let file = dir.path().join("not-a-folder");
        std::fs::write(&file, b"x").expect("file");
        let fake = Arc::new(Fake::default());
        let (service, published) = start(&file.join("hotkeys.json"), &fake);
        let error = service.set(&list(true, default_bindings())).expect_err("not saved");
        assert_eq!(error.code, ErrorCode::Internal);
        assert_eq!(error.details.expect("details")["reason"], "hotkeys_not_saved");
        assert_eq!(fake.calls.lock().unwrap().last().map(Vec::len), Some(18));
        assert!(published.lock().unwrap().last().is_some_and(|state| state.enabled));
    }

    #[test]
    fn a_later_answer_of_the_system_is_published_once() {
        let dir = tempfile::tempdir().expect("temp dir");
        let fake = Arc::new(Fake {
            refuse: vec![0],
            ..Fake::default()
        });
        let (service, published) = start(&dir.path().join("hotkeys.json"), &fake);
        service
            .set(&list(true, vec![binding("scene.1", &[HotkeyModifier::Ctrl], "Digit1")]))
            .expect("accepted");
        assert!(!published.lock().unwrap()[0].bindings[0].registered);
        *fake.later.lock().unwrap() = vec![Registration {
            registered: true,
            system_keys: Some("Super+1".to_owned()),
        }];
        let changed = fake.watcher.lock().unwrap().take().expect("watching");
        changed();
        changed();
        let states = published.lock().unwrap();
        assert_eq!(states.len(), 2);
        assert!(states[1].bindings[0].registered);
        assert_eq!(states[1].bindings[0].system_keys.as_deref(), Some("Super+1"));
    }

    #[test]
    fn close_gives_the_keys_back_for_good() {
        let dir = tempfile::tempdir().expect("temp dir");
        let fake = Arc::new(Fake::default());
        let (service, _) = start(&dir.path().join("hotkeys.json"), &fake);
        service.set(&list(true, default_bindings())).expect("accepted");
        service.close();
        assert_eq!(fake.calls.lock().unwrap().last(), Some(&Vec::new()));
        assert_eq!(service.action_at(0), None);
        service.set(&list(true, default_bindings())).expect("accepted");
        assert_eq!(fake.calls.lock().unwrap().last(), Some(&Vec::new()));
    }

    fn studio_room() -> LoadedProject {
        let path =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../bridge-project/tests/fixtures/studio/studio-room.json");
        let value: Value = serde_json::from_str(&std::fs::read_to_string(path).expect("fixture")).expect("json");
        let Value::Object(map) = value else {
            panic!("not an object")
        };
        let parsed = bridge_project::parse(&ProjectBlob(map)).expect("parses");
        LoadedProject {
            revision: 1,
            project: parsed.project,
            issues: parsed.issues,
        }
    }

    /// The id of the scene a press switches to.
    fn switched(action: Action, project: Option<&Project>) -> Option<String> {
        let mut to = None;
        press(action, project, |scene| {
            to = Some(scene.to_string());
            Ok(())
        });
        to
    }

    #[test]
    fn a_press_switches_to_the_scene_behind_the_number() {
        let loaded = studio_room();
        let project = Some(&loaded.project);
        let id = |n| Some(format!("00000000-0000-4000-8000-{n:012}"));
        assert_eq!(switched(Action { orbit: false, n: 2 }, project), id(3));
        assert_eq!(switched(Action { orbit: true, n: 1 }, project), id(5));
        assert_eq!(switched(Action { orbit: false, n: 9 }, project), None);
        assert_eq!(switched(Action { orbit: false, n: 1 }, None), None);
    }

    #[test]
    fn the_press_thread_acts_on_the_list_and_ends_with_the_channel() {
        let dir = tempfile::tempdir().expect("temp dir");
        let fake = Arc::new(Fake::default());
        let (service, _) = start(&dir.path().join("hotkeys.json"), &fake);
        service.set(&list(true, default_bindings())).expect("accepted");
        let (_program, view) = watch::channel(ProgramView {
            project: Some(Arc::new(studio_room())),
            scene_id: None,
        });
        let (press, presses) = mpsc::channel();
        let (switched, seen) = mpsc::channel();
        listen(presses, &service, view, move |scene| {
            let _ = switched.send(scene.to_string());
            Ok(())
        })
        .expect("a thread");
        // `scene.9` has no scene, `scene.1` has one.
        press.send(8).expect("sent");
        press.send(0).expect("sent");
        let wait = Duration::from_secs(5);
        assert_eq!(
            seen.recv_timeout(wait).expect("switched"),
            "00000000-0000-4000-8000-000000000002"
        );
        drop(press);
        assert_eq!(seen.recv_timeout(wait), Err(mpsc::RecvTimeoutError::Disconnected));
    }
}
