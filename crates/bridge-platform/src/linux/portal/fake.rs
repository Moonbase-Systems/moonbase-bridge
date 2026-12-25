//! A portal for tests: it answers from a script and counts what it is asked.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};

use super::{Closed, Portal, PortalFailure, PortalInfo, PortalStream, StartRequest, Started, Token, lock};
use crate::PickTarget;

/// What one `start` answers.
#[derive(Debug, Clone)]
pub(in crate::linux) enum Answer {
    /// A session with a new token.
    Start,
    /// A session whose portal says that this was picked, whatever was asked for.
    StartWith(PickTarget),
    /// A session of a portal without tokens.
    StartWithoutToken,
    /// A new token, but no stream.
    NoStream,
    Fail(PortalFailure),
}

/// What one `start` was asked: target, cursor and token.
pub(in crate::linux) type Asked = (PickTarget, bool, Option<String>);

#[derive(Default)]
struct Script {
    answers: VecDeque<Answer>,
    asked: Vec<Asked>,
    sessions: Vec<Arc<Closed>>,
    /// `start` waits while this is set, like a dialog nobody has answered.
    held: bool,
    keeps_cursor: bool,
    issued: usize,
}

#[derive(Default)]
struct Shared {
    script: Mutex<Script>,
    changed: Condvar,
    open: AtomicUsize,
    node: Mutex<u32>,
}

/// Clones share the script.
#[derive(Clone, Default)]
pub(in crate::linux) struct FakePortal(Arc<Shared>);

struct Guard(Arc<Shared>);

impl Drop for Guard {
    fn drop(&mut self) {
        self.0.open.fetch_sub(1, Ordering::SeqCst);
    }
}

impl FakePortal {
    pub(in crate::linux) fn answer(&self, answer: Answer) {
        lock(&self.0.script).answers.push_back(answer);
    }

    /// The node the streams name.
    pub(in crate::linux) fn set_node(&self, node: u32) {
        *lock(&self.0.node) = node;
    }

    pub(in crate::linux) fn asked(&self) -> Vec<Asked> {
        lock(&self.0.script).asked.clone()
    }

    /// Sessions that were started and not closed.
    pub(in crate::linux) fn open_sessions(&self) -> usize {
        self.0.open.load(Ordering::SeqCst)
    }

    /// The system closes the session started `index`th.
    pub(in crate::linux) fn stop_sharing(&self, index: usize) {
        let closed = Arc::clone(&lock(&self.0.script).sessions[index]);
        closed.fire();
    }

    /// Like the portal of Hyprland: a restore ignores the cursor setting. Set it before the first
    /// question.
    pub(in crate::linux) fn keep_cursor(&self) {
        lock(&self.0.script).keeps_cursor = true;
    }

    pub(in crate::linux) fn hold(&self, held: bool) {
        lock(&self.0.script).held = held;
        self.0.changed.notify_all();
    }
}

impl Portal for FakePortal {
    fn probe(&self) -> Result<PortalInfo, PortalFailure> {
        Ok(PortalInfo {
            screen: true,
            window: true,
            keeps_cursor: lock(&self.0.script).keeps_cursor,
        })
    }

    fn start(&self, request: StartRequest) -> Result<Started, PortalFailure> {
        let mut script = lock(&self.0.script);
        script.asked.push((
            request.target,
            request.cursor,
            request.token.map(|token| token.reveal().to_owned()),
        ));
        while script.held {
            script = self.0.changed.wait(script).unwrap();
        }
        let answer = script.answers.pop_front().unwrap_or(Answer::Start);
        if let Answer::Fail(failure) = answer {
            return Err(failure);
        }
        script.issued += 1;
        let token =
            (!matches!(answer, Answer::StartWithoutToken)).then(|| Token::new(format!("token-{}", script.issued)));
        let closed = Arc::new(Closed::default());
        script.sessions.push(Arc::clone(&closed));
        self.0.open.fetch_add(1, Ordering::SeqCst);
        let stream = if matches!(answer, Answer::NoStream) {
            Err(PortalFailure::NoStream)
        } else {
            Ok(PortalStream {
                node: *lock(&self.0.node),
                size: Some((1280, 720)),
                target: match answer {
                    Answer::StartWith(target) => Some(target),
                    _ => None,
                },
                remote: None,
            })
        };
        Ok(Started {
            token,
            stream,
            closed,
            guard: Box::new(Guard(Arc::clone(&self.0))),
        })
    }
}
