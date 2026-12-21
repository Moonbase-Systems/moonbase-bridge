//! Global hotkeys: keys that reach Bridge while another program has the focus.
//!
//! The names of the keys and the chords are plain code, tested on every system. Registering them is
//! Windows only (`RegisterHotKey`), on a thread of its own: it does not depend on the tray.

use std::io;

/// Whether this system can register global hotkeys. Only Windows can for now.
#[must_use]
pub const fn can_register_hotkeys() -> bool {
    cfg!(windows)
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

/// The hotkey thread. Dropping it gives every key back to the system.
#[derive(Debug)]
pub struct Hotkeys {
    #[cfg(windows)]
    thread: crate::windows::HotkeyThread,
    /// There is no way to make one here.
    #[cfg(not(windows))]
    never: std::convert::Infallible,
}

impl Hotkeys {
    /// Starts the thread. Nothing is registered yet.
    ///
    /// # Errors
    ///
    /// The thread cannot be started. Other systems than Windows give
    /// [`io::ErrorKind::Unsupported`].
    #[cfg(windows)]
    pub fn start(on_press: OnPress) -> io::Result<Self> {
        Ok(Self {
            thread: crate::windows::HotkeyThread::start(on_press)?,
        })
    }

    /// Starts the thread. Nothing is registered yet.
    ///
    /// # Errors
    ///
    /// The thread cannot be started. Other systems than Windows give
    /// [`io::ErrorKind::Unsupported`].
    #[cfg(not(windows))]
    #[expect(clippy::needless_pass_by_value, reason = "Windows keeps it")]
    pub fn start(on_press: OnPress) -> io::Result<Self> {
        let _ = on_press;
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "global hotkeys are not supported here",
        ))
    }

    /// Replaces the registered chords. One result per chord: `true` when the system accepted it.
    #[cfg(windows)]
    #[must_use]
    pub fn set(&self, chords: &[Chord]) -> Vec<bool> {
        self.thread.set(chords)
    }

    /// Replaces the registered chords. One result per chord: `true` when the system accepted it.
    #[cfg(not(windows))]
    #[must_use]
    pub fn set(&self, _chords: &[Chord]) -> Vec<bool> {
        match self.never {}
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

    #[cfg(not(windows))]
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
        assert_eq!(first.set(&[chord]), [true]);
        let second = Hotkeys::start(Box::new(|_| {})).expect("a thread");
        assert_eq!(second.set(&[chord]), [false]);
        assert_eq!(first.set(&[]), Vec::<bool>::new());
        assert_eq!(second.set(&[chord]), [true]);
    }
}
