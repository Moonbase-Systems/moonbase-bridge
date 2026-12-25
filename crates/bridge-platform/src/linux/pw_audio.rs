//! What the audio list, capture and playback share: a connection to the PipeWire daemon with a
//! mirror of the part of its graph they read, and the rules that are plain functions.
//!
//! Every user owns its connection and runs its loop on its own thread: a session, an output and
//! the device list do not share state, a daemon that restarts ends each of them on its own, and
//! stopping one is leaving a loop and dropping it. PipeWire objects are not `Send`, so a
//! [`Connection`] never leaves the thread that made it.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap};
use std::rc::Rc;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use bridge_contract::source_error_code;
use pipewire as pw;
use pw::context::ContextRc;
use pw::core::{CoreRc, PW_ID_CORE};
use pw::loop_::Timeout;
use pw::main_loop::MainLoopRc;
use pw::metadata::{Metadata, MetadataListener};
use pw::node::{Node as NodeProxy, NodeListener};
use pw::properties::PropertiesBox;
use pw::registry::{GlobalObject, Listener as RegistryListener, RegistryRc};
use pw::spa::param::ParamType;
use pw::spa::param::audio::{AudioFormat as SampleFormat, AudioInfoRaw};
use pw::spa::pod::serialize::PodSerializer;
use pw::spa::pod::{Object, Value};
use pw::spa::sys as spa_sys;
use pw::spa::utils::SpaTypes;
use pw::spa::utils::dict::DictRef;
use pw::types::ObjectType;

use crate::live::LiveError;

/// The node property that marks a stream of this Bridge, next to the check by process id.
pub(super) const INSTANCE_PROPERTY: &str = "moonbase.bridge.instance";
/// How long one round trip to the daemon may take.
pub(super) const SYNC_LIMIT: Duration = Duration::from_secs(2);
/// One turn of a loop: how often a thread looks at its stop flag.
pub(super) const TURN: Duration = Duration::from_millis(50);

const EPERM: i32 = -1;
const EACCES: i32 = -13;
const EPIPE: i32 = -32;
const ECONNRESET: i32 = -104;

/// A node of the graph, as far as audio reads it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct NodeEntry {
    pub(super) name: String,
    pub(super) class: String,
    pub(super) description: Option<String>,
    pub(super) client: Option<u32>,
    /// What only the node's info says. `None` until it arrived, and for classes that are not
    /// bound.
    pub(super) info: Option<NodeDetails>,
}

/// The properties of a node that its registry entry does not carry.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct NodeDetails {
    /// `application.process.id`: for a `PulseAudio` program the process behind `pipewire-pulse`.
    pub(super) app_pid: Option<u32>,
    pub(super) link_group: Option<String>,
    pub(super) instance: Option<String>,
}

/// A port of a node.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct PortEntry {
    pub(super) node: u32,
    /// The index of the port on its node.
    pub(super) index: u32,
    pub(super) output: bool,
    /// `audio.channel`, empty when the port has none.
    pub(super) channel: String,
}

/// A link between two ports.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct LinkEntry {
    pub(super) output_node: u32,
    pub(super) input_node: u32,
}

/// The mirror of the graph.
#[derive(Debug, Default)]
pub(super) struct Graph {
    pub(super) nodes: BTreeMap<u32, NodeEntry>,
    pub(super) ports: BTreeMap<u32, PortEntry>,
    pub(super) links: BTreeMap<u32, LinkEntry>,
    /// `pipewire.sec.pid` of every client: the process the daemon saw on the socket.
    pub(super) clients: HashMap<u32, u32>,
    pub(super) default_sink: Option<String>,
    pub(super) default_source: Option<String>,
    pub(super) link_factory: bool,
    /// Counts changes, so a user only looks again when something moved.
    pub(super) generation: u64,
}

impl Graph {
    /// The node called `name` whose class is one of `classes`.
    pub(super) fn find(&self, name: &str, classes: &[&str]) -> Option<u32> {
        self.nodes
            .iter()
            .find(|(_, node)| node.name == name && classes.contains(&node.class.as_str()))
            .map(|(id, _)| *id)
    }

