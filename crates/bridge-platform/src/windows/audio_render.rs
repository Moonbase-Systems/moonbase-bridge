//! Audio outputs through WASAPI: shared mode, event-driven, the device's mix format (stage 9, H).
//!
//! One thread per output opens the render endpoint, then waits for the buffer event, asks the
//! [`OutputFeed`] for the free frames and writes them in the device's format. The open runs on
//! that thread and answers over a channel, like the capture does. The feed runs on this thread
//! and never allocates, locks or logs. A failure after the open sets `Failed` and ends the
//! thread; the monitor closes the output and tries again.

use std::slice;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError, mpsc};
use std::thread::JoinHandle;

use bridge_contract::source_error_code;
use tracing::{debug, info, warn};
use windows::Win32::Media::Audio::{
    AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
    AUDCLNT_STREAMFLAGS_NOPERSIST, DEVICE_STATE_ACTIVE, IAudioClient, IAudioRenderClient, IMMDevice,
    IMMDeviceEnumerator, IMMEndpoint, MMDeviceEnumerator, eConsole, eRender,
};
use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance};
use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
use windows::core::{HSTRING, Interface};

use super::Com;
use super::audio::id;
use super::wasapi::{MixFormat, OwnedEvent, describe, fail, flag};
use crate::audio_device::{BUFFER_100NS, DeviceFormat, INPUT_STARVED_NS, MONITOR_OUTPUT, WAIT_MS, inactive, starved};
use crate::audio_output::{AudioOutput, AudioOutputFactory, FeedBuilder, OutputFeed, OutputTarget};
use crate::clock::MediaClock;
use crate::live::{LiveError, LiveStatus};

/// The rates Bridge plays at. Anything else is a device it does not know how to feed.
const RATES: [u32; 6] = [44_100, 48_000, 88_200, 96_000, 176_400, 192_000];

/// Opens outputs with WASAPI.
#[derive(Debug, Default, Clone, Copy)]
pub(crate) struct WasapiOutputs;

impl AudioOutputFactory for WasapiOutputs {
    fn open(&self, target: &OutputTarget, feed: FeedBuilder) -> Result<Box<dyn AudioOutput>, LiveError> {
        Ok(Box::new(RenderOutput::open(target, feed)?))
    }
}

/// An output played by its own thread. Dropping it stops the thread.
pub(crate) struct RenderOutput {
    stop: Arc<AtomicBool>,
    status: Arc<Mutex<LiveStatus>>,
    /// Milliseconds queued in the device after the last write, as `f64` bits.
    padding: Arc<AtomicU64>,
    endpoint: String,
    thread: Option<JoinHandle<()>>,
}

impl std::fmt::Debug for RenderOutput {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("RenderOutput")
            .field("endpoint", &self.endpoint)
            .finish_non_exhaustive()
    }
}

impl AudioOutput for RenderOutput {
    fn status(&self) -> LiveStatus {
        self.status.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    fn endpoint(&self) -> &str {
        &self.endpoint
    }

    fn padding_ms(&self) -> f64 {
        f64::from_bits(self.padding.load(Ordering::Relaxed))
    }
}

impl RenderOutput {
    /// Opens the endpoint and starts playing. Returns once the device plays or has failed.
    pub(crate) fn open(target: &OutputTarget, feed: FeedBuilder) -> Result<Self, LiveError> {
        let stop = Arc::new(AtomicBool::new(false));
        let status = Arc::new(Mutex::new(LiveStatus::Starting));
        let padding = Arc::new(AtomicU64::new(0.0_f64.to_bits()));
        let (ready_tx, ready_rx) = mpsc::channel::<Result<String, LiveError>>();
        let thread = std::thread::Builder::new()
            .name("audio-output".to_owned())
            .spawn({
                let target = target.clone();
                let (stop, status, padding) = (Arc::clone(&stop), Arc::clone(&status), Arc::clone(&padding));
                move || run(&target, feed, &stop, &status, &padding, &ready_tx)
            })
            .map_err(|error| LiveError {
                code: source_error_code::DEVICE_LOST,
                message: format!("monitor output thread: {error}"),
            })?;
        match ready_rx.recv() {
            Ok(Ok(endpoint)) => Ok(Self {
                stop,
                status,
                padding,
                endpoint,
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
                    message: "the monitor output thread ended before it opened the device".to_owned(),
                })
            }
        }
    }
}

