//! Audio capture through PipeWire: microphones, system audio and what an output plays.
//!
//! One thread per session owns a connection and one input stream of `f32` at 48 kHz; PipeWire
//! converts to it. Its process callback runs on that thread, not on the data thread, so it may
//! use the [`AudioSink`] freely.
//!
//! **Microphone.** The stream names its node in `target.object` and tells the session manager
//! never to move it (`node.dont-reconnect`, `node.dont-fallback`, `node.dont-move`). Those are
//! requests, and each release of the session manager honours another set of them, so the session
//! also looks at the links itself: samples are taken only while the stream is linked from the
//! chosen node and from nothing else.
//!
//! **System audio** is everything other programs play and nothing Bridge plays. The stream is
//! left unconnected (`node.autoconnect = false`) and Bridge links to it the output ports of each
//! `Stream/Output/Audio` node, also of those that appear later. A stream is Bridge's own, and is
//! left out, when either
//!
//! - it carries the instance property every stream of this process is created with, or
//! - its process, or for a `PulseAudio` program the one in `application.process.id`, is this
//!   process or a child of it, however deep.
//!
//! The first holds where process ids are not comparable (a sandbox), the second covers children
//! that play (an `ffmpeg`, a browser helper), like process loopback excluding a process tree on
//! Windows. Names are not used: a second copy of Bridge has the same ones, and it is another
//! program, so it is heard. A stream in the link group of a sink is left out too: it is the far
//! side of a virtual sink or a filter chain, whose sound is taken at the streams that play into
//! it, and which would carry Bridge's monitor when the monitor plays into it.
//!
//! When this cannot be set up (no link factory, no ports without a session manager, a sandbox
//! that may not link), the session captures the monitor of the default sink instead and reports
//! the sink in [`LoopbackState`], as Windows does with plain loopback. The monitor follows the
//! default.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock, mpsc};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use bridge_contract::source_error_code;
use pipewire as pw;
use pw::link::Link;
use pw::properties::{PropertiesBox, properties};
use pw::spa::pod::Pod;
use pw::spa::utils::Direction;
use pw::stream::{Stream, StreamFlags, StreamListener, StreamRc, StreamState};
use rustix::time::{ClockId, clock_gettime};
use tracing::{debug, info, warn};

use super::pw_audio::{
    Connection, Graph, INSTANCE_PROPERTY, Identity, NodeEntry, SINK, SOURCE, STREAM_OUTPUT, TURN, VIRTUAL_SOURCE,
    channel_position, descends, failed, format_pod, gone, parent_of, unreachable_daemon,
};
use crate::audio_device::{InputWatch, MICROPHONE, OUTPUT, SYSTEM_AUDIO, loopback_stamp, starved};
use crate::audio_live::{AudioFormat, AudioSink, AudioWriter};
use crate::clock::MediaClock;
use crate::live::{LiveError, LiveStatus};
use crate::{AudioSession, LoopbackSource, LoopbackState};

/// The rate every capture asks for: the one the mixer runs at.
const RATE: u32 = 48_000;
/// The buffer asked of the graph: 10 ms.
const LATENCY: &str = "480/48000";
/// How long an open waits for its device and its links.
const OPEN_LIMIT: Duration = Duration::from_secs(2);
/// How long [`supported`] waits for a daemon.
const PROBE_LIMIT: Duration = Duration::from_secs(2);
/// A delay a stream reports beyond this is not believed.
const MAX_AGE_NS: u64 = 1_000_000_000;

/// The session manager or the sandbox refused a link once: later opens of system audio take the
/// monitor of the default sink at once.
static LINKS_REFUSED: AtomicBool = AtomicBool::new(false);
/// The reason for the fallback is logged once per process.
static WARNED: AtomicBool = AtomicBool::new(false);

