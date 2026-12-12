//! Video sessions of the source manager: one `ffmpeg` decoder for each video that plays.
//!
//! Each session has a thread that starts `ffmpeg`, reads one frame at a time, and publishes it
//! when it is due. `ffmpeg` runs as fast as the pipe lets it, so not reading pauses it.

use std::collections::{HashMap, VecDeque};
use std::io::{BufRead, BufReader, Read};
use std::path::PathBuf;
use std::process::{Child, ChildStderr, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use bridge_contract::source_error_code;
use bridge_platform::{
    CapturePath, CpuReason, FramePixels, LiveError, LiveSink, LiveStatus, MediaClock, PixelFormat, Plane, Session,
    SessionFactory, SessionKey, VideoFrame, VideoKey,
};

use super::args::{decode_args, streams_loop};
use super::pace::{PlayClock, align};
use super::probe::{OutputStream, ProbedInput, parse_input, parse_output_stream};
use crate::child_guard;

/// How long `ffmpeg` may take to read a file or to start writing frames.
const START_TIMEOUT: Duration = Duration::from_secs(5);
/// Lines of `ffmpeg` errors kept for the report of a failed decode.
const TAIL_LINES: usize = 20;
/// Videos whose position is remembered after their decoder closed.
const REMEMBERED: usize = 64;
/// How far before its end a finished video is opened again to get its last frame back.
const SEEK_BACK: Duration = Duration::from_secs(1);
/// No picture is larger than this on a side.
const MAX_SIDE: u32 = 16_384;

/// Opens video files itself and every other session with `inner`.
pub struct VideoSessions {
    ffmpeg: Option<PathBuf>,
    inner: Box<dyn SessionFactory>,
    library: Arc<Library>,
}

impl std::fmt::Debug for VideoSessions {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("VideoSessions")
            .field("ffmpeg", &self.ffmpeg)
            .finish_non_exhaustive()
    }
}

impl VideoSessions {
    /// Videos from the files `{assets}/{sha256}`, decoded with `ffmpeg`.
    ///
    /// `ticks` holds the media clock time of the newest Program tick (`0` before the first), so
    /// frames are published between two ticks.
    pub fn new(
        ffmpeg: Option<PathBuf>,
        assets: PathBuf,
        inner: Box<dyn SessionFactory>,
        ticks: Arc<AtomicU64>,
    ) -> Self {
        Self {
            ffmpeg,
            inner,
            library: Arc::new(Library {
                assets,
                ticks,
                seq: AtomicU64::new(1),
                probes: Mutex::default(),
                positions: Mutex::default(),
            }),
        }
    }

    fn open_video(&self, key: &VideoKey, sink: LiveSink) -> Result<Box<dyn Session>, LiveError> {
        let Some(ffmpeg) = self.ffmpeg.clone() else {
            return Err(failure(
                source_error_code::UNSUPPORTED,
                "ffmpeg is not installed, so video files are not drawn",
            ));
        };
        let path = self.library.assets.join(&key.sha256);
        if !path.is_file() {
            return Err(failure(
                source_error_code::ASSET_MISSING,
                "the video file is not in the Bridge cache",
            ));
        }
        // A reopened source still says why it failed, which would close this session at once.
        sink.set_status(LiveStatus::Starting);
        sink.set_path(CapturePath::Cpu(CpuReason::DeviceMemory));
        let control = Arc::new(Control::default());
        let player = Player {
            ffmpeg,
            path,
            key: key.clone(),
            sink,
            library: Arc::clone(&self.library),
            control: Arc::clone(&control),
        };
        let thread = thread::Builder::new()
            .name("video".to_owned())
            .spawn(move || player.run())
            .map_err(|error| failure(source_error_code::DECODE_FAILED, error.to_string()))?;
        Ok(Box::new(VideoSession {
            control,
            restart_on_activate: key.restart_on_activate,
            thread: Some(thread),
        }))
    }
}

impl SessionFactory for VideoSessions {
    fn open(&self, key: &SessionKey, sink: LiveSink) -> Result<Box<dyn Session>, LiveError> {
        match key {
            SessionKey::Video(key) => self.open_video(key, sink),
            other => self.inner.open(other, sink),
        }
    }
}

fn failure(code: &'static str, message: impl Into<String>) -> LiveError {
    LiveError {
        code,
        message: message.into(),
    }
}

