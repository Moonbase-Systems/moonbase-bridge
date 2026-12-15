//! Microphones through WASAPI: shared mode, event-driven, the device's mix format, packets
//! stamped from their QPC position (stage 9, D4).
//!
//! One thread per session opens the endpoint, then waits for the buffer event and moves every
//! packet through [`DeviceFormat::convert`] into the ring of the session's [`AudioWriter`]. The
//! open runs on that thread and answers over a channel, as the camera does, so the manager can
//! report why an open failed. A failure after the open (the device is unplugged, or delivers
//! nothing) sets `Failed`; the manager closes the session and tries again (D14).

use std::slice;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::thread::JoinHandle;

use bridge_contract::source_error_code;
use tracing::{debug, info, warn};
use windows::Win32::Media::Audio::{
    AUDCLNT_BUFFERFLAGS_DATA_DISCONTINUITY, AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_BUFFERFLAGS_TIMESTAMP_ERROR,
    AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_EVENTCALLBACK, AUDCLNT_STREAMFLAGS_LOOPBACK, DEVICE_STATE_ACTIVE,
    IAudioCaptureClient, IAudioClient, IMMDeviceEnumerator, IMMEndpoint, MMDeviceEnumerator, eRender,
};
use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance};
use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
use windows::core::{HSTRING, Interface};

use super::wasapi::{MixFormat, OwnedEvent, describe, fail, flag, wasapi_error};
use super::{Com, qpc_100ns_to_media_ns};
use crate::audio_device::{BUFFER_100NS, DeviceFormat, InputWatch, MICROPHONE, OUTPUT, WAIT_MS, inactive, starved};
use crate::audio_live::{AudioKey, AudioSink, AudioWriter};
use crate::audio_manager::{AudioSession, AudioSessionFactory};
use crate::clock::MediaClock;
use crate::live::{LiveError, LiveStatus};

/// Opens microphones with WASAPI. System audio and files follow in steps I and J.
#[derive(Debug, Default, Clone, Copy)]
pub(crate) struct WasapiSessions;

impl AudioSessionFactory for WasapiSessions {
    fn open(&self, key: &AudioKey, sink: AudioSink) -> Result<Box<dyn AudioSession>, LiveError> {
        match key {
            AudioKey::Input { endpoint } => Ok(Box::new(InputCapture::open(endpoint, sink)?)),
            AudioKey::System => Err(unsupported("Bridge cannot capture system audio yet")),
            AudioKey::File { .. } => Err(unsupported("Bridge cannot play audio files yet")),
        }
    }
}

fn unsupported(message: &str) -> LiveError {
    LiveError {
        code: source_error_code::UNSUPPORTED,
        message: message.to_owned(),
    }
}

/// What a capture session reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// A capture endpoint. Packets must keep coming (D14).
    Microphone,
    /// What a render endpoint plays. Windows sends no packet while nothing plays, so silence is
    /// not a failure.
    Loopback,
}

impl Kind {
    /// The name error texts use.
    const fn device(self) -> &'static str {
        match self {
            Self::Microphone => MICROPHONE,
            Self::Loopback => OUTPUT,
        }
    }

    const fn starves(self) -> bool {
        matches!(self, Self::Microphone)
    }
}

/// A capture being read by its own thread. Dropping it stops the thread.
pub(crate) struct InputCapture {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl std::fmt::Debug for InputCapture {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("InputCapture").finish_non_exhaustive()
    }
}

impl AudioSession for InputCapture {}

impl InputCapture {
    /// Opens the microphone and starts delivering into `sink`. Returns once the device is open or
    /// has failed.
    pub(crate) fn open(endpoint: &str, sink: AudioSink) -> Result<Self, LiveError> {
        Self::open_kind(endpoint, Kind::Microphone, sink)
    }

    /// Opens the loopback of the render endpoint `endpoint`: what that output plays.
    pub(crate) fn open_loopback(endpoint: &str, sink: AudioSink) -> Result<Self, LiveError> {
        Self::open_kind(endpoint, Kind::Loopback, sink)
    }

    fn open_kind(endpoint: &str, kind: Kind, sink: AudioSink) -> Result<Self, LiveError> {
        let stop = Arc::new(AtomicBool::new(false));
        let (ready_tx, ready_rx) = mpsc::channel::<Result<(), LiveError>>();
        let thread = std::thread::Builder::new()
            .name("audio-input".to_owned())
            .spawn({
                let (endpoint, stop) = (endpoint.to_owned(), Arc::clone(&stop));
                move || run(&endpoint, kind, &sink, &stop, &ready_tx)
            })
            .map_err(|error| LiveError {
                code: source_error_code::DEVICE_LOST,
                message: format!("{} thread: {error}", kind.device()),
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
                    message: format!("the {} thread ended before it opened the device", kind.device()),
                })
            }
        }
    }
}

