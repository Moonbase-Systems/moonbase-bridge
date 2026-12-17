//! What the operator does to a film, and what a film session reports back.
//!
//! The holds live once, in the [`SourceManager`](crate::SourceManager), keyed by the film: a
//! [`VideoKey`](crate::VideoKey) without `sound`. Every session of the film reads them from its
//! [`FilmShared`], which sits in its [`LiveSink`](crate::LiveSink). The session reports that the
//! film ended in the same place, with one atomic, so the decoder thread never waits for anyone.

use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};

/// What `media.control` asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FilmAction {
    /// Go on from where the film is. An ended film starts again (the manager sends `Restart`).
    Play,
    /// Freeze the picture and the sound.
    Pause,
    /// Back to the first frame, held there.
    Stop,
    /// From the beginning, playing.
    Restart,
}

/// How the operator holds a film.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FilmHold {
    /// Frozen where it was.
    Paused,
    /// At the first frame, frozen.
    Stopped,
}

/// What a film that does not play is doing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FilmState {
    /// Held by the operator.
    Held(FilmHold),
    /// It reached its end and holds the last frame.
    Ended,
}

const NONE: u8 = 0;
const PAUSED: u8 = 1;
const STOPPED: u8 = 2;

/// What the manager and the sessions of one film share. All of it is atomic, so the manager can
/// write it with its lock held and a decoder can read it in the middle of a frame.
#[derive(Debug, Default)]
pub struct FilmShared {
    hold: AtomicU8,
    ended: AtomicBool,
    from_start: AtomicBool,
}

impl FilmShared {
    /// How the operator holds the film, `None` while it plays.
    pub fn hold(&self) -> Option<FilmHold> {
        match self.hold.load(Ordering::Acquire) {
            PAUSED => Some(FilmHold::Paused),
            STOPPED => Some(FilmHold::Stopped),
            _ => None,
        }
    }

    /// Set by the manager.
    pub fn set_hold(&self, hold: Option<FilmHold>) {
        let value = match hold {
            None => NONE,
            Some(FilmHold::Paused) => PAUSED,
            Some(FilmHold::Stopped) => STOPPED,
        };
        self.hold.store(value, Ordering::Release);
    }

    /// The film played to its end and holds its last frame. Set by the session.
    pub fn ended(&self) -> bool {
        self.ended.load(Ordering::Acquire)
    }

    /// Set by the session when the film ends, and when it starts over.
    pub fn set_ended(&self, ended: bool) {
        self.ended.store(ended, Ordering::Release);
    }

    /// The session is to forget where the film stopped and start at the first frame. Set by the
    /// manager for a session that is not open to be told directly.
    pub fn set_from_start(&self, from_start: bool) {
        self.from_start.store(from_start, Ordering::Release);
    }

    /// Whether [`set_from_start`](Self::set_from_start) is pending.
    pub fn from_start(&self) -> bool {
        self.from_start.load(Ordering::Acquire)
    }

    /// Reads and clears the request to start at the first frame.
    pub fn take_from_start(&self) -> bool {
        self.from_start.swap(false, Ordering::AcqRel)
    }
}