/// Whether audio devices open: whether a PipeWire daemon answered when it was first asked. It
/// turns on the program mix and everything that needs it: `audio_mix`, `mixer_control`,
/// `audio_monitor`, `director`, `system_audio`, `visual_audio` and `overlay_sounds`.
pub(super) fn supported() -> bool {
    static SUPPORTED: OnceLock<bool> = OnceLock::new();
    *SUPPORTED.get_or_init(|| {
        let (answer, answered) = mpsc::channel();
        // A thread, so a daemon that hangs cannot hold the start of Bridge.
        let spawned = std::thread::Builder::new()
            .name("pipewire-probe".to_owned())
            .spawn(move || {
                let _ = answer.send(Connection::open(false).map(drop));
            });
        let result =
            spawned
                .map_err(|error| error.to_string())
                .and_then(|_| match answered.recv_timeout(PROBE_LIMIT) {
                    Ok(result) => result.map_err(|error| error.to_string()),
                    Err(_) => Err("no answer".to_owned()),
                });
        if let Err(error) = &result {
            info!(%error, "PipeWire does not answer, so Bridge has no audio");
        }
        result.is_ok()
    })
}

/// Captures the input `endpoint` into `sink`.
pub(super) fn open_input(endpoint: &str, sink: AudioSink) -> Result<Box<dyn AudioSession>, LiveError> {
    let target = Target::Device {
        endpoint: endpoint.to_owned(),
        monitor: false,
    };
    Ok(Box::new(Capture::open(target, sink, None)?))
}

/// Captures what the system plays into `sink`, and says in `state` when it had to fall back.
pub(super) fn open_system(sink: AudioSink, state: &LoopbackState) -> Result<Box<dyn AudioSession>, LiveError> {
    Ok(Box::new(Capture::open(
        Target::Programs(Rule::AllButBridge),
        sink,
        Some(state.clone()),
    )?))
}

/// Captures what an output or a process plays.
pub(super) fn open_loopback(source: LoopbackSource, sink: AudioSink) -> Result<Box<dyn AudioSession>, LiveError> {
    let target = match source {
        LoopbackSource::Endpoint(endpoint) => Target::Device {
            endpoint,
            monitor: true,
        },
        LoopbackSource::ProcessTree { pid, exclude } => Target::Programs(Rule::Tree { pid, exclude }),
    };
    Ok(Box::new(Capture::open(target, sink, None)?))
}

/// What a session reads.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Target {
    /// A source, or with `monitor` what a sink plays.
    Device { endpoint: String, monitor: bool },
    /// The streams of programs.
    Programs(Rule),
    /// The monitor of whatever the default sink is: the fallback of system audio.
    DefaultMonitor,
}

/// Which programs are captured.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Rule {
    AllButBridge,
    /// The tree of `pid`, or with `exclude` everything but it.
    Tree {
        pid: u32,
        exclude: bool,
    },
}

impl Target {
    /// The name error texts use.
    const fn device(&self) -> &'static str {
        match self {
            Self::Device { monitor: false, .. } => MICROPHONE,
            Self::Device { monitor: true, .. } => OUTPUT,
            Self::Programs(_) | Self::DefaultMonitor => SYSTEM_AUDIO,
        }
    }

    /// Only a microphone must keep delivering: nothing playing is silence.
    const fn starves(&self) -> bool {
        matches!(self, Self::Device { monitor: false, .. })
    }
}

