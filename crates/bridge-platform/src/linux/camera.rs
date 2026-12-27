//! A camera session: V4L2 streaming into memory-mapped buffers.
//!
//! One thread per session opens the device, picks a mode (`camera::pick_mode`), and reads frames
//! until it is told to stop. It waits for a buffer in short steps, so dropping the session does
//! not wait for a camera that says nothing. NV12 goes to the renderer as it is; YUYV and MJPEG
//! become BGRA here. A device that is busy, closed to this user, or gone becomes a [`LiveError`]
//! with the matching `source.error` code.

use std::borrow::Cow;
use std::io;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use bridge_contract::source_error_code;
use rustix::io::Errno;
use v4l::buffer::Type;
use v4l::io::mmap::Stream as MmapStream;
use v4l::io::traits::{CaptureStream, Stream as _};
use v4l::video::Capture;
use v4l::video::capture::Parameters;
use v4l::{Device, Fraction};
use zune_jpeg::JpegDecoder;
use zune_jpeg::zune_core::bytestream::ZCursor;
use zune_jpeg::zune_core::colorspace::ColorSpace;
use zune_jpeg::zune_core::options::DecoderOptions;

use super::cameras::{self, STREAMING, VIDEO_CAPTURE};
use crate::camera::{CameraFormat, CameraMode, CameraRequest, pick_mode, yuy2_to_bgra};
use crate::clock::{MediaClock, stamp_age_ns};
use crate::frame::{ColorInfo, VideoFrame};
use crate::preview::{PreviewPace, PreviewPath, PreviewPicture};
use crate::{CapturePath, CpuReason, LiveError, LiveSink, LiveStatus, Session};

/// Buffers asked of the driver.
const BUFFERS: u32 = 4;

/// The limit the stream waits for a buffer. A buffer is waited for in [`STEP`]s first, so this
/// is reached only when the driver signals one and then does not hand it over.
const STREAM_TIMEOUT: Duration = Duration::from_millis(500);

/// How long one wait lasts before the order to stop is looked at again.
const STEP: Duration = Duration::from_millis(100);

/// When a camera counts as silent: cameras can take seconds to start, and a slow mode delivers
/// a few frames a second.
const PATIENCE: Patience = Patience {
    first: Duration::from_secs(10),
    next: Duration::from_secs(5),
};

/// `V4L2_BUF_FLAG_ERROR`: the driver says the data of the buffer is damaged.
const BUFFER_ERROR: u32 = 0x0040;
/// `V4L2_BUF_FLAG_TIMESTAMP_MASK` and `_MONOTONIC`.
const TIMESTAMP_MASK: u32 = 0xe000;
const TIMESTAMP_MONOTONIC: u32 = 0x2000;

/// A buffer older than this has a timestamp that cannot be right.
const OLDEST_NS: u64 = 2_000_000_000;

/// Whether cameras are captured. It turns on `camera_capture`, the source previews and the
/// `v4l2` device platform.
pub(super) const fn supported() -> bool {
    true
}

fn failure(code: &'static str, message: impl Into<String>) -> LiveError {
    LiveError {
        code,
        message: message.into(),
    }
}

/// The `source.error` code of a V4L2 call that failed. `None` is a failure without an errno,
/// such as a timeout.
fn v4l_error_code(errno: Option<i32>) -> &'static str {
    let Some(errno) = errno else {
        return source_error_code::DEVICE_LOST;
    };
    match Errno::from_raw_os_error(errno) {
        // ENOSPC: the USB bus has no bandwidth left, which other cameras on it use up.
        Errno::BUSY | Errno::NOSPC => source_error_code::DEVICE_BUSY,
        Errno::ACCESS | Errno::PERM => source_error_code::PERMISSION_DENIED,
        // The node does not take the call: not a camera, or not in this format.
        Errno::INVAL | Errno::NOTTY => source_error_code::UNSUPPORTED,
        // ENOENT, ENODEV, ENXIO, EIO and everything else: the manager tries again.
        _ => source_error_code::DEVICE_LOST,
    }
}

fn classify(what: &str, error: &io::Error) -> LiveError {
    let code = v4l_error_code(error.raw_os_error());
    let message = match code {
        source_error_code::PERMISSION_DENIED => {
            format!("{what}: this user may not open the camera (the video group): {error}")
        }
        source_error_code::DEVICE_BUSY if error.raw_os_error() == Some(Errno::NOSPC.raw_os_error()) => {
            format!("{what}: the USB bus has no bandwidth left for the camera: {error}")
        }
        source_error_code::DEVICE_BUSY => format!("{what}: another program is using the camera: {error}"),
        _ => format!("{what}: {error}"),
    };
    failure(code, message)
}