/// What all video sessions share.
struct Library {
    assets: PathBuf,
    ticks: Arc<AtomicU64>,
    /// Frame numbers, unique over all runs: the renderer uploads when it sees a new one.
    seq: AtomicU64,
    /// What each file is, by digest.
    probes: Mutex<HashMap<String, ProbedInput>>,
    /// Where each video stopped, the newest last.
    positions: Mutex<Vec<(VideoKey, Position)>>,
}

/// Where a video stopped.
#[derive(Debug, Clone, Copy, Default)]
struct Position {
    /// From the start the key names, in time of the file.
    offset: Duration,
    /// It played to its end and holds the last frame.
    ended: bool,
}

impl Library {
    fn position(&self, key: &VideoKey) -> Option<Position> {
        lock(&self.positions)
            .iter()
            .find(|(other, _)| other == key)
            .map(|(_, position)| *position)
    }

    fn remember(&self, key: &VideoKey, position: Option<Position>) {
        let mut positions = lock(&self.positions);
        positions.retain(|(other, _)| other != key);
        if let Some(position) = position {
            if positions.len() >= REMEMBERED {
                positions.remove(0);
            }
            positions.push((key.clone(), position));
        }
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What the manager and the player thread of one session share.
#[derive(Default)]
struct Control {
    state: Mutex<State>,
    changed: Condvar,
}

#[derive(Default)]
#[expect(clippy::struct_excessive_bools, reason = "independent flags between two threads")]
struct State {
    stop: bool,
    /// Nobody shows the video: it is paused.
    idle: bool,
    /// Play from the start again.
    restart: bool,
    /// The clock of the running decode, from its first frame on.
    clock: Option<PlayClock>,
    /// The running `ffmpeg`, here so that another thread can end it.
    child: Option<Child>,
    /// `child` reads the file and does not play it: starting over does not end it.
    probing: bool,
}

impl State {
    fn interrupted(&self) -> bool {
        self.stop || self.restart
    }

    fn kill(&mut self) {
        if let Some(child) = &mut self.child {
            // It may have exited already.
            let _ = child.kill();
        }
    }
}

struct VideoSession {
    control: Arc<Control>,
    restart_on_activate: bool,
    thread: Option<JoinHandle<()>>,
}

impl Session for VideoSession {
    fn consumers_changed(&self, count: usize) {
        let mut state = lock(&self.control.state);
        let now = MediaClock::now_ns();
        if count == 0 {
            state.idle = true;
            if let Some(clock) = &mut state.clock {
                clock.pause(now);
            }
        } else if std::mem::take(&mut state.idle) {
            if self.restart_on_activate {
                state.restart = true;
                if !state.probing {
                    state.kill();
                }
            } else if let Some(clock) = &mut state.clock {
                clock.resume(now);
            }
        }
        drop(state);
        self.control.changed.notify_all();
    }
}

impl Drop for VideoSession {
    fn drop(&mut self) {
        {
            let mut state = lock(&self.control.state);
            state.stop = true;
            state.kill();
        }
        self.control.changed.notify_all();
        if let Some(thread) = self.thread.take()
            && thread.join().is_err()
        {
            tracing::warn!("a video decoder thread panicked");
        }
    }
}

/// How one run of `ffmpeg` ended.
enum Run {
    /// The session closes.
    Stopped,
    /// Play from the start again.
    Restart,
    /// The end of the file or of the chosen range, after this many frames.
    Ended { frames: u64 },
    /// The first frame is shown and stays: the video does not play by itself.
    Held,
    /// `ffmpeg` could not go on.
    Failed(String),
}

/// A started `ffmpeg`.
struct Spawned {
    stdout: ChildStdout,
    stderr: ChildStderr,
}

struct Player {
    ffmpeg: PathBuf,
    path: PathBuf,
    key: VideoKey,
    sink: LiveSink,
    library: Arc<Library>,
    control: Arc<Control>,
}

impl Player {
    fn run(self) {
        let input = match self.probe() {
            Ok(input) => input,
            Err(message) => {
                self.fail(&message);
                return;
            }
        };
        let mut position = self
            .library
            .position(&self.key)
            .filter(|_| self.key.autoplay)
            .unwrap_or_default();
        loop {
            let seek = if position.ended {
                position.offset.saturating_sub(SEEK_BACK)
            } else {
                position.offset
            };
            match self.decode(&input, seek, &mut position) {
                Run::Stopped => break,
                Run::Restart => {
                    lock(&self.control.state).restart = false;
                    position = Position::default();
                }
                // Nothing left after the seek: the range starts past the end of the file.
                Run::Ended { frames: 0 } if seek.is_zero() => {
                    self.fail("the file has no frames in the chosen range");
                    break;
                }
                Run::Ended { frames } if self.key.looping || frames == 0 => {
                    position = Position {
                        offset: Duration::ZERO,
                        ended: !self.key.looping,
                    };
                }
                Run::Ended { .. } => {
                    position.ended = true;
                    if !self.hold() {
                        break;
                    }
                    position = Position::default();
                }
                Run::Held => {
                    if !self.hold() {
                        break;
                    }
                }
                Run::Failed(message) => {
                    self.fail(&message);
                    break;
                }
            }
        }
        let forget = self.key.restart_on_activate && lock(&self.control.state).idle;
        self.library.remember(&self.key, (!forget).then_some(position));
    }

    /// Keeps the last frame until the session closes (`false`) or must start over (`true`).
    fn hold(&self) -> bool {
        let mut state = lock(&self.control.state);
        while !state.interrupted() {
            state = self.control.changed.wait(state).unwrap_or_else(PoisonError::into_inner);
        }
        state.restart = false;
        !state.stop
    }

    /// Reports a failed decode. The manager closes the session and opens it again later.
    fn fail(&self, message: &str) {
        if lock(&self.control.state).stop {
            return;
        }
        self.sink.clear_frame();
        self.sink.set_status(LiveStatus::Failed(failure(
            source_error_code::DECODE_FAILED,
            format!("ffmpeg cannot decode the video: {message}"),
        )));
    }

    /// Starts `ffmpeg`, unless the session closes. A decode (not `probing`) also waits for a
    /// requested restart to be taken.
    fn spawn(&self, command: &mut Command, probing: bool) -> Result<Spawned, Run> {
        command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        child_guard::prepare_std(command);
        let mut state = lock(&self.control.state);
        if state.stop {
            return Err(Run::Stopped);
        }
        if state.restart && !probing {
            return Err(Run::Restart);
        }
        state.probing = probing;
        state.clock = None;
        let mut child = command
            .spawn()
            .map_err(|error| Run::Failed(format!("cannot start ffmpeg: {error}")))?;
        child_guard::attach_std(&child);
        let pipes = child.stdout.take().zip(child.stderr.take());
        state.child = Some(child);
        let (stdout, stderr) = pipes.ok_or_else(|| Run::Failed("ffmpeg has no pipes".to_owned()))?;
        Ok(Spawned { stdout, stderr })
    }

    /// Ends the running `ffmpeg` and waits for it. `true` when it exited cleanly by itself.
    fn reap(&self, kill: bool) -> bool {
        let child = {
            let mut state = lock(&self.control.state);
            if kill {
                state.kill();
            }
            state.child.take()
        };
        child.is_some_and(|mut child| child.wait().is_ok_and(|status| status.success()))
    }

    /// What the file is, asked once for each file.
    fn probe(&self) -> Result<ProbedInput, String> {
        if let Some(input) = lock(&self.library.probes).get(&self.key.sha256) {
            return Ok(input.clone());
        }
        let mut command = Command::new(&self.ffmpeg);
        command.args(["-hide_banner", "-nostdin", "-i"]).arg(&self.path);
        let Spawned { stdout: _, mut stderr } = match self.spawn(&mut command, true) {
            Ok(spawned) => spawned,
            Err(Run::Failed(message)) => return Err(message),
            // Closing: nobody reads the message.
            Err(_) => return Err("stopped".to_owned()),
        };
        let (sender, report) = mpsc::channel();
        let reader = thread::spawn(move || {
            let mut bytes = Vec::new();
            // A broken pipe leaves what was read so far.
            let _ = stderr.read_to_end(&mut bytes);
            let _ = sender.send(String::from_utf8_lossy(&bytes).into_owned());
        });
        let report = report.recv_timeout(START_TIMEOUT);
        // Without an output file `ffmpeg` exits with an error, so the status says nothing.
        self.reap(report.is_err());
        let _ = reader.join();
        let report = report.map_err(|_| "ffmpeg took too long to read the file".to_owned())?;
        let Some(input) = parse_input(&report) else {
            let last = report.lines().rfind(|line| !line.trim().is_empty());
            return Err(format!("no video in the file ({})", last.unwrap_or("no output")));
        };
        lock(&self.library.probes).insert(self.key.sha256.clone(), input.clone());
        Ok(input)
    }

    /// One run of `ffmpeg` from `seek`, publishing its frames as they come due.
    fn decode(&self, input: &ProbedInput, seek: Duration, position: &mut Position) -> Run {
        let alpha = input.alpha();
        let mut command = Command::new(&self.ffmpeg);
        command.args(decode_args(&self.path, &self.key, seek, alpha, input.decoder()));
        let Spawned { mut stdout, stderr } = match self.spawn(&mut command, false) {
            Ok(spawned) => spawned,
            Err(run) => return run,
        };
        let tail = Arc::new(Mutex::new(VecDeque::new()));
        let (sender, output) = mpsc::sync_channel(1);
        let errors = {
            let tail = Arc::clone(&tail);
            thread::spawn(move || read_errors(stderr, &tail, &sender))
        };
        let finish = |frames, kill| {
            let clean = self.reap(kill);
            let _ = errors.join();
            let state = lock(&self.control.state);
            if state.stop {
                Run::Stopped
            } else if state.restart {
                Run::Restart
            } else if clean {
                Run::Ended { frames }
            } else {
                Run::Failed(lock(&tail).iter().cloned().collect::<Vec<_>>().join("\n"))
            }
        };
        let output = match output.recv_timeout(START_TIMEOUT) {
            Ok(output) => output,
            Err(RecvTimeoutError::Disconnected) => return finish(0, false),
            Err(RecvTimeoutError::Timeout) => {
                lock(&tail).push_back("no picture within 5 s".to_owned());
                return finish(0, true);
            }
        };
        let Some(length) = frame_length(output, alpha) else {
            lock(&tail).push_back(format!("a picture of {}x{}", output.width, output.height));
            return finish(0, true);
        };

        // A video that had ended only needs its last frame: the others are read over.
        let catching_up = position.ended;
        let mut data = vec![0; length];
        let mut last = Vec::new();
        let mut frames = 0;
        while self.wait_while_idle() && stdout.read_exact(&mut data).is_ok() {
            if catching_up {
                std::mem::swap(&mut data, &mut last);
                data.resize(length, 0);
            } else {
                let Some(due) = self.wait_until_due(frames) else {
                    break;
                };
                self.publish(output, alpha, std::mem::replace(&mut data, vec![0; length]), due);
                position.offset = self.offset(input, seek, frames);
                if !self.key.autoplay {
                    // The picture is here: `ffmpeg` has nothing more to do.
                    finish(1, true);
                    return Run::Held;
                }
            }
            frames += 1;
        }
        if catching_up && frames > 0 && !lock(&self.control.state).interrupted() {
            self.publish(output, alpha, last, MediaClock::now_ns());
            position.offset = self.offset(input, seek, frames - 1);
        }
        // The pipe is closed or nobody wants more. A partial frame counts as the end.
        let interrupted = lock(&self.control.state).interrupted();
        finish(frames, interrupted)
    }

    /// Waits while nobody shows the video. `false` when the run must end.
    fn wait_while_idle(&self) -> bool {
        let mut state = lock(&self.control.state);
        while state.idle && !state.interrupted() {
            state = self.control.changed.wait(state).unwrap_or_else(PoisonError::into_inner);
        }
        !state.interrupted()
    }

    /// Waits until frame `n` of the run is due and returns that time. `None` when the run must
    /// end first. The first frame starts the clock.
    fn wait_until_due(&self, n: u64) -> Option<u64> {
        let period = u64::try_from(self.key.fps.frame_time(1).as_nanos()).unwrap_or(u64::MAX);
        let mut state = lock(&self.control.state);
        if state.clock.is_none() {
            let now = MediaClock::now_ns();
            let origin = align(now, self.library.ticks.load(Ordering::Relaxed), period);
            let mut clock = PlayClock::new(origin, self.key.fps);
            if state.idle {
                clock.pause(now);
            }
            state.clock = Some(clock);
        }
        loop {
            if state.interrupted() {
                return None;
            }
            let now = MediaClock::now_ns();
            let idle = state.idle;
            let clock = state.clock.as_mut()?;
            let wait = if idle {
                None
            } else {
                let due = clock.due(n);
                if now >= due {
                    let late = now - due;
                    if late <= period.saturating_mul(2) {
                        return Some(due);
                    }
                    // The decoder fell behind: go on from here instead of rushing.
                    clock.delay(late);
                    return Some(now);
                }
                Some(Duration::from_nanos(due - now))
            };
            state = match wait {
                Some(wait) => {
                    self.control
                        .changed
                        .wait_timeout(state, wait)
                        .unwrap_or_else(PoisonError::into_inner)
                        .0
                }
                None => self.control.changed.wait(state).unwrap_or_else(PoisonError::into_inner),
            };
        }
    }

    /// Where in the file frame `n` of a run from `seek` is.
    fn offset(&self, input: &ProbedInput, seek: Duration, n: u64) -> Duration {
        let played = self.key.fps.frame_time(n).as_nanos() * u128::from(self.key.rate_milli) / 1000;
        let offset = seek + Duration::from_nanos(u64::try_from(played).unwrap_or(u64::MAX));
        if !streams_loop(&self.key, seek) {
            return offset;
        }
        match input.duration.map(|duration| duration.as_nanos()) {
            Some(duration) if duration > 0 => {
                Duration::from_nanos(u64::try_from(offset.as_nanos() % duration).unwrap_or(0))
            }
            // Without a length there is no telling where the loop is.
            _ => Duration::ZERO,
        }
    }

    fn publish(&self, output: OutputStream, alpha: bool, mut data: Vec<u8>, due: u64) {
        let seq = self.library.seq.fetch_add(1, Ordering::Relaxed);
        let (width, height) = (output.width, output.height);
        let frame = if alpha {
            premultiply(&mut data);
            VideoFrame::bgra(seq, due, width, height, width as usize * 4, data)
        } else {
            let (luma, chroma_row) = (width as usize * height as usize, width.div_ceil(2) as usize * 2);
            VideoFrame {
                seq,
                captured_ns: due,
                width,
                height,
                color: output.color,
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
                            stride: chroma_row,
                        },
                    ],
                },
            }
        };
        self.sink.publish(frame);
    }
}

