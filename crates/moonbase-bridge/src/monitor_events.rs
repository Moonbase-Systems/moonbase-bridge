//! The newest `monitor.state`, kept for a Studio that connects later.
//!
//! Bridge sends `monitor.state` on every change. The snapshot of a handshake does not carry it,
//! so without this a tab that connects while the monitor is `failed` would not hear why its
//! headphones are silent.

use std::sync::{Arc, Mutex, MutexGuard};

use bridge_contract::{MonitorStatePayload, ServerFrame};
use bridge_server::Publisher;

/// The newest monitor state. Clones share it.
#[derive(Clone, Default)]
pub(crate) struct LastMonitor(Arc<Mutex<Option<MonitorStatePayload>>>);

impl LastMonitor {
    fn lock(&self) -> MutexGuard<'_, Option<MonitorStatePayload>> {
        self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Records `payload` and sends it, under one lock, so a snapshot never sees one without the
    /// other.
    pub(crate) fn publish(&self, publisher: &Publisher, payload: MonitorStatePayload) {
        let mut last = self.lock();
        publisher.publish(&ServerFrame::MonitorState {
            payload: payload.clone(),
        });
        *last = Some(payload);
    }

    /// Sends the newest state again, if there is one.
    pub(crate) fn repeat(&self, publisher: &Publisher) {
        if let Some(payload) = self.newest() {
            publisher.publish(&ServerFrame::MonitorState { payload });
        }
    }

    fn newest(&self) -> Option<MonitorStatePayload> {
        self.lock().clone()
    }
}

#[cfg(test)]
mod tests {
    use bridge_contract::MonitorState;

    use super::*;

    fn payload(state: MonitorState) -> MonitorStatePayload {
        MonitorStatePayload {
            state,
            device_id: None,
            code: None,
            message: None,
            echo_risk: false,
        }
    }

    #[test]
    fn nothing_is_repeated_before_the_first_state() {
        assert_eq!(LastMonitor::default().newest(), None);
    }

    #[test]
    fn the_newest_state_replaces_the_older_ones() {
        let last = LastMonitor::default();
        *last.lock() = Some(payload(MonitorState::Starting));
        *last.lock() = Some(payload(MonitorState::Failed));
        assert_eq!(last.newest(), Some(payload(MonitorState::Failed)));
        assert_eq!(last.clone().newest(), last.newest(), "clones share it");
    }
}
