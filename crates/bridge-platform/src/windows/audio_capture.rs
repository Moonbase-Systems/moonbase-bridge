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
use std::time::Duration;

use bridge_contract::source_error_code;
use tracing::{debug, info, warn};
use windows::Win32::Media::Audio::{
    AUDCLNT_BUFFERFLAGS_DATA_DISCONTINUITY, AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_BUFFERFLAGS_TIMESTAMP_ERROR,
    AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM, AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
    AUDCLNT_STREAMFLAGS_LOOPBACK, AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY, DEVICE_STATE_ACTIVE, IAudioCaptureClient,
    IAudioClient, IMMDeviceEnumerator, IMMEndpoint, MMDeviceEnumerator, WAVEFORMATEX, WAVEFORMATEXTENSIBLE,
    WAVEFORMATEXTENSIBLE_0, eConsole, eRender,
};
use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance};
use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
use windows::core::{HSTRING, Interface};

use super::audio_activate::activate_process_loopback;
use super::wasapi::{MixFormat, OwnedEvent, describe, fail, flag, wasapi_error};
use super::{Com, qpc_100ns_to_media_ns};
use crate::LoopbackState;
use crate::audio_device::{
    BUFFER_100NS, DeviceFormat, InputWatch, MICROPHONE, OUTPUT, SUBTYPE_IEEE_FLOAT, SYSTEM_AUDIO, WAIT_MS,
    WAVE_FORMAT_EXTENSIBLE, WAVE_FORMAT_PCM, WaveDescription, inactive, loopback_stamp, starved,
};
use crate::audio_live::{AudioFormat, AudioKey, AudioSink, AudioWriter};
use crate::audio_manager::{AudioSession, AudioSessionFactory};
use crate::clock::MediaClock;
use crate::live::{LiveError, LiveStatus};

/// Opens microphones and system audio with WASAPI. Files are not its business: `AudioFileSessions` handles them in front of it.
#[derive(Debug, Default, Clone)]
pub(crate) struct WasapiSessions {
    state: LoopbackState,
}

impl WasapiSessions {
    pub(crate) fn new(state: LoopbackState) -> Self {
        Self { state }
    }
}