/// Whether `id` names a node the camera list can give. The id comes from the project document,
/// and opening another device node can have effects of its own.
fn is_camera_path(id: &str) -> bool {
    if let Some(name) = id.strip_prefix("/dev/v4l/by-id/") {
        !matches!(name, "" | "." | "..") && !name.contains('/')
    } else {
        id.strip_prefix("/dev/video")
            .is_some_and(|number| !number.is_empty() && number.bytes().all(|byte| byte.is_ascii_digit()))
    }
}

/// An open camera. Dropping it stops the thread and releases the device.
#[derive(Debug)]
struct CameraCapture {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Session for CameraCapture {}

impl Drop for CameraCapture {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Opens the camera `id` and publishes into `sink`. Returns once the camera streams or has
/// failed, so the manager can report the reason.
pub(super) fn open(id: &str, request: CameraRequest, sink: &LiveSink) -> Result<Box<dyn Session>, LiveError> {
    if !is_camera_path(id) {
        return Err(failure(
            source_error_code::DEVICE_LOST,
            "this camera is not on this computer: pick it again",
        ));
    }
    sink.set_path(CapturePath::Cpu(CpuReason::DeviceMemory));
    let stop = Arc::new(AtomicBool::new(false));
    let (ready_tx, ready_rx) = mpsc::channel::<Result<(), LiveError>>();
    let thread = std::thread::Builder::new()
        .name("camera".to_owned())
        .spawn({
            let (id, sink, stop) = (id.to_owned(), sink.clone(), Arc::clone(&stop));
            move || run(&id, request, &sink, &stop, &ready_tx)
        })
        .map_err(|error| failure(source_error_code::DEVICE_LOST, format!("camera thread: {error}")))?;
    let opened = ready_rx.recv().unwrap_or_else(|_| {
        Err(failure(
            source_error_code::DEVICE_LOST,
            "the camera thread ended before it opened the device",
        ))
    });
    match opened {
        Ok(()) => Ok(Box::new(CameraCapture {
            stop,
            thread: Some(thread),
        })),
        Err(error) => {
            let _ = thread.join();
            Err(error)
        }
    }
}

/// What the driver set for the asked format.
#[derive(Debug, Clone, Copy)]
struct Negotiated {
    width: u32,
    height: u32,
    fourcc: [u8; 4],
    bytes_per_line: u32,
    colorspace: u32,
    ycbcr_enc: u32,
    quantization: u32,
}

/// How the bytes of a buffer are read.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Layout {
    width: u32,
    height: u32,
    /// Bytes from one row to the next. Not used for MJPEG.
    stride: usize,
    format: CameraFormat,
    color: ColorInfo,
}

fn layout_of(set: &Negotiated) -> Result<Layout, LiveError> {
    let format = match &set.fourcc {
        b"NV12" => CameraFormat::Nv12,
        b"YUYV" => CameraFormat::Yuy2,
        b"MJPG" => CameraFormat::Mjpeg,
        _ => {
            return Err(failure(
                source_error_code::UNSUPPORTED,
                "the camera offers no NV12, YUY2 or MJPEG mode",
            ));
        }
    };
    if set.width == 0 || set.height == 0 {
        return Err(failure(
            source_error_code::UNSUPPORTED,
            "the camera set an empty picture",
        ));
    }
    let tight = match format {
        CameraFormat::Yuy2 => set.width as usize * 2,
        _ => set.width as usize,
    };
    Ok(Layout {
        width: set.width,
        height: set.height,
        stride: match set.bytes_per_line {
            0 => tight,
            bytes => bytes as usize,
        },
        format,
        color: ColorInfo::from_v4l2(set.colorspace, set.ycbcr_enc, set.quantization, set.height),
    })
}

/// `VIDIOC_S_FMT`. Not `Capture::set_format`, which drops `ycbcr_enc` and panics on a field
/// value it does not know.
#[allow(unsafe_code)]
fn set_format(device: &Device, mode: &CameraMode) -> io::Result<Negotiated> {
    let handle = device.handle();
    // SAFETY: a zeroed `v4l2_format` is valid: it holds only integers and byte arrays.
    let mut format: v4l::v4l_sys::v4l2_format = unsafe { std::mem::zeroed() };
    format.type_ = Type::VideoCapture as u32;
    format.fmt.pix.width = mode.width;
    format.fmt.pix.height = mode.height;
    format.fmt.pix.pixelformat = u32::from_le_bytes(*match mode.format {
        CameraFormat::Nv12 => b"NV12",
        CameraFormat::Yuy2 => b"YUYV",
        CameraFormat::Mjpeg => b"MJPG",
    });
    // SAFETY: `VIDIOC_S_FMT` reads and writes one `v4l2_format`, which the pointer is valid for,
    // and `handle` keeps the descriptor open.
    unsafe { v4l::v4l2::ioctl(handle.fd(), v4l::v4l2::vidioc::VIDIOC_S_FMT, (&raw mut format).cast()) }?;
    // SAFETY: the type is video capture, so the driver filled `pix`; every union member here is
    // made of integers.
    let (pix, ycbcr_enc) = unsafe {
        let pix = format.fmt.pix;
        (pix, pix.__bindgen_anon_1.ycbcr_enc)
    };
    Ok(Negotiated {
        width: pix.width,
        height: pix.height,
        fourcc: pix.pixelformat.to_le_bytes(),
        bytes_per_line: pix.bytesperline,
        colorspace: pix.colorspace,
        ycbcr_enc,
        quantization: pix.quantization,
    })
}

/// The frame interval of `rate` frames a second, `None` when the rate is unknown.
fn interval_of(rate: f64) -> Option<(u32, u32)> {
    // A frame rate is a small positive number, so the cast is exact enough.
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let thousandths = (rate * 1000.0).round().max(0.0) as u32;
    (thousandths > 0).then_some((1000, thousandths))
}

/// Opens the node and sets the mode closest to `request`.
fn configure(id: &str, request: CameraRequest) -> Result<(Device, Layout), LiveError> {
    let device = Device::with_path(id).map_err(|error| classify("the camera could not be opened", &error))?;
    let info = cameras::query_info(&device).map_err(|error| classify("the camera could not be read", &error))?;
    if info.capabilities & VIDEO_CAPTURE == 0 || info.capabilities & STREAMING == 0 {
        return Err(failure(
            source_error_code::UNSUPPORTED,
            "this device does not stream pictures",
        ));
    }
    let modes = cameras::read_modes(&device).map_err(|error| classify("the camera could not be read", &error))?;
    let mode = pick_mode(&modes, request).ok_or_else(|| {
        failure(
            source_error_code::UNSUPPORTED,
            "the camera offers no NV12, YUY2 or MJPEG mode",
        )
    })?;
    tracing::info!(
        id,
        width = mode.width,
        height = mode.height,
        fps = mode.frame_rate,
        format = ?mode.format,
        "camera mode"
    );
    let set = set_format(&device, &mode).map_err(|error| classify("the camera mode could not be set", &error))?;
    let layout = layout_of(&set)?;
    if let Some((numerator, denominator)) = interval_of(mode.frame_rate) {
        // The camera keeps its own rate when it refuses.
        if let Err(error) = device.set_params(&Parameters::new(Fraction::new(numerator, denominator))) {
            tracing::debug!(%error, "the camera did not take the frame rate");
        }
    }
    Ok((device, layout))
}

/// One filled buffer.
struct Buffer<'a> {
    data: &'a [u8],
    flags: u32,
    /// Seconds and microseconds of the capture.
    stamp: (i64, i64),
}

