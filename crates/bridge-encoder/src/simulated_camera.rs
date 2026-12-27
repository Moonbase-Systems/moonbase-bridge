//! The cameras of a simulated studio (`--simulate-studio`, `docs/simulation.md`): each one is an
//! `ffmpeg` that decodes its file from the place the shared timeline of the pack is at, and a
//! thread that publishes each picture when it is due, as a camera delivers it through memory.
//!
//! The decoder of the next round of the pack starts before this one ends, so the loop has no gap.

use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use bridge_contract::source_error_code;
use bridge_platform::{
    CapturePath, ColorInfo, ColorMatrix, ColorRange, CpuReason, FramePixels, LiveError, LiveSink, LiveStatus,
    MediaClock, PixelFormat, Plane, SIMULATED_PREFIX, Session, SessionFactory, SessionKey, SimulatedCamera,
    SimulatedStudio, VideoFrame,
};

use crate::child_guard;

/// How long before the end of the pack the decoder of the next round starts.
const PREPARE_NS: u64 = 3_000_000_000;

/// Opens the cameras of a pack, and every other key from `inner`.
pub struct SimulatedCameras {
    studio: Arc<SimulatedStudio>,
    ffmpeg: PathBuf,
    inner: Box<dyn SessionFactory>,
    /// Picture numbers, unique over all sessions: the renderer uploads when it sees a new one.
    seq: Arc<AtomicU64>,
}

impl SimulatedCameras {
    /// The cameras of `studio`, decoded with `ffmpeg`, on top of `inner`.
    pub fn new(studio: Arc<SimulatedStudio>, ffmpeg: PathBuf, inner: Box<dyn SessionFactory>) -> Self {
        Self {
            studio,
            ffmpeg,
            inner,
            seq: Arc::new(AtomicU64::new(1)),
        }
    }
}

impl std::fmt::Debug for SimulatedCameras {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("SimulatedCameras").finish_non_exhaustive()
    }
}

fn failure(code: &'static str, message: String) -> LiveError {
    LiveError { code, message }
}

impl SessionFactory for SimulatedCameras {
    fn open(&self, key: &SessionKey, sink: LiveSink) -> Result<Box<dyn Session>, LiveError> {
        let SessionKey::Camera { id, .. } = key else {
            return self.inner.open(key, sink);
        };
        if !id.starts_with(SIMULATED_PREFIX) {
            return self.inner.open(key, sink);
        }
        // Whatever size the project asks for, the picture has the size of the file.
        let Some(camera) = self.studio.cameras().iter().find(|camera| &camera.device_id == id) else {
            return Err(failure(
                source_error_code::DEVICE_LOST,
                format!("the simulation has no camera {id}"),
            ));
        };
        sink.set_status(LiveStatus::Starting);
        sink.set_path(CapturePath::Cpu(CpuReason::DeviceMemory));
        let shared = Arc::new(Shared::default());
        let player = Player {
            studio: Arc::clone(&self.studio),
            ffmpeg: self.ffmpeg.clone(),
            camera: camera.clone(),
            sink,
            seq: Arc::clone(&self.seq),
            shared: Arc::clone(&shared),
        };
        let thread = thread::Builder::new()
            .name("sim-camera".to_owned())
            .spawn(move || player.run())
            .map_err(|error| failure(source_error_code::UNSUPPORTED, error.to_string()))?;
        Ok(Box::new(CameraSession {
            shared,
            thread: Some(thread),
        }))
    }
}

/// What the session and its thread share. The decoders are here so that closing the session ends
/// them, which also ends a read that waits for one.
#[derive(Default)]
struct Shared {
    stop: AtomicBool,
    children: Mutex<Vec<Child>>,
}

impl Shared {
    fn stopped(&self) -> bool {
        self.stop.load(Ordering::Acquire)
    }

    fn children(&self) -> MutexGuard<'_, Vec<Child>> {
        self.children.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Ends one decoder and waits for it.
    fn end(&self, id: u32) {
        let child = {
            let mut children = self.children();
            children
                .iter()
                .position(|child| child.id() == id)
                .map(|at| children.swap_remove(at))
        };
        if let Some(mut child) = child {
            // It may have exited already.
            let _ = child.kill();
            let _ = child.wait();
        }
    }

    fn end_all(&self) {
        for child in self.children().iter_mut() {
            let _ = child.kill();
        }
    }
}

struct CameraSession {
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
}

impl Session for CameraSession {}

