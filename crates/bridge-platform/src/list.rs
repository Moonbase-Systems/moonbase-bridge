//! The device list: order, comparison, and the thread that polls the system.

use std::collections::HashSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use bridge_contract::{Device, DeviceKind};
use tokio::sync::watch;

/// How often the system is asked (D9). Two seconds is enough for an operator plugging in a camera.
pub const POLL_INTERVAL: Duration = Duration::from_secs(2);

/// The list could not be read.
#[derive(Debug, thiserror::Error)]
#[error("cannot list devices: {0}")]
pub struct DeviceError(pub String);

/// Reads the devices of one operating system.
///
/// `list` runs on the watcher thread, one call after another, and may block.
pub trait DeviceBackend: Send {
    /// Every device now. A kind that cannot be read keeps its previous entries, so a failing
    /// driver does not make the list flap.
    fn list(&mut self) -> Result<Vec<Device>, DeviceError>;
}

/// A system without a device backend: the list is always empty.
#[derive(Debug, Default, Clone, Copy)]
pub struct NoDevices;

impl DeviceBackend for NoDevices {
    fn list(&mut self) -> Result<Vec<Device>, DeviceError> {
        Ok(Vec::new())
    }
}

const fn kind_rank(kind: DeviceKind) -> u8 {
    match kind {
        DeviceKind::Display => 0,
        DeviceKind::Camera => 1,
        DeviceKind::AudioInput => 2,
        DeviceKind::AudioOutput => 3,
    }
}

/// Puts a list in a fixed order and drops repeated ids, so two reads of the same machine compare
/// equal: displays, cameras, inputs, outputs; the default first in each kind; then by name and id.
pub fn order(mut devices: Vec<Device>) -> Vec<Device> {
    devices.sort_by(|a, b| {
        kind_rank(a.kind)
            .cmp(&kind_rank(b.kind))
            .then(b.is_default.cmp(&a.is_default))
            .then_with(|| a.name.cmp(&b.name))
            .then_with(|| a.id.0.cmp(&b.id.0))
    });
    let mut seen = HashSet::new();
    devices.retain(|device| seen.insert((device.kind, device.id.0.clone())));
    devices
}

/// Polls a [`DeviceBackend`] on its own thread and publishes the list when it changes.
#[derive(Debug)]
pub struct DeviceWatcher {
    devices: watch::Receiver<Vec<Device>>,
    stop: Arc<AtomicBool>,
}

impl DeviceWatcher {
    /// Starts the thread. The first list lands within moments, the next ones every `interval`.
    pub fn spawn(backend: Box<dyn DeviceBackend>, interval: Duration) -> std::io::Result<Self> {
        let (sender, devices) = watch::channel(Vec::new());
        let stop = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&stop);
        thread::Builder::new()
            .name("devices".to_owned())
            .spawn(move || poll(backend, &sender, interval, &flag))?;
        Ok(Self { devices, stop })
    }

    /// The latest list. It changes only when a device appears, disappears, or is renamed.
    pub fn devices(&self) -> watch::Receiver<Vec<Device>> {
        self.devices.clone()
    }
}