    /// The ports of `node` in one direction, in the order of the node.
    pub(super) fn ports_of(&self, node: u32, output: bool) -> Vec<(u32, &PortEntry)> {
        let mut ports: Vec<_> = self
            .ports
            .iter()
            .filter(|(_, port)| port.node == node && port.output == output)
            .map(|(id, port)| (*id, port))
            .collect();
        ports.sort_by_key(|(_, port)| port.index);
        ports
    }
}

struct Bound {
    // The listener goes before its proxy.
    _listener: NodeListener,
    _node: NodeProxy,
}

struct BoundMetadata {
    _listener: MetadataListener,
    _metadata: Metadata,
    /// Kept to bind it again.
    global: GlobalObject<PropertiesBox>,
}

#[derive(Default)]
struct Flags {
    done: Cell<Option<i32>>,
    lost: Cell<bool>,
    /// The daemon refused something this connection asked for.
    refused: Cell<bool>,
}

/// A connection to the daemon and the mirror of its graph.
pub(super) struct Connection {
    // Fields drop in this order: listeners and proxies before what they belong to.
    _registry_listener: RegistryListener,
    _bound: Rc<RefCell<HashMap<u32, Bound>>>,
    metadata: Rc<RefCell<Option<BoundMetadata>>>,
    _core_listener: pw::core::Listener,
    registry: RegistryRc,
    pub(super) core: CoreRc,
    _context: ContextRc,
    mainloop: MainLoopRc,
    pub(super) graph: Rc<RefCell<Graph>>,
    flags: Rc<Flags>,
}

impl std::fmt::Debug for Connection {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("Connection").finish_non_exhaustive()
    }
}

/// The error of a daemon that is not there or does not answer. `device` names what failed.
pub(super) fn unreachable_daemon(device: &str) -> LiveError {
    LiveError {
        code: source_error_code::DEVICE_LOST,
        message: format!("the {device} could not be opened: PipeWire does not answer"),
    }
}

/// A `source.error` for a failed PipeWire call.
pub(super) fn failed(device: &str, what: &str, error: &dyn std::fmt::Display) -> LiveError {
    LiveError {
        code: source_error_code::DEVICE_LOST,
        message: format!("the {device} {what}: {error}"),
    }
}

/// A device that is not in the graph.
pub(super) fn gone(device: &str) -> LiveError {
    LiveError {
        code: source_error_code::DEVICE_LOST,
        message: format!("the {device} is unplugged or does not exist"),
    }
}

impl Connection {
    /// Connects and reads the graph. `bind_nodes` also reads the info of the nodes that linking
    /// needs.
    pub(super) fn open(bind_nodes: bool) -> Result<Self, pw::Error> {
        pw::init();
        let mainloop = MainLoopRc::new(None)?;
        let context = ContextRc::new(&mainloop, None)?;
        let core = context.connect_rc(None)?;
        let registry = core.get_registry_rc()?;
        let graph = Rc::new(RefCell::new(Graph::default()));
        let flags = Rc::new(Flags::default());
        let bound = Rc::new(RefCell::new(HashMap::new()));
        let metadata = Rc::new(RefCell::new(None));

        let core_listener = core
            .add_listener_local()
            .done({
                let flags = Rc::clone(&flags);
                move |id, seq| {
                    if id == PW_ID_CORE {
                        flags.done.set(Some(seq.seq()));
                    }
                }
            })
            .error({
                let flags = Rc::clone(&flags);
                move |id, _, result, message| {
                    tracing::debug!(id, result, message, "PipeWire error");
                    if id == PW_ID_CORE && (result == EPIPE || result == ECONNRESET) {
                        flags.lost.set(true);
                    }
                    if result == EPERM || result == EACCES {
                        flags.refused.set(true);
                    }
                }
            })
            .register();

        let weak = registry.downgrade();
        let registry_listener = registry
            .add_listener_local()
            .global({
                let graph = Rc::clone(&graph);
                let bound = Rc::clone(&bound);
                let metadata = Rc::clone(&metadata);
                move |global| {
                    let Some(registry) = weak.upgrade() else { return };
                    on_global(&registry, &graph, &bound, &metadata, bind_nodes, global);
                }
            })
            .global_remove({
                let graph = Rc::clone(&graph);
                let bound = Rc::clone(&bound);
                move |id| {
                    bound.borrow_mut().remove(&id);
                    let mut graph = graph.borrow_mut();
                    graph.nodes.remove(&id);
                    graph.ports.remove(&id);
                    graph.links.remove(&id);
                    graph.clients.remove(&id);
                    graph.generation += 1;
                }
            })
            .register();

        let connection = Self {
            _registry_listener: registry_listener,
            _bound: bound,
            metadata,
            _core_listener: core_listener,
            registry,
            core,
            _context: context,
            mainloop,
            graph,
            flags,
        };
        // Once for the globals, once for what binding them sends.
        for _ in 0..2 {
            if !connection.sync(SYNC_LIMIT) {
                return Err(pw::Error::CreationFailed);
            }
        }
        Ok(connection)
    }

