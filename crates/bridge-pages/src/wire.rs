//! What Bridge and `moonbase-bridge-browser` say to each other.
//!
//! One socket of the kind `SOCK_SEQPACKET`: a message is one packet of JSON, and an [`Order::Open`]
//! carries the shared memory of its page beside it. The only message that is not JSON is [`Sound`]:
//! a hundred a second for a page that plays. The helper gets its end as standard input, so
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
    /// Whether the mix listens to the page. While it does, the page hands over its sound without a
    /// pause, so no beginning is lost.
    Listen {
        page: PageId,
        on: bool,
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

/// Frames of [`Sound`] a second.
pub const SOUND_RATE: u32 = 48_000;
/// Samples of one frame: left and right.
pub const SOUND_CHANNELS: usize = 2;
/// The most frames in one [`Sound`]: 100 ms.
pub const MAX_SOUND_FRAMES: usize = 4800;

/// What a page plays, from the helper to Bridge.
#[derive(Debug, Clone, PartialEq)]
pub struct Sound {
    pub page: PageId,
    /// When the first frame played, on the monotonic clock of the system in nanoseconds.
    pub played_ns: u64,
    /// Left and right by turns.
    pub samples: Vec<f32>,
}

/// Begins a [`Sound`]. No JSON begins with it.
const SOUND_MARK: u8 = 0;
/// The mark, the page and the time.
const SOUND_HEAD: usize = 1 + 8 + 8;

impl Sound {
    fn to_bytes(&self) -> io::Result<Vec<u8>> {
        if self.samples.len() > MAX_SOUND_FRAMES * SOUND_CHANNELS {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "the sound is too long"));
        }
        let mut bytes = Vec::with_capacity(SOUND_HEAD + self.samples.len() * 4);
        bytes.push(SOUND_MARK);
        bytes.extend(self.page.to_le_bytes());
        bytes.extend(self.played_ns.to_le_bytes());
        bytes.extend(self.samples.iter().flat_map(|sample| sample.to_le_bytes()));
        Ok(bytes)
    }

    /// `None` when it is cut or too long.
    fn from_bytes(bytes: &[u8]) -> Option<Self> {
        let (head, samples) = bytes.split_at_checked(SOUND_HEAD)?;
        let number = |at: usize| Some(u64::from_le_bytes(head.get(at..at + 8)?.try_into().ok()?));
        let (samples, rest) = samples.as_chunks::<4>();
        let whole = rest.is_empty()
            && samples.len().is_multiple_of(SOUND_CHANNELS)
            && samples.len() <= MAX_SOUND_FRAMES * SOUND_CHANNELS;
        whole.then_some(Self {
            page: number(1)?,
            played_ns: number(9)?,
            samples: samples.iter().map(|sample| f32::from_le_bytes(*sample)).collect(),
        })
    }
}

/// Left and right by turns, from one plane for each channel. A single channel is both sides, and of
/// more than two the first two count.
pub fn interleaved(planes: &[&[f32]]) -> Vec<f32> {
    let (Some(left), Some(right)) = (planes.first(), planes.get(1).or(planes.first())) else {
        return Vec::new();
    };
    left.iter()
        .zip(*right)
        .flat_map(|(left, right)| [*left, *right])
        .collect()
}

/// What Bridge hears from the helper.
#[derive(Debug, Clone, PartialEq)]
pub enum FromHelper {
    Report(Report),
    Sound(Sound),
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
            Self::Listen { page, on } => write!(formatter, "Listen({page}, {on})"),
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
        self.send_bytes(&serde_json::to_vec(message)?, file, flags)
    }

    /// Sends what a page plays. Never waits: with no room in the socket it is lost.
    pub fn send_sound(&self, sound: &Sound) -> io::Result<()> {
        self.send_bytes(&sound.to_bytes()?, None, SendFlags::DONTWAIT)
    }

    fn send_bytes(&self, bytes: &[u8], file: Option<BorrowedFd<'_>>, flags: SendFlags) -> io::Result<()> {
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
                &[IoSlice::new(bytes)],
                &mut beside,
                flags | SendFlags::NOSIGNAL,
            )
        })?;
        Ok(())
    }

    /// The next message and the file that came with it. `None` when the other side is gone.
    pub fn receive<M: for<'de> Deserialize<'de>>(&self) -> io::Result<Option<(M, Option<OwnedFd>)>> {
        self.receive_bytes()?
            .map(|(bytes, file)| Ok((serde_json::from_slice(&bytes)?, file)))
            .transpose()
    }

    /// The next message of the helper. `None` when it is gone.
    pub fn receive_from_helper(&self) -> io::Result<Option<FromHelper>> {
        let Some((bytes, _)) = self.receive_bytes()? else {
            return Ok(None);
        };
        if bytes.first() == Some(&SOUND_MARK) {
            let sound = Sound::from_bytes(&bytes);
            return sound
                .map(|sound| Some(FromHelper::Sound(sound)))
                .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "a sound was cut"));
        }
        Ok(Some(FromHelper::Report(serde_json::from_slice(&bytes)?)))
    }

    /// The bytes of the next message, never none of them.
    fn receive_bytes(&self) -> io::Result<Option<(Vec<u8>, Option<OwnedFd>)>> {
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
        bytes.truncate(received.bytes);
        Ok(Some((bytes, file)))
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
    fn sound_and_reports_arrive_in_their_order() {
        let (bridge, helper) = Channel::pair().unwrap();
        let sound = Sound {
            page: u64::MAX,
            played_ns: 1 << 60,
            samples: vec![0.25; MAX_SOUND_FRAMES * SOUND_CHANNELS],
        };
        helper.send_waiting(&Report::Ready).unwrap();
        helper.send_sound(&sound).unwrap();
        helper.send_waiting(&Report::Pong).unwrap();
        let next = || bridge.receive_from_helper().unwrap().unwrap();
        assert_eq!(next(), FromHelper::Report(Report::Ready));
        assert_eq!(next(), FromHelper::Sound(sound.clone()));
        assert_eq!(next(), FromHelper::Report(Report::Pong));
        let longer = Sound {
            samples: vec![0.0; (MAX_SOUND_FRAMES + 1) * SOUND_CHANNELS],
            ..sound
        };
        assert!(helper.send_sound(&longer).is_err());
        drop(helper);
        assert_eq!(bridge.receive_from_helper().unwrap(), None);
    }

    #[test]
    fn one_channel_is_both_sides_and_two_go_by_turns() {
        assert_eq!(interleaved(&[&[0.1, 0.2]]), [0.1, 0.1, 0.2, 0.2]);
        assert_eq!(interleaved(&[&[0.1, 0.2], &[0.3, 0.4]]), [0.1, 0.3, 0.2, 0.4]);
        assert!(interleaved(&[]).is_empty());
    }

    #[test]
    fn a_sound_that_is_cut_is_refused() {
        let sound = Sound {
            page: 3,
            played_ns: 5,
            samples: vec![1.0, -1.0],
        };
        let bytes = sound.to_bytes().unwrap();
        assert_eq!(Sound::from_bytes(&bytes), Some(sound));
        for length in [0, 1, SOUND_HEAD - 1, SOUND_HEAD + 3, SOUND_HEAD + 4] {
            assert_eq!(Sound::from_bytes(&bytes[..length]), None, "{length}");
        }
    }

    #[test]
    fn an_order_never_prints_an_address() {
        let text = format!("{:?}", open("https://alerts.example.com/box/SECRET?token=SECRET"));
        assert_eq!(text, "Open(7, 4x2)");
    }
}