impl Drop for RenderOutput {
    fn drop(&mut self) {
        // The thread looks at the flag at least every `WAIT_MS`.
        self.stop.store(true, Ordering::Release);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Everything the render loop needs, built by [`setup`].
struct Opened {
    endpoint: String,
    client: IAudioClient,
    render: IAudioRenderClient,
    event: OwnedEvent,
    format: DeviceFormat,
    buffer: u32,
    feed: Box<dyn OutputFeed>,
    /// Stereo frames of one fill, allocated once at the size of the device buffer.
    scratch: Vec<f32>,
}

fn device_of(enumerator: &IMMDeviceEnumerator, target: &OutputTarget) -> Result<IMMDevice, LiveError> {
    let found = match target {
        // SAFETY: plain query with a NUL-terminated id.
        OutputTarget::Endpoint(endpoint) => unsafe { enumerator.GetDevice(&HSTRING::from(endpoint.as_str())) },
        // SAFETY: plain query on a live enumerator.
        OutputTarget::Default => unsafe { enumerator.GetDefaultAudioEndpoint(eRender, eConsole) },
    };
    found.map_err(fail(MONITOR_OUTPUT, "could not be found"))
}

/// Opens the endpoint, builds the feed, starts the stream.
fn setup(target: &OutputTarget, feed: FeedBuilder) -> Result<Opened, LiveError> {
    let name = MONITOR_OUTPUT;
    // SAFETY: plain object creation; COM is initialized by `run`.
    let enumerator: IMMDeviceEnumerator =
        unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }.map_err(fail(name, "could not be found"))?;
    let device = device_of(&enumerator, target)?;
    let endpoint = id(&device).map_err(fail(name, "could not be found"))?;
    // SAFETY: plain query on a live endpoint.
    let state = unsafe { device.GetState() }.map_err(fail(name, "could not be found"))?;
    if state != DEVICE_STATE_ACTIVE {
        return Err(inactive(name, state.0));
    }
    // SAFETY: plain query on a live endpoint.
    let flow = device
        .cast::<IMMEndpoint>()
        .and_then(|endpoint| unsafe { endpoint.GetDataFlow() })
        .map_err(fail(name, "could not be found"))?;
    if flow != eRender {
        return Err(LiveError {
            code: source_error_code::DEVICE_LOST,
            message: format!("the {name} is not an output"),
        });
    }
    // SAFETY: activation of the audio client of an endpoint.
    let client: IAudioClient =
        unsafe { device.Activate(CLSCTX_ALL, None) }.map_err(fail(name, "could not be opened"))?;
    // SAFETY: the system allocates the format; `MixFormat` frees it.
    let mix = MixFormat(unsafe { client.GetMixFormat() }.map_err(fail(name, "format could not be read"))?);
    let format = DeviceFormat::from_wave(name, describe(&mix))?;
    if !RATES.contains(&format.sample_rate) {
        return Err(LiveError {
            code: source_error_code::UNSUPPORTED,
            message: format!(
                "the {name} runs at {} Hz, which Bridge does not play",
                format.sample_rate
            ),
        });
    }
    let feed = feed(format.sample_rate)?;
    // Shared mode, event-driven, the mix format as it is. Event-driven shared mode takes a
    // periodicity of 0.
    // SAFETY: `mix` is the format the client gave out.
    unsafe {
        client.Initialize(
            AUDCLNT_SHAREMODE_SHARED,
            AUDCLNT_STREAMFLAGS_EVENTCALLBACK | AUDCLNT_STREAMFLAGS_NOPERSIST,
            BUFFER_100NS,
            0,
            mix.0.cast_const(),
            None,
        )
    }
    .map_err(fail(name, "could not be opened"))?;
    // SAFETY: an auto-reset event that starts unsignaled.
    let event =
        OwnedEvent(unsafe { CreateEventW(None, false, false, None) }.map_err(fail(name, "could not be opened"))?);
    // SAFETY: `event` lives as long as the client.
    unsafe { client.SetEventHandle(event.0) }.map_err(fail(name, "could not be opened"))?;
    // SAFETY: the client is initialized.
    let render: IAudioRenderClient = unsafe { client.GetService() }.map_err(fail(name, "could not be opened"))?;
    // SAFETY: the client is initialized.
    let buffer = unsafe { client.GetBufferSize() }.map_err(fail(name, "could not be opened"))?;
    // One buffer of silence, so the device does not play garbage before the first fill.
    // SAFETY: the buffer is empty and the client is initialized; the buffer is released at once.
    unsafe {
        render.GetBuffer(buffer).map_err(fail(name, "could not be started"))?;
        render
            .ReleaseBuffer(buffer, flag(AUDCLNT_BUFFERFLAGS_SILENT.0))
            .map_err(fail(name, "could not be started"))?;
    }
    // SAFETY: the client is initialized and has its event.
    unsafe { client.Start() }.map_err(fail(name, "could not be started"))?;
    info!(
        endpoint,
        rate = format.sample_rate,
        channels = format.channels,
        kind = ?format.kind,
        buffer_frames = buffer,
        "monitor output open"
    );
    let scratch = vec![0.0_f32; buffer as usize * 2];
    Ok(Opened {
        endpoint,
        client,
        render,
        event,
        format,
        buffer,
        feed,
        scratch,
    })
}

fn run(
    target: &OutputTarget,
    feed: FeedBuilder,
    stop: &AtomicBool,
    status: &Mutex<LiveStatus>,
    padding: &AtomicU64,
    ready: &mpsc::Sender<Result<String, LiveError>>,
) {
    let _com = Com::init();
    let _priority = crate::pro_audio_thread();
    let mut opened = match setup(target, feed) {
        Ok(opened) => opened,
        Err(error) => {
            let _ = ready.send(Err(error));
            return;
        }
    };
    *status.lock().unwrap_or_else(PoisonError::into_inner) = LiveStatus::Live;
    let _ = ready.send(Ok(opened.endpoint.clone()));
    if let Err(error) = play(&mut opened, stop, padding) {
        warn!(code = error.code, "{}", error.message);
        *status.lock().unwrap_or_else(PoisonError::into_inner) = LiveStatus::Failed(error);
    }
    // SAFETY: the client is started.
    let _ = unsafe { opened.client.Stop() };
}

/// Fills the device whenever it has room, until `stop`, or until the device fails or goes quiet.
fn play(opened: &mut Opened, stop: &AtomicBool, padding: &AtomicU64) -> Result<(), LiveError> {
    let name = MONITOR_OUTPUT;
    let rate = f64::from(opened.format.sample_rate);
    let mut last_signal = MediaClock::now_ns();
    let mut fills = 0_u64;
    while !stop.load(Ordering::Acquire) {
        // SAFETY: the event is open.
        let waited = unsafe { WaitForSingleObject(opened.event.0, WAIT_MS) };
        if waited.0 != 0 {
            // A timeout: the device must ask again within `INPUT_STARVED_NS`.
            if MediaClock::now_ns().saturating_sub(last_signal) >= INPUT_STARVED_NS {
                return Err(starved(name));
            }
            continue;
        }
        let now = MediaClock::now_ns();
        last_signal = now;
        // SAFETY: the client is started.
        let queued = unsafe { opened.client.GetCurrentPadding() }.map_err(fail(name, "stopped playing"))?;
        let frames = opened.buffer.saturating_sub(queued);
        if frames == 0 {
            continue;
        }
        // SAFETY: asks for `frames`, which the buffer has room for.
        let data = unsafe { opened.render.GetBuffer(frames) }.map_err(fail(name, "stopped playing"))?;
        let stereo = &mut opened.scratch[..frames as usize * 2];
        opened.feed.fill(stereo, now);
        // SAFETY: the buffer holds `frames` frames of `block_align` bytes until `ReleaseBuffer`.
        let bytes = unsafe { slice::from_raw_parts_mut(data, frames as usize * opened.format.block_align) };
        opened.format.write_stereo(stereo, bytes);
        // SAFETY: releases the buffer `GetBuffer` just gave out, with all its frames.
        unsafe { opened.render.ReleaseBuffer(frames, 0) }.map_err(fail(name, "stopped playing"))?;
        let queued_ms = f64::from(queued + frames) * 1000.0 / rate;
        padding.store(queued_ms.to_bits(), Ordering::Relaxed);
        fills += 1;
        if fills == 1 {
            debug!("monitor output asked for audio");
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn open_error(endpoint: &str) -> LiveError {
        RenderOutput::open(
            &OutputTarget::Endpoint(endpoint.to_owned()),
            Box::new(|_| unreachable!("no device, no feed")),
        )
        .unwrap_err()
    }

    #[test]
    fn an_unknown_endpoint_is_device_lost() {
        let error = open_error("{0.0.0.00000000}.{00000000-0000-0000-0000-000000000000}");
        assert_eq!(error.code, source_error_code::DEVICE_LOST, "{}", error.message);
        assert!(!error.message.contains("microphone"), "{}", error.message);
    }

    #[test]
    fn a_browser_device_id_is_device_lost() {
        let error = open_error("d41d8cd98f00b204e9800998ecf8427e");
        assert_eq!(error.code, source_error_code::DEVICE_LOST, "{}", error.message);
    }
}