/// A capture run by its own thread. Dropping it stops the thread.
#[derive(Debug)]
pub(super) struct Capture {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl AudioSession for Capture {}

impl Capture {
    /// Returns once the capture runs or has failed.
    fn open(target: Target, sink: AudioSink, state: Option<LoopbackState>) -> Result<Self, LiveError> {
        let device = target.device();
        let stop = Arc::new(AtomicBool::new(false));
        let (ready_tx, ready_rx) = mpsc::channel::<Result<(), LiveError>>();
        let name = match target {
            Target::Device { .. } => "audio-input",
            Target::Programs(_) | Target::DefaultMonitor => "audio-system",
        };
        let thread = std::thread::Builder::new()
            .name(name.to_owned())
            .spawn({
                let stop = Arc::clone(&stop);
                move || run(&target, &sink, state.as_ref(), &stop, &ready_tx)
            })
            .map_err(|error| failed(device, "thread did not start", &error))?;
        let ready = ready_rx.recv().unwrap_or_else(|_| {
            Err(LiveError {
                code: source_error_code::DEVICE_LOST,
                message: format!("the {device} thread ended before it opened"),
            })
        });
        match ready {
            Ok(()) => Ok(Self {
                stop,
                thread: Some(thread),
            }),
            Err(error) => {
                let _ = thread.join();
                Err(error)
            }
        }
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        // The thread looks at the flag every `TURN`.
        self.stop.store(true, Ordering::Release);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// What the callbacks of a stream and the loop around them share.
struct Shared {
    error: RefCell<Option<LiveError>>,
    watch: Cell<InputWatch>,
}

impl Shared {
    fn fail(&self, error: LiveError) {
        self.error.borrow_mut().get_or_insert(error);
    }
}

/// An open capture, on its thread.
struct Running {
    target: Target,
    // Fields drop in this order: the links and the listeners, then the stream, then the
    // connection.
    links: BTreeMap<(u32, u32), Link>,
    _listener: StreamListener<Packets>,
    _state_listener: StreamListener<()>,
    stream: StreamRc,
    shared: Rc<Shared>,
    /// The node of `Target::Device`.
    node: Option<u32>,
    /// The generation of the graph the links were last made for.
    linked: Option<u64>,
    connection: Connection,
}

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.stream.disconnect();
    }
}

fn run(
    target: &Target,
    sink: &AudioSink,
    state: Option<&LoopbackState>,
    stop: &AtomicBool,
    ready: &mpsc::Sender<Result<(), LiveError>>,
) {
    let mut running = match open(target, sink) {
        Ok(running) => running,
        Err(error) => {
            let _ = ready.send(Err(error));
            return;
        }
    };
    let name = running.target.device();
    let mut reported = None;
    report_fallback(&running, state, &mut reported);
    if !running.target.starves() {
        // Live as soon as it runs: nothing comes while nothing plays.
        sink.set_status(LiveStatus::Live);
    }
    info!(target = ?running.target, "{name} open");
    let _ = ready.send(Ok(()));
    while !stop.load(Ordering::Acquire) {
        running.connection.turn(TURN);
        if let Err(error) = running.check() {
            warn!(code = error.code, "{}", error.message);
            sink.set_status(LiveStatus::Failed(error));
            break;
        }
        report_fallback(&running, state, &mut reported);
    }
    if let Some(state) = state {
        state.set_endpoint(None);
    }
    debug!("{name} stopped");
}

/// The name of the sink whose monitor the input node `own` is linked from.
fn linked_sink(graph: &Graph, own: u32) -> Option<String> {
    let link = graph.links.values().find(|link| link.input_node == own)?;
    graph.nodes.get(&link.output_node).map(|node| node.name.clone())
}

/// Says which sink the fallback captures, and again when the session manager moves it. The links
/// say so, not the default metadata: what is reported is what is captured, and a connection that
/// has been open for long can miss a change of the metadata under load.
fn report_fallback(running: &Running, state: Option<&LoopbackState>, reported: &mut Option<String>) {
    let (Some(state), Target::DefaultMonitor) = (state, &running.target) else {
        return;
    };
    let linked = linked_sink(&running.connection.graph.borrow(), running.stream.node_id());
    // Between two links, while it moves, the previous sink stays.
    if linked.is_some() && linked != *reported {
        info!(
            endpoint = linked,
            "system audio takes the monitor of the default output"
        );
        state.set_endpoint(linked.clone());
        *reported = linked;
    }
}

/// Opens `target`. System audio that cannot link programs becomes the monitor of the default
/// sink.
fn open(target: &Target, sink: &AudioSink) -> Result<Running, LiveError> {
    let connect = || {
        Connection::open(true).map_err(|error| {
            debug!(%error, "cannot connect to PipeWire");
            unreachable_daemon(target.device())
        })
    };
    if *target != Target::Programs(Rule::AllButBridge) {
        return Running::open(connect()?, target.clone(), sink);
    }
    let reason = if LINKS_REFUSED.load(Ordering::Relaxed) {
        "PipeWire refused to link the streams of programs".to_owned()
    } else {
        match Running::open(connect()?, target.clone(), sink) {
            Ok(running) => return Ok(running),
            Err(error) => error.message,
        }
    };
    if !WARNED.swap(true, Ordering::Relaxed) {
        warn!("system audio takes the monitor of the default output instead, with Bridge's own sound in it: {reason}");
    }
    Running::open(connect()?, Target::DefaultMonitor, sink)
}

/// Turns the loop until `ready` says so.
fn wait_for(connection: &Connection, device: &str, mut ready: impl FnMut() -> bool) -> Result<(), LiveError> {
    let deadline = Instant::now() + OPEN_LIMIT;
    while !ready() {
        if connection.lost() {
            return Err(unreachable_daemon(device));
        }
        if Instant::now() >= deadline {
            return Err(LiveError {
                code: source_error_code::DEVICE_LOST,
                message: format!("the {device} did not start within 2 s"),
            });
        }
        connection.turn(TURN);
    }
    Ok(())
}

/// The node of a device target and the positions of its channels, once it has ports.
fn device_node(
    connection: &Connection,
    endpoint: &str,
    monitor: bool,
    device: &str,
) -> Result<(u32, Vec<u32>), LiveError> {
    let classes: &[&str] = if monitor { &[SINK] } else { &[SOURCE, VIRTUAL_SOURCE] };
    let node = connection
        .graph
        .borrow()
        .find(endpoint, classes)
        .ok_or_else(|| gone(device))?;
    let positions = |graph: &Graph| -> Vec<u32> {
        // The output ports of a sink are its monitor.
        let ports = graph.ports_of(node, true);
        ports.iter().map(|(_, port)| channel_position(&port.channel)).collect()
    };
    // A device that was just plugged in has no ports for a moment.
    wait_for(connection, device, || !positions(&connection.graph.borrow()).is_empty())?;
    let positions = positions(&connection.graph.borrow());
    Ok((node, positions))
}

/// The properties every capture stream has.
fn stream_properties(name: &str) -> PropertiesBox {
    let mut props = properties! {
        "media.type" => "Audio",
        "media.category" => "Capture",
        "media.role" => "Production",
        "application.name" => "MoonBase Bridge",
        "node.latency" => LATENCY,
        "state.restore-target" => "false",
        "state.restore-props" => "false",
    };
    props.insert("node.name", name);
    props.insert(INSTANCE_PROPERTY, Identity::this().instance.as_str());
    props
}

/// How the stream of a target is made.
struct Plan {
    /// The node of `Target::Device`.
    node: Option<u32>,
    flags: StreamFlags,
    props: PropertiesBox,
    positions: Vec<u32>,
}

fn plan(connection: &Connection, target: &Target) -> Result<Plan, LiveError> {
    let device = target.device();
    let stereo = vec![channel_position("FL"), channel_position("FR")];
    let mut node = None;
    let mut flags = StreamFlags::MAP_BUFFERS;
    let (props, positions) = match target {
        Target::Device { endpoint, monitor } => {
            let (id, positions) = device_node(connection, endpoint, *monitor, device)?;
            node = Some(id);
            flags |= StreamFlags::AUTOCONNECT | StreamFlags::DONT_RECONNECT;
            let mut props = stream_properties(if *monitor {
                "moonbase-bridge-loopback"
            } else {
                "moonbase-bridge-microphone"
            });
            props.insert("target.object", endpoint.as_str());
            for property in ["node.dont-reconnect", "node.dont-fallback", "node.dont-move"] {
                props.insert(property, "true");
            }
            if *monitor {
                props.insert("stream.capture.sink", "true");
            }
            if positions.len() > 2 {
                warn!(
                    endpoint,
                    channels = positions.len(),
                    "the {device} has more than two channels; Bridge uses the first two"
                );
            }
            (props, positions)
        }
        Target::DefaultMonitor => {
            if connection.graph.borrow().default_sink.is_none() {
                return Err(LiveError {
                    code: source_error_code::DEVICE_LOST,
                    message: format!("the {device} has no default output"),
                });
            }
            flags |= StreamFlags::AUTOCONNECT;
            let mut props = stream_properties("moonbase-bridge-system-fallback");
            props.insert("stream.capture.sink", "true");
            (props, stereo)
        }
        Target::Programs(_) => {
            if !connection.graph.borrow().link_factory {
                return Err(LiveError {
                    code: source_error_code::UNSUPPORTED,
                    message: "PipeWire has no link factory".to_owned(),
                });
            }
            let mut props = stream_properties("moonbase-bridge-system-audio");
            props.insert("node.autoconnect", "false");
            (props, stereo)
        }
    };
    Ok(Plan {
        node,
        flags,
        props,
        positions,
    })
}

impl Running {
    fn open(connection: Connection, target: Target, sink: &AudioSink) -> Result<Self, LiveError> {
        let device = target.device();
        let Plan {
            node,
            flags,
            mut props,
            positions,
        } = plan(&connection, &target)?;
        props.insert("stream.dont-remix", "true");

        let in_channels = positions.len();
        let out_channels = u16::try_from(in_channels.min(2)).unwrap_or(2);
        let format = AudioFormat {
            sample_rate: RATE,
            channels: out_channels,
        };
        let open_failed = |error: pw::Error| failed(device, "could not be opened", &error);
        let stream = StreamRc::new(connection.core.clone(), "MoonBase Bridge", props).map_err(open_failed)?;
        let shared = Rc::new(Shared {
            error: RefCell::new(None),
            watch: Cell::new(InputWatch::new(MediaClock::now_ns())),
        });
        let streaming = Rc::new(Cell::new(false));
        let state_listener = stream
            .add_local_listener::<()>()
            .state_changed({
                let shared = Rc::clone(&shared);
                let streaming = Rc::clone(&streaming);
                move |_, (), _, new| match new {
                    StreamState::Error(message) => shared.fail(failed(device, "stopped", &message)),
                    StreamState::Unconnected => shared.fail(gone(device)),
                    StreamState::Paused | StreamState::Streaming => streaming.set(true),
                    StreamState::Connecting => {}
                }
            })
            .register()
            .map_err(open_failed)?;
        let packets = Packets {
            writer: sink.start(format),
            sink: sink.clone(),
            shared: Rc::clone(&shared),
            graph: Rc::clone(&connection.graph),
            node,
            stamped: !matches!(target, Target::Device { monitor: false, .. }),
            scratch: vec![0.0; 8192 * usize::from(out_channels)],
            in_channels,
            out_channels: usize::from(out_channels),
            live: false,
        };
        let listener = stream
            .add_local_listener_with_user_data(packets)
            .process(|stream, packets| packets.process(stream))
            .register()
            .map_err(open_failed)?;
        let values = format_pod(RATE, &positions);
        let pod = Pod::from_bytes(&values).ok_or_else(|| gone(device))?;
        stream
            .connect(Direction::Input, None, flags, &mut [pod])
            .map_err(open_failed)?;

        let mut running = Self {
            target,
            links: BTreeMap::new(),
            _listener: listener,
            _state_listener: state_listener,
            stream,
            shared,
            node,
            linked: None,
            connection,
        };
        running.wait_until_ready(&streaming)?;
        Ok(running)
    }

