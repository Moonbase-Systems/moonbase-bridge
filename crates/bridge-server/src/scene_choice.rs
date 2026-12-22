//! Which scene the scene preview draws. Every connection has its own wish, and there is one
//! `/preview.mjpeg`: it shows the wish set last among the open connections.

use std::sync::{Mutex, PoisonError};

use bridge_contract::SceneId;
use tokio::sync::watch;

use crate::app::ConnectionId;

/// The wishes that name a scene, oldest first.
#[derive(Debug, Default)]
struct Wishes(Vec<(ConnectionId, SceneId)>);

impl Wishes {
    /// Replaces the wish of `connection`, and makes a scene the latest one, also when it is the
    /// same as before.
    fn set(&mut self, connection: ConnectionId, scene: Option<SceneId>) {
        self.0.retain(|(other, _)| *other != connection);
        if let Some(scene) = scene {
            self.0.push((connection, scene));
        }
    }

    fn current(&self) -> Option<&SceneId> {
        self.0.last().map(|(_, scene)| scene)
    }
}

/// The wishes of `preview.setScene`, and the channel the renderer reads the drawn scene from.
#[derive(Debug)]
pub struct SceneChoice {
    wishes: Mutex<Wishes>,
    drawn: watch::Sender<Option<SceneId>>,
}

impl SceneChoice {
    /// No wishes yet. `drawn` gets the scene to draw, or `None`.
    pub fn new(drawn: watch::Sender<Option<SceneId>>) -> Self {
        Self {
            wishes: Mutex::default(),
            drawn,
        }
    }

    /// The wish of one connection. `None` withdraws it, as closing the connection does.
    pub fn set(&self, connection: ConnectionId, scene: Option<SceneId>) {
        // Sent under the lock, so a closing socket and a command cannot publish out of order.
        let mut wishes = self.wishes.lock().unwrap_or_else(PoisonError::into_inner);
        wishes.set(connection, scene);
        self.drawn.send_replace(wishes.current().cloned());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIRST: ConnectionId = ConnectionId(1);
    const SECOND: ConnectionId = ConnectionId(2);

    fn scene(id: &str) -> SceneId {
        SceneId::from(id)
    }

    fn choice() -> (SceneChoice, watch::Receiver<Option<SceneId>>) {
        let (drawn, seen) = watch::channel(None);
        (SceneChoice::new(drawn), seen)
    }

    #[test]
    fn one_connection_chooses_and_withdraws() {
        let (choice, seen) = choice();
        choice.set(FIRST, Some(scene("a")));
        assert_eq!(*seen.borrow(), Some(scene("a")));
        choice.set(FIRST, Some(scene("b")));
        assert_eq!(*seen.borrow(), Some(scene("b")));
        choice.set(FIRST, None);
        assert_eq!(*seen.borrow(), None);
    }

    #[test]
    fn the_later_wish_wins_and_withdrawing_it_returns_the_earlier_one() {
        let (choice, seen) = choice();
        choice.set(FIRST, Some(scene("a")));
        choice.set(SECOND, Some(scene("b")));
        assert_eq!(*seen.borrow(), Some(scene("b")));
        choice.set(SECOND, None);
        assert_eq!(*seen.borrow(), Some(scene("a")));
    }

    #[test]
    fn withdrawing_a_wish_that_is_not_drawn_changes_nothing() {
        let (choice, seen) = choice();
        choice.set(FIRST, Some(scene("a")));
        choice.set(SECOND, None);
        assert_eq!(*seen.borrow(), Some(scene("a")));
    }

    #[test]
    fn no_wishes_left_is_no_scene() {
        let (choice, seen) = choice();
        choice.set(FIRST, Some(scene("a")));
        choice.set(SECOND, Some(scene("b")));
        choice.set(FIRST, None);
        choice.set(SECOND, None);
        assert_eq!(*seen.borrow(), None);
    }

    #[test]
    fn setting_the_same_scene_again_makes_it_the_latest() {
        let (choice, seen) = choice();
        choice.set(FIRST, Some(scene("a")));
        choice.set(SECOND, Some(scene("b")));
        choice.set(FIRST, Some(scene("a")));
        assert_eq!(*seen.borrow(), Some(scene("a")));
    }
}