impl AudioSessionFactory for WasapiSessions {
    fn open(&self, key: &AudioKey, sink: AudioSink) -> Result<Box<dyn AudioSession>, LiveError> {
        match key {
            AudioKey::Input { endpoint } => Ok(Box::new(InputCapture::open(endpoint, sink)?)),
            AudioKey::System => Ok(Box::new(super::audio_system::SystemCapture::open(
                sink,
                self.state.clone(),
            )?)),
            // Files are decoded by `AudioFileSessions` in front of this factory; reaching it means
            // nothing handles files (no `ffmpeg`, or no asset store).
            AudioKey::File { .. } => Err(unsupported("Bridge cannot play audio files without ffmpeg")),
            // `VisualSoundSessions` in front of this factory takes the sound of films and pages.
            AudioKey::Video(_) => Err(unsupported("Bridge cannot play the sound of videos without a renderer")),
            AudioKey::Page(_) => Err(unsupported(
                "Bridge cannot play the sound of web pages without a renderer",
            )),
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
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Target {
    /// A capture endpoint. Packets must keep coming (D14).
    Microphone(String),
    /// What a render endpoint plays. Windows sends no packet while nothing plays, so silence is
    /// not a failure.
    Loopback(String),
    /// What a process tree plays, or everything else (`exclude`). Silence is not a failure.
    Process { pid: u32, exclude: bool },
}

impl Target {
    /// The name error texts use.
    pub(super) const fn device(&self) -> &'static str {
        match self {
            Self::Microphone(_) => MICROPHONE,
            Self::Loopback(_) => OUTPUT,
            Self::Process { .. } => SYSTEM_AUDIO,
        }
    }

    pub(super) const fn starves(&self) -> bool {
        matches!(self, Self::Microphone(_))
    }

    fn describe(&self) -> String {
        match self {
            Self::Microphone(endpoint) | Self::Loopback(endpoint) => endpoint.clone(),
            Self::Process { pid, exclude } => format!("process {pid} (exclude {exclude})"),
        }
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
        Self::open_target(Target::Microphone(endpoint.to_owned()), sink)
    }

    /// Opens the loopback of the render endpoint `endpoint`: what that output plays.
    pub(crate) fn open_loopback(endpoint: &str, sink: AudioSink) -> Result<Self, LiveError> {
        Self::open_target(Target::Loopback(endpoint.to_owned()), sink)
    }

    /// Opens process loopback: what the tree of `pid` plays, or all but it with `exclude`.
    pub(crate) fn open_process(pid: u32, exclude: bool, sink: AudioSink) -> Result<Self, LiveError> {
        Self::open_target(Target::Process { pid, exclude }, sink)
    }

    fn open_target(target: Target, sink: AudioSink) -> Result<Self, LiveError> {
        let device = target.device();
        let stop = Arc::new(AtomicBool::new(false));
        let (ready_tx, ready_rx) = mpsc::channel::<Result<(), LiveError>>();
        let thread = std::thread::Builder::new()
            .name("audio-input".to_owned())
            .spawn({
                let stop = Arc::clone(&stop);
                move || run(&target, &sink, &stop, &ready_tx)
            })
            .map_err(|error| LiveError {
                code: source_error_code::DEVICE_LOST,
                message: format!("{device} thread: {error}"),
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
                    message: format!("the {device} thread ended before it opened the device"),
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
pub(super) struct Opened {
    /// What error texts call the device.
    name: &'static str,
    client: IAudioClient,
    capture: IAudioCaptureClient,
    event: OwnedEvent,
    format: DeviceFormat,
    writer: AudioWriter,
    scratch: Vec<f32>,
    /// What the loop has seen, for the logs and the smoke test.
    pub(super) counts: Counts,
}

/// Counters of one open. Nothing about what the audio contains.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(super) struct Counts {
    pub(super) packets: u64,
    /// Packets the device flagged silent.
    pub(super) silent: u64,
    /// Loopback packets whose own stamp was not believed (`loopback_stamp`).
    pub(super) stamps_off: u64,
    pub(super) discontinuities: u64,
}

/// The ring the new open writes: the previous writer when its format is the same (the mixer keeps
/// reading the ring it has and sees a discontinuity), a fresh one otherwise.
fn writer_for(sink: &AudioSink, format: AudioFormat, previous: Option<AudioWriter>) -> AudioWriter {
    match previous {
        Some(writer) if writer.format() == format => {
            writer.mark_discontinuity();
            writer
        }
        _ => sink.start(format),
    }
}

/// Opens the target, starts the stream, and makes the ring. `previous` is the writer of a session
/// that is being reopened into the same sink.
pub(super) fn setup(
    target: &Target,
    sink: &AudioSink,
    previous: &mut Option<AudioWriter>,
) -> Result<Opened, LiveError> {
    match target {
        Target::Process { pid, exclude } => setup_process(*pid, *exclude, sink, previous),
        Target::Microphone(endpoint) | Target::Loopback(endpoint) => setup_endpoint(endpoint, target, sink, previous),
    }
}

fn setup_endpoint(
    endpoint: &str,
    target: &Target,
    sink: &AudioSink,
    previous: &mut Option<AudioWriter>,
) -> Result<Opened, LiveError> {
    let name = target.device();
    let loopback = matches!(target, Target::Loopback(_));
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
    if loopback {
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
            if loopback {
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
    // SAFETY: the client is initialized.
    let buffer = unsafe { client.GetBufferSize() }.map_err(fail(name, "could not be opened"))?;
    let scratch_frames = buffer as usize;
    finish(
        client,
        name,
        format,
        audio_format,
        scratch_frames,
        sink,
        previous,
        endpoint,
    )
}

/// The format asked of process loopback: 48 kHz stereo, 32-bit float. `pcm16` asks for 16-bit
/// PCM instead, which Windows converts to when `AUTOCONVERTPCM` is set.
fn process_format(pcm16: bool) -> (WAVEFORMATEXTENSIBLE, WaveDescription) {
    let (bits, tag) = if pcm16 {
        (16_u16, WAVE_FORMAT_PCM)
    } else {
        (32, WAVE_FORMAT_EXTENSIBLE)
    };
    let block_align = 2 * bits / 8;
    let wave = WAVEFORMATEXTENSIBLE {
        Format: WAVEFORMATEX {
            wFormatTag: tag,
            nChannels: 2,
            nSamplesPerSec: 48_000,
            nAvgBytesPerSec: 48_000 * u32::from(block_align),
            nBlockAlign: block_align,
            wBitsPerSample: bits,
            cbSize: if pcm16 { 0 } else { 22 },
        },
        Samples: WAVEFORMATEXTENSIBLE_0 {
            wValidBitsPerSample: bits,
        },
        dwChannelMask: 3,
        SubFormat: windows::core::GUID::from_u128(SUBTYPE_IEEE_FLOAT),
    };
    let description = WaveDescription {
        tag,
        channels: 2,
        sample_rate: 48_000,
        bits,
        block_align,
        valid_bits: (!pcm16).then_some(bits),
        sub_format: (!pcm16).then_some(SUBTYPE_IEEE_FLOAT),
    };
    (wave, description)
}

/// Process loopback in 48 kHz stereo float; when `Initialize` refuses, activates again and asks
/// for 16-bit PCM with conversion. The client has no mix format and no buffer size to ask for, so
/// the scratch starts at 100 ms and grows with the packets.
fn setup_process(
    pid: u32,
    exclude: bool,
    sink: &AudioSink,
    previous: &mut Option<AudioWriter>,
) -> Result<Opened, LiveError> {
    let name = SYSTEM_AUDIO;
    let initialize = |client: &IAudioClient, wave: &WAVEFORMATEXTENSIBLE, flags: u32| {
        // SAFETY: `wave` is a complete format that outlives the call; the client has no endpoint,
        // so nothing but `Initialize` is asked of it first.
        unsafe {
            client.Initialize(
                AUDCLNT_SHAREMODE_SHARED,
                flags,
                BUFFER_100NS,
                0,
                (&raw const *wave).cast::<WAVEFORMATEX>(),
                None,
            )
        }
    };
    let base = AUDCLNT_STREAMFLAGS_LOOPBACK | AUDCLNT_STREAMFLAGS_EVENTCALLBACK;
    let (wave, description) = process_format(false);
    let mut client = activate_process_loopback(pid, exclude)?;
    let mut used = description;
    if let Err(error) = initialize(&client, &wave, base) {
        debug!(error = %error, "process loopback refused 32-bit float; asking for 16-bit PCM");
        let (wave, description) = process_format(true);
        client = activate_process_loopback(pid, exclude)?;
        initialize(
            &client,
            &wave,
            base | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
        )
        .map_err(fail(name, "could not be opened"))?;
        used = description;
    }
    let format = DeviceFormat::from_wave(name, used)?;
    let audio_format = format.audio_format(name)?;
    finish(
        client,
        name,
        format,
        audio_format,
        4800,
        sink,
        previous,
        &format!("process {pid} (exclude {exclude})"),
    )
}

/// The rest of an open that endpoints and process loopback share: the event, the service, the
/// ring, and `Start`.
#[allow(clippy::too_many_arguments, reason = "one call site per open path")]
fn finish(
    client: IAudioClient,
    name: &'static str,
    format: DeviceFormat,
    audio_format: AudioFormat,
    scratch_frames: usize,
    sink: &AudioSink,
    previous: &mut Option<AudioWriter>,
    what: &str,
) -> Result<Opened, LiveError> {
    // SAFETY: an auto-reset event that starts unsignaled.
    let event =
        OwnedEvent(unsafe { CreateEventW(None, false, false, None) }.map_err(fail(name, "could not be opened"))?);
    // SAFETY: `event` lives as long as the client.
    unsafe { client.SetEventHandle(event.0) }.map_err(fail(name, "could not be opened"))?;
    // SAFETY: the client is initialized.
    let capture: IAudioCaptureClient = unsafe { client.GetService() }.map_err(fail(name, "could not be opened"))?;
    let out_channels = usize::from(format.out_channels());
    let scratch = vec![0.0_f32; scratch_frames * out_channels];
    let writer = writer_for(sink, audio_format, previous.take());
    // SAFETY: the client is initialized and has its event.
    unsafe { client.Start() }.map_err(fail(name, "could not be started"))?;
    info!(
        target = what,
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
        counts: Counts::default(),
    })
}

impl Opened {
    /// The format this open reads, for the checks that print it.
    pub(super) fn describe_format(&self) -> String {
        format!(
            "{} Hz, {} channels, {:?}",
            self.format.sample_rate, self.format.channels, self.format.kind
        )
    }

    /// Gives the writer to the next open of the same session, and stops the stream.
    pub(super) fn into_writer(self) -> AudioWriter {
        // SAFETY: the client is started.
        let _ = unsafe { self.client.Stop() };
        self.writer
    }
}

fn run(target: &Target, sink: &AudioSink, stop: &AtomicBool, ready: &mpsc::Sender<Result<(), LiveError>>) {
    let _com = Com::init();
    let _priority = crate::pro_audio_thread();
    let mut opened = match setup(target, sink, &mut None) {
        Ok(opened) => opened,
        Err(error) => {
            let _ = ready.send(Err(error));
            return;
        }
    };
    let _ = ready.send(Ok(()));
    if let Err(error) = read_packets(&mut opened, sink, stop, !target.starves(), &mut || false) {
        warn!(code = error.code, target = %target.describe(), "{}", error.message);
        sink.set_status(LiveStatus::Failed(error));
    }
    // SAFETY: the client is started.
    let _ = unsafe { opened.client.Stop() };
}

/// The id of the default render endpoint, which a fallback system capture follows.
pub(super) fn default_render_endpoint() -> Result<String, LiveError> {
    let name = SYSTEM_AUDIO;
    // SAFETY: plain object creation; COM is initialized by the caller.
    let enumerator: IMMDeviceEnumerator = unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }
        .map_err(|error| wasapi_error(name, "the audio devices could not be listed", &error))?;
    // SAFETY: plain query on a live enumerator.
    let device = unsafe { enumerator.GetDefaultAudioEndpoint(eRender, eConsole) }
        .map_err(fail(name, "has no default output"))?;
    super::audio::id(&device).map_err(fail(name, "has no default output"))
}

/// How often a system capture on the fallback looks at the default output.
pub(super) const DEFAULT_CHECK: Duration = Duration::from_secs(2);

/// Moves packets into the ring until `stop`, `ends` says so, or the device fails or goes quiet.
/// `loopback` captures do not starve (Windows sends nothing while it is silent) and are stamped
/// from the clock when their own stamp is not believable. `ends` is asked about every 100 ms.
pub(super) fn read_packets(
    opened: &mut Opened,
    sink: &AudioSink,
    stop: &AtomicBool,
    loopback: bool,
    ends: &mut dyn FnMut() -> bool,
) -> Result<(), LiveError> {
    let name = opened.name;
    let out_channels = usize::from(opened.format.out_channels());
    let mut watch = InputWatch::new(MediaClock::now_ns());
    // A loopback is live as soon as it runs: Windows sends nothing while the output is silent.
    let mut live = loopback;
    if live {
        sink.set_status(LiveStatus::Live);
    }
    while !stop.load(Ordering::Acquire) && !ends() {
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
                opened.counts.discontinuities += 1;
                debug!(
                    discontinuities = opened.counts.discontinuities,
                    "the {name} lost samples"
                );
            }
            let device_stamp = (flags & flag(AUDCLNT_BUFFERFLAGS_TIMESTAMP_ERROR.0) == 0)
                .then(|| qpc_100ns_to_media_ns(i64::try_from(qpc).unwrap_or(i64::MAX)));
            let granted = frames;
            let frames = granted as usize;
            let stamp = if loopback {
                let now = MediaClock::now_ns();
                let used = loopback_stamp(device_stamp, frames, opened.format.sample_rate, now);
                if device_stamp != Some(used) {
                    opened.counts.stamps_off += 1;
                }
                Some(used)
            } else {
                device_stamp
            };
            opened.counts.packets += 1;
            if flags & flag(AUDCLNT_BUFFERFLAGS_SILENT.0) != 0 {
                opened.counts.silent += 1;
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
        if !loopback && watch.starved(MediaClock::now_ns()) {
            return Err(starved(name));
        }
    }
    debug!(counts = ?opened.counts, "the {name} stopped");
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicBool;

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
    fn a_file_key_is_unsupported() {
        let key = AudioKey::File {
            sha256: "00".to_owned(),
        };
        let Err(error) = WasapiSessions::default().open(&key, AudioSink::new().0) else {
            panic!("{key:?} opened");
        };
        assert_eq!(error.code, source_error_code::UNSUPPORTED, "{key:?}");
    }

    /// Opens process loopback (both modes) and endpoint loopback on this machine, plays nothing,
    /// and keeps only counters: no sample is looked at or printed. The facts it prints are the
    /// ones step I needs from a real Windows: the format process loopback accepted, whether the
    /// stamps passed the check, and how many packets a quiet machine delivers.
    #[test]
    fn loopbacks_deliver_packets_without_a_sound() {
        let _com = Com::init();
        let pid = std::process::id();
        let mut targets = vec![
            Target::Process { pid, exclude: false },
            Target::Process { pid, exclude: true },
        ];
        if let Ok(endpoint) = default_render_endpoint() {
            targets.push(Target::Loopback(endpoint));
        }
        for target in targets {
            let (sink, live) = AudioSink::new();
            let mut opened = match setup(&target, &sink, &mut None) {
                Ok(opened) => opened,
                Err(error) => {
                    eprintln!(
                        "loopback fact: {target:?} did not open ({}): {}",
                        error.code, error.message
                    );
                    continue;
                }
            };
            let stop = AtomicBool::new(false);
            let started = std::time::Instant::now();
            read_packets(&mut opened, &sink, &stop, true, &mut || {
                started.elapsed() >= Duration::from_millis(2000)
            })
            .unwrap();
            assert_eq!(*live.status.borrow(), LiveStatus::Live, "{target:?}");
            eprintln!(
                "loopback fact: {target:?} opened as {}, {:?} in {:.1} s",
                opened.describe_format(),
                opened.counts,
                started.elapsed().as_secs_f64()
            );
            let _ = opened.into_writer();
        }
    }

    /// Opens system audio on this machine and keeps nothing: the sink is dropped unread. It plays
    /// nothing and prints nothing about what the machine plays. An open that fails must say why
    /// and must not hang.
    #[test]
    fn system_audio_opens_or_fails_within_3_s() {
        let started = std::time::Instant::now();
        let result = WasapiSessions::default().open(&AudioKey::System, AudioSink::new().0);
        assert!(started.elapsed() < Duration::from_secs(3), "{:?}", started.elapsed());
        if let Err(error) = result {
            assert!(!error.message.is_empty());
        }
    }
}