impl Drop for CameraSession {
    fn drop(&mut self) {
        // Under the lock of the children: a decoder cannot start after they are ended.
        {
            let _children = self.shared.children();
            self.shared.stop.store(true, Ordering::Release);
        }
        self.shared.end_all();
        if let Some(thread) = self.thread.take()
            && thread.join().is_err()
        {
            tracing::warn!("a simulated camera thread panicked");
        }
        for mut child in self.shared.children().drain(..) {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

/// A running `ffmpeg` of one round.
struct Decoder {
    id: u32,
    pictures: ChildStdout,
    /// The picture it gives first.
    first: u64,
}

struct Player {
    studio: Arc<SimulatedStudio>,
    ffmpeg: PathBuf,
    camera: SimulatedCamera,
    sink: LiveSink,
    seq: Arc<AtomicU64>,
    shared: Arc<Shared>,
}

impl Player {
    fn run(self) {
        if let Err(error) = self.play()
            && !self.shared.stopped()
        {
            self.shared.end_all();
            self.sink.clear_frame();
            self.sink.set_status(LiveStatus::Failed(failure(
                source_error_code::DECODE_FAILED,
                format!("cannot play {}: {error}", self.camera.file.display()),
            )));
        }
    }

    fn play(&self) -> io::Result<()> {
        let studio = &self.studio;
        let rounds_end = studio.video_frames();
        let (width, height) = (self.camera.width as usize, self.camera.height as usize);
        let length = width * height * 3 / 2;
        // The picture that is due now or next: a camera that opens late joins the timeline.
        let (mut round, first) = studio.next_video_frame(MediaClock::now_ns());
        let mut decoder = self.decoder(first)?;
        let mut upcoming = None;
        loop {
            let mut shown = 0;
            for index in decoder.first..rounds_end {
                let mut data = vec![0; length];
                match decoder.pictures.read_exact(&mut data) {
                    Ok(()) => shown += 1,
                    // A file shorter than the pack holds its last picture until the round ends.
                    Err(error) if error.kind() == io::ErrorKind::UnexpectedEof && (shown > 0 || index > 0) => break,
                    Err(error) => return Err(error),
                }
                let due = studio.video_due_ns(round, index);
                // Late by more than a picture, after the start of `ffmpeg`: read on to now.
                let late = MediaClock::now_ns().saturating_sub(due) > 1_000_000_000 / u64::from(studio.fps());
                if !late {
                    if !self.wait_until(due) {
                        return Ok(());
                    }
                    self.publish(data, due);
                }
                let left = studio
                    .video_due_ns(round + 1, 0)
                    .saturating_sub(studio.video_due_ns(round, index));
                if upcoming.is_none() && left <= PREPARE_NS {
                    upcoming = Some(self.decoder(0)?);
                }
            }
            if self.shared.stopped() {
                return Ok(());
            }
            let next = match upcoming.take() {
                Some(next) => next,
                None => self.decoder(0)?,
            };
            self.shared.end(decoder.id);
            decoder = next;
            round += 1;
        }
    }

    /// Starts `ffmpeg` at picture `first` of the file.
    fn decoder(&self, first: u64) -> io::Result<Decoder> {
        let mut command = Command::new(&self.ffmpeg);
        command
            .args(arguments(
                &self.camera.file,
                first,
                self.studio.fps(),
                self.camera.width,
                self.camera.height,
            ))
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        child_guard::prepare_std(&mut command);
        let mut children = self.shared.children();
        if self.shared.stopped() {
            return Err(io::Error::other("closing"));
        }
        let mut child = command.spawn()?;
        child_guard::attach_std(&child);
        let id = child.id();
        let pictures = child.stdout.take();
        children.push(child);
        let pictures = pictures.ok_or_else(|| io::Error::other("ffmpeg has no pipe"))?;
        Ok(Decoder { id, pictures, first })
    }

    /// Sleeps until `due` on the media clock. `false` when the session closes.
    fn wait_until(&self, due: u64) -> bool {
        loop {
            if self.shared.stopped() {
                return false;
            }
            let now = MediaClock::now_ns();
            if now >= due {
                return true;
            }
            thread::sleep(Duration::from_nanos((due - now).min(10_000_000)));
        }
    }

    fn publish(&self, data: Vec<u8>, due: u64) {
        let (width, height) = (self.camera.width, self.camera.height);
        let luma = width as usize * height as usize;
        self.sink.publish(VideoFrame {
            seq: self.seq.fetch_add(1, Ordering::Relaxed),
            captured_ns: due,
            width,
            height,
            color: ColorInfo {
                matrix: ColorMatrix::Bt601,
                range: ColorRange::Limited,
            },
            pixels: FramePixels::Cpu {
                format: PixelFormat::Nv12,
                data,
                planes: vec![
                    Plane {
                        offset: 0,
                        stride: width as usize,
                    },
                    Plane {
                        offset: luma,
                        stride: width as usize,
                    },
                ],
            },
        });
    }
}

/// The command line: NV12 pictures of exactly `width` x `height` at `fps`, from picture `first` on.
fn arguments(file: &Path, first: u64, fps: u32, width: u32, height: u32) -> Vec<std::ffi::OsString> {
    let mut args: Vec<std::ffi::OsString> = ["-hide_banner", "-nostdin", "-loglevel", "quiet"]
        .map(Into::into)
        .to_vec();
    if first > 0 {
        // Half a picture early, so rounding cannot skip the picture asked for.
        let seek_us = (first * 2 - 1) * 500_000 / u64::from(fps);
        args.push("-ss".into());
        args.push(format!("{}.{:06}", seek_us / 1_000_000, seek_us % 1_000_000).into());
    }
    args.push("-i".into());
    args.push(file.into());
    let filter = format!("fps={fps},scale={width}:{height}:out_color_matrix=bt601:out_range=tv");
    args.extend(
        [
            "-map", "0:V:0", "-an", "-sn", "-dn", "-vf", &filter, "-pix_fmt", "nv12", "-f", "rawvideo", "pipe:1",
        ]
        .map(Into::into),
    );
    args
}