    fn wait_until_ready(&mut self, streaming: &Cell<bool>) -> Result<(), LiveError> {
        let device = self.target.device();
        let (connection, stream, shared, node) = (&self.connection, &self.stream, &self.shared, self.node);
        let programs = matches!(self.target, Target::Programs(_));
        let fallback = self.target == Target::DefaultMonitor;
        wait_for(connection, device, || {
            if shared.error.borrow().is_some() {
                return true;
            }
            if !streaming.get() {
                return false;
            }
            let own = stream.node_id();
            let graph = connection.graph.borrow();
            match node {
                Some(target) => linked_only_to(&graph, own, target) == Some(true),
                // Without its ports nothing could ever be linked to it.
                None if programs => graph.ports_of(own, false).len() == 2,
                None if fallback => linked_sink(&graph, own).is_some(),
                None => true,
            }
        })?;
        self.check()?;
        if programs {
            // A refusal arrives after the request.
            self.connection.sync(super::pw_audio::SYNC_LIMIT);
            self.check()?;
        }
        Ok(())
    }

    /// One look at the graph after a turn of the loop: links new programs, and says why the
    /// capture cannot go on.
    fn check(&mut self) -> Result<(), LiveError> {
        let device = self.target.device();
        if let Some(error) = self.shared.error.borrow().clone() {
            return Err(error);
        }
        if self.connection.lost() {
            return Err(LiveError {
                code: source_error_code::DEVICE_LOST,
                message: format!("the {device} stopped: the PipeWire daemon went away"),
            });
        }
        if let Some(node) = self.node {
            let graph = self.connection.graph.borrow();
            if !graph.nodes.contains_key(&node) {
                return Err(gone(device));
            }
            if linked_only_to(&graph, self.stream.node_id(), node) == Some(false) {
                return Err(LiveError {
                    code: source_error_code::DEVICE_LOST,
                    message: format!("the {device} is gone: the session manager moved the capture elsewhere"),
                });
            }
        }
        if let Target::Programs(rule) = self.target {
            self.link_programs(rule)?;
        }
        if self.target.starves() && self.shared.watch.get().starved(MediaClock::now_ns()) {
            return Err(starved(device));
        }
        Ok(())
    }

