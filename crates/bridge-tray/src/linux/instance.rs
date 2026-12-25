//! One Bridge with a tray per user and port.
//!
//! Windows finds the hidden window of the running Bridge. Here the running one holds a socket in
//! the abstract namespace: it needs no session bus and no file, and the kernel frees the name when
//! the process ends. A second start sends one byte and leaves.

use std::io::{self, Read as _, Write as _};
use std::os::linux::net::SocketAddrExt as _;
use std::os::unix::fs::MetadataExt as _;
use std::os::unix::net::{SocketAddr, UnixListener, UnixStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::Duration;

/// Byte of a second start that wants the running Bridge to say so.
const POKE: u8 = b'p';
/// Byte that only wakes the thread so it can end.
const WAKE: u8 = b'w';

fn name_of(port: u16) -> String {
    // The user, so that two sessions on one machine do not find each other.
    let uid = std::fs::metadata("/proc/self").map_or(0, |meta| meta.uid());
    format!("moonbase-bridge.{uid}.{port}")
}

fn address(name: &str) -> io::Result<SocketAddr> {
    SocketAddr::from_abstract_name(name.as_bytes())
}

/// What the start found.
#[derive(Debug)]
pub enum Claim {
    /// This Bridge holds the port's name.
    First(Instance),
    /// Another one does.
    Running,
}

/// The held name. Dropping it frees the name.
#[derive(Debug)]
pub struct Instance {
    name: String,
    listener: Option<UnixListener>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

/// Claims `port`. When another Bridge has it and `poke` is set, that one is told.
///
/// # Errors
///
/// The socket cannot be made for another reason than being taken.
pub fn claim(port: u16, poke: bool) -> io::Result<Claim> {
    claim_name(name_of(port), poke)
}

fn claim_name(name: String, poke: bool) -> io::Result<Claim> {
    match UnixListener::bind_addr(&address(&name)?) {
        Ok(listener) => Ok(Claim::First(Instance {
            name,
            listener: Some(listener),
            stop: Arc::default(),
            thread: None,
        })),
        Err(error) if error.kind() == io::ErrorKind::AddrInUse => {
            if poke && let Err(error) = send(&name, POKE) {
                tracing::debug!(%error, "cannot tell the running Bridge");
            }
            Ok(Claim::Running)
        }
        Err(error) => Err(error),
    }
}

fn send(name: &str, byte: u8) -> io::Result<()> {
    UnixStream::connect_addr(&address(name)?)?.write_all(&[byte])
}

impl Instance {
    /// Calls `on_poke` for every second start from now on, on a thread of its own.
    ///
    /// # Errors
    ///
    /// The thread cannot be started.
    pub fn watch(&mut self, on_poke: impl Fn() + Send + 'static) -> io::Result<()> {
        let Some(listener) = self.listener.take() else {
            return Ok(());
        };
        let stop = Arc::clone(&self.stop);
        let thread = std::thread::Builder::new().name("instance".to_owned()).spawn(move || {
            for stream in listener.incoming() {
                if stop.load(Ordering::Acquire) {
                    break;
                }
                let Ok(mut stream) = stream else {
                    // Out of descriptors, say: do not spin.
                    std::thread::sleep(Duration::from_secs(1));
                    continue;
                };
                let _ = stream.set_read_timeout(Some(Duration::from_secs(1)));
                let mut byte = [0_u8];
                if stream.read_exact(&mut byte).is_ok() && byte == [POKE] {
                    on_poke();
                }
            }
        })?;
        self.thread = Some(thread);
        Ok(())
    }
}

impl Drop for Instance {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(thread) = self.thread.take()
            && send(&self.name, WAKE).is_ok()
        {
            let _ = thread.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;

    use super::*;

    #[test]
    fn a_second_claim_pokes_the_first_and_a_dropped_one_frees_the_name() {
        let name = format!("moonbase-bridge.test.{}", std::process::id());
        let Claim::First(mut first) = claim_name(name.clone(), true).expect("claim") else {
            panic!("the name is free")
        };
        let (sender, pokes) = mpsc::channel();
        first
            .watch(move || {
                let _ = sender.send(());
            })
            .expect("a thread");
        assert!(matches!(
            claim_name(name.clone(), false).expect("claim"),
            Claim::Running
        ));
        assert!(
            pokes.recv_timeout(Duration::from_millis(200)).is_err(),
            "not asked to poke"
        );
        assert!(matches!(claim_name(name.clone(), true).expect("claim"), Claim::Running));
        pokes.recv_timeout(Duration::from_secs(5)).expect("poked");
        drop(first);
        assert!(matches!(claim_name(name, true).expect("claim"), Claim::First(_)));
    }

    #[test]
    fn ports_have_their_own_names() {
        assert_ne!(name_of(9473), name_of(9474));
    }
}
