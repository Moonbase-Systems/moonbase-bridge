//! Cameras through the Media Foundation source reader.
//!
//! D7 names `nokhwa` first and allows the source reader as the substitute. This is the substitute:
//! `nokhwa` binds an older `windows` crate than the rest of Bridge, and the reader hands over NV12
//! as the driver sent it and decodes MJPEG with the system decoder, which the renderer wants.
//!
//! One thread per session opens the device, picks a mode (`camera::pick_mode`), and reads frames
//! until it is told to stop. The reader runs asynchronously: a blocking `ReadSample` does not
//! return for some cameras when the source shuts down, so the thread waits on a channel that the
//! reader's callback and `Drop` both write to. A device that is busy, blocked by Windows, or gone becomes a
//! [`LiveError`] with the matching `source.error` code.

use std::collections::HashMap;
use std::sync::mpsc;
use std::sync::{Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use bridge_contract::{VideoMode, source_error_code};
use windows::Win32::Media::MediaFoundation::{
    IMF2DBuffer, IMFAttributes, IMFMediaSource, IMFMediaType, IMFSample, IMFSourceReader, IMFSourceReaderCallback,
    MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE, MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_GUID,
    MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_SYMBOLIC_LINK, MF_E_HW_MFT_FAILED_START_STREAMING, MF_E_NO_MORE_TYPES,
    MF_E_VIDEO_RECORDING_DEVICE_PREEMPTED, MF_MT_FRAME_RATE, MF_MT_FRAME_SIZE, MF_MT_MAJOR_TYPE, MF_MT_SUBTYPE,
    MF_MT_VIDEO_NOMINAL_RANGE, MF_MT_YUV_MATRIX, MF_SOURCE_READER_ASYNC_CALLBACK,
    MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING, MF_SOURCE_READER_FIRST_VIDEO_STREAM,
    MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED, MF_SOURCE_READERF_ENDOFSTREAM, MF_SOURCE_READERF_ERROR, MF_VERSION,
    MFCreateAttributes, MFCreateDeviceSource, MFCreateMediaType, MFCreateSourceReaderFromMediaSource,
    MFMediaType_Video, MFSTARTUP_FULL, MFShutdown, MFStartup, MFVideoFormat_MJPG, MFVideoFormat_NV12,
    MFVideoFormat_YUY2,
};
use windows::core::{GUID, HRESULT, HSTRING, Interface};

use crate::camera::{CameraFormat, CameraMode, CameraRequest, pick_mode, yuy2_to_bgra};
use crate::clock::MediaClock;
use crate::frame::{ColorInfo, PixelFormat, VideoFrame};
use crate::live::{CapturePath, CpuReason, LiveError, LiveSink, LiveStatus};
use crate::manager::Session;
use crate::preview::{PreviewPace, PreviewPath, PreviewPicture};

/// The first video stream of a reader, as the `u32` the calls take.
#[allow(clippy::cast_sign_loss)]
const FIRST_VIDEO: u32 = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;

/// How long a camera that could not be read keeps its empty format list before the next try.
const FORMATS_RETRY: Duration = Duration::from_secs(30);

fn failure(code: &'static str, message: impl Into<String>) -> LiveError {
    LiveError {
        code,
        message: message.into(),
    }
}

/// The `source.error` for a Media Foundation failure: Windows refused (the camera privacy
/// setting), another program holds the camera, or the camera is gone.
fn classify(what: &str, error: &windows::core::Error) -> LiveError {
    #[allow(clippy::cast_sign_loss)]
    let code = match error.code().0 as u32 {
        // E_ACCESSDENIED.
        0x8007_0005 => source_error_code::PERMISSION_DENIED,
        // ERROR_SHARING_VIOLATION, ERROR_BUSY.
        0x8007_0020 | 0x8007_00AA => source_error_code::DEVICE_BUSY,
        _ if error.code() == MF_E_HW_MFT_FAILED_START_STREAMING
            || error.code() == MF_E_VIDEO_RECORDING_DEVICE_PREEMPTED =>
        {
            source_error_code::DEVICE_BUSY
        }
        _ => source_error_code::DEVICE_LOST,
    };
    let message = match code {
        source_error_code::PERMISSION_DENIED => {
            format!("{what}: Windows does not let Bridge use the camera (privacy settings): {error}")
        }
        source_error_code::DEVICE_BUSY => format!("{what}: another program is using the camera: {error}"),
        _ => format!("{what}: {error}"),
    };
    failure(code, message)
}

/// Media Foundation started for the length of one use.
struct Platform;

impl Platform {
    fn start() -> windows::core::Result<Self> {
        // SAFETY: plain startup, paired with `MFShutdown` in `Drop`.
        unsafe { MFStartup(MF_VERSION, MFSTARTUP_FULL) }?;
        Ok(Self)
    }
}

impl Drop for Platform {
    fn drop(&mut self) {
        // SAFETY: pairs the successful `MFStartup` of `start`.
        let _ = unsafe { MFShutdown() };
    }
}

/// What the camera thread waits for: a sample the reader read, or the order to stop.
enum Event {
    Read {
        status: HRESULT,
        flags: u32,
        sample: Option<SendSample>,
    },
    Stop,
}

/// A sample on its way from the reader's callback to the camera thread.
struct SendSample(IMFSample);

// SAFETY: Media Foundation samples are free-threaded; the callback hands one over and keeps no
// reference to it.
#[allow(unsafe_code)]
unsafe impl Send for SendSample {}

/// The reader's callback, apart so the lints its generated code trips stay local.
mod callback {
    #![allow(
        clippy::ref_as_ptr,
        clippy::inline_always,
        reason = "code the `implement` macro generates"
    )]

    use std::sync::mpsc;

    use windows::Win32::Media::MediaFoundation::{
        IMFMediaEvent, IMFSample, IMFSourceReaderCallback, IMFSourceReaderCallback_Impl,
    };
    use windows::core::{HRESULT, Ref, implement};

    use super::{Event, SendSample};

    /// Receives the asynchronous reader's results and passes them to the camera thread.
    #[allow(
        clippy::ref_as_ptr,
        clippy::inline_always,
        reason = "code the `implement` macro generates"
    )]
    #[implement(IMFSourceReaderCallback)]
    pub(super) struct ReadCallback(pub(super) mpsc::Sender<Event>);

    impl IMFSourceReaderCallback_Impl for ReadCallback_Impl {
        fn OnReadSample(
            &self,
            status: HRESULT,
            _stream: u32,
            flags: u32,
            _timestamp: i64,
            sample: Ref<IMFSample>,
        ) -> windows::core::Result<()> {
            // The thread is gone when the session closed; the sample is then simply dropped.
            let _ = self.0.send(Event::Read {
                status,
                flags,
                sample: sample.cloned().map(SendSample),
            });
            Ok(())
        }

        fn OnFlush(&self, _stream: u32) -> windows::core::Result<()> {
            Ok(())
        }

        fn OnEvent(&self, _stream: u32, _event: Ref<IMFMediaEvent>) -> windows::core::Result<()> {
            Ok(())
        }
    }
}

