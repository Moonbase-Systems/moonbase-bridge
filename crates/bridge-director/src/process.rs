//! One running plugin program: its pipes, and the end of it.
//!
//! Three threads serve a child: one writes its stdin from a queue, so Bridge never waits for a
//! plugin that does not read; one reads its stdout into messages; one copies stderr to the log.
//! None of them is joined: they end with the pipes.

use std::io::{self, BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, Sender, SyncSender, channel};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use bridge_contract::{DIRECTOR_PLUGIN_API, PluginMessage};
use serde_json::Value;
use tracing::{info, warn};

use crate::child::ProcessTree;

/// Longest line of the protocol.
pub(crate) const MAX_LINE: usize = 1024 * 1024;
/// Invalid lines in a row that end a plugin.
const MAX_INVALID: u32 = 20;
/// Messages waiting for a plugin that does not read. Far more than the changes of a session make.
const MAX_PENDING: usize = 512;
/// Levels are dropped while this many messages wait.
const LEVELS_PENDING: usize = 4;
/// Lines of stderr copied to the log in one second.
const STDERR_PER_SECOND: u32 = 100;
/// Longest line of stderr that is logged.
const MAX_LOG_LINE: usize = 2000;
/// Types of messages this Bridge knows; others are ignored.
const KNOWN_TYPES: [&str; 4] = ["ready", "status", "next", "cut"];

/// What the readers of a plugin report.
#[derive(Debug)]
pub(crate) enum FromPlugin {
    /// A valid message, with the operator epoch the plugin had been told when it wrote it.
    Message(PluginMessage, u64),
    /// The protocol is broken.
    Broken(String),
    /// Stdout ended.
    Closed,
}

/// One line for the plugin.
struct Outgoing {
    line: String,
    /// The operator epoch this line tells the plugin, stored once it is written.
    epoch: Option<u64>,
}

/// State the threads of one process share with the director.
#[derive(Debug)]
struct Pipes {
    /// Lines waiting in the queue.
    pending: AtomicUsize,
    /// Newest operator epoch written to the plugin.
    told_epoch: AtomicU64,
    /// When the last line arrived, in milliseconds since `started`.
    last_line_ms: AtomicU64,
    started: Instant,
}

/// A started plugin.
#[derive(Debug)]
pub(crate) struct Process {
    child: Option<Child>,
    tree: ProcessTree,
    queue: Option<Sender<Outgoing>>,
    pipes: Arc<Pipes>,
}

/// What a program is started with.
pub(crate) struct Start<'a> {
    pub(crate) id: &'a str,
    pub(crate) program: &'a Path,
    pub(crate) args: &'a [String],
    pub(crate) dir: &'a Path,
    pub(crate) data_dir: PathBuf,
    /// The operator epoch at the start.
    pub(crate) epoch: u64,
}

