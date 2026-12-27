//! The hotkey thread: `RegisterHotKey` without a window.
//!
//! `WM_HOTKEY` arrives in the queue of the thread that registered the key, so registration and the
//! message loop are on the same thread. Commands reach it through a channel, with a posted message
//! as the wake-up.

use std::io;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use windows::Win32::Foundation::{LPARAM, WPARAM};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    HOT_KEY_MODIFIERS, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT, MOD_WIN, RegisterHotKey, UnregisterHotKey,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetMessageW, MSG, PM_NOREMOVE, PeekMessageW, PostThreadMessageW, WM_APP, WM_HOTKEY, WM_QUIT,
};

use crate::hotkeys::{Chord, OnPress};

/// Thread message: a command waits in the channel.
const WM_WAKE: u32 = WM_APP + 1;
/// Longest wait for the thread to report.
const START_TIMEOUT: Duration = Duration::from_secs(5);
/// Longest wait for a registration and for the thread to end.
const REPLY_TIMEOUT: Duration = Duration::from_secs(2);

/// A new list of chords, and where to say which of them the system took.
struct Command {
    chords: Vec<Chord>,
    reply: Sender<Vec<bool>>,
}

/// The running thread.
#[derive(Debug)]
pub(crate) struct HotkeyThread {
    id: u32,
    commands: Sender<Command>,
    /// Closes when the thread ends. The lock only makes the handle shareable between threads.
    done: Mutex<Receiver<()>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl HotkeyThread {
    pub(crate) fn start(on_press: OnPress) -> io::Result<Self> {
        let (commands, inbox) = mpsc::channel::<Command>();
        let (ready, started) = mpsc::channel::<u32>();
        let (done_tx, done) = mpsc::channel::<()>();
        let thread = std::thread::Builder::new().name("hotkeys".to_owned()).spawn(move || {
            // The sender drops when the thread ends, which is the "done" signal.
            let _done = done_tx;
            run(&inbox, &ready, &on_press);
        })?;
        let id = started
            .recv_timeout(START_TIMEOUT)
            .map_err(|_| io::Error::other("the hotkey thread did not report in time"))?;
        Ok(Self {
            id,
            commands,
            done: Mutex::new(done),
            thread: Some(thread),
        })
    }

    pub(crate) fn set(&self, chords: &[Chord]) -> Vec<bool> {
        let (reply, answer) = mpsc::channel();
        let command = Command {
            chords: chords.to_vec(),
            reply,
        };
        let asked = self.commands.send(command).is_ok() && self.post(WM_WAKE);
        if let Some(Ok(registered)) = asked.then(|| answer.recv_timeout(REPLY_TIMEOUT)) {
            return registered;
        }
        tracing::warn!("the hotkey thread does not answer; no hotkey counts as registered");
        vec![false; chords.len()]
    }

    fn post(&self, message: u32) -> bool {
        // SAFETY: plain call with no pointers. A thread that is gone is an error.
        unsafe { PostThreadMessageW(self.id, message, WPARAM(0), LPARAM(0)) }.is_ok()
    }
}

impl Drop for HotkeyThread {
    fn drop(&mut self) {
        self.post(WM_QUIT);
        let done = self.done.get_mut().unwrap_or_else(PoisonError::into_inner);
        if matches!(
            done.recv_timeout(REPLY_TIMEOUT),
            Err(mpsc::RecvTimeoutError::Disconnected)
        ) && let Some(thread) = self.thread.take()
        {
            let _ = thread.join();
        }
    }
}

/// The message loop. Ends on `WM_QUIT` and gives every key back.
fn run(inbox: &Receiver<Command>, ready: &Sender<u32>, on_press: &OnPress) {
    let mut message = MSG::default();
    // SAFETY: `message` is valid for writes. The call makes the queue of this thread, so that a
    // message posted after `ready` is not lost.
    let _ = unsafe { PeekMessageW(&raw mut message, None, 0, 0, PM_NOREMOVE) };
    // SAFETY: plain call.
    if ready.send(unsafe { GetCurrentThreadId() }).is_err() {
        return;
    }
    // How many ids, from 1, may be registered.
    let mut held = 0;
    loop {
        // SAFETY: `message` is valid for writes. No window: the messages of the thread.
        let got = unsafe { GetMessageW(&raw mut message, None, 0, 0) };
        if got.0 <= 0 {
            if got.0 < 0 {
                tracing::error!("the hotkey thread cannot read its messages; the hotkeys are off");
            }
            break;
        }
        match message.message {
            WM_WAKE => {
                while let Ok(command) = inbox.try_recv() {
                    unregister(held);
                    held = command.chords.len();
                    let _ = command.reply.send(register(&command.chords));
                }
            }
            WM_HOTKEY => {
                let Some(index) = message.wParam.0.checked_sub(1) else {
                    continue;
                };
                if catch_unwind(AssertUnwindSafe(|| on_press(index))).is_err() {
                    tracing::error!("handling a global hotkey failed");
                }
            }
            _ => {}
        }
    }
    unregister(held);
}

/// The id of the chord at `index`. The list holds a handful of entries.
fn id_of(index: usize) -> i32 {
    i32::try_from(index + 1).unwrap_or(i32::MAX)
}

fn modifiers(chord: Chord) -> HOT_KEY_MODIFIERS {
    // Holding the keys down is one press.
    let mut modifiers = MOD_NOREPEAT;
    for (held, flag) in [
        (chord.ctrl, MOD_CONTROL),
        (chord.alt, MOD_ALT),
        (chord.shift, MOD_SHIFT),
        (chord.win, MOD_WIN),
    ] {
        if held {
            modifiers |= flag;
        }
    }
    modifiers
}

fn register(chords: &[Chord]) -> Vec<bool> {
    chords
        .iter()
        .enumerate()
        .map(|(index, &chord)| {
            // SAFETY: no window and no pointers: the key belongs to this thread.
            unsafe { RegisterHotKey(None, id_of(index), modifiers(chord), u32::from(chord.vk)) }
                .inspect_err(|error| tracing::debug!(%error, ?chord, "the system did not give the hotkey"))
                .is_ok()
        })
        .collect()
}

fn unregister(count: usize) {
    for index in 0..count {
        // SAFETY: as in `register`. An id that was refused is an error that is ignored.
        let _ = unsafe { UnregisterHotKey(None, id_of(index)) };
    }
}