use callback::ReadCallback;

fn open_source(id: &str) -> windows::core::Result<IMFMediaSource> {
    // The device as Media Foundation lists it. Creating a source from the symbolic link alone
    // answers "element not found" for some cameras, virtual ones among them.
    let found = super::cameras::activates()?
        .into_iter()
        .find(|(link, _)| link.eq_ignore_ascii_case(id));
    if let Some((_, activate)) = found {
        // SAFETY: the activation object came from the enumeration and creates the source.
        return unsafe { activate.ActivateObject::<IMFMediaSource>() };
    }
    let mut attributes: Option<IMFAttributes> = None;
    // SAFETY: `attributes` is valid for writes.
    unsafe { MFCreateAttributes(&raw mut attributes, 2) }?;
    let attributes = attributes.ok_or_else(windows::core::Error::empty)?;
    // SAFETY: plain attribute writes on an object we own.
    unsafe {
        attributes.SetGUID(
            &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE,
            &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_GUID,
        )?;
        attributes.SetString(
            &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_SYMBOLIC_LINK,
            &HSTRING::from(id),
        )?;
    }
    // SAFETY: the attributes name a video capture device.
    unsafe { MFCreateDeviceSource(&attributes) }
}

/// A reader for `source`. With `callback` it reads asynchronously and reports there.
fn reader_for(
    source: &IMFMediaSource,
    callback: Option<&IMFSourceReaderCallback>,
) -> windows::core::Result<IMFSourceReader> {
    let mut attributes: Option<IMFAttributes> = None;
    // SAFETY: `attributes` is valid for writes.
    unsafe { MFCreateAttributes(&raw mut attributes, 2) }?;
    let attributes = attributes.ok_or_else(windows::core::Error::empty)?;
    // Lets the reader decode MJPEG and convert colors when the type asked for differs.
    // SAFETY: plain attribute write on an object we own.
    unsafe { attributes.SetUINT32(&MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING, 1) }?;
    if let Some(callback) = callback {
        // SAFETY: as above; the reader keeps its own reference to the callback.
        unsafe { attributes.SetUnknown(&MF_SOURCE_READER_ASYNC_CALLBACK, callback) }?;
    }
    // SAFETY: `source` is a live media source.
    unsafe { MFCreateSourceReaderFromMediaSource(source, &attributes) }
}

