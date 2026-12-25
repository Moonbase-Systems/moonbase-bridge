//! What Bridge and `moonbase-bridge-browser` say to each other.
//!
//! One socket of the kind `SOCK_SEQPACKET`: a message is one packet of JSON, and an [`Order::Open`]
//! carries the shared memory of its page beside it. The helper gets its end as standard input, so
//! its command line and its environment hold nothing about the pages. The end of either process
//! closes the socket, and the other side sees it.
//!
//! Both programs come from one package, so there is no version in here.

use std::io::{self, IoSlice, IoSliceMut};
use std::mem::MaybeUninit;
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::path::PathBuf;

use rustix::net::{
    AddressFamily, RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags, ReturnFlags, SendAncillaryBuffer,
    SendAncillaryMessage, SendFlags, SocketFlags, SocketType,
};
use serde::{Deserialize, Serialize};

/// The number of a page, given by Bridge and never used twice.
pub type PageId = u64;

/// The longest message: the longest address with every character escaped, and room to spare.
const MAX_MESSAGE: usize = 64 * 1024;

/// From Bridge to the helper.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Order {
    /// The first message: starts the engine.
    Start {
        /// The unpacked engine.
        engine: PathBuf,
        /// The empty folder for what the engine writes.
        data: PathBuf,
        /// The port Bridge listens on. No page may reach it.
        bridge_port: u16,
    },
    /// Opens a page. The memory for its pictures comes with the message.
    Open {
        page: PageId,
        url: String,
        width: u32,
        height: u32,
    },
    Reload {
        page: PageId,
        bypass_cache: bool,
    },
    Close {
        page: PageId,
    },
    /// The picture in `slot` was read; the slot is free.
    Release {
        page: PageId,
        slot: u8,
    },
    /// Draw the page again although nothing on it changed.
    Repaint {
        page: PageId,
    },
    /// Ask the page something; [`Report::Answer`] comes back when its script ran.
    Ask {
        page: PageId,
        question: Question,
    },
    /// Is the engine's main thread alive? Answered with [`Report::Pong`].
    Ping,
    /// Close every page and end.
    Quit,
}

/// What Bridge asks a page.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Question {
    /// Does your script run?
    Script,
    /// Say when you drew two more frames.
    Painted,
}

/// Why a page did not load.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LoadFailure {
    /// The page could not be made.
    Create,
    /// A rule refused the address, or a redirect to it.
    Blocked,
    /// The address did not answer with a page.
    Network,
    /// The engine shows its own error page.
    ErrorPage,
}

/// From the helper to Bridge. No message holds an address.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Report {
    /// The engine runs.
    Ready,
    /// The engine did not start. The helper ends after it.
    StartFailed {
        why: String,
    },
    /// A picture is in `slot`.
    Frame {
        page: PageId,
        slot: u8,
    },
    /// A new document began, the `navigation`-th of this page.
    Navigated {
        page: PageId,
        navigation: u64,
    },
    /// `DOMContentLoaded` of that document.
    DomLoaded {
        page: PageId,
        navigation: u64,
    },
    LoadFailed {
        page: PageId,
        why: LoadFailure,
    },
    /// The process that draws the page ended.
    PageGone {
        page: PageId,
    },
    /// `done` is false when the question could not be asked, or its document went away.
    Answer {
        page: PageId,
        question: Question,
        done: bool,
    },
    Pong,
    /// For Bridge's log. Holds at most the scheme and the host of an address.
    Log {
        level: Level,
        text: String,
    },
}

/// How loud a [`Report::Log`] is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Level {
    Warn,
    Info,
    Debug,
}

impl std::fmt::Debug for Order {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            // The address may hold a token.
            Self::Open {
                page, width, height, ..
            } => write!(formatter, "Open({page}, {width}x{height})"),
            Self::Start { bridge_port, .. } => write!(formatter, "Start({bridge_port})"),
            Self::Reload { page, bypass_cache } => write!(formatter, "Reload({page}, bypass_cache: {bypass_cache})"),
            Self::Close { page } => write!(formatter, "Close({page})"),
            Self::Release { page, slot } => write!(formatter, "Release({page}, {slot})"),
            Self::Repaint { page } => write!(formatter, "Repaint({page})"),
            Self::Ask { page, question } => write!(formatter, "Ask({page}, {question:?})"),
            Self::Ping => formatter.write_str("Ping"),
            Self::Quit => formatter.write_str("Quit"),
        }
    }
}

/// One end of the socket.
#[derive(Debug)]
pub struct Channel(OwnedFd);

impl Channel {
    /// Both ends. They close on `exec`: the helper gets its end as standard input.
    pub fn pair() -> io::Result<(Self, Self)> {
        let (ours, theirs) =
            rustix::net::socketpair(AddressFamily::UNIX, SocketType::SEQPACKET, SocketFlags::CLOEXEC, None)?;
        Ok((Self(ours), Self(theirs)))
    }

    /// Sends one message, with a file beside it. Never waits: a full socket is
    /// [`io::ErrorKind::WouldBlock`], and means that the other side stopped reading.
    pub fn send<M: Serialize>(&self, message: &M, file: Option<BorrowedFd<'_>>) -> io::Result<()> {
        self.send_with(message, file, SendFlags::DONTWAIT)
    }

    /// [`Self::send`] that waits for room in the socket.
    pub fn send_waiting<M: Serialize>(&self, message: &M) -> io::Result<()> {
        self.send_with(message, None, SendFlags::empty())
    }

