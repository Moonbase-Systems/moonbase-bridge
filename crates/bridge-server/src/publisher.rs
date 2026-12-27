//! Fan-out of events to sockets that have finished `hello`.
//!
//! Each socket has a queue of [`EVENT_CAPACITY`] frames. A socket that does not keep up is marked
//! lagged; the socket task then closes it with `1008`. The next connection gets a fresh snapshot.

use std::fmt;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use bridge_contract::ServerFrame;
use tokio::sync::{Notify, mpsc};

/// Frames buffered for one socket before it is closed for falling behind.
const EVENT_CAPACITY: usize = 64;

/// Sends [`ServerFrame`] values to every socket that has completed `hello`.
///
/// Publish from [`crate::Application::handle`] or from any other task. A command runs under the
/// same lock as the handshake snapshot. A new socket subscribes before it reads the snapshot, so
/// an event published outside a command (for example an output report) arrives after the
/// snapshot. The client may receive a state the snapshot already showed. It never misses one.
#[derive(Clone)]
pub struct Publisher {
    hub: Arc<Hub>,
}

impl fmt::Debug for Publisher {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let subscribers = lock(&self.hub.slots).len();
        formatter
            .debug_struct("Publisher")
            .field("subscribers", &subscribers)
            .finish()
    }
}

impl Publisher {
    pub(crate) fn new() -> Self {
        Self {
            hub: Arc::new(Hub {
                next_id: AtomicU64::new(1),
                slots: Mutex::new(Vec::new()),
            }),
        }
    }

    /// Queues `frame` for every handshaken socket.
    ///
    /// A socket whose queue is already full is dropped from the set and closed with `1008`.
    pub fn publish(&self, frame: &ServerFrame) {
        let mut slots = lock(&self.hub.slots);
        if slots.is_empty() {
            return;
        }
        slots.retain(|slot| {
            if slot.lagged.load(Ordering::SeqCst) {
                return false;
            }
            match slot.tx.try_send(frame.clone()) {
                Ok(()) => true,
                Err(mpsc::error::TrySendError::Full(_)) => {
                    slot.lagged.store(true, Ordering::SeqCst);
                    slot.wake.notify_one();
                    false
                }
                Err(mpsc::error::TrySendError::Closed(_)) => false,
            }
        });
    }

    /// Queues `frame` for the sockets that have at least half of their queue free, and skips the
    /// others. It never marks a socket lagged, and [`Self::publish`] always keeps the other half
    /// for events that must arrive. For readings that the next frame replaces, such as meters.
    pub fn publish_lossy(&self, frame: &ServerFrame) {
        let slots = lock(&self.hub.slots);
        for slot in slots.iter() {
            if slot.lagged.load(Ordering::SeqCst) || slot.tx.capacity() <= slot.tx.max_capacity() / 2 {
                continue;
            }
            let _ = slot.tx.try_send(frame.clone());
        }
    }

    /// Sockets that have finished `hello` and are connected now.
    pub fn subscribers(&self) -> usize {
        lock(&self.hub.slots).len()
    }

    pub(crate) fn register(&self) -> Subscription {
        let (tx, rx) = mpsc::channel(EVENT_CAPACITY);
        let wake = Arc::new(Notify::new());
        let lagged = Arc::new(AtomicBool::new(false));
        let id = self.hub.next_id.fetch_add(1, Ordering::Relaxed);
        lock(&self.hub.slots).push(Slot {
            id,
            tx,
            wake: Arc::clone(&wake),
            lagged: Arc::clone(&lagged),
        });
        Subscription {
            id,
            rx,
            wake,
            lagged,
            hub: Arc::clone(&self.hub),
        }
    }
}

struct Hub {
    next_id: AtomicU64,
    slots: Mutex<Vec<Slot>>,
}

struct Slot {
    id: u64,
    tx: mpsc::Sender<ServerFrame>,
    wake: Arc<Notify>,
    lagged: Arc<AtomicBool>,
}

