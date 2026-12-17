//! System audio (stage 9, D6, I): everything the machine plays except Bridge itself.
//!
//! First choice is process loopback excluding Bridge's own process tree, so the monitor, which
//! Bridge plays, never returns to the program. Windows without it (before build 20348) or any
//! failure of it falls back on plain loopback of the default output, which captures the monitor
//! too; [`LoopbackState`] says so, and the mixer then keeps system audio out of the monitor.
//!
//! The fallback follows the default output: a thread that looks at it every 2 s reopens into the
//! same ring when it moves or the endpoint is invalidated. Silence is not a failure: Windows sends
//! no packets while nothing plays, and the session stays live.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::thread::JoinHandle;
use std::time::Instant;

use bridge_contract::source_error_code;
use tracing::{info, warn};

use super::Com;
use super::audio_capture::{DEFAULT_CHECK, Opened, Target, default_render_endpoint, read_packets, setup};
use crate::LoopbackState;
use crate::audio_live::{AudioSink, AudioWriter};
use crate::audio_manager::AudioSession;
use crate::live::{LiveError, LiveStatus};

/// The process loopback failure is logged once per process, not at every retry.
static WARNED: AtomicBool = AtomicBool::new(false);

/// A system audio capture read by its own thread. Dropping it stops the thread.
pub(crate) struct SystemCapture {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl std::fmt::Debug for SystemCapture {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("SystemCapture").finish_non_exhaustive()
    }
}

impl AudioSession for SystemCapture {}

impl SystemCapture {
    /// Opens system audio and delivers into `sink`. Returns once it runs or has failed.
    pub(crate) fn open(sink: AudioSink, state: LoopbackState) -> Result<Self, LiveError> {
        let stop = Arc::new(AtomicBool::new(false));
        let (ready_tx, ready_rx) = mpsc::channel::<Result<(), LiveError>>();
        let thread = std::thread::Builder::new()
            .name("audio-system".to_owned())
            .spawn({
                let stop = Arc::clone(&stop);
                move || run(&sink, &state, &stop, &ready_tx)
            })
            .map_err(|error| LiveError {
                code: source_error_code::DEVICE_LOST,
                message: format!("system audio thread: {error}"),
            })?;
        match ready_rx.recv() {
            Ok(Ok(())) => Ok(Self {
                stop,
                thread: Some(thread),
            }),
            Ok(Err(error)) => {
                let _ = thread.join();
                Err(error)
            }
            Err(_) => {
                let _ = thread.join();
                Err(LiveError {
                    code: source_error_code::DEVICE_LOST,
                    message: "the system audio thread ended before it opened".to_owned(),
                })
            }
        }
    }
}

impl Drop for SystemCapture {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Opens process loopback excluding Bridge, or else the loopback of the default output. Returns
/// the open and the endpoint of the fallback.
fn open_system(sink: &AudioSink, previous: &mut Option<AudioWriter>) -> Result<(Opened, Option<String>), LiveError> {
    let process = Target::Process {
        pid: std::process::id(),
        exclude: true,
    };
    match setup(&process, sink, previous) {
        Ok(opened) => Ok((opened, None)),
        Err(error) => {
            if !WARNED.swap(true, Ordering::Relaxed) {
                warn!(
                    code = error.code,
                    "process loopback is not available, so system audio falls back on the loopback of the default \
                     output and Bridge's own sound is in it: {}",
                    error.message
                );
            }
            open_fallback(sink, previous).map(|(opened, endpoint)| (opened, Some(endpoint)))
        }
    }
}

fn open_fallback(sink: &AudioSink, previous: &mut Option<AudioWriter>) -> Result<(Opened, String), LiveError> {
    let endpoint = default_render_endpoint()?;
    let opened = setup(&Target::Loopback(endpoint.clone()), sink, previous)?;
    Ok((opened, endpoint))
}

fn run(sink: &AudioSink, state: &LoopbackState, stop: &AtomicBool, ready: &mpsc::Sender<Result<(), LiveError>>) {
    let _com = Com::init();
    let _priority = crate::pro_audio_thread();
    let (mut opened, mut endpoint) = match open_system(sink, &mut None) {
        Ok(open) => open,
        Err(error) => {
            let _ = ready.send(Err(error));
            return;
        }
    };
    state.set_endpoint(endpoint.clone());
    info!(
        fallback = endpoint.as_deref(),
        format = %opened.describe_format(),
        "system audio open"
    );
    let _ = ready.send(Ok(()));
    loop {
        let mut checked = Instant::now();
        let followed = endpoint.clone();
        let result = read_packets(&mut opened, sink, stop, true, &mut || {
            // Process loopback does not depend on an endpoint, so only the fallback looks.
            let Some(current) = followed.as_deref() else {
                return false;
            };
            if checked.elapsed() < DEFAULT_CHECK {
                return false;
            }
            checked = Instant::now();
            matches!(default_render_endpoint(), Ok(id) if id != current)
        });
        if stop.load(Ordering::Acquire) {
            break;
        }
        let error = result.err();
        if endpoint.is_none() {
            // Process loopback ended on its own: report it, the manager retries.
            if let Some(error) = error {
                warn!(code = error.code, "{}", error.message);
                sink.set_status(LiveStatus::Failed(error));
            }
            break;
        }
        // The default output moved, or the endpoint was invalidated: follow it into the same ring.
        let mut writer = Some(opened.into_writer());
        match open_fallback(sink, &mut writer) {
            Ok((next, id)) => {
                info!(endpoint = %id, "system audio follows the default output");
                state.set_endpoint(Some(id.clone()));
                opened = next;
                endpoint = Some(id);
            }
            Err(reopen_error) => {
                warn!(code = reopen_error.code, "{}", reopen_error.message);
                sink.set_status(LiveStatus::Failed(reopen_error));
                state.set_endpoint(None);
                return;
            }
        }
    }
    state.set_endpoint(None);
}
