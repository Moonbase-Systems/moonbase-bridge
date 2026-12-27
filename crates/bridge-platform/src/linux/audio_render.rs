//! Audio outputs through PipeWire: one stream of stereo `f32` at 48 kHz per output.
//!
//! A thread owns the connection, opens the stream and watches it. The stream asks for audio on
//! the data thread of PipeWire, and only the [`OutputFeed`] runs there: it is handed over
//! through a queue, and the callback never allocates, locks or logs.
//!
//! The default target names no node, so the session manager routes the stream and moves it when
//! the default changes. A chosen endpoint is held like a microphone is (`audio_capture`): the
//! stream asks not to be moved, and the thread fails it when it is linked anywhere else.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError, mpsc};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use bridge_contract::source_error_code;
use pipewire as pw;
use pw::properties::properties;
use pw::spa::pod::Pod;
use pw::spa::utils::Direction;
use pw::stream::{Stream, StreamFlags, StreamRc, StreamState};
use tracing::{debug, info, warn};

use super::pw_audio::{
    Connection, Graph, INSTANCE_PROPERTY, Identity, SINK, TURN, channel_position, failed, format_pod, gone,
    unreachable_daemon,
};
use crate::audio_device::{INPUT_STARVED_NS, MONITOR_OUTPUT, starved};
use crate::clock::MediaClock;
use crate::live::{LiveError, LiveStatus};
use crate::tone_check::OutputVolume;
use crate::{AudioOutput, FeedBuilder, OutputFeed, OutputTarget};

/// The rate every output asks for: the one the mixer runs at.
const RATE: u32 = 48_000;
/// The buffer asked of the graph: 10 ms.
const LATENCY: &str = "480/48000";
/// How long an open waits for the device to ask for audio.
const OPEN_LIMIT: Duration = Duration::from_secs(2);
/// The most frames one call of the feed fills: the largest quantum PipeWire allows.
const MAX_FRAMES: usize = 8192;
/// Bytes of one stereo frame.
const FRAME: usize = 2 * size_of::<f32>();

/// Plays what `feed` fills on `target`.
pub(super) fn open(target: &OutputTarget, feed: FeedBuilder) -> Result<Box<dyn AudioOutput>, LiveError> {
    Ok(Box::new(RenderOutput::open(target, feed)?))
}

/// Reads, and never sets, the volume of the output `endpoint` and of process `pid` on it.
pub(super) fn volume(_endpoint: &str, _pid: u32) -> Result<OutputVolume, LiveError> {
    Err(super::unsupported(
        "this system cannot read the volume of an output yet",
    ))
}

/// What the data thread, the output's thread and its owner share. Atomics only, so the data
/// thread cannot be held up.
#[derive(Debug, Default)]
struct Played {
    /// Calls of the process callback.
    calls: AtomicU64,
    /// Milliseconds queued after the last write, as `f64` bits.
    padding: AtomicU64,
}

/// An output run by its own thread. Dropping it stops the thread.
#[derive(Debug)]
struct RenderOutput {
    stop: Arc<AtomicBool>,
    status: Arc<Mutex<LiveStatus>>,
    played: Arc<Played>,
    endpoint: String,
    thread: Option<JoinHandle<()>>,
}

