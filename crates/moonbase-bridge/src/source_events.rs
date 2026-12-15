//! Open `source.error` reports, kept for a Studio that connects later.
//!
//! Bridge reports a source problem once. A Studio that reconnects clears its errors at the
//! handshake and the snapshot carries none, so without this a dead microphone would look healthy
//! after a dropped socket.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};

use bridge_contract::{ServerFrame, SourceError, SourceId};
use bridge_server::Publisher;
use bridge_session::ProgramView;

/// Open `source.error` reports by source. Clones share them.
#[derive(Clone, Default)]
pub(crate) struct OpenErrors(Arc<Mutex<HashMap<SourceId, SourceError>>>);

impl OpenErrors {
    fn lock(&self) -> MutexGuard<'_, HashMap<SourceId, SourceError>> {
        self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// `source.error` inserts or replaces, `source.recovered` removes. Other frames change nothing.
    fn apply(open: &mut HashMap<SourceId, SourceError>, frame: &ServerFrame) {
        match frame {
            ServerFrame::SourceError { payload } => {
                open.insert(payload.source_id.clone(), payload.clone());
            }
            ServerFrame::SourceRecovered { payload } => {
                open.remove(&payload.source_id);
            }
            _ => {}
        }
    }

    /// Records `frame` and sends it, under one lock, so a snapshot never sees one without the
    /// other.
    pub(crate) fn publish(&self, publisher: &Publisher, frame: &ServerFrame) {
        let mut open = self.lock();
        Self::apply(&mut open, frame);
        publisher.publish(frame);
    }

    /// Sends every open report of a source that the document in `view` still has.
    pub(crate) fn repeat(&self, publisher: &Publisher, view: &ProgramView) {
        let open = self.lock();
        for error in Self::known(&open, |id| {
            view.project
                .as_ref()
                .is_some_and(|loaded| loaded.project.source(id).is_some())
        }) {
            publisher.publish(&ServerFrame::SourceError { payload: error });
        }
    }

    /// The open reports of the sources `known` accepts.
    fn known(open: &HashMap<SourceId, SourceError>, known: impl Fn(&SourceId) -> bool) -> Vec<SourceError> {
        open.values().filter(|error| known(&error.source_id)).cloned().collect()
    }
}

#[cfg(test)]
mod tests {
    use bridge_contract::SourceRecovered;

    use super::*;

    fn error(source: &str, code: &str) -> ServerFrame {
        ServerFrame::SourceError {
            payload: SourceError {
                source_id: SourceId::from(source),
                element_id: None,
                asset_id: None,
                code: code.to_owned(),
                message: "text".to_owned(),
            },
        }
    }

    fn recovered(source: &str) -> ServerFrame {
        ServerFrame::SourceRecovered {
            payload: SourceRecovered {
                source_id: SourceId::from(source),
            },
        }
    }

    fn open(frames: &[ServerFrame]) -> HashMap<SourceId, SourceError> {
        let mut open = HashMap::new();
        for frame in frames {
            OpenErrors::apply(&mut open, frame);
        }
        open
    }

    #[test]
    fn an_error_is_kept_until_the_source_recovers() {
        let all = |_: &SourceId| true;
        assert_eq!(OpenErrors::known(&open(&[error("a", "device_lost")]), all).len(), 1);
        assert!(OpenErrors::known(&open(&[error("a", "device_lost"), recovered("a")]), all).is_empty());
        assert!(OpenErrors::known(&open(&[recovered("a")]), all).is_empty());
    }

    #[test]
    fn a_newer_error_replaces_the_older_one_of_the_same_source() {
        let kept = OpenErrors::known(
            &open(&[
                error("a", "device_lost"),
                error("b", "device_busy"),
                error("a", "unsupported"),
            ]),
            |_| true,
        );
        assert_eq!(kept.len(), 2);
        let first = kept
            .iter()
            .find(|error| error.source_id == SourceId::from("a"))
            .expect("a");
        assert_eq!(first.code, "unsupported");
    }

    #[test]
    fn a_source_that_left_the_document_is_not_repeated() {
        let kept = OpenErrors::known(&open(&[error("a", "device_lost"), error("b", "device_lost")]), |id| {
            *id == SourceId::from("b")
        });
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].source_id, SourceId::from("b"));
    }

    #[test]
    fn other_frames_change_nothing() {
        let frame = ServerFrame::DevicesChanged {
            payload: bridge_contract::DevicesChanged { devices: Vec::new() },
        };
        assert!(open(&[frame]).is_empty());
    }
}