    /// Asks for the defaults anew: binding their metadata again sends every value. A connection
    /// that stays open can miss a change under load (seen with `PipeWire` 1.0.5 and `WirePlumber`
    /// 0.4), and then holds the old default for good.
    pub(super) fn refresh_defaults(&self) {
        let Some(bound) = self.metadata.borrow_mut().take() else {
            return;
        };
        bind_defaults(&self.registry, &self.graph, &self.metadata, bound.global);
    }

    /// Runs the loop for at most `wait`.
    pub(super) fn turn(&self, wait: Duration) {
        self.mainloop.loop_().iterate(Timeout::Finite(wait));
    }

    /// Waits until the daemon has answered everything asked so far. `false` when it did not
    /// within `limit`, or the connection is lost.
    pub(super) fn sync(&self, limit: Duration) -> bool {
        let Ok(seq) = self.core.sync(0) else {
            return false;
        };
        let deadline = Instant::now() + limit;
        while self.flags.done.get() != Some(seq.seq()) {
            let left = deadline.saturating_duration_since(Instant::now());
            if self.lost() || left.is_zero() {
                return false;
            }
            self.turn(left.min(TURN));
        }
        true
    }

    /// Whether the daemon went away.
    pub(super) fn lost(&self) -> bool {
        self.flags.lost.get()
    }

    /// Whether the daemon refused a request for lack of permission.
    pub(super) fn refused(&self) -> bool {
        self.flags.refused.get()
    }
}

fn number(props: &DictRef, key: &str) -> Option<u32> {
    props.get(key).and_then(|value| value.parse().ok())
}

fn on_global(
    registry: &RegistryRc,
    graph: &Rc<RefCell<Graph>>,
    bound: &Rc<RefCell<HashMap<u32, Bound>>>,
    metadata: &Rc<RefCell<Option<BoundMetadata>>>,
    bind_nodes: bool,
    global: &GlobalObject<&DictRef>,
) {
    let Some(props) = global.props else { return };
    let id = global.id;
    match global.type_ {
        ObjectType::Node => {
            let class = props.get("media.class").unwrap_or_default().to_owned();
            let bind = bind_nodes && (class == STREAM_OUTPUT || class == SINK);
            let entry = NodeEntry {
                name: props.get("node.name").unwrap_or_default().to_owned(),
                class,
                description: props
                    .get("node.description")
                    .or_else(|| props.get("node.nick"))
                    .map(str::to_owned),
                client: number(props, "client.id"),
                info: None,
            };
            graph.borrow_mut().nodes.insert(id, entry);
            if bind {
                bind_node(registry, graph, bound, global);
            }
        }
        ObjectType::Port => {
            let (Some(node), Some(direction)) = (number(props, "node.id"), props.get("port.direction")) else {
                return;
            };
            let entry = PortEntry {
                node,
                index: number(props, "port.id").unwrap_or(id),
                output: direction == "out",
                channel: props.get("audio.channel").unwrap_or_default().to_owned(),
            };
            graph.borrow_mut().ports.insert(id, entry);
        }
        ObjectType::Link => {
            let (Some(output_node), Some(input_node)) =
                (number(props, "link.output.node"), number(props, "link.input.node"))
            else {
                return;
            };
            let entry = LinkEntry {
                output_node,
                input_node,
            };
            graph.borrow_mut().links.insert(id, entry);
        }
        ObjectType::Client => {
            if let Some(pid) = number(props, "pipewire.sec.pid") {
                graph.borrow_mut().clients.insert(id, pid);
            }
        }
        ObjectType::Factory => {
            if props.get("factory.name") == Some("link-factory") {
                graph.borrow_mut().link_factory = true;
            }
        }
        ObjectType::Metadata => {
            if props.get("metadata.name") == Some("default") {
                bind_defaults(registry, graph, metadata, global.to_owned());
            }
            return;
        }
        _ => return,
    }
    graph.borrow_mut().generation += 1;
}