impl Process {
    /// Starts the program. `events` gets what the plugin writes; it blocks the reader, and so
    /// the plugin, while it is full.
    pub(crate) fn spawn<T: Send + 'static>(
        start: &Start<'_>,
        events: SyncSender<T>,
        wrap: impl Fn(FromPlugin) -> T + Send + 'static,
    ) -> io::Result<Self> {
        std::fs::create_dir_all(&start.data_dir)?;
        let mut command = Command::new(start.program);
        command
            .args(start.args)
            .current_dir(start.dir)
            .env("MOONBASE_DIRECTOR_API", DIRECTOR_PLUGIN_API.to_string())
            .env("MOONBASE_DIRECTOR_PLUGIN_DIR", start.dir)
            .env("MOONBASE_DIRECTOR_DATA_DIR", &start.data_dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        ProcessTree::prepare(&mut command);
        let mut child = command.spawn()?;
        let tree = ProcessTree::attach(&child);
        let pipes = Arc::new(Pipes {
            pending: AtomicUsize::new(0),
            told_epoch: AtomicU64::new(start.epoch),
            last_line_ms: AtomicU64::new(0),
            started: Instant::now(),
        });
        let (queue, waiting) = channel();
        let (stdin, stdout, stderr) = (child.stdin.take(), child.stdout.take(), child.stderr.take());
        // Built before the threads: a thread that cannot start drops it, which ends the child.
        let process = Self {
            child: Some(child),
            tree,
            queue: Some(queue),
            pipes: Arc::clone(&pipes),
        };
        let (Some(stdin), Some(stdout), Some(stderr)) = (stdin, stdout, stderr) else {
            return Err(io::Error::other("the program has no pipes"));
        };
        let writer = Arc::clone(&pipes);
        thread::Builder::new()
            .name("plugin-stdin".to_owned())
            .spawn(move || write_lines(stdin, &waiting, &writer))?;
        thread::Builder::new()
            .name("plugin-stdout".to_owned())
            .spawn(move || read_messages(BufReader::new(stdout), &pipes, &events, &wrap))?;
        let id = start.id.to_owned();
        thread::Builder::new()
            .name("plugin-stderr".to_owned())
            .spawn(move || copy_log(BufReader::new(stderr), &id))?;
        Ok(process)
    }

    /// Queues a line. `false`: the plugin has not read for far too long.
    pub(crate) fn send(&self, line: String, epoch: Option<u64>) -> bool {
        if self.pipes.pending.load(Ordering::Acquire) >= MAX_PENDING {
            return false;
        }
        if let Some(queue) = &self.queue {
            self.pipes.pending.fetch_add(1, Ordering::AcqRel);
            // A writer that ended means a broken pipe; the reader or the exit reports it.
            let _ = queue.send(Outgoing { line, epoch });
        }
        true
    }

    /// Queues a line that may be lost: dropped while the plugin is behind.
    pub(crate) fn send_lossy(&self, line: String) {
        if self.pipes.pending.load(Ordering::Acquire) < LEVELS_PENDING {
            self.send(line, None);
        }
    }

    /// How long nothing has arrived, counted from `since` at the earliest.
    pub(crate) fn quiet_for(&self, since: Instant) -> Duration {
        let last = self.pipes.started + Duration::from_millis(self.pipes.last_line_ms.load(Ordering::Acquire));
        Instant::now().saturating_duration_since(last.max(since))
    }

    /// Whether the program ended by itself.
    pub(crate) fn exited(&mut self) -> Option<String> {
        match self.child.as_mut()?.try_wait() {
            Ok(Some(status)) => Some(status.to_string()),
            Ok(None) => None,
            Err(error) => Some(error.to_string()),
        }
    }

    /// Closes stdin and, on another thread, gives the program `grace` to exit before it is
    /// killed. With no grace it is killed at once. Join the handle to wait for the end.
    pub(crate) fn stop(mut self, grace: Duration) -> Option<JoinHandle<()>> {
        self.queue = None;
        let child = self.child.take()?;
        let tree = std::mem::take(&mut self.tree);
        if grace.is_zero() {
            end(child, &tree);
            return None;
        }
        let spawned = thread::Builder::new().name("plugin-stop".to_owned()).spawn(move || {
            let mut child = child;
            let deadline = Instant::now() + grace;
            while Instant::now() < deadline && matches!(child.try_wait(), Ok(None)) {
                thread::sleep(Duration::from_millis(20));
            }
            // Only a program that was given time is worth a word: one that is killed at once
            // may still be on its way out.
            if matches!(child.try_wait(), Ok(None)) {
                warn!("the director plugin did not exit; it is killed");
            }
            end(child, &tree);
        });
        spawned
            .inspect_err(|error| warn!(%error, "cannot wait for the director plugin"))
            .ok()
    }
}

/// Kills what is left of the program and takes its exit status.
fn end(mut child: Child, tree: &ProcessTree) {
    // The whole tree also after an exit: a launcher script may have left a program behind.
    tree.kill(&child);
    let _ = child.kill();
    let _ = child.wait();
}

impl Drop for Process {
    fn drop(&mut self) {
        if let Some(child) = self.child.take() {
            end(child, &self.tree);
        }
    }
}

fn write_lines(mut stdin: ChildStdin, waiting: &Receiver<Outgoing>, pipes: &Pipes) {
    while let Ok(Outgoing { line, epoch }) = waiting.recv() {
        let written = stdin.write_all(line.as_bytes()).and_then(|()| stdin.flush());
        pipes.pending.fetch_sub(1, Ordering::AcqRel);
        if written.is_err() {
            return;
        }
        if let Some(epoch) = epoch {
            pipes.told_epoch.store(epoch, Ordering::Release);
        }
    }
}

/// One line of at most `max` bytes without its end. `Ok(None)` at the end of the stream,
/// `Err` with `InvalidData` for a longer line.
fn read_line(reader: &mut impl BufRead, max: usize, line: &mut Vec<u8>) -> io::Result<Option<()>> {
    line.clear();
    loop {
        let chunk = reader.fill_buf()?;
        if chunk.is_empty() {
            return Ok((!line.is_empty()).then_some(()));
        }
        let end = chunk.iter().position(|&byte| byte == b'\n');
        let take = end.unwrap_or(chunk.len());
        if line.len() + take > max {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "line too long"));
        }
        line.extend_from_slice(&chunk[..take]);
        reader.consume(take + usize::from(end.is_some()));
        if end.is_some() {
            return Ok(Some(()));
        }
    }
}

/// What one line of stdout is.
#[derive(Debug)]
enum Line {
    Message(PluginMessage),
    /// A message of a type this Bridge does not know.
    Unknown,
    Invalid(String),
}

