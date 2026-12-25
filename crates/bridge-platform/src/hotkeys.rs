//! Global hotkeys: keys that reach Bridge while another program has the focus.
//!
//! The names of the keys and the chords are plain code, tested on every system. Windows registers
//! them with `RegisterHotKey`; Linux asks the `GlobalShortcuts` portal, where the system decides
//! which keys they get. Both use a thread of their own: they do not depend on the tray.

use std::io;

/// Whether this system can register global hotkeys: Windows, and Linux with the
/// `GlobalShortcuts` portal. Linux asks the session bus, once.
#[must_use]
pub fn can_register_hotkeys() -> bool {
    #[cfg(target_os = "linux")]
    {
        crate::linux::hotkeys::available()
    }
    #[cfg(not(target_os = "linux"))]
    {
        cfg!(windows)
    }
}

/// Starts the question of [`can_register_hotkeys`] without waiting for the answer. A start that
/// also waits for other portals calls it first, so the waits run side by side.
pub fn begin_hotkeys_probe() {
    #[cfg(target_os = "linux")]
    crate::linux::hotkeys::begin_probe();
}

/// One key with its modifiers, as the system registers it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[expect(clippy::struct_excessive_bools, reason = "one flag per modifier key")]
pub struct Chord {
    /// Ctrl.
    pub ctrl: bool,
    /// Alt.
    pub alt: bool,
    /// Shift.
    pub shift: bool,
    /// The Windows key.
    pub win: bool,
    /// Virtual-key code, see [`virtual_key`].
    pub vk: u16,
}

const VK_DIGIT_0: u16 = 0x30;
const VK_A: u16 = 0x41;
const VK_NUMPAD_0: u16 = 0x60;
const VK_F1: u16 = 0x70;
const VK_F13: u16 = 0x7C;
const VK_F24: u16 = 0x87;

/// Virtual-key code of a `KeyboardEvent.code` name: `Digit0`…`Digit9`, `KeyA`…`KeyZ`, `F1`…`F24`,
/// `Numpad0`…`Numpad9`. `None` for a name outside this set.
#[must_use]
pub fn virtual_key(code: &str) -> Option<u16> {
    let digit = |rest: &str| match rest.as_bytes() {
        &[byte @ b'0'..=b'9'] => Some(u16::from(byte - b'0')),
        _ => None,
    };
    if let Some(rest) = code.strip_prefix("Digit") {
        return digit(rest).map(|n| VK_DIGIT_0 + n);
    }
    if let Some(rest) = code.strip_prefix("Numpad") {
        return digit(rest).map(|n| VK_NUMPAD_0 + n);
    }
    if let Some(rest) = code.strip_prefix("Key") {
        return match rest.as_bytes() {
            &[byte @ b'A'..=b'Z'] => Some(VK_A + u16::from(byte - b'A')),
            _ => None,
        };
    }
    let rest = code.strip_prefix('F')?;
    // `parse` also takes `+1` and `01`, which are not key names.
    if rest.starts_with(['0', '+']) {
        return None;
    }
    let n: u16 = rest.parse().ok()?;
    (1..=24).contains(&n).then(|| VK_F1 + n - 1)
}

/// `F13`…`F24`: keys no keyboard types with, so a hotkey may use them without a modifier.
#[must_use]
pub fn is_bare_function_key(vk: u16) -> bool {
    (VK_F13..=VK_F24).contains(&vk)
}

/// Called on the hotkey thread with the index of the pressed chord in the list given to
/// [`Hotkeys::set`].
pub type OnPress = Box<dyn Fn(usize) + Send + 'static>;

/// Called on the hotkey thread when [`Hotkeys::current`] changed by itself.
pub type OnChange = Box<dyn Fn() + Send + Sync + 'static>;

/// One hotkey to register.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hotkey {
    /// The keys asked for.
    pub chord: Chord,
    /// Stable name of what the key does. A system that keeps its own assignments knows the hotkey
    /// by it.
    pub id: String,
    /// What the user reads where the system lets them assign keys.
    pub description: String,
}

/// What the system did with one hotkey.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Registration {
    /// The hotkey works. On Linux: the system assigned keys to it, which need not be the ones
    /// asked for.
    pub registered: bool,
    /// The assigned keys in the system's words, for display only. `None` when they are the ones
    /// asked for (Windows) or there are none.
    pub system_keys: Option<String>,
}

/// The hotkey thread. Dropping it gives every key back to the system.
#[derive(Debug)]
pub struct Hotkeys {
    #[cfg(windows)]
    thread: crate::windows::HotkeyThread,
    #[cfg(target_os = "linux")]
    thread: crate::linux::hotkeys::PortalThread,
    /// There is no way to make one here.
    #[cfg(not(any(windows, target_os = "linux")))]
    never: std::convert::Infallible,
}

impl Hotkeys {
    /// Starts the thread. Nothing is registered yet.
    ///
    /// # Errors
    ///
    /// The thread cannot be started, or the system has no hotkeys to give (no portal on Linux).
    /// Other systems give [`io::ErrorKind::Unsupported`].
    #[cfg(any(windows, target_os = "linux"))]
    pub fn start(on_press: OnPress) -> io::Result<Self> {
        #[cfg(windows)]
        let thread = crate::windows::HotkeyThread::start(on_press)?;
        #[cfg(target_os = "linux")]
        let thread = crate::linux::hotkeys::PortalThread::start(on_press)?;
        Ok(Self { thread })
    }