/// Reads the info of a node.
fn bind_node(
    registry: &RegistryRc,
    graph: &Rc<RefCell<Graph>>,
    bound: &Rc<RefCell<HashMap<u32, Bound>>>,
    global: &GlobalObject<&DictRef>,
) {
    let id = global.id;
    let Ok(node) = registry.bind::<NodeProxy, _>(global) else {
        return;
    };
    let listener = node
        .add_listener_local()
        .info({
            let graph = Rc::clone(graph);
            move |info| {
                let Some(props) = info.props() else { return };
                let details = NodeDetails {
                    app_pid: number(props, "application.process.id"),
                    link_group: props.get("node.link-group").map(str::to_owned),
                    instance: props.get(INSTANCE_PROPERTY).map(str::to_owned),
                };
                let mut graph = graph.borrow_mut();
                if let Some(node) = graph.nodes.get_mut(&id)
                    && node.info.as_ref() != Some(&details)
                {
                    node.info = Some(details);
                    graph.generation += 1;
                }
            }
        })
        .register();
    bound.borrow_mut().insert(
        id,
        Bound {
            _listener: listener,
            _node: node,
        },
    );
}

/// Follows the default sink and source.
fn bind_defaults(
    registry: &RegistryRc,
    graph: &Rc<RefCell<Graph>>,
    metadata: &Rc<RefCell<Option<BoundMetadata>>>,
    global: GlobalObject<PropertiesBox>,
) {
    let Ok(proxy) = registry.bind::<Metadata, _>(&global) else {
        return;
    };
    let listener = proxy
        .add_listener_local()
        .property({
            let graph = Rc::clone(graph);
            move |_, key, _, value| {
                let name = value.and_then(default_name);
                let mut graph = graph.borrow_mut();
                match key {
                    Some("default.audio.sink") => graph.default_sink = name,
                    Some("default.audio.source") => graph.default_source = name,
                    // Every property is gone.
                    None => (graph.default_sink, graph.default_source) = (None, None),
                    Some(_) => return 0,
                }
                graph.generation += 1;
                0
            }
        })
        .register();
    *metadata.borrow_mut() = Some(BoundMetadata {
        _listener: listener,
        _metadata: proxy,
        global,
    });
}

/// The calling thread in the real-time class PipeWire gives its own threads, asked through its
/// `module-rt` (directly, or through `rtkit`). Dropping it gives the class back.
pub(crate) struct RealtimeThread {
    utils: std::ptr::NonNull<spa_sys::spa_thread_utils>,
    // The module lives in the context, and the context in its loop.
    _context: ContextRc,
    _mainloop: MainLoopRc,
}

impl std::fmt::Debug for RealtimeThread {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("RealtimeThread").finish_non_exhaustive()
    }
}

#[expect(unsafe_code, reason = "pipewire-rs does not wrap the thread utilities")]
mod rt {
    use std::ffi::{c_int, c_ulong, c_void};
    use std::ptr::NonNull;

    use super::{ContextRc, MainLoopRc, RealtimeThread, pw, spa_sys};

    unsafe extern "C" {
        // `pthread_t` is an `unsigned long` in the C libraries of Linux.
        safe fn pthread_self() -> c_ulong;
    }

    type Change = unsafe extern "C" fn(*mut c_void, *mut spa_sys::spa_thread, c_int) -> c_int;

    fn methods(utils: NonNull<spa_sys::spa_thread_utils>) -> Option<(spa_sys::spa_thread_utils_methods, *mut c_void)> {
        // SAFETY: `utils` is the interface a live context handed out; its table is a
        // `spa_thread_utils_methods`.
        unsafe {
            let callbacks = utils.as_ref().iface.cb;
            let table = callbacks.funcs.cast::<spa_sys::spa_thread_utils_methods>();
            Some((*table.as_ref()?, callbacks.data))
        }
    }