fn parse(line: &[u8]) -> Line {
    let value: Value = match serde_json::from_slice(line) {
        Ok(value) => value,
        Err(error) => return Line::Invalid(format!("not JSON: {error}")),
    };
    let Some(kind) = value.get("type").and_then(Value::as_str) else {
        return Line::Invalid("not an object with a \"type\"".to_owned());
    };
    if !KNOWN_TYPES.contains(&kind) {
        return Line::Unknown;
    }
    match serde_json::from_value(value) {
        Ok(message) => Line::Message(message),
        Err(error) => Line::Invalid(error.to_string()),
    }
}

fn read_messages<T>(mut stdout: impl BufRead, pipes: &Pipes, events: &SyncSender<T>, wrap: &impl Fn(FromPlugin) -> T) {
    let mut line = Vec::new();
    let mut invalid = 0;
    loop {
        match read_line(&mut stdout, MAX_LINE, &mut line) {
            Ok(Some(())) => {}
            Err(error) if error.kind() == io::ErrorKind::InvalidData => {
                let _ = events.send(wrap(FromPlugin::Broken(format!("a line over {MAX_LINE} bytes"))));
                return;
            }
            Ok(None) | Err(_) => break,
        }
        let elapsed = u64::try_from(pipes.started.elapsed().as_millis()).unwrap_or(u64::MAX);
        pipes.last_line_ms.store(elapsed, Ordering::Release);
        let event = match parse(&line) {
            Line::Message(message) => {
                invalid = 0;
                FromPlugin::Message(message, pipes.told_epoch.load(Ordering::Acquire))
            }
            Line::Unknown => {
                invalid = 0;
                continue;
            }
            Line::Invalid(why) => {
                invalid += 1;
                if invalid == 1 {
                    warn!(error = %why, "the director plugin wrote an invalid line");
                }
                if invalid < MAX_INVALID {
                    continue;
                }
                let _ = events.send(wrap(FromPlugin::Broken(format!(
                    "{MAX_INVALID} invalid lines in a row, the last: {why}"
                ))));
                return;
            }
        };
        if events.send(wrap(event)).is_err() {
            return;
        }
    }
    let _ = events.send(wrap(FromPlugin::Closed));
}

/// Copies the plugin's log, at most `STDERR_PER_SECOND` lines a second. A line too long for the
/// log is cut.
fn copy_log(mut stderr: impl BufRead, id: &str) {
    let mut window = Instant::now();
    let (mut count, mut dropped) = (0_u32, 0_u64);
    let mut line = Vec::new();
    loop {
        line.clear();
        // Bounded, so a plugin that never ends a line cannot fill the memory.
        let read = io::Read::take(&mut stderr, MAX_LOG_LINE as u64).read_until(b'\n', &mut line);
        if !matches!(read, Ok(length) if length > 0) {
            return;
        }
        if window.elapsed() >= Duration::from_secs(1) {
            if dropped > 0 {
                warn!(
                    plugin = id,
                    dropped, "lines of the director plugin's log were not copied"
                );
            }
            (window, count, dropped) = (Instant::now(), 0, 0);
        }
        if count >= STDERR_PER_SECOND {
            dropped += 1;
            continue;
        }
        count += 1;
        let text = String::from_utf8_lossy(&line);
        info!(plugin = id, "{}", text.trim_end());
    }
}

#[cfg(test)]
mod tests {
    use std::io::BufReader;

    use super::{Line, parse, read_line};

    #[test]
    fn lines_are_split_and_bounded() {
        let mut reader = BufReader::with_capacity(4, &b"abcdefgh\n\nxy"[..]);
        let mut line = Vec::new();
        assert!(read_line(&mut reader, 8, &mut line).expect("line").is_some());
        assert_eq!(line, b"abcdefgh");
        assert!(read_line(&mut reader, 8, &mut line).expect("empty").is_some());
        assert!(line.is_empty());
        assert!(read_line(&mut reader, 8, &mut line).expect("last").is_some());
        assert_eq!(line, b"xy");
        assert!(read_line(&mut reader, 8, &mut line).expect("end").is_none());
        let mut long = BufReader::with_capacity(4, &b"123456789\n"[..]);
        assert!(read_line(&mut long, 8, &mut line).is_err());
    }

    #[test]
    fn unknown_types_are_not_invalid() {
        assert!(matches!(parse(br#"{"type":"status"}"#), Line::Message(_)));
        assert!(matches!(parse(br#"{"type":"later","x":1}"#), Line::Unknown));
        assert!(matches!(parse(br#"{"type":"cut"}"#), Line::Invalid(_)));
        assert!(matches!(parse(b"hello"), Line::Invalid(_)));
        assert!(matches!(parse(b"[1]"), Line::Invalid(_)));
    }
}