/// The calls the reading loop makes on a stream, so tests can answer them.
trait Buffers {
    /// Waits at most `step` for a filled buffer.
    fn wait(&mut self, step: Duration) -> io::Result<bool>;
    /// Hands the previous buffer back to the driver and takes the filled one.
    fn take(&mut self) -> io::Result<Buffer<'_>>;
}

struct Mapped<'a>(MmapStream<'a>);

impl Buffers for Mapped<'_> {
    fn wait(&mut self, step: Duration) -> io::Result<bool> {
        let millis = i32::try_from(step.as_millis()).unwrap_or(i32::MAX);
        // `POLLIN`. A camera that was unplugged answers too, and `take` then says why.
        match self.0.handle().poll(0x001, millis) {
            Ok(ready) => Ok(ready > 0),
            Err(error) if error.kind() == io::ErrorKind::Interrupted => Ok(false),
            Err(error) => Err(error),
        }
    }

    fn take(&mut self) -> io::Result<Buffer<'_>> {
        let (data, meta) = CaptureStream::next(&mut self.0)?;
        let used = data.len().min(meta.bytesused as usize);
        Ok(Buffer {
            data: &data[..used],
            flags: meta.flags.bits(),
            stamp: (meta.timestamp.sec, meta.timestamp.usec),
        })
    }
}