    fn this_thread() -> *mut spa_sys::spa_thread {
        std::ptr::without_provenance_mut(usize::try_from(pthread_self()).unwrap_or_default())
    }

    impl RealtimeThread {
        /// `None` when the system does not allow it; the thread keeps its priority.
        pub(crate) fn acquire() -> Option<Self> {
            pw::init();
            let mainloop = MainLoopRc::new(None).ok()?;
            let context = ContextRc::new(&mainloop, None).ok()?;
            // SAFETY: a live context and a NUL-terminated type name.
            let object = unsafe {
                pw::sys::pw_context_get_object(context.as_raw_ptr(), c"Spa:Pointer:Interface:ThreadUtils".as_ptr())
            };
            let utils = NonNull::new(object.cast::<spa_sys::spa_thread_utils>())?;
            let (methods, data) = methods(utils)?;
            let acquire: Change = methods.acquire_rt?;
            // SAFETY: the calling thread, with the priority the module is configured with (-1).
            let result = unsafe { acquire(data, this_thread(), -1) };
            (result >= 0).then_some(Self {
                utils,
                _context: context,
                _mainloop: mainloop,
            })
        }
    }

    impl Drop for RealtimeThread {
        fn drop(&mut self) {
            let Some((methods, data)) = methods(self.utils) else {
                return;
            };
            if let Some(release) = methods.drop_rt {
                // SAFETY: the thread that acquired the class: `RealtimeThread` is not `Send`.
                unsafe { release(data, this_thread()) };
            }
        }
    }
}

pub(super) const SOURCE: &str = "Audio/Source";
pub(super) const VIRTUAL_SOURCE: &str = "Audio/Source/Virtual";
pub(super) const SINK: &str = "Audio/Sink";
pub(super) const STREAM_OUTPUT: &str = "Stream/Output/Audio";

/// The `name` of a default metadata value such as `{"name":"alsa_output.x"}`.
pub(super) fn default_name(value: &str) -> Option<String> {
    let rest = value.split_once("\"name\"")?.1.trim_start().strip_prefix(':')?;
    let mut characters = rest.trim_start().strip_prefix('"')?.chars();
    let mut name = String::new();
    loop {
        match characters.next()? {
            '"' => return (!name.is_empty()).then_some(name),
            '\\' => name.push(characters.next()?),
            other => name.push(other),
        }
    }
}

/// What tells the streams of this Bridge from all others.
#[derive(Debug, Clone)]
pub(super) struct Identity {
    pub(super) pid: u32,
    pub(super) instance: String,
}

impl Identity {
    /// This process. The instance also holds its start time, so it differs between two Bridges
    /// that have the same process id in two sandboxes.
    pub(super) fn this() -> &'static Self {
        static THIS: OnceLock<Identity> = OnceLock::new();
        THIS.get_or_init(|| {
            let pid = std::process::id();
            let start = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |since| since.as_nanos());
            Self {
                pid,
                instance: format!("{pid}-{start}"),
            }
        })
    }
}

/// Whether `pid` is `ancestor` or one of its descendants. `parent_of` answers `None` for a
/// process that is gone.
pub(super) fn descends(pid: u32, ancestor: u32, parent_of: &dyn Fn(u32) -> Option<u32>) -> bool {
    let mut current = pid;
    // Deeper than any real tree: a loop of ids cannot hang the walk.
    for _ in 0..64 {
        if current == ancestor {
            return true;
        }
        match parent_of(current) {
            Some(parent) if parent > 1 => current = parent,
            _ => return false,
        }
    }
    false
}

/// The parent of `pid`, from `/proc`.
pub(super) fn parent_of(pid: u32) -> Option<u32> {
    parent_in_stat(&std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?)
}

fn parent_in_stat(stat: &str) -> Option<u32> {
    // The name in brackets may itself hold spaces and brackets.
    stat.rsplit_once(')')?.1.split_whitespace().nth(1)?.parse().ok()
}

