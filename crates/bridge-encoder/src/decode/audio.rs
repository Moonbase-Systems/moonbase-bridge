//! Audio files as live sources: `ffmpeg` decodes to 48 kHz `f32` on a pipe.
//!
//! One session plays one file in a loop. Its thread reads the pipe in packets of 10 ms and writes
//! each packet into the ring when the packet is due on the media clock. The mixer's drift
//! controller then sees a source as steady as a device, which a decoder that ran ahead of the
//! mixer would not be. A full pipe holds `ffmpeg`, so nothing is read ahead.

use std::collections::VecDeque;
use std::ffi::OsString;
use std::io::{BufRead, BufReader, ErrorKind, Read};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStderr, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use bridge_audio::{AudioClip, ClipLoader};
use bridge_contract::source_error_code;
use bridge_platform::{
    AudioFormat, AudioKey, AudioSession, AudioSessionFactory, AudioSink, AudioWriter, LiveError, LiveStatus, MediaClock,
};

use crate::child_guard;

/// Sample rate of every decoded file.
const SAMPLE_RATE: u32 = 48_000;
/// Frames in a packet: 10 ms.
const PACKET_FRAMES: usize = 480;
/// A packet this much later than its time starts the clock again.
const MAX_LATE_NS: u64 = 100_000_000;
/// How long `ffmpeg` may take to open the file and describe its output.
const START_TIMEOUT: Duration = Duration::from_secs(5);
/// Lines of `ffmpeg` errors kept for the report of a failed decode.
const TAIL_LINES: usize = 20;
/// The most a decoded clip may hold: 128 MiB of `f32`, about 5.8 minutes of stereo.
const MAX_CLIP_BYTES: usize = 128 * 1024 * 1024;
/// A clip decode that gives no new sound for this long is ended.
const STALL: Duration = Duration::from_secs(30);

/// Opens audio files itself and every other key with `inner`.
pub struct AudioFileSessions {
    ffmpeg: Option<PathBuf>,
    assets: PathBuf,
    inner: Box<dyn AudioSessionFactory>,
}

impl std::fmt::Debug for AudioFileSessions {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("AudioFileSessions")
            .field("ffmpeg", &self.ffmpeg)
            .finish_non_exhaustive()
    }
}

impl AudioFileSessions {
    /// Files `{assets}/{sha256}`, decoded with `ffmpeg`.
    pub fn new(ffmpeg: Option<PathBuf>, assets: PathBuf, inner: Box<dyn AudioSessionFactory>) -> Self {
        Self { ffmpeg, assets, inner }
    }

    fn open_file(&self, sha256: &str, sink: AudioSink) -> Result<Box<dyn AudioSession>, LiveError> {
        let Some(ffmpeg) = self.ffmpeg.clone() else {
            return Err(failure(
                source_error_code::UNSUPPORTED,
                "ffmpeg is not installed, so audio files are not played",
            ));
        };
        let path = asset_path(&self.assets, sha256)?;
        // A reopened source still says why it failed, which would close this session at once.
        sink.set_status(LiveStatus::Starting);
        let control = Arc::new(Control::default());
        let player = Player {
            ffmpeg,
            path,
            sink,
            control: Arc::clone(&control),
        };
        let thread = thread::Builder::new()
            .name("audio-file".to_owned())
            .spawn(move || player.run())
            .map_err(|error| failure(source_error_code::DECODE_FAILED, error.to_string()))?;
        Ok(Box::new(FileSession {
            control,
            thread: Some(thread),
        }))
    }
}