pub(crate) struct Subscription {
    id: u64,
    pub(crate) rx: mpsc::Receiver<ServerFrame>,
    wake: Arc<Notify>,
    lagged: Arc<AtomicBool>,
    hub: Arc<Hub>,
}

impl Subscription {
    /// The number of this socket, unique while the server runs.
    pub(crate) fn id(&self) -> u64 {
        self.id
    }

    pub(crate) fn is_lagged(&self) -> bool {
        self.lagged.load(Ordering::SeqCst)
    }

    /// Wakes the socket task when [`Publisher::publish`] decides this socket fell behind.
    pub(crate) fn wake_handle(&self) -> Arc<Notify> {
        Arc::clone(&self.wake)
    }

    /// Drops queued events. The following snapshot replaces them.
    pub(crate) fn drain(&mut self) {
        while self.rx.try_recv().is_ok() {}
    }
}

impl Drop for Subscription {
    fn drop(&mut self) {
        lock(&self.hub.slots).retain(|slot| slot.id != self.id);
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use bridge_contract::DevicesChanged;

    use super::*;

    fn event() -> ServerFrame {
        ServerFrame::DevicesChanged {
            payload: DevicesChanged { devices: Vec::new() },
        }
    }

    #[test]
    fn subscribers_counts_the_sockets_that_are_registered() {
        let publisher = Publisher::new();
        assert_eq!(publisher.subscribers(), 0);
        let first = publisher.register();
        let second = publisher.register();
        assert_eq!(publisher.subscribers(), 2);
        drop(first);
        assert_eq!(publisher.subscribers(), 1);
        drop(second);
        assert_eq!(publisher.subscribers(), 0);
    }

    #[test]
    fn publish_without_subscribers_does_nothing() {
        Publisher::new().publish(&event());
    }

    #[test]
    fn a_subscriber_that_reads_is_not_marked_lagged() {
        let publisher = Publisher::new();
        let mut subscription = publisher.register();
        let event = event();
        for _ in 0..200 {
            publisher.publish(&event);
            assert!(subscription.rx.try_recv().is_ok());
            assert!(!subscription.is_lagged());
        }
    }

    #[test]
    fn the_subscriber_is_marked_lagged_when_the_queue_is_full() {
        let publisher = Publisher::new();
        let subscription = publisher.register();
        let event = event();
        for _ in 0..EVENT_CAPACITY {
            publisher.publish(&event);
            assert!(!subscription.is_lagged());
        }
        publisher.publish(&event);
        assert!(subscription.is_lagged());
    }

    #[test]
    fn lossy_frames_fill_half_of_the_queue_and_leave_the_rest_to_events() {
        let publisher = Publisher::new();
        let mut subscription = publisher.register();
        let event = event();
        for _ in 0..1000 {
            publisher.publish_lossy(&event);
        }
        assert_eq!(subscription.rx.len(), EVENT_CAPACITY / 2);
        assert!(!subscription.is_lagged());
        for _ in 0..EVENT_CAPACITY / 2 {
            publisher.publish(&event);
            assert!(!subscription.is_lagged());
        }
        publisher.publish(&event);
        assert!(subscription.is_lagged());
        // A lagged socket is skipped too.
        publisher.publish_lossy(&event);
        assert_eq!(subscription.rx.len(), EVENT_CAPACITY);
        assert!(subscription.rx.try_recv().is_ok());
    }

    #[test]
    fn one_read_from_a_half_full_queue_lets_one_lossy_frame_in() {
        let publisher = Publisher::new();
        let mut subscription = publisher.register();
        let event = event();
        for _ in 0..EVENT_CAPACITY / 2 {
            publisher.publish_lossy(&event);
        }
        publisher.publish_lossy(&event);
        assert_eq!(subscription.rx.len(), EVENT_CAPACITY / 2);
        assert!(subscription.rx.try_recv().is_ok());
        publisher.publish_lossy(&event);
        publisher.publish_lossy(&event);
        assert_eq!(subscription.rx.len(), EVENT_CAPACITY / 2);
    }

    #[test]
    fn a_lossy_frame_without_subscribers_does_nothing() {
        Publisher::new().publish_lossy(&event());
    }
}