/// Keeps the last lines of `ffmpeg`'s errors and sends the description of its output.
fn read_errors(stderr: ChildStderr, tail: &Mutex<VecDeque<String>>, output: &mpsc::SyncSender<OutputStream>) {
    let mut reader = BufReader::new(stderr);
    let mut line = Vec::new();
    let mut in_output = false;
    let mut sent = false;
    while matches!(reader.read_until(b'\n', &mut line), Ok(1..)) {
        let text = String::from_utf8_lossy(&line).trim_end().to_owned();
        line.clear();
        in_output |= text.starts_with("Output #0");
        if in_output
            && !sent
            && let Some(stream) = parse_output_stream(&text)
        {
            // The receiver is gone when the run already ended.
            let _ = output.send(stream);
            sent = true;
        }
        let mut tail = lock(tail);
        if tail.len() == TAIL_LINES {
            tail.pop_front();
        }
        tail.push_back(text);
    }
}

/// Bytes of one frame, `None` for a size no picture has.
fn frame_length(output: OutputStream, alpha: bool) -> Option<usize> {
    let sides = 1..=MAX_SIDE;
    if !sides.contains(&output.width) || !sides.contains(&output.height) {
        return None;
    }
    let (width, height) = (output.width as usize, output.height as usize);
    Some(if alpha {
        width * height * 4
    } else {
        width * height + 2 * width.div_ceil(2) * height.div_ceil(2)
    })
}