/// Maps the buffers and starts the stream.
///
/// `v4l` hands a buffer back at the start of the next `next`, beginning with buffer 0, and its
/// own first call queues every buffer before it waits. A wait that ends there leaves it queuing
/// a queued buffer. So all buffers but the first are queued here: the first `next` queues that
/// one, and it is only called when a buffer is ready.
fn start_stream(device: &Device) -> io::Result<Mapped<'static>> {
    let mut stream = MmapStream::with_buffers(device, Type::VideoCapture, BUFFERS)?;
    stream.set_timeout(STREAM_TIMEOUT);
    // The driver may give more or fewer than asked; it refuses the first index past the last.
    for index in 1..32 {
        if CaptureStream::queue(&mut stream, index).is_err() {
            break;
        }
    }
    stream.start()?;
    Ok(Mapped(stream))
}

fn run(
    id: &str,
    request: CameraRequest,
    sink: &LiveSink,
    stop: &AtomicBool,
    ready: &mpsc::Sender<Result<(), LiveError>>,
) {
    let opened = configure(id, request).and_then(|(device, layout)| {
        let stream = start_stream(&device).map_err(|error| classify("the camera did not start", &error))?;
        Ok((device, stream, layout))
    });
    let (device, mut stream, layout) = match opened {
        Ok(opened) => opened,
        Err(error) => {
            let _ = ready.send(Err(error));
            return;
        }
    };
    if ready.send(Ok(())).is_ok()
        && let Err(error) = read_frames(&mut stream, &layout, sink, stop, PATIENCE)
    {
        tracing::warn!(code = error.code, "{}", error.message);
        sink.clear_frame();
        sink.set_status(LiveStatus::Failed(error));
    }
    drop(stream);
    drop(device);
}

#[derive(Debug, Clone, Copy)]
struct Patience {
    first: Duration,
    next: Duration,
}

/// The age of a buffer on the monotonic clock now, `0` when its timestamp cannot be used.
fn buffer_age_ns(flags: u32, (seconds, micros): (i64, i64), now_ns: i128) -> u64 {
    if flags & TIMESTAMP_MASK != TIMESTAMP_MONOTONIC {
        return 0;
    }
    let stamp_ns = i128::from(seconds) * 1_000_000_000 + i128::from(micros) * 1_000;
    let age = stamp_age_ns(now_ns, stamp_ns);
    if age > OLDEST_NS { 0 } else { age }
}

fn monotonic_ns() -> i128 {
    let now = rustix::time::clock_gettime(rustix::time::ClockId::Monotonic);
    i128::from(now.tv_sec) * 1_000_000_000 + i128::from(now.tv_nsec)
}

fn read_frames(
    buffers: &mut impl Buffers,
    layout: &Layout,
    sink: &LiveSink,
    stop: &AtomicBool,
    patience: Patience,
) -> Result<(), LiveError> {
    let stopped = |error: io::Error| {
        let mut failed = classify("the camera stopped delivering", &error);
        // Whatever a running stream answers, the camera is to be opened again.
        if failed.code == source_error_code::UNSUPPORTED {
            failed.code = source_error_code::DEVICE_LOST;
        }
        failed
    };
    let mut seq = 0_u64;
    let mut pace = PreviewPace::new();
    let mut bad_logged = false;
    let mut last = Instant::now();
    while !stop.load(Ordering::Relaxed) {
        let limit = if seq == 0 { patience.first } else { patience.next };
        if last.elapsed() >= limit {
            return Err(failure(
                source_error_code::DEVICE_LOST,
                "the camera stopped delivering frames",
            ));
        }
        if !buffers.wait(STEP).map_err(stopped)? {
            continue;
        }
        let buffer = buffers.take().map_err(stopped)?;
        let age = buffer_age_ns(buffer.flags, buffer.stamp, monotonic_ns());
        let captured_ns = MediaClock::before_now(age);
        let frame = if buffer.flags & BUFFER_ERROR == 0 {
            frame_of(layout, buffer.data, seq + 1, captured_ns)
        } else {
            None
        };
        let Some(frame) = frame else {
            if !bad_logged {
                tracing::warn!("a camera delivered a frame that could not be read");
                bad_logged = true;
            }
            continue;
        };
        seq += 1;
        last = Instant::now();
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
    Ok(())
}

/// The bytes of a buffer as a frame. NV12 stays as it is for the GPU; YUYV and MJPEG become
/// BGRA. `None` when the data is short or is not a picture of the set size.
fn frame_of(layout: &Layout, data: &[u8], seq: u64, captured_ns: u64) -> Option<VideoFrame> {
    let Layout {
        width,
        height,
        stride,
        format,
        color,
    } = *layout;
    let bgra = |data| VideoFrame::bgra(seq, captured_ns, width, height, width as usize * 4, data);
    let frame = match format {
        CameraFormat::Nv12 => VideoFrame::nv12(
            seq,
            captured_ns,
            (width, height),
            color,
            stride,
            stride.checked_mul(height as usize)?,
            data.to_vec(),
        ),
        CameraFormat::Yuy2 => bgra(yuy2_to_bgra(width, height, stride, color, data)?),
        CameraFormat::Mjpeg => bgra(jpeg_to_bgra(width, height, data)?),
    };
    Some(frame).filter(VideoFrame::is_consistent)
}

/// An `APP0` segment that says `AVI1`: motion JPEG, which may leave its Huffman tables out.
const AVI1_SEGMENT: [u8; 9] = [0xff, 0xe0, 0x00, 0x07, b'A', b'V', b'I', b'1', 0x00];

/// Many UVC cameras send JPEG without Huffman tables and mean the standard ones. `zune-jpeg`
/// fills those in only for a picture marked `AVI1`, so such a picture is copied with the mark
/// after its start. Everything else, a damaged picture too, is returned as it is.
fn with_default_tables(data: &[u8]) -> Cow<'_, [u8]> {
    if !lacks_tables(data) {
        return Cow::Borrowed(data);
    }
    let (start, rest) = data.split_at(2);
    Cow::Owned([start, &AVI1_SEGMENT, rest].concat())
}

