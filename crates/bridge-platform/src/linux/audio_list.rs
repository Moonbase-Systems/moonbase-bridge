//! The audio device list: the PipeWire nodes. The id of a device is its `node.name`, which stays
//! the same across restarts of the daemon and of the machine.
//!
//! PipeWire objects cannot leave their thread and the watcher owns the list, so the connection
//! lives on a thread of its own and the list asks it.

use std::sync::mpsc;
use std::time::Duration;

use bridge_contract::{Device, DeviceKind};

use super::pw_audio::{Connection, Graph, Identity, SINK, SOURCE, SYNC_LIMIT, TURN, VIRTUAL_SOURCE};
use crate::DeviceError;

/// How long the list waits for its thread: a connect and a round trip fit in it.
const ANSWER_LIMIT: Duration = Duration::from_secs(3);

type Answer = mpsc::Sender<Result<Vec<Device>, DeviceError>>;

/// Reads the audio devices. It lives as long as the device watcher and keeps a connection.
#[derive(Debug, Default)]
pub(super) struct AudioList {
    /// The thread ends when this is dropped, or when the daemon goes away.
    requests: Option<mpsc::Sender<Answer>>,
}

impl AudioList {
    /// Every input and output now. Empty on a system without PipeWire.
    pub(super) fn list(&mut self) -> Result<Vec<Device>, DeviceError> {
        if !super::audio_capture::supported() {
            return Ok(Vec::new());
        }
        let (answer, answered) = mpsc::channel();
        let sent = self
            .requests
            .as_ref()
            .is_some_and(|requests| requests.send(answer.clone()).is_ok());
        if sent {
            // The thread's copy is the last one, so its end ends the wait.
            drop(answer);
        } else {
            // The first call, or the thread of a lost connection is gone.
            let requests = spawn()?;
            requests
                .send(answer)
                .map_err(|_| DeviceError("the PipeWire list thread ended".to_owned()))?;
            self.requests = Some(requests);
        }
        answered.recv_timeout(ANSWER_LIMIT).unwrap_or_else(|_| {
            self.requests = None;
            Err(DeviceError("PipeWire does not answer".to_owned()))
        })
    }
}

fn spawn() -> Result<mpsc::Sender<Answer>, DeviceError> {
    let (requests, received) = mpsc::channel::<Answer>();
    std::thread::Builder::new()
        .name("pipewire-list".to_owned())
        .spawn(move || serve(&received))
        .map_err(|error| DeviceError(format!("PipeWire list thread: {error}")))?;
    Ok(requests)
}

fn serve(requests: &mpsc::Receiver<Answer>) {
    let connection = match Connection::open(false) {
        Ok(connection) => connection,
        Err(error) => {
            if let Ok(answer) = requests.recv() {
                let _ = answer.send(Err(DeviceError(format!("PipeWire: {error}"))));
            }
            return;
        }
    };
    loop {
        match requests.recv_timeout(TURN * 4) {
            Ok(answer) => {
                connection.refresh_defaults();
                let result = if connection.sync(SYNC_LIMIT) {
                    Ok(devices(&connection.graph.borrow(), Identity::this()))
                } else {
                    Err(DeviceError("PipeWire does not answer".to_owned()))
                };
                // Only a lost connection is given up: the thread ends before the list sends
                // again, so it starts a new one. A slow answer keeps this one.
                if connection.lost() {
                    return drop(answer.send(result));
                }
                let _ = answer.send(result);
            }
            // Read what the daemon sent, so it does not pile up between two calls. A loss seen
            // here is reported by the next call.
            Err(mpsc::RecvTimeoutError::Timeout) => connection.turn(Duration::ZERO),
            Err(mpsc::RecvTimeoutError::Disconnected) => return,
        }
    }
}

/// The inputs and outputs of `graph`. Monitors are ports in PipeWire, not nodes; a node that a
/// program made to look like one is left out by its name. The streams of Bridge are not devices,
/// and neither is a device a Bridge process made.
fn devices(graph: &Graph, identity: &Identity) -> Vec<Device> {
    graph
        .nodes
        .values()
        .filter_map(|node| {
            let kind = match node.class.as_str() {
                SOURCE | VIRTUAL_SOURCE => DeviceKind::AudioInput,
                SINK => DeviceKind::AudioOutput,
                _ => return None,
            };
            let own = node.client.and_then(|client| graph.clients.get(&client)) == Some(&identity.pid);
            if own || node.name.is_empty() || node.name.ends_with(".monitor") {
                return None;
            }
            let default = match kind {
                DeviceKind::AudioInput => &graph.default_source,
                _ => &graph.default_sink,
            };
            Some(Device {
                id: node.name.clone().into(),
                kind,
                name: node.description.clone().unwrap_or_else(|| node.name.clone()),
                is_default: default.as_deref() == Some(node.name.as_str()),
                video: None,
                formats: None,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::super::pw_audio::NodeEntry;
    use super::*;

    fn node(name: &str, class: &str, client: Option<u32>) -> NodeEntry {
        NodeEntry {
            name: name.to_owned(),
            class: class.to_owned(),
            client,
            ..NodeEntry::default()
        }
    }

    #[test]
    fn only_devices_of_others_are_listed_and_defaults_marked() {
        let mut graph = Graph {
            default_sink: Some("speakers".to_owned()),
            default_source: Some("mic".to_owned()),
            ..Graph::default()
        };
        graph.clients.insert(1, 42);
        let nodes = [
            node("mic", SOURCE, None),
            node("virtual", VIRTUAL_SOURCE, None),
            node("speakers", SINK, None),
            node("speakers.monitor", SOURCE, None),
            node("a stream", "Stream/Output/Audio", None),
            node("camera", "Video/Source", None),
            node("own", SINK, Some(1)),
        ];
        graph.nodes = (10..).zip(nodes).collect();
        let identity = Identity {
            pid: 42,
            instance: "42-0".to_owned(),
        };
        let found: Vec<_> = devices(&graph, &identity)
            .into_iter()
            .map(|device| (device.id.0, device.kind, device.is_default))
            .collect();
        assert_eq!(
            found,
            [
                ("mic".to_owned(), DeviceKind::AudioInput, true),
                ("virtual".to_owned(), DeviceKind::AudioInput, false),
                ("speakers".to_owned(), DeviceKind::AudioOutput, true),
            ]
        );
    }
}
