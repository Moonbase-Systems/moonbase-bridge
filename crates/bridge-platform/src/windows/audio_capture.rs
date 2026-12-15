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
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Media::Audio::{
    AUDCLNT_BUFFERFLAGS_DATA_DISCONTINUITY, AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_BUFFERFLAGS_TIMESTAMP_ERROR,
    AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_EVENTCALLBACK, DEVICE_STATE_ACTIVE, IAudioCaptureClient,
    IAudioClient, IMMDeviceEnumerator, MMDeviceEnumerator, WAVEFORMATEX, WAVEFORMATEXTENSIBLE,
};
use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance, CoTaskMemFree};
use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
use windows::core::HSTRING;

use super::{Com, qpc_100ns_to_media_ns};
use crate::audio_device::{
    BUFFER_100NS, DeviceFormat, InputWatch, WAIT_MS, WAVE_FORMAT_EXTENSIBLE, WaveDescription, audio_error, inactive,
    starved,
};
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

/// A microphone being read by its own thread. Dropping it stops the thread.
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
        let stop = Arc::new(AtomicBool::new(false));
        let (ready_tx, ready_rx) = mpsc::channel::<Result<(), LiveError>>();
        let thread = std::thread::Builder::new()
            .name("audio-input".to_owned())
            .spawn({
                let (endpoint, stop) = (endpoint.to_owned(), Arc::clone(&stop));
                move || run(&endpoint, &sink, &stop, &ready_tx)
            })
            .map_err(|error| LiveError {
                code: source_error_code::DEVICE_LOST,
                message: format!("microphone thread: {error}"),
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
                    message: "the microphone thread ended before it opened the device".to_owned(),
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

/// An event handle, closed on drop.
struct OwnedEvent(HANDLE);

impl Drop for OwnedEvent {
    fn drop(&mut self) {
        // SAFETY: the handle came from `CreateEventW` and is closed once.
        let _ = unsafe { CloseHandle(self.0) };
    }
}

/// The format `GetMixFormat` allocated, freed on drop.
struct MixFormat(*mut WAVEFORMATEX);

impl Drop for MixFormat {
    fn drop(&mut self) {
        // SAFETY: `GetMixFormat` allocates with `CoTaskMemAlloc`.
        unsafe { CoTaskMemFree(Some(self.0.cast_const().cast())) };
    }
}

/// Everything the capture loop needs, built by [`setup`].
struct Opened {
    client: IAudioClient,
    capture: IAudioCaptureClient,
    event: OwnedEvent,
    format: DeviceFormat,
    writer: AudioWriter,
    scratch: Vec<f32>,
}

fn wasapi_error(what: &str, error: &windows::core::Error) -> LiveError {
    #[allow(clippy::cast_sign_loss, reason = "an HRESULT is a bit pattern")]
    let hresult = error.code().0 as u32;
    audio_error(what, hresult, &error.message())
}

/// The fields of the mix format that decide how to read it.
fn describe(mix: &MixFormat) -> WaveDescription {
    // SAFETY: `GetMixFormat` returned a `WAVEFORMATEX`, which is packed, so it is read unaligned.
    let base = unsafe { mix.0.read_unaligned() };
    let mut description = WaveDescription {
        tag: base.wFormatTag,
        channels: base.nChannels,
        sample_rate: base.nSamplesPerSec,
        bits: base.wBitsPerSample,
        block_align: base.nBlockAlign,
        valid_bits: None,
        sub_format: None,
    };
    if base.wFormatTag == WAVE_FORMAT_EXTENSIBLE && usize::from(base.cbSize) >= 22 {
        // SAFETY: an extensible format with `cbSize` 22 or more is a `WAVEFORMATEXTENSIBLE`.
        let extended = unsafe { mix.0.cast::<WAVEFORMATEXTENSIBLE>().read_unaligned() };
        // SAFETY: `wValidBitsPerSample` is the member of the union the extensible format uses.
        description.valid_bits = Some(unsafe { extended.Samples.wValidBitsPerSample });
        let sub_format = extended.SubFormat;
        description.sub_format = Some(sub_format.to_u128());
    }
    description
}

/// Opens the endpoint, starts the stream, and makes the ring.
fn setup(endpoint: &str, sink: &AudioSink) -> Result<Opened, LiveError> {
    // SAFETY: plain object creation; COM is initialized by `run`.
    let enumerator: IMMDeviceEnumerator = unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }
        .map_err(|error| wasapi_error("the audio devices could not be listed", &error))?;
    // SAFETY: plain query with a NUL-terminated id.
    let device = unsafe { enumerator.GetDevice(&HSTRING::from(endpoint)) }
        .map_err(|error| wasapi_error("the microphone could not be found", &error))?;
    // SAFETY: plain query on a live endpoint.
    let state =
        unsafe { device.GetState() }.map_err(|error| wasapi_error("the microphone could not be found", &error))?;
    if state != DEVICE_STATE_ACTIVE {
        return Err(inactive(state.0));
    }
    // SAFETY: activation of the audio client of an endpoint.
    let client: IAudioClient = unsafe { device.Activate(CLSCTX_ALL, None) }
        .map_err(|error| wasapi_error("the microphone could not be opened", &error))?;
    // SAFETY: the system allocates the format; `MixFormat` frees it.
    let mix = MixFormat(
        unsafe { client.GetMixFormat() }
            .map_err(|error| wasapi_error("the microphone format could not be read", &error))?,
    );
    let format = DeviceFormat::from_wave(describe(&mix))?;
    let audio_format = format.audio_format()?;
    if format.channels > 2 {
        warn!(
            endpoint,
            channels = format.channels,
            "the microphone has more than two channels; Bridge uses the first two"
        );
    }
    // Shared mode, event-driven, the mix format as it is (no conversion, D3). Event-driven
    // shared mode takes a periodicity of 0.
    // SAFETY: `mix` is the format the client gave out.
    unsafe {
        client.Initialize(
            AUDCLNT_SHAREMODE_SHARED,
            AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
            BUFFER_100NS,
            0,
            mix.0.cast_const(),
            None,
        )
    }
    .map_err(|error| wasapi_error("the microphone could not be opened", &error))?;
    // SAFETY: an auto-reset event that starts unsignaled.
    let event = OwnedEvent(
        unsafe { CreateEventW(None, false, false, None) }
            .map_err(|error| wasapi_error("the microphone could not be opened", &error))?,
    );
    // SAFETY: `event` lives as long as the client.
    unsafe { client.SetEventHandle(event.0) }
        .map_err(|error| wasapi_error("the microphone could not be opened", &error))?;
    // SAFETY: the client is initialized.
    let capture: IAudioCaptureClient =
        unsafe { client.GetService() }.map_err(|error| wasapi_error("the microphone could not be opened", &error))?;
    // SAFETY: the client is initialized.
    let buffer = unsafe { client.GetBufferSize() }
        .map_err(|error| wasapi_error("the microphone could not be opened", &error))?;
    let out_channels = usize::from(format.out_channels());
    let scratch = vec![0.0_f32; buffer as usize * out_channels];
    let writer = sink.start(audio_format);
    // SAFETY: the client is initialized and has its event.
    unsafe { client.Start() }.map_err(|error| wasapi_error("the microphone could not be started", &error))?;
    info!(
        endpoint,
        rate = format.sample_rate,
        channels = format.channels,
        kind = ?format.kind,
        "microphone open"
    );
    Ok(Opened {
        client,
        capture,
        event,
        format,
        writer,
        scratch,
    })
}

fn run(endpoint: &str, sink: &AudioSink, stop: &AtomicBool, ready: &mpsc::Sender<Result<(), LiveError>>) {
    let _com = Com::init();
    let _priority = crate::pro_audio_thread();
    let mut opened = match setup(endpoint, sink) {
        Ok(opened) => opened,
        Err(error) => {
            let _ = ready.send(Err(error));
            return;
        }
    };
    let _ = ready.send(Ok(()));
    if let Err(error) = read_packets(&mut opened, sink, stop) {
        warn!(code = error.code, "{}", error.message);
        sink.set_status(LiveStatus::Failed(error));
    }
    // SAFETY: the client is started.
    let _ = unsafe { opened.client.Stop() };
}

/// Moves packets into the ring until `stop`, or until the device fails or goes quiet.
fn read_packets(opened: &mut Opened, sink: &AudioSink, stop: &AtomicBool) -> Result<(), LiveError> {
    let out_channels = usize::from(opened.format.out_channels());
    let mut watch = InputWatch::new(MediaClock::now_ns());
    let mut live = false;
    let mut discontinuities = 0_u64;
    while !stop.load(Ordering::Acquire) {
        // A signal and a timeout both fall through: the packets are drained either way.
        // SAFETY: the event is open.
        let _ = unsafe { WaitForSingleObject(opened.event.0, WAIT_MS) };
        loop {
            // SAFETY: the client is started.
            let next = unsafe { opened.capture.GetNextPacketSize() }
                .map_err(|error| wasapi_error("the microphone stopped delivering", &error))?;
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
            .map_err(|error| wasapi_error("the microphone stopped delivering", &error))?;
            if flags & flag(AUDCLNT_BUFFERFLAGS_DATA_DISCONTINUITY.0) != 0 {
                opened.writer.mark_discontinuity();
                discontinuities += 1;
                debug!(discontinuities, "the microphone lost samples");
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
            unsafe { opened.capture.ReleaseBuffer(granted) }
                .map_err(|error| wasapi_error("the microphone stopped delivering", &error))?;
            watch.packet(MediaClock::now_ns());
            if !live {
                live = true;
                sink.set_status(LiveStatus::Live);
                info!("microphone delivering");
            }
        }
        if watch.starved(MediaClock::now_ns()) {
            return Err(starved());
        }
    }
    Ok(())
}

/// A `AUDCLNT_BUFFERFLAGS_*` value as the `u32` `GetBuffer` fills in.
#[allow(clippy::cast_sign_loss, reason = "a flag is a positive bit")]
const fn flag(value: i32) -> u32 {
    value as u32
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