/// Whether the segments up to the start of the scan hold neither Huffman tables nor the `AVI1`
/// mark. `false` when they cannot be walked to the scan.
fn lacks_tables(data: &[u8]) -> bool {
    if !data.starts_with(&[0xff, 0xd8]) {
        return false;
    }
    // Every turn moves forward, so damaged data ends the walk.
    let mut at = 2;
    loop {
        let Some(&[0xff, marker]) = data.get(at..at + 2) else {
            return false;
        };
        match marker {
            // A fill byte before a marker.
            0xff => at += 1,
            // Start of the scan.
            0xda => return true,
            // Huffman tables, and the end of a picture that never had a scan.
            0xc4 | 0xd9 => return false,
            // Markers without a length.
            0x01 | 0xd0..=0xd8 => at += 2,
            _ => {
                let Some(&[high, low]) = data.get(at + 2..at + 4) else {
                    return false;
                };
                // The length counts its own two bytes.
                let length = usize::from(u16::from_be_bytes([high, low]));
                let Some(body) = data.get(at + 4..at + 2 + length) else {
                    return false;
                };
                if marker == 0xe0 && body.starts_with(b"AVI1\0") {
                    return false;
                }
                at += 2 + length;
            }
        }
    }
}

fn jpeg_to_bgra(width: u32, height: u32, data: &[u8]) -> Option<Vec<u8>> {
    let data = with_default_tables(data);
    let options = DecoderOptions::default().jpeg_set_out_colorspace(ColorSpace::BGRA);
    let mut decoder = JpegDecoder::new_with_options(ZCursor::new(data.as_ref()), options);
    decoder.decode_headers().ok()?;
    // Checked before the pixels are allocated.
    if decoder.dimensions()? != (width as usize, height as usize) {
        return None;
    }
    let mut bgra = vec![0; decoder.output_buffer_size()?];
    decoder.decode_into(&mut bgra).ok()?;
    Some(bgra)
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;

    use super::*;
    use crate::frame::{ColorMatrix, ColorRange, FramePixels, PixelFormat, Plane};

    fn set(fourcc: [u8; 4], width: u32, height: u32, bytes_per_line: u32) -> Negotiated {
        Negotiated {
            width,
            height,
            fourcc,
            bytes_per_line,
            colorspace: 0,
            ycbcr_enc: 0,
            quantization: 0,
        }
    }

    fn layout(fourcc: [u8; 4], width: u32, height: u32, bytes_per_line: u32) -> Layout {
        layout_of(&set(fourcc, width, height, bytes_per_line)).unwrap()
    }

    fn jpeg(width: u32, height: u32, color: [u8; 3]) -> Vec<u8> {
        let pixels = color.repeat((width * height) as usize);
        let mut out = Vec::new();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 95)
            .encode(&pixels, width, height, image::ExtendedColorType::Rgb8)
            .unwrap();
        out
    }

    #[test]
    fn errno_gives_the_source_error_code() {
        let code = |errno: Errno| v4l_error_code(Some(errno.raw_os_error()));
        assert_eq!(code(Errno::BUSY), "device_busy");
        assert_eq!(code(Errno::NOSPC), "device_busy");
        assert_eq!(code(Errno::ACCESS), "permission_denied");
        assert_eq!(code(Errno::PERM), "permission_denied");
        for lost in [Errno::NOENT, Errno::NODEV, Errno::NXIO, Errno::IO, Errno::PROTO] {
            assert_eq!(code(lost), "device_lost", "{lost}");
        }
        assert_eq!(code(Errno::INVAL), "unsupported");
        assert_eq!(code(Errno::NOTTY), "unsupported");
        // A timeout of the stream carries no errno.
        assert_eq!(v4l_error_code(None), "device_lost");
        let busy = classify("x", &io::Error::from_raw_os_error(Errno::BUSY.raw_os_error()));
        assert!(busy.message.starts_with("x: another program"), "{}", busy.message);
    }

    #[test]
    fn only_the_nodes_of_the_list_are_opened() {
        assert!(is_camera_path("/dev/video0"));
        assert!(is_camera_path("/dev/v4l/by-id/usb-Cam-video-index0"));
        for other in [
            "/dev/video",
            "/dev/video0x",
            "/dev/watchdog",
            "/dev/v4l/by-id/",
            "/dev/v4l/by-id/..",
            "/dev/v4l/by-id/../../sda",
            r"\\?\usb#vid_046d",
        ] {
            assert!(!is_camera_path(other), "{other}");
            let (sink, _source) = LiveSink::new();
            let request = CameraRequest {
                width: 1280,
                height: 720,
                frame_rate: 30,
            };
            let Err(error) = open(other, request, &sink) else {
                panic!("opened {other}");
            };
            assert_eq!(error.code, "device_lost");
        }
    }

    #[test]
    fn a_camera_that_is_not_there_is_lost_without_its_path_in_the_message() {
        let (sink, _source) = LiveSink::new();
        let request = CameraRequest {
            width: 1280,
            height: 720,
            frame_rate: 30,
        };
        let Err(error) = open("/dev/v4l/by-id/no-such-camera", request, &sink) else {
            panic!("opened");
        };
        assert_eq!(error.code, "device_lost");
        assert!(!error.message.contains("no-such"), "{}", error.message);
    }

    #[test]
    fn the_layout_follows_what_the_driver_set() {
        assert_eq!(layout(*b"NV12", 640, 480, 704).stride, 704);
        assert_eq!(layout(*b"NV12", 640, 480, 0).stride, 640);
        assert_eq!(layout(*b"YUYV", 640, 480, 0).stride, 1280);
        let mut full = set(*b"YUYV", 1920, 1080, 0);
        (full.ycbcr_enc, full.quantization) = (1, 1);
        let color = layout_of(&full).unwrap().color;
        assert_eq!((color.matrix, color.range), (ColorMatrix::Bt601, ColorRange::Full));
        for refused in [set(*b"H264", 640, 480, 0), set(*b"NV12", 0, 480, 0)] {
            assert_eq!(layout_of(&refused).unwrap_err().code, "unsupported");
        }
    }

    #[test]
    fn nv12_keeps_the_stride_of_the_driver() {
        // 2 x 2 with rows of 4 bytes; the last chroma row has no padding.
        let data = [1, 2, 0, 0, 3, 4, 0, 0, 5, 6];
        let frame = frame_of(&layout(*b"NV12", 2, 2, 4), &data, 7, 9).unwrap();
        assert_eq!((frame.seq, frame.captured_ns), (7, 9));
        let FramePixels::Cpu {
            format,
            data: kept,
            planes,
        } = frame.pixels
        else {
            panic!("not in memory");
        };
        assert_eq!(format, PixelFormat::Nv12);
        assert_eq!(planes, [Plane { offset: 0, stride: 4 }, Plane { offset: 8, stride: 4 }]);
        assert_eq!(kept, data);
        assert!(frame_of(&layout(*b"NV12", 2, 2, 4), &data[..9], 1, 0).is_none());
    }

    #[test]
    fn yuyv_becomes_bgra() {
        let frame = frame_of(&layout(*b"YUYV", 2, 1, 4), &[235, 128, 16, 128], 1, 0).unwrap();
        assert_eq!(frame.color, ColorInfo::RGB);
        let FramePixels::Cpu { data, .. } = frame.pixels else {
            panic!("not in memory");
        };
        assert_eq!(data, [255, 255, 255, 255, 0, 0, 0, 255]);
        assert!(frame_of(&layout(*b"YUYV", 2, 1, 4), &[235, 128], 1, 0).is_none());
    }

    #[test]
    fn mjpeg_becomes_bgra_and_a_broken_picture_is_refused() {
        let picture = jpeg(16, 8, [250, 10, 30]);
        let frame = frame_of(&layout(*b"MJPG", 16, 8, 0), &picture, 1, 0).unwrap();
        let FramePixels::Cpu { format, data, .. } = frame.pixels else {
            panic!("not in memory");
        };
        assert_eq!(format, PixelFormat::Bgra8);
        assert_eq!(data.len(), 16 * 8 * 4);
        let [blue, green, red, alpha] = [data[0], data[1], data[2], data[3]];
        assert!(
            red > 240 && green < 20 && blue.abs_diff(30) < 10,
            "{blue} {green} {red}"
        );
        assert_eq!(alpha, 255);
        // Another size than the one set, a cut header, and noise.
        assert!(frame_of(&layout(*b"MJPG", 8, 8, 0), &picture, 1, 0).is_none());
        assert!(frame_of(&layout(*b"MJPG", 16, 8, 0), &picture[..20], 1, 0).is_none());
        assert!(frame_of(&layout(*b"MJPG", 16, 8, 0), &[0; 64], 1, 0).is_none());
    }

    /// A small baseline JPEG with the standard Huffman tables and detail that uses them.
    fn detailed_jpeg() -> Vec<u8> {
        let pixels: Vec<u8> = (0..16 * 8 * 3_u32)
            .map(|index| u8::try_from(index * 37 % 256).unwrap())
            .collect();
        let mut out = Vec::new();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 90)
            .encode(&pixels, 16, 8, image::ExtendedColorType::Rgb8)
            .unwrap();
        out
    }

    /// Where each segment before the scan starts and ends.
    fn segments(data: &[u8]) -> Vec<(u8, std::ops::Range<usize>)> {
        let mut at = 2;
        let mut found = Vec::new();
        while data[at + 1] != 0xda {
            let end = at + 2 + usize::from(u16::from_be_bytes([data[at + 2], data[at + 3]]));
            found.push((data[at + 1], at..end));
            at = end;
        }
        found
    }

    fn without_tables(data: &[u8]) -> Vec<u8> {
        let mut out = data.to_vec();
        for (marker, range) in segments(data).into_iter().rev() {
            if marker == 0xc4 {
                out.drain(range);
            }
        }
        out
    }

    #[test]
    fn a_picture_without_huffman_tables_decodes_with_the_standard_ones() {
        let whole = detailed_jpeg();
        let bare = without_tables(&whole);
        assert!(bare.len() < whole.len());
        assert!(segments(&bare).iter().all(|(marker, _)| *marker != 0xc4));
        let expected = jpeg_to_bgra(16, 8, &whole).unwrap();
        assert_eq!(jpeg_to_bgra(16, 8, &bare), Some(expected));
    }

    #[test]
    fn only_a_picture_without_tables_and_mark_is_copied() {
        let whole = detailed_jpeg();
        assert!(matches!(with_default_tables(&whole), Cow::Borrowed(_)));
        let marked = with_default_tables(&without_tables(&whole)).into_owned();
        assert_eq!(marked[2..11], AVI1_SEGMENT);
        assert!(matches!(with_default_tables(&marked), Cow::Borrowed(_)));
        for other in [&[][..], &[0xff, 0xd8], &[0xff, 0xd8, 0xff, 0xd9], b"not a jpeg"] {
            assert!(matches!(with_default_tables(other), Cow::Borrowed(_)), "{other:?}");
        }
    }

    #[test]
    fn damaged_segment_lengths_end_without_a_panic() {
        let whole = detailed_jpeg();
        for picture in [without_tables(&whole), whole] {
            for (_, range) in segments(&picture) {
                for length in [0_u16, 1, 2, 3, 0x7fff, 0xffff] {
                    let mut damaged = picture.clone();
                    damaged[range.start + 2..range.start + 4].copy_from_slice(&length.to_be_bytes());
                    let _ = jpeg_to_bgra(16, 8, &damaged);
                }
            }
            for end in 0..picture.len() {
                let _ = jpeg_to_bgra(16, 8, &picture[..end]);
            }
        }
        // Lengths of zero one after another, and nothing but fill bytes.
        let zeros = [&[0xff, 0xd8][..], &[0xff, 0xe1, 0x00, 0x00].repeat(64)].concat();
        assert!(!lacks_tables(&zeros));
        assert!(!lacks_tables(&[&[0xff, 0xd8][..], &[0xff; 4096]].concat()));
    }

    #[test]
    fn a_monotonic_stamp_gives_the_age_of_a_buffer() {
        let now = 10_000_000_000;
        assert_eq!(buffer_age_ns(TIMESTAMP_MONOTONIC, (9, 970_000), now), 30_000_000);
        // Another clock, the future, and a stamp that is far too old.
        assert_eq!(buffer_age_ns(0, (9, 970_000), now), 0);
        assert_eq!(buffer_age_ns(TIMESTAMP_MONOTONIC, (11, 0), now), 0);
        assert_eq!(buffer_age_ns(TIMESTAMP_MONOTONIC, (1, 0), now), 0);
        assert!(monotonic_ns() > 0);
    }

    #[test]
    fn an_interval_is_the_inverse_of_the_rate() {
        assert_eq!(interval_of(30.0), Some((1000, 30_000)));
        assert_eq!(interval_of(30_000.0 / 1001.0), Some((1000, 29_970)));
        assert_eq!(interval_of(0.0), None);
    }

    /// What the fake stream answers, in turn. When nothing is left it stays silent.
    enum Step {
        Frame(Vec<u8>, u32),
        Fail(Errno),
    }

    struct Fake<'a> {
        steps: VecDeque<Step>,
        current: Vec<u8>,
        /// Set when the steps run out, when the test wants the loop to end by itself.
        stop_at_end: Option<&'a AtomicBool>,
    }

    impl Buffers for Fake<'_> {
        fn wait(&mut self, step: Duration) -> io::Result<bool> {
            if self.steps.is_empty() {
                if let Some(stop) = self.stop_at_end {
                    stop.store(true, Ordering::Relaxed);
                }
                std::thread::sleep(step.min(Duration::from_millis(5)));
                return Ok(false);
            }
            Ok(true)
        }

        fn take(&mut self) -> io::Result<Buffer<'_>> {
            match self.steps.pop_front() {
                Some(Step::Frame(data, flags)) => {
                    self.current = data;
                    Ok(Buffer {
                        data: &self.current,
                        flags,
                        stamp: (0, 0),
                    })
                }
                Some(Step::Fail(errno)) => Err(io::Error::from_raw_os_error(errno.raw_os_error())),
                None => Err(io::ErrorKind::TimedOut.into()),
            }
        }
    }

    const QUICK: Patience = Patience {
        first: Duration::from_millis(60),
        next: Duration::from_millis(30),
    };

    fn read(steps: Vec<Step>, stopping: bool) -> (Result<(), LiveError>, u64) {
        let stop = AtomicBool::new(false);
        let mut fake = Fake {
            steps: steps.into(),
            current: Vec::new(),
            stop_at_end: stopping.then_some(&stop),
        };
        let (sink, source) = LiveSink::new();
        let result = read_frames(&mut fake, &layout(*b"YUYV", 2, 1, 4), &sink, &stop, QUICK);
        let seq = source.frames.borrow().as_ref().map_or(0, |frame| frame.seq);
        (result, seq)
    }

    fn good() -> Step {
        Step::Frame(vec![16, 128, 16, 128], 0)
    }

    #[test]
    fn frames_are_published_and_damaged_ones_skipped() {
        let steps = vec![
            good(),
            Step::Frame(vec![16], 0),
            Step::Frame(vec![16, 128, 16, 128], BUFFER_ERROR),
            good(),
        ];
        let (result, seq) = read(steps, true);
        assert_eq!(result, Ok(()));
        assert_eq!(seq, 2);
    }

    #[test]
    fn a_silent_camera_is_lost() {
        for steps in [Vec::new(), vec![good()], vec![Step::Frame(Vec::new(), 0)]] {
            let (result, _) = read(steps, false);
            assert_eq!(result.unwrap_err().code, "device_lost");
        }
    }

    #[test]
    fn an_unplugged_camera_is_lost() {
        for errno in [Errno::NODEV, Errno::IO, Errno::INVAL] {
            let (result, seq) = read(vec![good(), Step::Fail(errno)], false);
            assert_eq!(result.unwrap_err().code, "device_lost", "{errno}");
            assert_eq!(seq, 1);
        }
    }

    #[test]
    fn dropping_the_session_ends_the_wait_for_a_silent_camera() {
        let stop = Arc::new(AtomicBool::new(false));
        let (done_tx, done) = mpsc::channel();
        let thread = std::thread::spawn({
            let stop = Arc::clone(&stop);
            move || {
                let mut fake = Fake {
                    steps: VecDeque::new(),
                    current: Vec::new(),
                    stop_at_end: None,
                };
                let (sink, _source) = LiveSink::new();
                done_tx
                    .send(read_frames(
                        &mut fake,
                        &layout(*b"YUYV", 2, 1, 4),
                        &sink,
                        &stop,
                        PATIENCE,
                    ))
                    .unwrap();
            }
        });
        let started = Instant::now();
        drop(CameraCapture {
            stop,
            thread: Some(thread),
        });
        assert!(started.elapsed() < Duration::from_secs(1));
        assert_eq!(done.try_recv().unwrap(), Ok(()));
    }
}