/// `(high, low)` of a packed `UINT64` attribute such as a frame size or rate.
#[allow(clippy::cast_possible_truncation, reason = "the low half is what is wanted")]
const fn unpack(value: u64) -> (u32, u32) {
    ((value >> 32) as u32, value as u32)
}

const fn pack(high: u32, low: u32) -> u64 {
    ((high as u64) << 32) | low as u64
}

fn format_of(subtype: &GUID) -> Option<CameraFormat> {
    if *subtype == MFVideoFormat_NV12 {
        Some(CameraFormat::Nv12)
    } else if *subtype == MFVideoFormat_YUY2 {
        Some(CameraFormat::Yuy2)
    } else if *subtype == MFVideoFormat_MJPG {
        Some(CameraFormat::Mjpeg)
    } else {
        None
    }
}

/// What a media type says about its size, rate, and colors.
struct Described {
    width: u32,
    height: u32,
    frame_rate: f64,
    format: Option<CameraFormat>,
    color: ColorInfo,
}

fn describe(media_type: &IMFMediaType) -> Option<Described> {
    // SAFETY: plain attribute reads.
    let (subtype, size) = unsafe {
        (
            media_type.GetGUID(&MF_MT_SUBTYPE).ok()?,
            media_type.GetUINT64(&MF_MT_FRAME_SIZE).ok()?,
        )
    };
    let (width, height) = unpack(size);
    // SAFETY: plain attribute reads; a missing rate is not an error.
    let rate = unsafe { media_type.GetUINT64(&MF_MT_FRAME_RATE) }.ok().map(unpack);
    let frame_rate = match rate {
        Some((numerator, denominator)) if denominator > 0 => f64::from(numerator) / f64::from(denominator),
        _ => 0.0,
    };
    // SAFETY: plain attribute reads; both attributes are optional.
    let (matrix, range) = unsafe {
        (
            media_type.GetUINT32(&MF_MT_YUV_MATRIX).ok(),
            media_type.GetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE).ok(),
        )
    };
    Some(Described {
        width,
        height,
        frame_rate,
        format: format_of(&subtype),
        color: ColorInfo::from_media_foundation(matrix, range, height),
    })
}

/// A mode the camera offers, with the type that selects it.
struct Native {
    mode: CameraMode,
    media_type: IMFMediaType,
}

fn native_modes(reader: &IMFSourceReader) -> Vec<Native> {
    let mut modes = Vec::new();
    for index in 0..512 {
        // SAFETY: plain query of a type by index.
        let media_type = match unsafe { reader.GetNativeMediaType(FIRST_VIDEO, index) } {
            Ok(media_type) => media_type,
            Err(error) if error.code() == MF_E_NO_MORE_TYPES => break,
            Err(error) => {
                tracing::debug!(%error, index, "a camera type could not be read");
                break;
            }
        };
        let Some(described) = describe(&media_type) else {
            continue;
        };
        let Some(format) = described.format else {
            continue;
        };
        if described.width == 0 || described.height == 0 {
            continue;
        }
        modes.push(Native {
            mode: CameraMode {
                width: described.width,
                height: described.height,
                frame_rate: described.frame_rate,
                format,
            },
            media_type,
        });
    }
    modes
}