    /// Makes the links the graph asks for now, and drops the others.
    fn link_programs(&mut self, rule: Rule) -> Result<(), LiveError> {
        if self.connection.refused() {
            LINKS_REFUSED.store(true, Ordering::Relaxed);
            return Err(LiveError {
                code: source_error_code::DEVICE_LOST,
                message: "PipeWire refused to link the streams of programs".to_owned(),
            });
        }
        let own = self.stream.node_id();
        let (generation, wanted) = {
            let graph = self.connection.graph.borrow();
            if self.linked == Some(graph.generation) {
                return Ok(());
            }
            (
                graph.generation,
                wanted_links(&graph, own, rule, Identity::this(), &parent_of),
            )
        };
        self.linked = Some(generation);
        self.links.retain(|ports, _| wanted.contains_key(ports));
        for (&(output, input), &node) in &wanted {
            if self.links.contains_key(&(output, input)) {
                continue;
            }
            let mut props = PropertiesBox::new();
            props.insert("link.output.node", node.to_string());
            props.insert("link.output.port", output.to_string());
            props.insert("link.input.node", own.to_string());
            props.insert("link.input.port", input.to_string());
            props.insert("object.linger", "false");
            match self.connection.core.create_object::<Link>("link-factory", &props) {
                Ok(link) => {
                    debug!(node, output, input, "system audio takes a stream");
                    self.links.insert((output, input), link);
                }
                Err(error) => return Err(failed(SYSTEM_AUDIO, "could not link a program", &error)),
            }
        }
        Ok(())
    }
}

/// Whether the input node `own` is linked from `target` and nothing else. `None` while it is not
/// linked at all.
fn linked_only_to(graph: &Graph, own: u32, target: u32) -> Option<bool> {
    let mut from = graph.links.values().filter(|link| link.input_node == own).peekable();
    from.peek()?;
    Some(from.all(|link| link.output_node == target))
}

/// Whether the stream `node` is captured under `rule`. `None` while that is not known yet.
fn selected(
    graph: &Graph,
    node: &NodeEntry,
    rule: Rule,
    identity: &Identity,
    parents: &dyn Fn(u32) -> Option<u32>,
) -> Option<bool> {
    let info = node.info.as_ref()?;
    let daemon_pid = match node.client {
        Some(client) => Some(*graph.clients.get(&client)?),
        None => None,
    };
    let in_tree = |root: u32| {
        [daemon_pid, info.app_pid]
            .into_iter()
            .flatten()
            .any(|pid| descends(pid, root, parents))
    };
    Some(match rule {
        Rule::AllButBridge => info.instance.as_ref() != Some(&identity.instance) && !in_tree(identity.pid),
        Rule::Tree { pid, exclude } => in_tree(pid) != exclude,
    })
}

/// The links `own` needs, as (output port, input port) with the node of the output. The left
/// channels of a stream go to the left input and the right ones to the right; a centre goes to
/// both.
fn wanted_links(
    graph: &Graph,
    own: u32,
    rule: Rule,
    identity: &Identity,
    parents: &dyn Fn(u32) -> Option<u32>,
) -> BTreeMap<(u32, u32), u32> {
    let inputs = graph.ports_of(own, false);
    let input = |channel: &str| {
        inputs
            .iter()
            .find(|(_, port)| port.channel == channel)
            .map(|(id, _)| *id)
    };
    let (Some(left), Some(right)) = (input("FL"), input("FR")) else {
        return BTreeMap::new();
    };
    let sink_groups: BTreeSet<&str> = graph
        .nodes
        .values()
        .filter(|node| node.class == SINK)
        .filter_map(|node| node.info.as_ref()?.link_group.as_deref())
        .collect();
    let mut links = BTreeMap::new();
    for (&id, node) in &graph.nodes {
        if id == own || node.class != STREAM_OUTPUT {
            continue;
        }
        let group = node.info.as_ref().and_then(|info| info.link_group.as_deref());
        if group.is_some_and(|group| sink_groups.contains(group))
            || selected(graph, node, rule, identity, parents) != Some(true)
        {
            continue;
        }
        for (port, entry) in graph.ports_of(id, true) {
            let (to_left, to_right) = sides(&entry.channel);
            if to_left {
                links.insert((port, left), id);
            }
            if to_right {
                links.insert((port, right), id);
            }
        }
    }
    links
}

/// Which inputs a channel goes to: left, right.
fn sides(channel: &str) -> (bool, bool) {
    match channel {
        "FL" | "SL" | "RL" | "FLC" => (true, false),
        "FR" | "SR" | "RR" | "FRC" => (false, true),
        "LFE" => (false, false),
        _ => match channel.strip_prefix("AUX").and_then(|n| n.parse::<u32>().ok()) {
            // The first two of a device without positions are its left and right.
            Some(0) => (true, false),
            Some(1) => (false, true),
            Some(_) => (false, false),
            // MONO, FC, RC and a port without a name.
            None => (true, true),
        },
    }
}

/// What the process callback needs.
struct Packets {
    writer: AudioWriter,
    sink: AudioSink,
    shared: Rc<Shared>,
    graph: Rc<RefCell<Graph>>,
    node: Option<u32>,
    /// Not a microphone: a stamp far from the clock is not believed.
    stamped: bool,
    scratch: Vec<f32>,
    in_channels: usize,
    out_channels: usize,
    live: bool,
}

/// `CLOCK_MONOTONIC` in nanoseconds, the clock of `pw_time.now`.
fn monotonic_ns() -> i128 {
    let time = clock_gettime(ClockId::Monotonic);
    i128::from(time.tv_sec) * 1_000_000_000 + i128::from(time.tv_nsec)
}

/// The `MediaClock` time at the end of the newest packet of `stream`: now, less the delay from
/// the device and less the time since the graph reported it.
fn packet_end_ns(stream: &Stream) -> u64 {
    let now = MediaClock::now_ns();
    let Ok(time) = stream.time() else { return now };
    let rate = time.rate();
    if time.now() == 0 || rate.denom == 0 {
        return now;
    }
    let delay = i128::from(time.delay()) * i128::from(rate.num) * 1_000_000_000 / i128::from(rate.denom);
    let age = monotonic_ns() - i128::from(time.now()) + delay;
    let age = u64::try_from(age.max(0)).unwrap_or(u64::MAX);
    if age > MAX_AGE_NS {
        return now;
    }
    now.saturating_sub(age)
}

impl Packets {
    fn process(&mut self, stream: &Stream) {
        let Some(mut buffer) = stream.dequeue_buffer() else {
            return;
        };
        // Nothing but the chosen device is ever taken.
        if let Some(target) = self.node
            && linked_only_to(&self.graph.borrow(), stream.node_id(), target) != Some(true)
        {
            return;
        }
        let Some(data) = buffer.datas_mut().first_mut() else {
            return;
        };
        let (offset, size) = (data.chunk().offset() as usize, data.chunk().size() as usize);
        let Some(bytes) = data.data() else { return };
        let start = offset.min(bytes.len());
        let bytes = &bytes[start..start.saturating_add(size).min(bytes.len())];
        let frame = self.in_channels * size_of::<f32>();
        let frames = bytes.len() / frame;
        if frames == 0 {
            return;
        }
        if self.scratch.len() < frames * self.out_channels {
            self.scratch.resize(frames * self.out_channels, 0.0);
        }
        let out = &mut self.scratch[..frames * self.out_channels];
        for (source, target) in bytes.chunks_exact(frame).zip(out.chunks_exact_mut(self.out_channels)) {
            for (sample, value) in source.as_chunks::<4>().0.iter().zip(target.iter_mut()) {
                *value = f32::from_le_bytes(*sample);
            }
        }
        let length = frames as u64 * 1_000_000_000 / u64::from(RATE);
        let start = packet_end_ns(stream).saturating_sub(length);
        let start = if self.stamped {
            loopback_stamp(Some(start), frames, RATE, MediaClock::now_ns())
        } else {
            start
        };
        self.writer.write(out, Some(start));
        self.shared.watch.set({
            let mut watch = self.shared.watch.get();
            watch.packet(MediaClock::now_ns());
            watch
        });
        if !self.live {
            self.live = true;
            self.sink.set_status(LiveStatus::Live);
        }
    }
}

#[cfg(test)]
#[path = "audio_pw_tests.rs"]
mod pw_tests;

#[cfg(test)]
mod tests {
    use super::super::pw_audio::{NodeDetails, PortEntry};
    use super::*;