/// Multiplies the colour of BGRA pixels by their alpha, as the compositor blends them.
fn premultiply(pixels: &mut [u8]) {
    for pixel in pixels.as_chunks_mut::<4>().0 {
        let alpha = u16::from(pixel[3]);
        if alpha == 255 {
            continue;
        }
        for channel in &mut pixel[..3] {
            // At most 255, the product of two bytes divided by 255.
            *channel = u8::try_from((u16::from(*channel) * alpha + 127) / 255).unwrap_or(u8::MAX);
        }
    }
}

#[cfg(test)]
mod tests {
    use bridge_platform::ColorInfo;

    use super::*;

    #[test]
    fn colour_is_multiplied_by_alpha() {
        let mut pixels = [200, 100, 0, 128, 10, 20, 30, 255, 250, 250, 250, 0];
        premultiply(&mut pixels);
        assert_eq!(pixels, [100, 50, 0, 128, 10, 20, 30, 255, 0, 0, 0, 0]);
    }

    #[test]
    fn frame_lengths() {
        let output = |width, height| OutputStream {
            width,
            height,
            color: ColorInfo::RGB,
        };
        assert_eq!(frame_length(output(64, 36), false), Some(64 * 36 * 3 / 2));
        assert_eq!(frame_length(output(63, 35), false), Some(63 * 35 + 64 * 18));
        assert_eq!(frame_length(output(64, 36), true), Some(64 * 36 * 4));
        assert_eq!(frame_length(output(0, 36), false), None);
        assert_eq!(frame_length(output(64, 100_000), false), None);
    }
}