impl AudioSessionFactory for AudioFileSessions {
    fn open(&self, key: &AudioKey, sink: AudioSink) -> Result<Box<dyn AudioSession>, LiveError> {
        match key {
            AudioKey::File { sha256 } => self.open_file(sha256, sink),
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

/// The file `{assets}/{sha256}`, when the digest names one. A digest is never a path.
fn asset_path(assets: &Path, sha256: &str) -> Result<PathBuf, LiveError> {
    let path = assets.join(sha256);
    if sha256.is_empty() || !sha256.bytes().all(|byte| byte.is_ascii_hexdigit()) || !path.is_file() {
        return Err(failure(
            source_error_code::ASSET_MISSING,
            "the audio file is not in the Bridge cache",
        ));
    }
    Ok(path)
}

/// The arguments that decode `path` to 48 kHz `f32` on stdout. Mono stays mono, stereo stays
/// stereo, and anything wider is folded to stereo: `-ac 2` would also lower a mono file by 3 dB.
pub(crate) fn audio_args(path: &Path, looping: bool) -> Vec<OsString> {
    let mut args: Vec<OsString> = ["-hide_banner", "-nostdin", "-nostats", "-loglevel", "info"]
        .map(OsString::from)
        .to_vec();
    if looping {
        args.extend(["-stream_loop", "-1"].map(OsString::from));
    }
    args.push("-i".into());
    args.push(path.into());
    args.extend(
        [
            "-map",
            "0:a:0",
            "-vn",
            "-sn",
            "-dn",
            "-af",
            "aformat=sample_fmts=flt:sample_rates=48000:channel_layouts=mono|stereo",
            "-f",
            "f32le",
            "pipe:1",
        ]
        .map(OsString::from),
    );
    args
}

/// The channels of the output stream line, `Stream #0:0: Audio: pcm_f32le, 48000 Hz, mono, flt, ...`.
/// `None` for any other line, for example the description of the input.
pub(crate) fn parse_output_channels(line: &str) -> Option<u16> {
    let (_, rest) = line.split_once("Audio: pcm_f32le, ")?;
    let mut fields = rest.split(", ");
    if fields.next()? != "48000 Hz" {
        return None;
    }
    match fields.next()? {
        "mono" => Some(1),
        "stereo" => Some(2),
        _ => None,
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
struct State {
    stop: bool,
    /// The running `ffmpeg`, here so that another thread can end it.
    child: Option<Child>,
}

impl State {
    fn kill(&mut self) {
        if let Some(child) = &mut self.child {
            // It may have exited already.
            let _ = child.kill();
        }
    }
}

struct FileSession {
    control: Arc<Control>,
    thread: Option<JoinHandle<()>>,
}

impl AudioSession for FileSession {}

impl Drop for FileSession {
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
            tracing::warn!("an audio file decoder thread panicked");
        }
    }
}

/// How one run of `ffmpeg` ended.
enum Run {
    /// The session closes.
    Stopped,
    /// `ffmpeg` exited cleanly after this many frames: decode again.
    Ended,
    /// `ffmpeg` could not go on.
    Failed(String),
}

/// When each packet is due: frame 0 at `origin_ns`, then 48 000 frames a second.
#[derive(Default)]
struct Pacer {
    origin_ns: Option<u64>,
    frames: u64,
}

impl Pacer {
    fn time_of(frames: u64) -> u64 {
        frames * 1_000_000_000 / u64::from(SAMPLE_RATE)
    }

    /// Time of the first frame of the next packet. The first packet ends now.
    fn start_ns(&mut self, now_ns: u64, packet_frames: u64) -> u64 {
        let origin = *self
            .origin_ns
            .get_or_insert_with(|| now_ns.saturating_sub(Self::time_of(packet_frames)));
        origin + Self::time_of(self.frames)
    }

    /// The decoder fell behind: the packet that is ready now ends now. Never a burst.
    fn restart(&mut self, now_ns: u64, packet_frames: u64) {
        self.origin_ns = Some(now_ns.saturating_sub(Self::time_of(packet_frames)));
        self.frames = 0;
    }
}

struct Player {
    ffmpeg: PathBuf,
    path: PathBuf,
    sink: AudioSink,
    control: Arc<Control>,
}

impl Player {
    fn run(self) {
        let mut pacer = Pacer::default();
        let mut writer: Option<AudioWriter> = None;
        loop {
            match self.decode(&mut pacer, &mut writer) {
                Run::Stopped => return,
                // The file is played again, and the clock goes on.
                Run::Ended => {}
                Run::Failed(message) => {
                    self.fail(&message);
                    return;
                }
            }
        }
    }

    /// Reports a failed decode. The manager closes the session and opens it again later.
    fn fail(&self, message: &str) {
        if lock(&self.control.state).stop {
            return;
        }
        self.sink.set_status(LiveStatus::Failed(failure(
            source_error_code::DECODE_FAILED,
            format!("ffmpeg cannot decode the audio: {message}"),
        )));
    }

    /// Starts `ffmpeg`, unless the session closes.
    fn spawn(&self) -> Result<(ChildStdout, ChildStderr), Run> {
        let mut command = Command::new(&self.ffmpeg);
        command
            .args(audio_args(&self.path, true))
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        child_guard::prepare_std(&mut command);
        let mut state = lock(&self.control.state);
        if state.stop {
            return Err(Run::Stopped);
        }
        let mut child = command
            .spawn()
            .map_err(|error| Run::Failed(format!("cannot start ffmpeg: {error}")))?;
        child_guard::attach_std(&child);
        let pipes = child.stdout.take().zip(child.stderr.take());
        state.child = Some(child);
        pipes.ok_or_else(|| Run::Failed("ffmpeg has no pipes".to_owned()))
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

    /// One run of `ffmpeg`, writing its packets as they come due.
    fn decode(&self, pacer: &mut Pacer, writer: &mut Option<AudioWriter>) -> Run {
        let (mut stdout, stderr) = match self.spawn() {
            Ok(pipes) => pipes,
            Err(run) => return run,
        };
        let tail = Arc::new(Mutex::new(VecDeque::new()));
        let (sender, output) = mpsc::sync_channel(1);
        let errors = {
            let tail = Arc::clone(&tail);
            thread::spawn(move || read_errors(stderr, &tail, &sender))
        };
        let finish = |frames: u64, kill: bool| {
            let clean = self.reap(kill);
            let _ = errors.join();
            if lock(&self.control.state).stop {
                Run::Stopped
            } else if clean && frames > 0 {
                Run::Ended
            } else {
                let lines = lock(&tail).iter().cloned().collect::<Vec<_>>().join("\n");
                Run::Failed(if lines.is_empty() {
                    "no sound in the file".to_owned()
                } else {
                    lines
                })
            }
        };
        let channels = match output.recv_timeout(START_TIMEOUT) {
            Ok(channels) => channels,
            Err(RecvTimeoutError::Disconnected) => return finish(0, false),
            Err(RecvTimeoutError::Timeout) => {
                lock(&tail).push_back("no output within 5 s".to_owned());
                return finish(0, true);
            }
        };
        let Some(format) = AudioFormat::new(SAMPLE_RATE, channels) else {
            return finish(0, true);
        };
        if writer.as_ref().map(AudioWriter::format) != Some(format) {
            *writer = Some(self.sink.start(format));
        }
        let Some(writer) = writer.as_mut() else {
            return finish(0, true);
        };

        let width = usize::from(channels);
        let mut bytes = vec![0_u8; PACKET_FRAMES * width * 4];
        let mut samples = vec![0.0_f32; PACKET_FRAMES * width];
        let mut frames = 0_u64;
        let mut announced = false;
        loop {
            let filled = read_packet(&mut stdout, &mut bytes);
            let packet = filled / (width * 4);
            if packet == 0 {
                break;
            }
            for (sample, raw) in samples.iter_mut().zip(bytes[..packet * width * 4].as_chunks::<4>().0) {
                *sample = f32::from_le_bytes(*raw);
            }
            let packet_frames = packet as u64;
            let start = pacer.start_ns(MediaClock::now_ns(), packet_frames);
            let end = start + Pacer::time_of(packet_frames);
            if !self.wait_until(end) {
                break;
            }
            let now = MediaClock::now_ns();
            let mut late = false;
            let mut captured = start;
            if now > end + MAX_LATE_NS {
                pacer.restart(now, packet_frames);
                captured = pacer.start_ns(now, packet_frames);
                late = true;
            }
            writer.write(&samples[..packet * width], Some(captured));
            if late {
                writer.mark_discontinuity();
            }
            pacer.frames += packet_frames;
            frames += packet_frames;
            if !announced {
                self.sink.set_status(LiveStatus::Live);
                announced = true;
            }
        }
        let stopped = lock(&self.control.state).stop;
        finish(frames, stopped)
    }

    /// Waits until `due_ns` on the media clock. `false` when the session closes first.
    fn wait_until(&self, due_ns: u64) -> bool {
        let mut state = lock(&self.control.state);
        loop {
            if state.stop {
                return false;
            }
            let now = MediaClock::now_ns();
            if now >= due_ns {
                return true;
            }
            state = self
                .control
                .changed
                .wait_timeout(state, Duration::from_nanos(due_ns - now))
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
    }
}

/// Fills `buffer` from the pipe. Fewer bytes than its length mean the end of the stream.
fn read_packet(stdout: &mut ChildStdout, buffer: &mut [u8]) -> usize {
    let mut filled = 0;
    while filled < buffer.len() {
        match stdout.read(&mut buffer[filled..]) {
            Ok(0) => break,
            Ok(count) => filled += count,
            Err(error) if error.kind() == ErrorKind::Interrupted => {}
            // A broken pipe is the end too.
            Err(_) => break,
        }
    }
    filled
}

/// Keeps the last lines of `ffmpeg`'s errors and sends the channels of its output.
fn read_errors(stderr: ChildStderr, tail: &Mutex<VecDeque<String>>, output: &mpsc::SyncSender<u16>) {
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
            && let Some(channels) = parse_output_channels(&text)
        {
            // The receiver is gone when the run already ended.
            let _ = output.send(channels);
            sent = true;
        }
        let mut tail = lock(tail);
        if tail.len() == TAIL_LINES {
            tail.pop_front();
        }
        tail.push_back(text);
    }
}

/// A running `ffmpeg` that `cancel` and the watchdog can end.
type Shared = Arc<Mutex<Option<Child>>>;

/// Decodes whole audio files for the overlay sounds: no loop, to the end of the file.
///
/// It stops at 128 MiB of samples and ends `ffmpeg` after 30 s without new sound. [`cancel`]
/// ends the decodes in progress and every later one.
///
/// [`cancel`]: ClipLoader::cancel
#[derive(Debug)]
pub struct AudioClips {
    ffmpeg: PathBuf,
    assets: PathBuf,
    max_bytes: usize,
    stall: Duration,
    cancelled: AtomicBool,
    running: Mutex<Vec<Shared>>,
}

impl AudioClips {
    /// Clips from the files `{assets}/{sha256}`, decoded with `ffmpeg`.
    pub fn new(ffmpeg: PathBuf, assets: PathBuf) -> Self {
        Self {
            ffmpeg,
            assets,
            max_bytes: MAX_CLIP_BYTES,
            stall: STALL,
            cancelled: AtomicBool::new(false),
            running: Mutex::new(Vec::new()),
        }
    }

    /// Other limits than 128 MiB and 30 s, for tests.
    #[must_use]
    pub fn with_limits(mut self, max_bytes: usize, stall: Duration) -> Self {
        self.max_bytes = max_bytes;
        self.stall = stall;
        self
    }

    fn decode(&self, path: &Path) -> Result<AudioClip, LiveError> {
        let mut command = Command::new(&self.ffmpeg);
        command
            .args(audio_args(path, false))
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        child_guard::prepare_std(&mut command);
        let child: Shared = Arc::new(Mutex::new(None));
        // The child is registered under the lock `cancel` takes, so a cancel cannot miss it.
        let (mut stdout, stderr) = {
            let mut running = lock(&self.running);
            if self.cancelled.load(Ordering::SeqCst) {
                return Err(failure(source_error_code::DECODE_FAILED, "the decode was cancelled"));
            }
            let mut spawned = command.spawn().map_err(|error| {
                failure(
                    source_error_code::DECODE_FAILED,
                    format!("cannot start ffmpeg: {error}"),
                )
            })?;
            child_guard::attach_std(&spawned);
            let pipes = spawned.stdout.take().zip(spawned.stderr.take());
            *lock(&child) = Some(spawned);
            running.push(Arc::clone(&child));
            pipes.ok_or_else(|| failure(source_error_code::DECODE_FAILED, "ffmpeg has no pipes"))?
        };
        let result = self.read(&child, &mut stdout, stderr);
        // Whatever happened, no process is left, and nobody can cancel a finished decode.
        let status = {
            let mut slot = lock(&child);
            if result.is_err()
                && let Some(process) = slot.as_mut()
            {
                let _ = process.kill();
            }
            slot.take()
        };
        let clean = status.is_some_and(|mut process| process.wait().is_ok_and(|status| status.success()));
        lock(&self.running).retain(|other| !Arc::ptr_eq(other, &child));
        let (channels, samples, tail) = result?;
        if self.cancelled.load(Ordering::SeqCst) {
            return Err(failure(source_error_code::DECODE_FAILED, "the decode was cancelled"));
        }
        if !clean || samples.len() < usize::from(channels) {
            let report = if tail.is_empty() {
                "no sound in the file".to_owned()
            } else {
                tail
            };
            return Err(failure(
                source_error_code::DECODE_FAILED,
                format!("ffmpeg cannot decode the audio: {report}"),
            ));
        }
        let whole = samples.len() / usize::from(channels) * usize::from(channels);
        let mut samples = samples;
        samples.truncate(whole);
        Ok(AudioClip {
            channels: usize::from(channels),
            samples: samples.into(),
        })
    }

    /// Reads the sound to its end. Returns the channels, the samples, and the last lines of
    /// `ffmpeg`'s errors.
    fn read(
        &self,
        child: &Shared,
        stdout: &mut ChildStdout,
        stderr: ChildStderr,
    ) -> Result<(u16, Vec<f32>, String), LiveError> {
        let tail = Arc::new(Mutex::new(VecDeque::new()));
        let (sender, output) = mpsc::sync_channel(1);
        let errors = {
            let tail = Arc::clone(&tail);
            thread::spawn(move || read_errors(stderr, &tail, &sender))
        };
        // The watchdog ends `ffmpeg` when it gives no sound for the stall time.
        let progress = Arc::new(Mutex::new(Instant::now()));
        let (done, watch) = mpsc::channel::<()>();
        let watchdog = {
            let (child, progress, stall) = (Arc::clone(child), Arc::clone(&progress), self.stall);
            thread::spawn(move || {
                let nap = (stall / 4).clamp(Duration::from_millis(5), Duration::from_millis(250));
                while let Err(RecvTimeoutError::Timeout) = watch.recv_timeout(nap) {
                    if lock(&progress).elapsed() >= stall {
                        if let Some(process) = lock(&child).as_mut() {
                            let _ = process.kill();
                        }
                        return;
                    }
                }
            })
        };
        let mut samples: Vec<f32> = Vec::new();
        let mut buffer = vec![0_u8; 64 * 1024];
        // The bytes of a sample that a read ended in the middle of.
        let mut rest: Vec<u8> = Vec::with_capacity(4);
        let mut too_long = false;
        loop {
            let count = match stdout.read(&mut buffer) {
                Ok(0) | Err(_) => break,
                Ok(count) => count,
            };
            *lock(&progress) = Instant::now();
            rest.extend_from_slice(&buffer[..count]);
            let whole = rest.len() / 4 * 4;
            if (samples.len() + whole / 4) * 4 > self.max_bytes {
                too_long = true;
                break;
            }
            samples.extend(
                rest[..whole]
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .map(|raw| f32::from_le_bytes(*raw))
                    // A file that decodes to NaN would silence the whole program.
                    .map(|sample| if sample.is_finite() { sample } else { 0.0 }),
            );
            rest.drain(..whole);
        }
        let stalled = lock(&progress).elapsed() >= self.stall;
        drop(done);
        let _ = watchdog.join();
        if too_long || stalled {
            if let Some(process) = lock(child).as_mut() {
                let _ = process.kill();
            }
            let _ = errors.join();
            let message = if too_long {
                format!(
                    "the sound is longer than {} MiB of samples",
                    self.max_bytes / (1024 * 1024)
                )
            } else {
                "ffmpeg gave no sound for too long".to_owned()
            };
            return Err(failure(source_error_code::DECODE_FAILED, message));
        }
        // The stream ended: `ffmpeg` exits by itself, or it was killed and its pipe closed.
        let channels = output.recv_timeout(START_TIMEOUT);
        let _ = errors.join();
        let report = lock(&tail).iter().cloned().collect::<Vec<_>>().join("\n");
        match channels {
            Ok(channels) => Ok((channels, samples, report)),
            Err(_) => Err(failure(
                source_error_code::DECODE_FAILED,
                format!("ffmpeg cannot decode the audio: {report}"),
            )),
        }
    }
}

impl ClipLoader for AudioClips {
    fn load(&self, sha256: &str) -> Result<AudioClip, LiveError> {
        let path = asset_path(&self.assets, sha256)?;
        self.decode(&path)
    }

    fn cancel(&self) {
        let running = lock(&self.running);
        self.cancelled.store(true, Ordering::SeqCst);
        for child in running.iter() {
            if let Some(process) = lock(child).as_mut() {
                let _ = process.kill();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strings(args: &[OsString]) -> Vec<&str> {
        args.iter().map(|arg| arg.to_str().expect("utf-8")).collect()
    }

    #[test]
    fn the_arguments_keep_mono_mono_and_loop_on_request() {
        let path = Path::new("/cache/abc");
        let once = audio_args(path, false);
        let once = strings(&once);
        assert_eq!(
            once,
            [
                "-hide_banner",
                "-nostdin",
                "-nostats",
                "-loglevel",
                "info",
                "-i",
                "/cache/abc",
                "-map",
                "0:a:0",
                "-vn",
                "-sn",
                "-dn",
                "-af",
                "aformat=sample_fmts=flt:sample_rates=48000:channel_layouts=mono|stereo",
                "-f",
                "f32le",
                "pipe:1",
            ]
        );
        assert!(!once.contains(&"-ac"), "-ac 2 would lower a mono file by 3 dB");
        let looped = audio_args(path, true);
        let looped = strings(&looped);
        let at = looped.iter().position(|arg| *arg == "-stream_loop").expect("loop");
        assert_eq!(looped[at + 1], "-1");
        assert!(at < looped.iter().position(|arg| *arg == "-i").expect("input"));
    }

    #[test]
    fn the_output_line_gives_the_channels() {
        let line = |layout: &str| format!("  Stream #0:0: Audio: pcm_f32le, 48000 Hz, {layout}, flt, 1536 kb/s");
        assert_eq!(parse_output_channels(&line("mono")), Some(1));
        assert_eq!(parse_output_channels(&line("stereo")), Some(2));
        assert_eq!(parse_output_channels(&line("5.1")), None);
        assert_eq!(
            parse_output_channels("  Stream #0:0: Audio: pcm_f32le, 44100 Hz, mono, flt, 1411 kb/s"),
            None
        );
    }

    #[test]
    fn the_input_line_and_garbage_give_nothing() {
        for line in [
            "  Stream #0:0: Audio: mp3, 44100 Hz, stereo, fltp, 128 kb/s",
            "  Stream #0:0: Audio: pcm_s16le ([1][0][0][0] / 0x0001), 48000 Hz, mono, s16, 768 kb/s",
            "Audio: pcm_f32le, ",
            "",
            "Output #0, f32le, to 'pipe:1':",
        ] {
            assert_eq!(parse_output_channels(line), None, "{line}");
        }
    }

    #[test]
    fn a_packet_that_is_late_starts_the_clock_again() {
        let mut pacer = Pacer::default();
        assert_eq!(
            pacer.start_ns(1_000_000_000, 480),
            990_000_000,
            "the first packet ends now"
        );
        pacer.frames += 480;
        assert_eq!(pacer.start_ns(1_005_000_000, 480), 1_000_000_000);
        pacer.restart(5_000_000_000, 480);
        assert_eq!(pacer.start_ns(5_000_000_000, 480), 4_990_000_000);
    }
}