    fn stream(client: u32, app_pid: Option<u32>) -> NodeEntry {
        NodeEntry {
            class: STREAM_OUTPUT.to_owned(),
            client: Some(client),
            info: Some(NodeDetails {
                app_pid,
                ..NodeDetails::default()
            }),
            ..NodeEntry::default()
        }
    }

    fn port(node: u32, output: bool, channel: &str) -> PortEntry {
        PortEntry {
            node,
            index: u32::from(channel == "FR"),
            output,
            channel: channel.to_owned(),
        }
    }

    fn identity() -> Identity {
        Identity {
            pid: 100,
            instance: "100-1".to_owned(),
        }
    }

    /// Bridge is 100 and its `ffmpeg` 101; another Bridge is 200; `pipewire-pulse` is 300.
    fn parents(pid: u32) -> Option<u32> {
        match pid {
            101 => Some(100),
            100 | 200 | 300 | 400 => Some(50),
            _ => None,
        }
    }

    fn graph(streams: Vec<(u32, NodeEntry)>) -> Graph {
        let mut graph = Graph::default();
        graph.clients.extend([(1, 100), (2, 101), (3, 200), (4, 300)]);
        graph.ports.insert(1, port(5, false, "FL"));
        graph.ports.insert(2, port(5, false, "FR"));
        for (id, node) in streams {
            graph.ports.insert(id * 10, port(id, true, "FL"));
            graph.ports.insert(id * 10 + 1, port(id, true, "FR"));
            graph.nodes.insert(id, node);
        }
        graph
    }