    /// Starts the thread. Nothing is registered yet.
    ///
    /// # Errors
    ///
    /// The thread cannot be started, or the system has no hotkeys to give (no portal on Linux).
    /// Other systems give [`io::ErrorKind::Unsupported`].
    #[cfg(not(any(windows, target_os = "linux")))]
    #[expect(clippy::needless_pass_by_value, reason = "Windows and Linux keep it")]
    pub fn start(on_press: OnPress) -> io::Result<Self> {
        let _ = on_press;
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "global hotkeys are not supported here",
        ))
    }

    /// Replaces the registered hotkeys and returns, per hotkey, what is known now. It does not
    /// wait for the user: on Linux later answers arrive through [`Hotkeys::watch`].
    #[cfg(windows)]
    #[must_use]
    pub fn set(&self, hotkeys: &[Hotkey]) -> Vec<Registration> {
        let chords: Vec<Chord> = hotkeys.iter().map(|hotkey| hotkey.chord).collect();
        let taken = self.thread.set(&chords);
        taken
            .into_iter()
            .map(|registered| Registration {
                registered,
                system_keys: None,
            })
            .collect()
    }

    /// Replaces the registered hotkeys and returns, per hotkey, what is known now. It does not
    /// wait for the user: on Linux later answers arrive through [`Hotkeys::watch`].
    #[cfg(target_os = "linux")]
    #[must_use]
    pub fn set(&self, hotkeys: &[Hotkey]) -> Vec<Registration> {
        self.thread.set(hotkeys)
    }

    /// Replaces the registered hotkeys and returns, per hotkey, what is known now.
    #[cfg(not(any(windows, target_os = "linux")))]
    #[must_use]
    pub fn set(&self, _hotkeys: &[Hotkey]) -> Vec<Registration> {
        match self.never {}
    }

    /// What is known now about the hotkeys of the last [`Hotkeys::set`], on Linux. Windows
    /// answers in full in `set` and never calls [`Hotkeys::watch`].
    #[must_use]
    pub fn current(&self) -> Vec<Registration> {
        #[cfg(target_os = "linux")]
        {
            self.thread.current()
        }
        #[cfg(not(target_os = "linux"))]
        {
            Vec::new()
        }
    }

    /// Calls `on_change` whenever [`Hotkeys::current`] changes by itself. Linux only; it is
    /// also called at once.
    #[cfg_attr(
        not(target_os = "linux"),
        expect(clippy::needless_pass_by_value, clippy::unused_self, reason = "Linux keeps it")
    )]
    pub fn watch(&self, on_change: OnChange) {
        #[cfg(target_os = "linux")]
        self.thread.watch(on_change);
        #[cfg(not(target_os = "linux"))]
        drop(on_change);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_family_of_key_names_has_its_virtual_keys() {
        for (code, vk) in [
            ("Digit0", 0x30),
            ("Digit9", 0x39),
            ("KeyA", 0x41),
            ("KeyZ", 0x5A),
            ("F1", 0x70),
            ("F12", 0x7B),
            ("F13", 0x7C),
            ("F24", 0x87),
            ("Numpad0", 0x60),
            ("Numpad9", 0x69),
        ] {
            assert_eq!(virtual_key(code), Some(vk), "{code}");
        }
    }

    #[test]
    fn names_outside_the_set_have_no_virtual_key() {
        for code in [
            "",
            "Digit",
            "Digit10",
            "DigitA",
            "Key",
            "keya",
            "Keya",
            "KeyAB",
            "F",
            "F0",
            "F01",
            "F+1",
            "F25",
            "f1",
            "Numpad",
            "NumpadAdd",
            "Enter",
            "Space",
        ] {
            assert_eq!(virtual_key(code), None, "{code}");
        }
    }

    #[test]
    fn only_f13_to_f24_may_stand_alone() {
        for code in ["F13", "F18", "F24"] {
            assert!(is_bare_function_key(virtual_key(code).expect("key")), "{code}");
        }
        for code in ["F1", "F12", "Digit1", "KeyA", "Numpad1"] {
            assert!(!is_bare_function_key(virtual_key(code).expect("key")), "{code}");
        }
    }

    #[cfg(not(any(windows, target_os = "linux")))]
    #[test]
    fn other_systems_have_no_hotkeys() {
        assert!(!can_register_hotkeys());
        let error = Hotkeys::start(Box::new(|_| {})).expect_err("not supported");
        assert_eq!(error.kind(), io::ErrorKind::Unsupported);
    }

    /// Starts and stops the thread. Registers nothing.
    #[cfg(windows)]
    #[test]
    fn the_thread_starts_takes_an_empty_list_and_ends() {
        let hotkeys = Hotkeys::start(Box::new(|_| {})).expect("a thread");
        assert!(hotkeys.set(&[]).is_empty());
        let before = std::time::Instant::now();
        drop(hotkeys);
        assert!(before.elapsed() < std::time::Duration::from_secs(2));
    }

    /// Takes a real key from the system for a moment, so only the owner runs it.
    #[cfg(windows)]
    #[test]
    #[ignore = "registers a real hotkey on this computer"]
    fn registers_a_real_hotkey() {
        let chord = Chord {
            ctrl: true,
            alt: true,
            shift: true,
            win: false,
            vk: virtual_key("F24").expect("key"),
        };
        let first = Hotkeys::start(Box::new(|_| {})).expect("a thread");
        let hotkey = Hotkey {
            chord,
            id: "scene.1".to_owned(),
            description: String::new(),
        };
        let taken = |hotkeys: &Hotkeys| hotkeys.set(std::slice::from_ref(&hotkey))[0].registered;
        assert!(taken(&first));
        let second = Hotkeys::start(Box::new(|_| {})).expect("a thread");
        assert!(!taken(&second));
        assert!(first.set(&[]).is_empty());
        assert!(taken(&second));
    }
}