/// The formats of the camera `id`, largest first, without starting it. `None` when it cannot be
/// opened (another program holds it, or Windows blocks it).
pub(super) fn formats_of(id: &str) -> Option<Vec<VideoMode>> {
    let _com = super::Com::init();
    let _platform = Platform::start().ok()?;
    let source = open_source(id)
        .inspect_err(|error| tracing::debug!(%error, id, "camera formats: the camera could not be opened"))
        .ok()?;
    let reader = reader_for(&source, None)
        .inspect_err(|error| tracing::debug!(%error, id, "camera formats: the camera could not be read"))
        .ok()?;
    let modes: Vec<CameraMode> = native_modes(&reader).into_iter().map(|native| native.mode).collect();
    // SAFETY: the source is ours and not used again.
    let _ = unsafe { source.Shutdown() };
    Some(video_modes(&modes))
}

/// The modes the contract lists: one per size and rate whatever the format, largest first.
fn video_modes(modes: &[CameraMode]) -> Vec<VideoMode> {
    let mut list: Vec<VideoMode> = Vec::new();
    for mode in modes {
        let rate = (mode.frame_rate > 0.0).then(|| (mode.frame_rate * 100.0).round() / 100.0);
        if !list
            .iter()
            .any(|known| known.width == mode.width && known.height == mode.height && known.frame_rate == rate)
        {
            list.push(VideoMode {
                width: mode.width,
                height: mode.height,
                frame_rate: rate,
            });
        }
    }
    list.sort_by(|a, b| {
        (u64::from(b.width) * u64::from(b.height))
            .cmp(&(u64::from(a.width) * u64::from(a.height)))
            .then(
                b.frame_rate
                    .partial_cmp(&a.frame_rate)
                    .unwrap_or(std::cmp::Ordering::Equal),
            )
    });
    list
}

/// What the last read of a camera's formats found, and when.
type Tried = (Option<Vec<VideoMode>>, Instant);

/// Formats are read once per camera: opening a device lights its LED on some models. A camera
/// that could not be read is tried again after [`FORMATS_RETRY`].
#[derive(Debug, Default)]
pub(super) struct FormatCache {
    known: Mutex<HashMap<String, Tried>>,
}

impl FormatCache {
    pub(super) fn formats(&self, id: &str) -> Option<Vec<VideoMode>> {
        {
            let known = self.known.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some((formats, tried)) = known.get(id)
                && (formats.is_some() || tried.elapsed() < FORMATS_RETRY)
            {
                return formats.clone();
            }
        }
        let formats = formats_of(id);
        self.known
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(id.to_owned(), (formats.clone(), Instant::now()));
        formats
    }

    /// Forgets the cameras that are not plugged in any more.
    pub(super) fn keep_only(&self, ids: &[&str]) {
        self.known
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .retain(|id, _| ids.contains(&id.as_str()));
    }
}

/// An open camera. Dropping it stops the thread and releases the device.
pub(crate) struct CameraCapture {
    events: mpsc::Sender<Event>,
    thread: Option<JoinHandle<()>>,
}

impl std::fmt::Debug for CameraCapture {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("CameraCapture").finish_non_exhaustive()
    }
}

impl Session for CameraCapture {}