    fn captured(graph: &Graph, rule: Rule) -> Vec<u32> {
        let mut nodes: Vec<u32> = wanted_links(graph, 5, rule, &identity(), &parents)
            .into_values()
            .collect();
        nodes.dedup();
        nodes
    }

    #[test]
    fn every_program_but_bridge_and_its_children_is_taken() {
        let mut marked = stream(9, None);
        marked.info.as_mut().unwrap().instance = Some("100-1".to_owned());
        let mut graph = graph(vec![
            (11, stream(1, Some(100))),
            (12, stream(2, None)),
            (13, stream(3, Some(200))),
            (14, stream(4, Some(400))),
            (15, stream(4, Some(101))),
            (16, marked),
        ]);
        graph.clients.insert(9, 7);
        // Another Bridge and a PulseAudio program; not this one, its child over either protocol,
        // or a stream of this instance seen from another process id space.
        assert_eq!(captured(&graph, Rule::AllButBridge), [13, 14]);
        assert_eq!(
            captured(
                &graph,
                Rule::Tree {
                    pid: 100,
                    exclude: false
                }
            ),
            [11, 12, 15]
        );
    }

    #[test]
    fn a_stream_is_not_linked_before_it_is_known() {
        let mut unknown = stream(3, None);
        unknown.info = None;
        let graph = graph(vec![(11, unknown), (12, stream(77, None))]);
        assert_eq!(captured(&graph, Rule::AllButBridge), Vec::<u32>::new());
    }