    fn send_with<M: Serialize>(&self, message: &M, file: Option<BorrowedFd<'_>>, flags: SendFlags) -> io::Result<()> {
        let bytes = serde_json::to_vec(message)?;
        if bytes.len() > MAX_MESSAGE {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "the message is too long"));
        }
        let files = file.map(|file| [file]);
        let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(1))];
        let mut beside = SendAncillaryBuffer::new(&mut space);
        if let Some(files) = &files {
            beside.push(SendAncillaryMessage::ScmRights(files));
        }
        rustix::io::retry_on_intr(|| {
            rustix::net::sendmsg(
                &self.0,
                &[IoSlice::new(&bytes)],
                &mut beside,
                flags | SendFlags::NOSIGNAL,
            )
        })?;
        Ok(())
    }

    /// The next message and the file that came with it. `None` when the other side is gone.
    pub fn receive<M: for<'de> Deserialize<'de>>(&self) -> io::Result<Option<(M, Option<OwnedFd>)>> {
        let mut bytes = vec![0_u8; MAX_MESSAGE];
        let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(1))];
        let mut beside = RecvAncillaryBuffer::new(&mut space);
        let received = rustix::io::retry_on_intr(|| {
            rustix::net::recvmsg(
                &self.0,
                &mut [IoSliceMut::new(&mut bytes)],
                &mut beside,
                RecvFlags::CMSG_CLOEXEC,
            )
        });
        let received = match received {
            Ok(received) => received,
            Err(rustix::io::Errno::CONNRESET) => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        let file = beside.drain().find_map(|message| match message {
            RecvAncillaryMessage::ScmRights(mut files) => files.next(),
            _ => None,
        });
        if received.bytes == 0 {
            return Ok(None);
        }
        if received.flags.contains(ReturnFlags::TRUNC) {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "a message was cut"));
        }
        let message = serde_json::from_slice(&bytes[..received.bytes])?;
        Ok(Some((message, file)))
    }

    /// Stops both directions: a thread that waits in [`Self::receive`] gets `None`.
    pub fn shut(&self) {
        let _ = rustix::net::shutdown(&self.0, rustix::net::Shutdown::Both);
    }

    /// Another handle of the same end.
    pub fn try_clone(&self) -> io::Result<Self> {
        self.0.try_clone().map(Self)
    }
}

impl From<OwnedFd> for Channel {
    fn from(socket: OwnedFd) -> Self {
        Self(socket)
    }
}

impl From<Channel> for OwnedFd {
    fn from(channel: Channel) -> Self {
        channel.0
    }
}

impl AsFd for Channel {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.0.as_fd()
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;
    use crate::frames::FrameStore;

    fn open(url: &str) -> Order {
        Order::Open {
            page: 7,
            url: url.to_owned(),
            width: 4,
            height: 2,
        }
    }

    #[test]
    fn a_message_arrives_with_its_memory() {
        let (bridge, helper) = Channel::pair().unwrap();
        let store = FrameStore::create(4, 2).unwrap();
        let order = open("https://example.com/box?token=SECRET");
        bridge.send(&order, Some(store.as_fd())).unwrap();
        bridge.send(&Order::Ping, None).unwrap();
        let (seen, memory) = helper.receive::<Order>().unwrap().unwrap();
        assert_eq!(seen, order);
        let theirs = FrameStore::adopt(memory.unwrap(), 4, 2).unwrap();
        theirs.write(1, &[9; 32]).unwrap();
        assert_eq!(store.read(1).unwrap(), vec![9; 32]);
        let (seen, memory) = helper.receive::<Order>().unwrap().unwrap();
        assert_eq!(seen, Order::Ping);
        assert!(memory.is_none());
    }

    #[test]
    fn the_longest_address_fits() {
        let (bridge, helper) = Channel::pair().unwrap();
        // A quote and a character outside the BMP are the longest in JSON.
        let order = open(&"\"\u{1F600}\u{0001}".repeat(crate::MAX_ADDRESS_LEN));
        bridge.send(&order, None).unwrap();
        assert_eq!(helper.receive::<Order>().unwrap().unwrap().0, order);
    }

    #[test]
    fn the_end_of_one_side_is_seen_by_the_other() {
        let (bridge, helper) = Channel::pair().unwrap();
        drop(helper);
        assert!(bridge.receive::<Report>().unwrap().is_none());
        assert!(bridge.send(&Order::Ping, None).is_err());

        let (bridge, helper) = Channel::pair().unwrap();
        let other = bridge.try_clone().unwrap();
        let waiting = std::thread::spawn(move || other.receive::<Report>().unwrap().is_none());
        bridge.shut();
        assert!(waiting.join().unwrap());
        assert!(helper.receive::<Order>().unwrap().is_none());
    }

    #[test]
    fn a_side_that_does_not_read_never_makes_the_other_wait() {
        let (bridge, _helper) = Channel::pair().unwrap();
        let error = (0..100_000)
            .find_map(|_| bridge.send(&Order::Ping, None).err())
            .unwrap();
        assert_eq!(error.kind(), io::ErrorKind::WouldBlock);
    }

    #[test]
    fn an_order_never_prints_an_address() {
        let text = format!("{:?}", open("https://alerts.example.com/box/SECRET?token=SECRET"));
        assert_eq!(text, "Open(7, 4x2)");
    }
}