impl AudioOutput for RenderOutput {
    fn status(&self) -> LiveStatus {
        self.status.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    fn endpoint(&self) -> &str {
        &self.endpoint
    }

    fn padding_ms(&self) -> f64 {
        f64::from_bits(self.played.padding.load(Ordering::Relaxed))
    }
}

impl RenderOutput {
    /// Returns once the device asks for audio or has failed.
    fn open(target: &OutputTarget, feed: FeedBuilder) -> Result<Self, LiveError> {
        let stop = Arc::new(AtomicBool::new(false));
        let status = Arc::new(Mutex::new(LiveStatus::Starting));
        let played = Arc::new(Played::default());
        let (ready_tx, ready_rx) = mpsc::channel::<Result<String, LiveError>>();
        let thread = std::thread::Builder::new()
            .name("audio-output".to_owned())
            .spawn({
                let target = target.clone();
                let (stop, status, played) = (Arc::clone(&stop), Arc::clone(&status), Arc::clone(&played));
                move || run(&target, feed, &stop, &status, &played, &ready_tx)
            })
            .map_err(|error| failed(MONITOR_OUTPUT, "thread did not start", &error))?;
        let ready = ready_rx.recv().unwrap_or_else(|_| {
            Err(LiveError {
                code: source_error_code::DEVICE_LOST,
                message: "the monitor output thread ended before it opened the device".to_owned(),
            })
        });
        match ready {
            Ok(endpoint) => Ok(Self {
                stop,
                status,
                played,
                endpoint,
                thread: Some(thread),
            }),
            Err(error) => {
                let _ = thread.join();
                Err(error)
            }
        }
    }
}

impl Drop for RenderOutput {
    fn drop(&mut self) {
        // The thread looks at the flag every `TURN`.
        self.stop.store(true, Ordering::Release);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// What the process callback owns, on the data thread.
struct Feeding {
    /// Brings the feed once it is built.
    arrives: rtrb::Consumer<Box<dyn OutputFeed>>,
    feed: Option<Box<dyn OutputFeed>>,
    /// Stereo frames of one fill, allocated before the stream starts.
    scratch: Vec<f32>,
    played: Arc<Played>,
}

impl Feeding {
    fn process(&mut self, stream: &Stream) {
        if self.feed.is_none() {
            self.feed = self.arrives.pop().ok();
        }
        let Some(mut buffer) = stream.dequeue_buffer() else {
            return;
        };
        let requested = usize::try_from(buffer.requested()).unwrap_or(usize::MAX);
        let Some(data) = buffer.datas_mut().first_mut() else {
            return;
        };
        let Some(bytes) = data.data() else { return };
        let mut frames = (bytes.len() / FRAME).min(self.scratch.len() / 2);
        if requested > 0 {
            frames = frames.min(requested);
        }
        let stereo = &mut self.scratch[..frames * 2];
        match &mut self.feed {
            Some(feed) => feed.fill(stereo, MediaClock::now_ns()),
            None => stereo.fill(0.0),
        }
        for (sample, target) in stereo.iter().zip(bytes.as_chunks_mut::<4>().0) {
            *target = sample.to_le_bytes();
        }
        let chunk = data.chunk_mut();
        *chunk.offset_mut() = 0;
        *chunk.stride_mut() = 8;
        *chunk.size_mut() = u32::try_from(frames * FRAME).unwrap_or(0);
        drop(buffer);

        // What the graph and the device still hold, and what was just written.
        let delay = stream.time().ok().map_or(0, |time| {
            let rate = time.rate();
            let delay = u64::try_from(time.delay()).unwrap_or(0);
            delay.saturating_mul(u64::from(rate.num)) * u64::from(RATE) / u64::from(rate.denom.max(1))
        });
        #[expect(clippy::cast_precision_loss, reason = "a few thousand frames")]
        let queued_ms = (delay + frames as u64) as f64 * 1000.0 / f64::from(RATE);
        self.played.padding.store(queued_ms.to_bits(), Ordering::Relaxed);
        self.played.calls.fetch_add(1, Ordering::Release);
    }
}

fn run(
    target: &OutputTarget,
    feed: FeedBuilder,
    stop: &AtomicBool,
    status: &Mutex<LiveStatus>,
    played: &Arc<Played>,
    ready: &mpsc::Sender<Result<String, LiveError>>,
) {
    let set = |new: LiveStatus| *status.lock().unwrap_or_else(PoisonError::into_inner) = new;
    let result = play(target, feed, stop, played, &mut |endpoint| {
        set(LiveStatus::Live);
        let _ = ready.send(Ok(endpoint));
    });
    if let Err(error) = result {
        if *status.lock().unwrap_or_else(PoisonError::into_inner) == LiveStatus::Live {
            warn!(code = error.code, "{}", error.message);
            set(LiveStatus::Failed(error));
        } else {
            let _ = ready.send(Err(error));
        }
    }
}

/// Whether the output node `own` is linked to `target` and nothing else. `None` while it is not
/// linked at all.
fn linked_only_to(graph: &Graph, own: u32, target: u32) -> Option<bool> {
    let mut to = graph.links.values().filter(|link| link.output_node == own).peekable();
    to.peek()?;
    Some(to.all(|link| link.input_node == target))
}

/// Opens the stream, says `opened` with the endpoint once it plays, and watches it until `stop`
/// or until it fails.
fn play(
    target: &OutputTarget,
    feed: FeedBuilder,
    stop: &AtomicBool,
    played: &Arc<Played>,
    opened: &mut dyn FnMut(String),
) -> Result<(), LiveError> {
    let name = MONITOR_OUTPUT;
    let connection = Connection::open(false).map_err(|_| unreachable_daemon(name))?;
    let (node, endpoint) = {
        let graph = connection.graph.borrow();
        match target {
            OutputTarget::Endpoint(endpoint) => {
                let node = graph.find(endpoint, &[SINK]).ok_or_else(|| gone(name))?;
                (Some(node), endpoint.clone())
            }
            OutputTarget::Default => {
                let endpoint = graph
                    .default_sink
                    .clone()
                    .filter(|sink| graph.find(sink, &[SINK]).is_some())
                    .ok_or_else(|| LiveError {
                        code: source_error_code::DEVICE_LOST,
                        message: format!("the {name} could not be found: there is no default output"),
                    })?;
                (None, endpoint)
            }
        }
    };

    let mut props = properties! {
        "media.type" => "Audio",
        "media.category" => "Playback",
        "media.role" => "Production",
        "node.name" => "moonbase-bridge-monitor",
        "application.name" => "Moonbase Bridge",
        "node.latency" => LATENCY,
        "state.restore-target" => "false",
        "state.restore-props" => "false",
    };
    props.insert(INSTANCE_PROPERTY, Identity::this().instance.as_str());
    let mut flags = StreamFlags::MAP_BUFFERS | StreamFlags::AUTOCONNECT | StreamFlags::RT_PROCESS;
    if node.is_some() {
        flags |= StreamFlags::DONT_RECONNECT;
        props.insert("target.object", endpoint.as_str());
        for property in ["node.dont-reconnect", "node.dont-fallback", "node.dont-move"] {
            props.insert(property, "true");
        }
    }

    let open_failed = |error: pw::Error| failed(name, "could not be opened", &error);
    let stream = StreamRc::new(connection.core.clone(), "Moonbase Bridge monitor", props).map_err(open_failed)?;
    let error: std::rc::Rc<std::cell::RefCell<Option<LiveError>>> = std::rc::Rc::default();
    let state_listener = stream
        .add_local_listener::<()>()
        .state_changed({
            let error = std::rc::Rc::clone(&error);
            move |_, (), _, new| {
                let failure = match new {
                    StreamState::Error(message) => failed(name, "stopped playing", &message),
                    StreamState::Unconnected => gone(name),
                    _ => return,
                };
                error.borrow_mut().get_or_insert(failure);
            }
        })
        .register()
        .map_err(open_failed)?;
    let (mut hand_over, arrives) = rtrb::RingBuffer::new(1);
    let feeding = Feeding {
        arrives,
        feed: None,
        scratch: vec![0.0; MAX_FRAMES * 2],
        played: Arc::clone(played),
    };
    let listener = stream
        .add_local_listener_with_user_data(feeding)
        .process(|stream, feeding| feeding.process(stream))
        .register()
        .map_err(open_failed)?;
    let feed = feed(RATE)?;
    // The queue has room for the one feed.
    let _ = hand_over.push(feed);
    // The clock starts its count off the data thread.
    let started = MediaClock::now_ns();
    let values = format_pod(RATE, &[channel_position("FL"), channel_position("FR")]);
    let pod = Pod::from_bytes(&values).ok_or_else(|| gone(name))?;
    stream
        .connect(Direction::Output, None, flags, &mut [pod])
        .map_err(open_failed)?;

    let result = watch(&connection, &stream, node, &error, stop, played, started, &mut || {
        info!(endpoint, "monitor output open");
        opened(endpoint.clone());
    });
    // Leaves the data thread before the listener it calls goes away.
    let _ = stream.disconnect();
    drop(listener);
    drop(state_listener);
    debug!("monitor output stopped");
    result
}

#[expect(clippy::too_many_arguments, reason = "one call site; the parts of one open output")]
fn watch(
    connection: &Connection,
    stream: &StreamRc,
    node: Option<u32>,
    error: &std::cell::RefCell<Option<LiveError>>,
    stop: &AtomicBool,
    played: &Played,
    started_ns: u64,
    opened: &mut dyn FnMut(),
) -> Result<(), LiveError> {
    let name = MONITOR_OUTPUT;
    let deadline = Instant::now() + OPEN_LIMIT;
    let mut open = false;
    let (mut calls, mut last_call) = (0, started_ns);
    while !stop.load(Ordering::Acquire) {
        connection.turn(TURN);
        if let Some(error) = error.borrow().clone() {
            return Err(error);
        }
        if connection.lost() {
            return Err(LiveError {
                code: source_error_code::DEVICE_LOST,
                message: format!("the {name} stopped: the PipeWire daemon went away"),
            });
        }
        let now = MediaClock::now_ns();
        let seen = played.calls.load(Ordering::Acquire);
        if seen != calls {
            (calls, last_call) = (seen, now);
        }
        let linked = match node {
            Some(node) => {
                let graph = connection.graph.borrow();
                if !graph.nodes.contains_key(&node) {
                    return Err(gone(name));
                }
                match linked_only_to(&graph, stream.node_id(), node) {
                    Some(false) => {
                        return Err(LiveError {
                            code: source_error_code::DEVICE_LOST,
                            message: format!("the {name} is gone: the session manager moved it elsewhere"),
                        });
                    }
                    linked => linked == Some(true),
                }
            }
            None => true,
        };
        if !open && calls > 0 && linked {
            open = true;
            opened();
        }
        if !open && Instant::now() >= deadline {
            return Err(starved(name));
        }
        if open && now.saturating_sub(last_call) >= INPUT_STARVED_NS {
            return Err(starved(name));
        }
    }
    Ok(())
}