impl CameraCapture {
    /// Opens the camera and starts delivering frames into `sink`. Returns once the device is open
    /// or has failed, so the manager can report the reason.
    pub(crate) fn open(id: &str, request: CameraRequest, sink: &LiveSink) -> Result<Self, LiveError> {
        sink.set_path(CapturePath::Cpu(CpuReason::DeviceMemory));
        let (events, received) = mpsc::channel::<Event>();
        let (ready_tx, ready_rx) = mpsc::channel::<Result<(), LiveError>>();
        let thread = std::thread::Builder::new()
            .name("camera".to_owned())
            .spawn({
                let (id, sink, events) = (id.to_owned(), sink.clone(), events.clone());
                move || run(&id, request, &sink, events, &received, &ready_tx)
            })
            .map_err(|error| failure(source_error_code::DEVICE_LOST, format!("camera thread: {error}")))?;
        match ready_rx.recv() {
            Ok(Ok(())) => Ok(Self {
                events,
                thread: Some(thread),
            }),
            Ok(Err(error)) => {
                let _ = thread.join();
                Err(error)
            }
            Err(_) => {
                let _ = thread.join();
                Err(failure(
                    source_error_code::DEVICE_LOST,
                    "the camera thread ended before it opened the device",
                ))
            }
        }
    }
}