impl Drop for InputCapture {
    fn drop(&mut self) {
        // The thread looks at the flag at least every `WAIT_MS`.
        self.stop.store(true, Ordering::Release);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Everything the capture loop needs, built by [`setup`].
struct Opened {
    /// What error texts call the device.
    name: &'static str,
    client: IAudioClient,
    capture: IAudioCaptureClient,
    event: OwnedEvent,
    format: DeviceFormat,
    writer: AudioWriter,
    scratch: Vec<f32>,
}

/// Opens the endpoint, starts the stream, and makes the ring.
fn setup(endpoint: &str, kind: Kind, sink: &AudioSink) -> Result<Opened, LiveError> {
    let name = kind.device();
    // SAFETY: plain object creation; COM is initialized by `run`.
    let enumerator: IMMDeviceEnumerator = unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }
        .map_err(|error| wasapi_error(name, "the audio devices could not be listed", &error))?;
    // SAFETY: plain query with a NUL-terminated id.
    let device = unsafe { enumerator.GetDevice(&HSTRING::from(endpoint)) }.map_err(fail(name, "could not be found"))?;
    // SAFETY: plain query on a live endpoint.
    let state = unsafe { device.GetState() }.map_err(fail(name, "could not be found"))?;
    if state != DEVICE_STATE_ACTIVE {
        return Err(inactive(name, state.0));
    }
    if kind == Kind::Loopback {
        // SAFETY: plain query on a live endpoint.
        let flow = device
            .cast::<IMMEndpoint>()
            .and_then(|endpoint| unsafe { endpoint.GetDataFlow() });
        if flow.map_err(fail(name, "could not be found"))? != eRender {
            return Err(LiveError {
                code: source_error_code::DEVICE_LOST,
                message: format!("the {name} is not an output"),
            });
        }
    }
    // SAFETY: activation of the audio client of an endpoint.
    let client: IAudioClient =
        unsafe { device.Activate(CLSCTX_ALL, None) }.map_err(fail(name, "could not be opened"))?;
    // SAFETY: the system allocates the format; `MixFormat` frees it.
    let mix = MixFormat(unsafe { client.GetMixFormat() }.map_err(fail(name, "format could not be read"))?);
    let format = DeviceFormat::from_wave(name, describe(&mix))?;
    let audio_format = format.audio_format(name)?;
    if format.channels > 2 {
        warn!(
            endpoint,
            channels = format.channels,
            "the {name} has more than two channels; Bridge uses the first two"
        );
    }
    // Shared mode, event-driven, the mix format as it is (no conversion, D3). Event-driven
    // shared mode takes a periodicity of 0.
    // SAFETY: `mix` is the format the client gave out.
    unsafe {
        client.Initialize(
            AUDCLNT_SHAREMODE_SHARED,
            if kind == Kind::Loopback {
                AUDCLNT_STREAMFLAGS_EVENTCALLBACK | AUDCLNT_STREAMFLAGS_LOOPBACK
            } else {
                AUDCLNT_STREAMFLAGS_EVENTCALLBACK
            },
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
    let capture: IAudioCaptureClient = unsafe { client.GetService() }.map_err(fail(name, "could not be opened"))?;
    // SAFETY: the client is initialized.
    let buffer = unsafe { client.GetBufferSize() }.map_err(fail(name, "could not be opened"))?;
    let out_channels = usize::from(format.out_channels());
    let scratch = vec![0.0_f32; buffer as usize * out_channels];
    let writer = sink.start(audio_format);
    // SAFETY: the client is initialized and has its event.
    unsafe { client.Start() }.map_err(fail(name, "could not be started"))?;
    info!(
        endpoint,
        rate = format.sample_rate,
        channels = format.channels,
        kind = ?format.kind,
        "{name} open"
    );
    Ok(Opened {
        name,
        client,
        capture,
        event,
        format,
        writer,
        scratch,
    })
}

fn run(endpoint: &str, kind: Kind, sink: &AudioSink, stop: &AtomicBool, ready: &mpsc::Sender<Result<(), LiveError>>) {
    let _com = Com::init();
    let _priority = crate::pro_audio_thread();
    let mut opened = match setup(endpoint, kind, sink) {
        Ok(opened) => opened,
        Err(error) => {
            let _ = ready.send(Err(error));
            return;
        }
    };
    let _ = ready.send(Ok(()));
    if let Err(error) = read_packets(&mut opened, sink, stop, kind.starves()) {
        warn!(code = error.code, "{}", error.message);
        sink.set_status(LiveStatus::Failed(error));
    }
    // SAFETY: the client is started.
    let _ = unsafe { opened.client.Stop() };
}

/// Moves packets into the ring until `stop`, or until the device fails or goes quiet.
fn read_packets(opened: &mut Opened, sink: &AudioSink, stop: &AtomicBool, starve: bool) -> Result<(), LiveError> {
    let name = opened.name;
    let out_channels = usize::from(opened.format.out_channels());
    let mut watch = InputWatch::new(MediaClock::now_ns());
    // A loopback is live as soon as it runs: Windows sends nothing while the output is silent.
    let mut live = !starve;
    if live {
        sink.set_status(LiveStatus::Live);
    }
    let mut discontinuities = 0_u64;
    while !stop.load(Ordering::Acquire) {
        // A signal and a timeout both fall through: the packets are drained either way.
        // SAFETY: the event is open.
        let _ = unsafe { WaitForSingleObject(opened.event.0, WAIT_MS) };
        loop {
            // SAFETY: the client is started.
            let next = unsafe { opened.capture.GetNextPacketSize() }.map_err(fail(name, "stopped delivering"))?;
            if next == 0 {
                break;
            }
            let (mut data, mut frames, mut flags, mut qpc) = (std::ptr::null_mut::<u8>(), 0_u32, 0_u32, 0_u64);
            // SAFETY: the four outputs are valid for writes.
            unsafe {
                opened
                    .capture
                    .GetBuffer(&raw mut data, &raw mut frames, &raw mut flags, None, Some(&raw mut qpc))
            }
            .map_err(fail(name, "stopped delivering"))?;
            if flags & flag(AUDCLNT_BUFFERFLAGS_DATA_DISCONTINUITY.0) != 0 {
                opened.writer.mark_discontinuity();
                discontinuities += 1;
                debug!(discontinuities, "the {name} lost samples");
            }
            let stamp = (flags & flag(AUDCLNT_BUFFERFLAGS_TIMESTAMP_ERROR.0) == 0)
                .then(|| qpc_100ns_to_media_ns(i64::try_from(qpc).unwrap_or(i64::MAX)));
            let granted = frames;
            let frames = granted as usize;
            if flags & flag(AUDCLNT_BUFFERFLAGS_SILENT.0) != 0 {
                opened.writer.write_silence(frames, stamp);
            } else {
                if opened.scratch.len() < frames * out_channels {
                    opened.scratch.resize(frames * out_channels, 0.0);
                }
                // SAFETY: the buffer holds `frames` frames of `block_align` bytes until
                // `ReleaseBuffer`.
                let bytes = unsafe { slice::from_raw_parts(data, frames * opened.format.block_align) };
                let converted = opened.format.convert(bytes, frames, &mut opened.scratch);
                opened.writer.write(&opened.scratch[..converted * out_channels], stamp);
            }
            // SAFETY: releases the buffer `GetBuffer` just gave out, with all its frames.
            unsafe { opened.capture.ReleaseBuffer(granted) }.map_err(fail(name, "stopped delivering"))?;
            watch.packet(MediaClock::now_ns());
            if !live {
                live = true;
                sink.set_status(LiveStatus::Live);
                info!("{name} delivering");
            }
        }
        if watch.starved(MediaClock::now_ns()) {
            return Err(starved(name));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn open_error(endpoint: &str) -> LiveError {
        InputCapture::open(endpoint, AudioSink::new().0).unwrap_err()
    }

    #[test]
    fn an_unknown_endpoint_is_device_lost() {
        let error = open_error("{0.0.1.00000000}.{00000000-0000-0000-0000-000000000000}");
        assert_eq!(error.code, source_error_code::DEVICE_LOST, "{}", error.message);
    }

    #[test]
    fn a_browser_device_id_is_device_lost() {
        let error = open_error("d41d8cd98f00b204e9800998ecf8427e");
        assert_eq!(error.code, source_error_code::DEVICE_LOST, "{}", error.message);
    }

    #[test]
    fn system_and_file_keys_are_unsupported() {
        for key in [
            AudioKey::System,
            AudioKey::File {
                sha256: "00".to_owned(),
            },
        ] {
            let Err(error) = WasapiSessions.open(&key, AudioSink::new().0) else {
                panic!("{key:?} opened");
            };
            assert_eq!(error.code, source_error_code::UNSUPPORTED, "{key:?}");
        }
    }
}