    #[test]
    fn the_far_side_of_a_virtual_sink_is_not_taken_twice() {
        let mut filter = stream(3, None);
        filter.info.as_mut().unwrap().link_group = Some("chain".to_owned());
        let mut loopback = stream(3, None);
        loopback.info.as_mut().unwrap().link_group = Some("mic-to-speakers".to_owned());
        let mut graph = graph(vec![(11, filter), (12, loopback)]);
        let mut sink = stream(3, None);
        SINK.clone_into(&mut sink.class);
        sink.info.as_mut().unwrap().link_group = Some("chain".to_owned());
        graph.nodes.insert(20, sink);
        assert_eq!(captured(&graph, Rule::AllButBridge), [12]);
    }

    #[test]
    fn channels_go_to_their_side() {
        let graph = graph(vec![(11, stream(3, None))]);
        let links: Vec<_> = wanted_links(&graph, 5, Rule::AllButBridge, &identity(), &parents)
            .into_keys()
            .collect();
        assert_eq!(links, [(110, 1), (111, 2)]);
        assert_eq!(sides("MONO"), (true, true));
        assert_eq!(sides("FC"), (true, true));
        assert_eq!(sides("RR"), (false, true));
        assert_eq!(sides("AUX0"), (true, false));
        assert_eq!(sides("LFE"), (false, false));
    }
}