/// The `SPA_AUDIO_CHANNEL_*` number of an `audio.channel` name.
pub(super) fn channel_position(name: &str) -> u32 {
    if let Some(aux) = name.strip_prefix("AUX").and_then(|n| n.parse::<u32>().ok()) {
        return spa_sys::SPA_AUDIO_CHANNEL_AUX0 + aux;
    }
    match name {
        "MONO" => spa_sys::SPA_AUDIO_CHANNEL_MONO,
        "FL" => spa_sys::SPA_AUDIO_CHANNEL_FL,
        "FR" => spa_sys::SPA_AUDIO_CHANNEL_FR,
        "FC" => spa_sys::SPA_AUDIO_CHANNEL_FC,
        "LFE" => spa_sys::SPA_AUDIO_CHANNEL_LFE,
        "SL" => spa_sys::SPA_AUDIO_CHANNEL_SL,
        "SR" => spa_sys::SPA_AUDIO_CHANNEL_SR,
        "FLC" => spa_sys::SPA_AUDIO_CHANNEL_FLC,
        "FRC" => spa_sys::SPA_AUDIO_CHANNEL_FRC,
        "RC" => spa_sys::SPA_AUDIO_CHANNEL_RC,
        "RL" => spa_sys::SPA_AUDIO_CHANNEL_RL,
        "RR" => spa_sys::SPA_AUDIO_CHANNEL_RR,
        _ => spa_sys::SPA_AUDIO_CHANNEL_UNKNOWN,
    }
}

/// The one format a stream offers: interleaved `f32`. `rate` 0 takes the rate of the graph.
pub(super) fn format_pod(rate: u32, positions: &[u32]) -> Vec<u8> {
    let mut info = AudioInfoRaw::new();
    info.set_format(SampleFormat::F32LE);
    info.set_rate(rate);
    let mut all = [0; spa_sys::SPA_AUDIO_MAX_CHANNELS as usize];
    let count = positions.len().min(all.len());
    all[..count].copy_from_slice(&positions[..count]);
    info.set_channels(u32::try_from(count).unwrap_or(0));
    info.set_position(all);
    let object = Object {
        type_: SpaTypes::ObjectParamFormat.as_raw(),
        id: ParamType::EnumFormat.as_raw(),
        properties: info.into(),
    };
    PodSerializer::serialize(std::io::Cursor::new(Vec::new()), &Value::Object(object))
        .map(|(cursor, _)| cursor.into_inner())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_name_of_a_default_is_read() {
        assert_eq!(
            default_name(r#"{"name":"alsa_output.a"}"#).as_deref(),
            Some("alsa_output.a")
        );
        assert_eq!(default_name(r#"{ "name": "a \"b\"" }"#).as_deref(), Some(r#"a "b""#));
        for broken in ["", "{}", r#"{"name":""}"#, r#"{"name":"a"#, r#"{"name":3}"#] {
            assert_eq!(default_name(broken), None, "{broken}");
        }
    }

    #[test]
    fn only_descendants_count_as_one_tree() {
        // 100 starts 200, which starts 300. 400 is another program under the same shell, 50.
        let parents = |pid| match pid {
            300 => Some(200),
            200 => Some(100),
            100 | 400 => Some(50),
            50 => Some(1),
            _ => None,
        };
        assert!(descends(100, 100, &parents));
        assert!(descends(300, 100, &parents));
        assert!(!descends(400, 100, &parents), "another copy beside it");
        assert!(!descends(50, 100, &parents), "a parent");
        assert!(!descends(999, 100, &parents), "gone");
        assert!(!descends(2, 100, &|_| Some(2)), "a loop of ids ends");
    }

    #[test]
    fn the_parent_is_read_past_a_name_with_brackets() {
        assert_eq!(parent_in_stat("12 (a) b) (c) S 7 12 12 0"), Some(7));
        assert_eq!(parent_in_stat("12"), None);
        assert_eq!(parent_of(std::process::id()), Some(std::os::unix::process::parent_id()));
    }

    #[test]
    fn channel_names_have_their_numbers() {
        assert_eq!(channel_position("FL"), spa_sys::SPA_AUDIO_CHANNEL_FL);
        assert_eq!(channel_position("AUX3"), spa_sys::SPA_AUDIO_CHANNEL_AUX0 + 3);
        assert_eq!(channel_position("?"), spa_sys::SPA_AUDIO_CHANNEL_UNKNOWN);
    }

    #[test]
    fn a_format_is_built() {
        assert!(!format_pod(48_000, &[3, 4]).is_empty());
    }
}