impl Drop for CameraCapture {
    fn drop(&mut self) {
        let _ = self.events.send(Event::Stop);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// The mode the session reads and how its frames are laid out now.
struct Stream {
    width: u32,
    height: u32,
    format: PixelFormat,
    color: ColorInfo,
}

struct Running {
    reader: IMFSourceReader,
    stream: Stream,
}

fn current_stream(reader: &IMFSourceReader, fallback: &Stream) -> Stream {
    // SAFETY: plain query of the current output type.
    let Ok(media_type) = (unsafe { reader.GetCurrentMediaType(FIRST_VIDEO) }) else {
        return Stream {
            width: fallback.width,
            height: fallback.height,
            format: fallback.format,
            color: fallback.color,
        };
    };
    let Some(described) = describe(&media_type) else {
        return Stream {
            width: fallback.width,
            height: fallback.height,
            format: fallback.format,
            color: fallback.color,
        };
    };
    Stream {
        width: described.width,
        height: described.height,
        format: match described.format {
            Some(CameraFormat::Yuy2) => PixelFormat::Yuy2,
            _ => PixelFormat::Nv12,
        },
        color: described.color,
    }
}

fn set_output(reader: &IMFSourceReader, native: &Native) -> windows::core::Result<()> {
    // Selects the camera's own mode.
    // SAFETY: the type came from this reader's `GetNativeMediaType`.
    unsafe { reader.SetCurrentMediaType(FIRST_VIDEO, None, &native.media_type) }?;
    if native.mode.format != CameraFormat::Mjpeg {
        // NV12 goes to the GPU as it is. YUY2 is converted on the CPU: plain video processing has
        // no YUY2 to NV12 transform (MF_E_TRANSFORM_NOT_FOUND on Windows 11).
        return Ok(());
    }
    // A camera that sends JPEG is asked for NV12: the system decoder runs between the two.
    // SAFETY: plain construction and attribute writes on a type we own.
    let wanted = unsafe { MFCreateMediaType() }?;
    // SAFETY: as above.
    unsafe {
        wanted.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        wanted.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12)?;
        wanted.SetUINT64(&MF_MT_FRAME_SIZE, pack(native.mode.width, native.mode.height))?;
    }
    // SAFETY: the reader decodes MJPEG to NV12 with video processing enabled.
    unsafe { reader.SetCurrentMediaType(FIRST_VIDEO, None, &wanted) }
}

fn setup(
    id: &str,
    request: CameraRequest,
    callback: &IMFSourceReaderCallback,
) -> Result<(IMFMediaSource, Running), LiveError> {
    let source = open_source(id).map_err(|error| classify("the camera could not be opened", &error))?;
    let reader =
        reader_for(&source, Some(callback)).map_err(|error| classify("the camera could not be read", &error))?;
    let natives = native_modes(&reader);
    let modes: Vec<CameraMode> = natives.iter().map(|native| native.mode).collect();
    let chosen = pick_mode(&modes, request)
        .and_then(|mode| natives.iter().find(|native| native.mode == mode))
        .ok_or_else(|| {
            failure(
                source_error_code::UNSUPPORTED,
                "the camera offers no NV12, YUY2 or MJPEG mode",
            )
        })?;
    tracing::info!(
        id,
        width = chosen.mode.width,
        height = chosen.mode.height,
        fps = chosen.mode.frame_rate,
        format = ?chosen.mode.format,
        "camera mode"
    );
    set_output(&reader, chosen).map_err(|error| classify("the camera mode could not be set", &error))?;
    let guess = Stream {
        width: chosen.mode.width,
        height: chosen.mode.height,
        format: PixelFormat::Nv12,
        color: ColorInfo::camera_default(chosen.mode.height),
    };
    let stream = current_stream(&reader, &guess);
    Ok((source, Running { reader, stream }))
}

fn run(
    id: &str,
    request: CameraRequest,
    sink: &LiveSink,
    events: mpsc::Sender<Event>,
    received: &mpsc::Receiver<Event>,
    ready: &mpsc::Sender<Result<(), LiveError>>,
) {
    let _com = super::Com::init();
    let platform = match Platform::start() {
        Ok(platform) => platform,
        Err(error) => {
            let _ = ready.send(Err(classify("Media Foundation did not start", &error)));
            return;
        }
    };
    let callback: IMFSourceReaderCallback = ReadCallback(events).into();
    let (source, running) = match setup(id, request, &callback) {
        Ok(opened) => opened,
        Err(error) => {
            let _ = ready.send(Err(error));
            return;
        }
    };
    if ready.send(Ok(())).is_ok()
        && let Err(error) = read_frames(&running, sink, received)
    {
        tracing::warn!(code = error.code, "{}", error.message);
        sink.clear_frame();
        sink.set_status(LiveStatus::Failed(error));
    }
    // A read may still be pending; shutting the source down ends it, and its result goes nowhere.
    // SAFETY: the source is ours and is not used after this.
    let _ = unsafe { source.Shutdown() };
    drop(running);
    drop(source);
    drop(platform);
}

fn read_frames(running: &Running, sink: &LiveSink, received: &mpsc::Receiver<Event>) -> Result<(), LiveError> {
    let request_next = || {
        // SAFETY: in asynchronous mode every out parameter is `None`; the result arrives in
        // `ReadCallback`.
        unsafe { running.reader.ReadSample(FIRST_VIDEO, 0, None, None, None, None) }
            .map_err(|error| classify("the camera stopped delivering", &error))
    };
    let mut stream = Stream { ..running.stream };
    let mut seq = 0_u64;
    let mut pace = PreviewPace::new();
    let mut bad_logged = false;
    request_next()?;
    loop {
        let (status, flags, sample) = match received.recv() {
            Ok(Event::Read { status, flags, sample }) => (status, flags, sample),
            Ok(Event::Stop) | Err(_) => return Ok(()),
        };
        if let Err(error) = status.ok() {
            return Err(classify("the camera stopped delivering", &error));
        }
        #[allow(clippy::cast_sign_loss)]
        let flag = |wanted: i32| flags & (wanted as u32) != 0;
        if flag(MF_SOURCE_READERF_ERROR.0) || flag(MF_SOURCE_READERF_ENDOFSTREAM.0) {
            return Err(failure(
                source_error_code::DEVICE_LOST,
                "the camera stopped delivering frames",
            ));
        }
        if flag(MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED.0) {
            stream = current_stream(&running.reader, &stream);
        }
        // The next frame is asked for before this one is converted, so the camera is not kept
        // waiting.
        request_next()?;
        let Some(SendSample(sample)) = sample else {
            continue;
        };
        let captured_ns = MediaClock::now_ns();
        seq += 1;
        let Some(frame) = frame_of(&sample, &stream, seq, captured_ns) else {
            if !bad_logged {
                tracing::warn!("a camera delivered a frame that could not be read");
                bad_logged = true;
            }
            continue;
        };
        if let Some(demand) = sink.preview_demand()
            && pace.take(Instant::now(), demand.fps)
            && let Some((width, height, rgba)) = frame.downscaled_rgba(demand.width)
        {
            sink.publish_preview(PreviewPicture {
                seq: frame.seq,
                captured_ns,
                ready_ns: MediaClock::now_ns(),
                width,
                height,
                rgba,
                gpu_resize_ns: 0,
                readback_ns: 0,
                path: PreviewPath::Cpu,
            });
        }
        sink.publish(frame);
    }
}

/// The bytes of a sample as a frame. NV12 stays as it is for the GPU; YUY2 becomes BGRA here.
fn frame_of(sample: &IMFSample, stream: &Stream, seq: u64, captured_ns: u64) -> Option<VideoFrame> {
    // SAFETY: plain conversion of the sample's buffers into one.
    let buffer = unsafe { sample.ConvertToContiguousBuffer() }.ok()?;
    // SAFETY: plain query.
    let length = unsafe { buffer.GetCurrentLength() }.ok()? as usize;
    let mut start: *mut u8 = std::ptr::null_mut();
    let mut pitch = 0_i32;
    let two_d = buffer.cast::<IMF2DBuffer>().ok();
    let locked_2d = two_d
        .as_ref()
        // SAFETY: both out parameters are valid for writes.
        .is_some_and(|buffer| unsafe { buffer.Lock2D(&raw mut start, &raw mut pitch) }.is_ok());
    if !locked_2d {
        // SAFETY: the out parameter is valid for writes.
        unsafe { buffer.Lock(&raw mut start, None, None) }.ok()?;
        pitch = i32::try_from(match stream.format {
            PixelFormat::Yuy2 => stream.width as usize * 2,
            _ => stream.width as usize,
        })
        .ok()?;
    }
    let result = (|| {
        let pitch = usize::try_from(pitch).ok().filter(|pitch| *pitch > 0)?;
        if start.is_null() || length == 0 {
            return None;
        }
        // SAFETY: a locked buffer has `GetCurrentLength` readable bytes at `start`.
        let data = unsafe { std::slice::from_raw_parts(start, length) }.to_vec();
        let height = stream.height as usize;
        match stream.format {
            PixelFormat::Nv12 => {
                // Some drivers pad the luma plane to a multiple of 16 rows before the chroma.
                let padded = height.next_multiple_of(16);
                let chroma_offset = if padded != height && length >= pitch * padded * 3 / 2 {
                    pitch * padded
                } else {
                    pitch * height
                };
                Some(VideoFrame::nv12(
                    seq,
                    captured_ns,
                    (stream.width, stream.height),
                    stream.color,
                    pitch,
                    chroma_offset,
                    data,
                ))
            }
            PixelFormat::Yuy2 => {
                let bgra = yuy2_to_bgra(stream.width, stream.height, pitch, stream.color, &data)?;
                Some(VideoFrame::bgra(
                    seq,
                    captured_ns,
                    stream.width,
                    stream.height,
                    stream.width as usize * 4,
                    bgra,
                ))
            }
            PixelFormat::Bgra8 => None,
        }
    })();
    // SAFETY: pairs the lock above.
    unsafe {
        if locked_2d {
            if let Some(buffer) = &two_d {
                let _ = buffer.Unlock2D();
            }
        } else {
            let _ = buffer.Unlock();
        }
    }
    result.filter(VideoFrame::is_consistent)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packed_attributes_round_trip() {
        assert_eq!(unpack(pack(1920, 1080)), (1920, 1080));
        assert_eq!(unpack(pack(30_000, 1001)), (30_000, 1001));
    }

    #[test]
    fn the_contract_lists_each_size_and_rate_once_largest_first() {
        let mode = |width, height, frame_rate, format| CameraMode {
            width,
            height,
            frame_rate,
            format,
        };
        let list = video_modes(&[
            mode(640, 480, 30.0, CameraFormat::Yuy2),
            mode(1920, 1080, 30.0, CameraFormat::Mjpeg),
            mode(1920, 1080, 30.0, CameraFormat::Nv12),
            mode(1920, 1080, 60.0, CameraFormat::Mjpeg),
            mode(1280, 720, 29.97003, CameraFormat::Nv12),
        ]);
        let sizes: Vec<_> = list
            .iter()
            .map(|mode| (mode.width, mode.height, mode.frame_rate))
            .collect();
        assert_eq!(
            sizes,
            vec![
                (1920, 1080, Some(60.0)),
                (1920, 1080, Some(30.0)),
                (1280, 720, Some(29.97)),
                (640, 480, Some(30.0)),
            ]
        );
    }
}