impl Drop for DeviceWatcher {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

fn poll(
    mut backend: Box<dyn DeviceBackend>,
    sender: &watch::Sender<Vec<Device>>,
    interval: Duration,
    stop: &AtomicBool,
) {
    let mut last_error = String::new();
    while !stop.load(Ordering::Relaxed) {
        match backend.list() {
            Ok(devices) => {
                last_error.clear();
                let devices = order(devices);
                sender.send_if_modified(|current| {
                    if *current == devices {
                        return false;
                    }
                    tracing::info!(count = devices.len(), "device list changed");
                    *current = devices;
                    true
                });
            }
            Err(error) => {
                // One line per distinct failure, not one every two seconds.
                let message = error.to_string();
                if message != last_error {
                    tracing::warn!(%error, "device list failed; the previous list stays");
                    last_error = message;
                }
            }
        }
        // Sleep in short steps so a dropped watcher ends the thread quickly.
        let wake = Instant::now() + interval;
        while !stop.load(Ordering::Relaxed) {
            let Some(left) = wake.checked_duration_since(Instant::now()) else {
                break;
            };
            thread::sleep(left.min(Duration::from_millis(100)));
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::sync::Mutex;

    use bridge_contract::DeviceId;
    use pretty_assertions::assert_eq;

    use super::*;

    fn device(kind: DeviceKind, id: &str, name: &str, is_default: bool) -> Device {
        Device {
            id: DeviceId::from(id),
            kind,
            name: name.to_owned(),
            is_default,
            video: None,
            formats: None,
        }
    }

    #[test]
    fn order_groups_kinds_and_puts_the_default_first() {
        let list = order(vec![
            device(DeviceKind::AudioInput, "m2", "Zebra mic", false),
            device(DeviceKind::Camera, "c1", "Camera B", false),
            device(DeviceKind::Display, "d2", "Second", false),
            device(DeviceKind::AudioInput, "m1", "Alpha mic", false),
            device(DeviceKind::Display, "d1", "Primary", true),
            device(DeviceKind::Camera, "c2", "Camera A", true),
        ]);
        let ids: Vec<&str> = list.iter().map(|device| device.id.0.as_str()).collect();
        assert_eq!(ids, ["d1", "d2", "c2", "c1", "m1", "m2"]);
    }

    #[test]
    fn order_is_the_same_whatever_the_input_order() {
        let a = device(DeviceKind::Camera, "c1", "Same name", false);
        let b = device(DeviceKind::Camera, "c2", "Same name", false);
        assert_eq!(order(vec![a.clone(), b.clone()]), order(vec![b, a]));
    }

    #[test]
    fn order_drops_a_repeated_id_but_keeps_the_same_id_in_another_kind() {
        let list = order(vec![
            device(DeviceKind::Camera, "x", "First", false),
            device(DeviceKind::Camera, "x", "First", false),
            device(DeviceKind::AudioInput, "x", "Other kind", false),
        ]);
        assert_eq!(list.len(), 2);
    }

    type Script = Arc<Mutex<VecDeque<Result<Vec<Device>, DeviceError>>>>;

    struct Scripted(Script);

    impl DeviceBackend for Scripted {
        fn list(&mut self) -> Result<Vec<Device>, DeviceError> {
            let mut script = self.0.lock().expect("script");
            // The last answer repeats, like a machine whose devices do not change.
            if script.len() > 1 {
                script.pop_front().expect("answer")
            } else {
                match script.front().expect("answer") {
                    Ok(devices) => Ok(devices.clone()),
                    Err(error) => Err(DeviceError(error.0.clone())),
                }
            }
        }
    }

    async fn next(receiver: &mut watch::Receiver<Vec<Device>>) -> Vec<Device> {
        tokio::time::timeout(Duration::from_secs(5), receiver.changed())
            .await
            .expect("a change within 5 s")
            .expect("sender alive");
        receiver.borrow_and_update().clone()
    }

    #[tokio::test]
    async fn the_watcher_publishes_only_real_changes_and_survives_an_error() {
        let camera = device(DeviceKind::Camera, "c1", "Camera", true);
        let script = Arc::new(Mutex::new(VecDeque::from([
            Ok(vec![camera.clone()]),
            // The same list again: no event.
            Ok(vec![camera.clone()]),
            Err(DeviceError("driver busy".to_owned())),
            Ok(Vec::new()),
        ])));
        let watcher =
            DeviceWatcher::spawn(Box::new(Scripted(Arc::clone(&script))), Duration::from_millis(20)).expect("spawn");
        let mut receiver = watcher.devices();
        assert_eq!(next(&mut receiver).await, vec![camera]);
        // The repeat and the error produce nothing. The next change is the camera leaving.
        assert_eq!(next(&mut receiver).await, Vec::new());
    }
}
