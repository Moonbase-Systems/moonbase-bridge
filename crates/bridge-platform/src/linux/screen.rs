//! A screen or window session: the desktop portal picks and restores it, and a `PipeWire` stream
//! delivers its frames through memory.
//!
//! [`open`] returns at once. A thread of the session asks the portal and then runs the stream, so
//! a dialog or a slow portal holds up no other source.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use bridge_contract::source_error_code;
use pipewire::channel;

use super::pipewire_video::{self, Quit, Source};
use super::portal::{self, Broker};
use crate::{
    CapturePath, CpuReason, LiveError, LiveSink, LiveStatus, MediaClock, PORTAL_ID_PREFIX, PreviewPace, PreviewPath,
    PreviewPicture, Session, VideoFrame,
};

/// How long a failed stream waits for the portal to say that the share was stopped: the two
/// arrive in either order.
const CLOSED_GRACE: Duration = Duration::from_millis(500);

/// Counts the frames of all screen sessions, so a session that takes over never repeats one.
static SEQUENCE: AtomicU64 = AtomicU64::new(1);

/// Whether displays are captured. It turns on `screen_capture` and the source previews.
pub(super) fn screen_supported() -> bool {
    super::broker().info().screen
}

/// Whether windows are captured. It turns on `window_capture` and the source previews.
pub(super) fn window_supported() -> bool {
    super::broker().info().window
}

/// Whether the system's own dialog picks screens and windows.
pub(super) fn pick_supported() -> bool {
    let info = super::broker().info();
    info.screen || info.window
}

/// Opens the screen or window `id` and publishes into `sink`. It does not wait for a dialog:
/// every source opens on one thread.
pub(super) fn open(id: &str, cursor: bool, sink: &LiveSink) -> Result<Box<dyn Session>, LiveError> {
    open_with(super::broker(), id, cursor, sink)
}

/// What the threads of one session publish through. Closed by the drop of the session, after
/// which nothing reaches the sink.
pub(super) struct Output {
    sink: LiveSink,
    state: Mutex<OutputState>,
}

#[derive(Default)]
struct OutputState {
    stopped: bool,
    pace: PreviewPace,
    /// The sequence of the newest frame of this session.
    newest: Option<u64>,
    /// The frame and width of the newest preview picture.
    previewed: Option<(u64, u32)>,
}

impl Output {
    fn state(&self) -> MutexGuard<'_, OutputState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn is_stopped(&self) -> bool {
        self.state().stopped
    }

    /// Publishes a frame of tight BGRA rows.
    pub(super) fn frame(&self, width: u32, height: u32, bgra: Vec<u8>) {
        let mut state = self.state();
        if state.stopped {
            return;
        }
        let seq = SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let frame = VideoFrame::bgra(seq, MediaClock::now_ns(), width, height, width as usize * 4, bgra);
        state.newest = Some(seq);
        self.preview(&mut state, &frame);
        self.sink.publish(frame);
    }

    /// Makes the preview picture a still screen owes: it sends no further frame when a preview
    /// starts to watch, or when its frame came too soon after the previous picture.
    pub(super) fn flush_preview(&self) {
        let mut state = self.state();
        if state.stopped {
            return;
        }
        if let Some(frame) = self.sink.frame()
            && state.newest == Some(frame.seq)
        {
            self.preview(&mut state, &frame);
        }
    }

    fn preview(&self, state: &mut OutputState, frame: &VideoFrame) {
        let Some(demand) = self.sink.preview_demand() else {
            return;
        };
        if state.previewed == Some((frame.seq, demand.width)) || !state.pace.take(Instant::now(), demand.fps) {
            return;
        }
        let Some((width, height, rgba)) = frame.downscaled_rgba(demand.width) else {
            return;
        };
        state.previewed = Some((frame.seq, demand.width));
        self.sink.publish_preview(PreviewPicture {
            seq: frame.seq,
            captured_ns: frame.captured_ns,
            ready_ns: MediaClock::now_ns(),
            width,
            height,
            rgba,
            gpu_resize_ns: 0,
            readback_ns: 0,
            path: PreviewPath::Cpu,
        });
    }

    fn fail(&self, error: LiveError) {
        let state = self.state();
        if state.stopped {
            return;
        }
        tracing::warn!(code = error.code, "{}", error.message);
        self.sink.clear_frame();
        self.sink.set_status(LiveStatus::Failed(error));
    }
}

struct ScreenSession {
    output: Arc<Output>,
    quit: channel::Sender<Quit>,
}

impl Session for ScreenSession {}

impl Drop for ScreenSession {
    /// Does not join the thread: it may be waiting for a dialog.
    fn drop(&mut self) {
        self.output.state().stopped = true;
        // Fails only when the thread is gone already.
        let _ = self.quit.send(Quit);
    }
}

fn open_with(broker: &Arc<Broker>, id: &str, cursor: bool, sink: &LiveSink) -> Result<Box<dyn Session>, LiveError> {
    if !id.starts_with(PORTAL_ID_PREFIX) {
        return Err(LiveError {
            code: source_error_code::DEVICE_LOST,
            message: "this screen was picked on another system; pick it again on this computer".to_owned(),
        });
    }
    if !broker.can_connect(id, cursor) {
        return Err(portal::not_picked());
    }
    sink.set_path(CapturePath::Cpu(CpuReason::GpuPathDisabled));
    // A failure left over from the previous session would close this one at once.
    sink.set_status(LiveStatus::Starting);
    let output = Arc::new(Output {
        sink: sink.clone(),
        state: Mutex::default(),
    });
    let (quit, quit_receiver) = channel::channel();
    let thread = {
        let broker = Arc::clone(broker);
        let output = Arc::clone(&output);
        let quit = quit.clone();
        let id = id.to_owned();
        thread::Builder::new()
            .name("screen-pw".to_owned())
            .spawn(move || run(&broker, &id, cursor, &output, quit, quit_receiver))
    };
    thread.map_err(|error| LiveError {
        code: source_error_code::DEVICE_LOST,
        message: format!("cannot start the screen capture thread: {error}"),
    })?;
    Ok(Box::new(ScreenSession { output, quit }))
}

/// The thread of one session.
fn run(
    broker: &Broker,
    id: &str,
    cursor: bool,
    output: &Arc<Output>,
    quit: channel::Sender<Quit>,
    quit_receiver: channel::Receiver<Quit>,
) {
    let connection = match broker.connect(id, cursor, &|| output.is_stopped()) {
        Ok(connection) => connection,
        Err(error) => {
            output.fail(error);
            return;
        }
    };
    if output.is_stopped() {
        return;
    }
    let closed = Arc::clone(&connection.closed);
    closed.on_fire(move || {
        let _ = quit.send(Quit);
    });
    tracing::info!(source = id, cursor, "screen capture started");
    let source = Source {
        remote: connection.stream.remote,
        node: connection.stream.node,
        size: connection.stream.size,
    };
    let ended = pipewire_video::run(source, quit_receiver, output);
    if closed.is_fired() || (ended.is_err() && closed.wait(CLOSED_GRACE)) {
        output.fail(LiveError {
            code: source_error_code::PERMISSION_DENIED,
            message: "screen sharing was stopped in the system; pick it again in Studio".to_owned(),
        });
    } else if let Err(why) = ended {
        output.fail(LiveError {
            code: source_error_code::DEVICE_LOST,
            message: format!("screen capture ended: {why}"),
        });
    }
    // The portal session stays open while the stream runs.
    drop(connection.guard);
}

#[cfg(test)]
mod tests;
