//! What system audio capture reports to the rest of Bridge (stage 9, I): which endpoint it
//! captures when it has to fall back on plain loopback.
//!
//! Process loopback leaves Bridge's own sound out of the capture, so with it there is nothing to
//! report. The fallback captures everything an output plays, the monitor included, and the mixer
//! must then keep system audio out of the monitor (`bridge-audio`, `MixerConfig::loopback`).

use std::sync::{Arc, Mutex, PoisonError};

/// Shared between the system audio session, the mixer's control and the monitor.
#[derive(Debug, Clone, Default)]
pub struct LoopbackState(Arc<Mutex<Option<String>>>);

impl LoopbackState {
    /// The endpoint captured by the fallback, `None` with process loopback or when closed.
    pub fn endpoint(&self) -> Option<String> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// Set by the session when it opens, reopens and closes.
    pub fn set_endpoint(&self, endpoint: Option<String>) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = endpoint;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clones_see_the_same_endpoint() {
        let state = LoopbackState::default();
        let other = state.clone();
        assert_eq!(state.endpoint(), None);
        other.set_endpoint(Some("speakers".to_owned()));
        assert_eq!(state.endpoint().as_deref(), Some("speakers"));
        state.set_endpoint(None);
        assert_eq!(other.endpoint(), None);
    }
}
