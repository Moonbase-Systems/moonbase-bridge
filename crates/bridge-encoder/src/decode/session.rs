//! Video sessions of the source manager: one `ffmpeg` decoder for each video that plays.
//!
//! Each session has a thread that starts `ffmpeg`, reads one frame at a time, and publishes it
//! when it is due. `ffmpeg` runs as fast as the pipe lets it, so not reading pauses it.

use std::collections::{HashMap, VecDeque};
use std::io::{BufRead, BufReader, Read};
use std::path::PathBuf;
use std::process::{Child, ChildStderr, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use bridge_contract::source_error_code;
use bridge_platform::{
    AudioFormat, AudioWriter, CapturePath, CpuReason, FilmAction, FilmHold, FilmRun, FilmShared, FramePixels,
    LiveError, LiveSink, LiveStatus, MediaClock, PixelFormat, Plane, Session, SessionFactory, SessionKey, TickHint,
    VideoFrame, VideoKey, VisualSounds,
};

use super::args::{decode_args_for, streams_loop};
use super::avi::{AviReader, Chunk};
use super::pace::{PlayClock, align, correction, on_grid};
use super::period::{Measurement, Outcome};
use super::probe::{OutputStream, ProbedInput, parse_input, parse_output_sound, parse_output_stream};
use super::sound::{PACKET_FRAMES, SAMPLE_RATE, SoundQueue, frames_at, nanos_of};
use crate::child_guard;

/// How long `ffmpeg` may take to read a file or to start writing frames.
const START_TIMEOUT: Duration = Duration::from_secs(5);
/// Lines of `ffmpeg` errors kept for the report of a failed decode.
const TAIL_LINES: usize = 20;
/// Videos whose position is remembered after their decoder closed.
const REMEMBERED: usize = 64;
/// Packets of silence after the faded one when the sound of a run stops. The compensator of the mix
/// leaves up to a block unread in the ring, so what stays there must be silence, not the end of the
/// sound.
const TAIL_SILENCE_PACKETS: u64 = 2;
/// How far before its end a finished video is opened again to get its last frame back.
const SEEK_BACK: Duration = Duration::from_secs(1);
/// No picture is larger than this on a side.
const MAX_SIDE: u32 = 16_384;
/// Pictures the reader of a decode with sound holds ahead of the one on screen.
const PICTURE_QUEUE: usize = 4;
/// A decode with sound starts with this much sound in the queue, or with [`START_FRAMES`] pictures,
/// or with the end of the file.
const START_SOUND_FRAMES: u64 = 2880;
/// See [`START_SOUND_FRAMES`].
const START_FRAMES: usize = 3;
/// A packet this much later than its time was missed because the thread was starved: the sound
/// goes on from where it is now.
const MAX_LATE_NS: u64 = 100_000_000;
/// A picture that is late is dropped, while the sound is on time, at most this many times in a
/// row. A decoder that cannot keep up must not freeze the picture: after this the clock is
/// delayed, as it is without sound.
const MAX_DROPPED_IN_A_ROW: u32 = 8;
/// How long a thread of a decode with sound sleeps at most before it looks at the run again.
const LOOK_EVERY: Duration = Duration::from_millis(10);
/// A film that loops gets its period measured after this much of its sound played, so that the
/// measurement never competes with the start of the film for the processor.
const MEASURE_AFTER_FRAMES: u64 = 14_400;
/// More than the length a file prints is ever off by (a tenth of a second in the files tried).
const LENGTH_MARGIN: Duration = Duration::from_millis(200);
/// The last part of a wait for a time is slept without the condvar. A condvar wait on Windows wakes
/// up to one timer tick (15.6 ms) late, while `thread::sleep` uses a high-resolution timer. So the
/// far part of a wait is the condvar's, and what is left within this much of the time is slept. A
/// thread in that sleep does not hear a stop, a pause or a restart: it hears it at the end of the
/// sleep, so the stop is at most this late.
const PRECISE_TAIL: Duration = Duration::from_millis(20);

/// Opens video files itself and every other session with `inner`.
pub struct VideoSessions {
    ffmpeg: Option<PathBuf>,
    inner: Box<dyn SessionFactory>,
    library: Arc<Library>,
    sounds: Option<VisualSounds>,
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
    /// `ticks` holds the time the newest Program tick was due, and the time between ticks, so
    /// frames are published between two ticks, and between the same two again after the renderer's
    /// clock restarts.
    pub fn new(ffmpeg: Option<PathBuf>, assets: PathBuf, inner: Box<dyn SessionFactory>, ticks: Arc<TickHint>) -> Self {
        Self {
            ffmpeg,
            inner,
            library: Arc::new(Library {
                assets,
                ticks,
                seq: AtomicU64::new(1),
                probes: Mutex::default(),
                periods: Mutex::default(),
                positions: Mutex::default(),
            }),
            sounds: None,
        }
    }

    /// Decodes the sound of videos whose key asks for it (`VideoKey::sound`) and writes it to the
    /// sinks registered in `sounds`. Without this, every video plays without sound.
    #[must_use]
    pub fn with_sounds(mut self, sounds: VisualSounds) -> Self {
        self.sounds = Some(sounds);
        self
    }

    fn open_video(&self, key: &VideoKey, sink: LiveSink) -> Result<Box<dyn Session>, LiveError> {
        let Some(ffmpeg) = self.ffmpeg.clone() else {
            return Err(failure(
                source_error_code::UNSUPPORTED,
                "ffmpeg is not installed, so video files are not drawn",
            ));
        };
        // The scene preview's copy of a film never has anything to do with the mix.
        let sounds = if key.preview { None } else { self.sounds.clone() };
        let path = self.library.assets.join(&key.sha256);
        if !path.is_file() {
            let error = failure(
                source_error_code::ASSET_MISSING,
                "the video file is not in the Bridge cache",
            );
            tell_the_mix(sounds.as_ref(), key, &error);
            return Err(error);
        }
        // A reopened source still says why it failed, which would close this session at once.
        sink.set_status(LiveStatus::Starting);
        sink.set_path(CapturePath::Cpu(CpuReason::DeviceMemory));
        let control = Arc::new(Control::default());
        let film = Arc::clone(sink.film());
        let player = Player {
            ffmpeg,
            path,
            key: key.clone(),
            sink,
            library: Arc::clone(&self.library),
            control: Arc::clone(&control),
            sounds,
            sound_out: Mutex::new(None),
            measurement: Mutex::new(None),
            covered: AtomicBool::new(false),
        };
        let thread = thread::Builder::new()
            .name("video".to_owned())
            .spawn(move || player.run())
            .map_err(|error| failure(source_error_code::DECODE_FAILED, error.to_string()))?;
        Ok(Box::new(VideoSession {
            control,
            film,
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

/// The mix reads the sound of this film and reports a failed decoder to Studio, also when the
/// renderer sleeps: it hears of the failure on the sink of its sound.
fn tell_the_mix(sounds: Option<&VisualSounds>, key: &VideoKey, error: &LiveError) {
    if let Some(target) = sounds.and_then(|sounds| sounds.target(key)) {
        target.sink.set_status(LiveStatus::Failed(error.clone()));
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
    ticks: Arc<TickHint>,
    /// Frame numbers, unique over all runs: the renderer uploads when it sees a new one.
    seq: AtomicU64,
    /// What each file is, by digest.
    probes: Mutex<HashMap<String, ProbedInput>>,
    /// How long each file takes to come round when `ffmpeg` loops it, by digest.
    periods: Mutex<HashMap<String, PeriodState>>,
    /// Where each video stopped, the newest last.
    positions: Mutex<Vec<(VideoKey, Position)>>,
}

/// What is known about the loop period of a file.
#[derive(Debug, Clone, Copy)]
enum PeriodState {
    /// A session measures it now.
    Measuring,
    /// Measured.
    Known(Duration),
    /// It could not be measured, and another try would not do better.
    Failed,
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
    /// Where the film of `key` stopped. The sound of the key does not matter: turning it on or off
    /// opens another session of the same film.
    fn position(&self, key: &VideoKey) -> Option<Position> {
        // The scene preview's copy starts where the film of Program would go on.
        let film = key.program().film();
        lock(&self.positions)
            .iter()
            .find(|(other, _)| *other == film)
            .map(|(_, position)| *position)
    }

    fn remember(&self, key: &VideoKey, position: Option<Position>) {
        // The scene preview's copy never moves the place of a film.
        if key.preview {
            return;
        }
        let key = &key.film();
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
    /// What the operator did to the film, read when the clock must run or not.
    film: Arc<FilmShared>,
    restart_on_activate: bool,
    thread: Option<JoinHandle<()>>,
}

impl VideoSession {
    /// The clock runs only while somebody shows the film and the operator does not hold it.
    fn sync_clock(&self, state: &mut State) {
        let paused = state.idle || self.film.hold().is_some();
        let now = MediaClock::now_ns();
        if let Some(clock) = &mut state.clock {
            if paused {
                clock.pause(now);
            } else {
                clock.resume(now);
            }
        }
    }
}

impl Session for VideoSession {
    fn consumers_changed(&self, count: usize) {
        let mut state = lock(&self.control.state);
        if count == 0 {
            state.idle = true;
            self.sync_clock(&mut state);
        } else if std::mem::take(&mut state.idle) {
            if self.restart_on_activate {
                state.restart = true;
                if !state.probing {
                    state.kill();
                }
            } else {
                // A held film stays held: the consumers are not the operator.
                self.sync_clock(&mut state);
            }
        }
        drop(state);
        self.control.changed.notify_all();
    }

    fn film(&self, action: FilmAction) {
        let mut state = lock(&self.control.state);
        match action {
            // The hold is in the cell. The clock follows it, and nothing else changes.
            FilmAction::Play | FilmAction::Pause => self.sync_clock(&mut state),
            // A new run reads the hold when its clock starts: held, it shows the first frame and
            // waits there with `ffmpeg` and the sound ready.
            FilmAction::Stop | FilmAction::Restart => {
                state.restart = true;
                if !state.probing {
                    state.kill();
                }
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
    /// Where the sound of this key goes, when the session plays sound at all.
    sounds: Option<VisualSounds>,
    /// The ring the sound goes into. It stays over runs, like the one of an audio file.
    sound_out: Mutex<Option<SoundOut>>,
    /// The measurement of the loop period that this session runs, if it does. Dropping it ends
    /// `ffmpeg`, so the measurement never outlives the session.
    measurement: Mutex<Option<Measurement>>,
    /// The sink already shows the picture where this session starts (the manager seeded it with the
    /// last picture of the film, and the film starts from its saved place). The first picture of the
    /// run is then not published when the film is paused: it is that picture again, rounded to
    /// the clip's pictures, and it would replace one that is on the screen already.
    covered: AtomicBool,
}

/// The next step of a wait.
#[derive(Debug, PartialEq, Eq)]
enum WaitStep {
    /// Wait on the condvar for this long, which a change of state ends at once.
    Condvar(Duration),
    /// Sleep this long, to the time.
    Sleep(Duration),
}

/// What to do first to wait `wait`: the far part is the condvar's, and only the last
/// [`PRECISE_TAIL`] before the time is slept.
fn wait_step(wait: Duration) -> WaitStep {
    if wait > PRECISE_TAIL {
        WaitStep::Condvar(wait.saturating_sub(PRECISE_TAIL))
    } else {
        WaitStep::Sleep(wait)
    }
}

/// A ring of the mixer that this decoder writes into.
struct SoundOut {
    /// Which registration of the key the ring belongs to.
    generation: u64,
    sink: bridge_platform::AudioSink,
    writer: AudioWriter,
    /// The status is `Live` since the first packet.
    announced: bool,
}

/// What the thread that reads the pipe and the thread that plays share, for one run.
struct SoundShared {
    queue: Mutex<SoundQueue>,
    /// The reader has read the stream to its end.
    ended: AtomicBool,
    /// The reader stopped at something that is not a stream of `ffmpeg`.
    broken: AtomicBool,
}

/// What the stream of a decode with sound looks like.
struct Described {
    output: OutputStream,
    /// Channels of the sound stream. Only asked for with sound.
    channels: Option<u16>,
}

/// What [`Player::wait_due`] decides about a picture.
enum Due {
    /// Show it, stamped with this time.
    At(u64),
    /// It is late and the sound is not: drop it and go on with the next.
    Drop,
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
        let saved = self.library.position(&self.key).filter(|_| self.key.autoplay);
        let mut position = saved.unwrap_or_default();
        // A stop or a restart of a film nobody had open: it starts at the first frame.
        let from_start = self.film().take_from_start();
        if from_start {
            position = Position::default();
            self.save(position);
        }
        self.covered.store(saved.is_some() && !from_start, Ordering::Release);
        loop {
            self.film().set_ended(position.ended);
            let seek = if position.ended {
                position.offset.saturating_sub(SEEK_BACK)
            } else {
                position.offset
            };
            let run = self.decode(&input, seek, &mut position);
            // Whatever ended the run, the next one does not start from what the sink shows.
            self.covered.store(false, Ordering::Release);
            match run {
                Run::Stopped => break,
                Run::Restart => {
                    lock(&self.control.state).restart = false;
                    position = Position::default();
                    self.save(position);
                    self.film().set_ended(false);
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
                    self.save(position);
                }
                Run::Ended { .. } => {
                    position.ended = true;
                    self.save(position);
                    // Reported without a lock or a wait: the manager reads it.
                    self.film().set_ended(true);
                    if !self.hold() {
                        break;
                    }
                    position = Position::default();
                    self.save(position);
                    self.film().set_ended(false);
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
        // The place is saved as the film plays, so that a session that opens meanwhile goes on
        // from it, and one that closes late does not move the film back. A film that restarts on
        // activation is not shared between sessions: it is saved when its session closes.
        if self.key.restart_on_activate {
            let forget = lock(&self.control.state).idle;
            self.library.remember(&self.key, (!forget).then_some(position));
        } else if lock(&self.control.state).restart {
            // A restart nobody took before the session closed: the film starts over.
            self.save(Position::default());
        }
    }

    /// Saves where the film is, as the newest news of it. The last writer wins.
    fn save(&self, position: Position) {
        if !self.key.restart_on_activate {
            self.library.remember(&self.key, Some(position));
        }
    }

    /// What the operator did to this film.
    fn film(&self) -> &FilmShared {
        self.sink.film()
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
        let error = failure(
            source_error_code::DECODE_FAILED,
            format!("ffmpeg cannot decode the video: {message}"),
        );
        tell_the_mix(self.sounds.as_ref(), &self.key, &error);
        self.sink.set_status(LiveStatus::Failed(error));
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
        // Sound plays while the video plays: not for the last frame of one that ended, and not for
        // one that holds its first frame.
        let with_sound =
            self.sounds.is_some() && self.key.sound && self.key.autoplay && !position.ended && input.has_audio;
        let mut command = Command::new(&self.ffmpeg);
        command.args(decode_args_for(
            &self.path,
            &self.key,
            seek,
            alpha,
            input.decoder(),
            with_sound,
        ));
        let Spawned { mut stdout, stderr } = match self.spawn(&mut command, false) {
            Ok(spawned) => spawned,
            Err(run) => return run,
        };
        let tail = Arc::new(Mutex::new(VecDeque::new()));
        let (sender, output) = mpsc::sync_channel(1);
        let errors = {
            let tail = Arc::clone(&tail);
            thread::spawn(move || read_errors(stderr, &tail, &sender, with_sound))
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
        let Described { output, channels } = match output.recv_timeout(START_TIMEOUT) {
            Ok(described) => described,
            Err(RecvTimeoutError::Disconnected) => return without_output(finish(0, false), seek),
            Err(RecvTimeoutError::Timeout) => {
                lock(&tail).push_back("no picture within 5 s".to_owned());
                return finish(0, true);
            }
        };
        let Some(length) = frame_length(output, alpha) else {
            lock(&tail).push_back(format!("a picture of {}x{}", output.width, output.height));
            return finish(0, true);
        };
        if with_sound {
            let Some(format) = channels.and_then(|channels| AudioFormat::new(SAMPLE_RATE, channels)) else {
                lock(&tail).push_back("no sound stream in the output".to_owned());
                return finish(0, true);
            };
            let decode = SoundDecode {
                input,
                seek,
                output,
                alpha,
                length,
                format,
            };
            return self.decode_with_sound(&decode, stdout, &tail, position, finish);
        }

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
                self.show(
                    output,
                    alpha,
                    std::mem::replace(&mut data, vec![0; length]),
                    due,
                    frames,
                );
                position.offset = self.offset(input, seek, frames, None);
                self.save(*position);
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
            position.offset = self.offset(input, seek, frames - 1, None);
            self.save(*position);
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
        match self.wait_due(n, None)? {
            Due::At(time) => Some(time),
            // Only a run with sound drops pictures.
            Due::Drop => None,
        }
    }

    /// Waits until frame `n` of the run is due. `None` when the run must end first. The first
    /// frame starts the clock.
    ///
    /// A frame more than two periods late means the decoder fell behind. Without sound the clock
    /// goes on from now. With sound (`sound`) the clock, which the sound follows, stays and the
    /// frame is dropped, as long as the sound is on time and fewer than [`MAX_DROPPED_IN_A_ROW`]
    /// frames went before it.
    fn wait_due(&self, n: u64, sound: Option<&Dropping<'_>>) -> Option<Due> {
        let period = u64::try_from(self.key.fps.frame_time(1).as_nanos()).unwrap_or(u64::MAX);
        let mut state = lock(&self.control.state);
        if state.clock.is_none() {
            let now = MediaClock::now_ns();
            let origin = match self.grid(period) {
                Some(tick) => align(now, tick.planned_ns, tick.period_ns),
                None => now,
            };
            let mut clock = PlayClock::new(origin, self.key.fps);
            if state.idle || self.film().hold().is_some() {
                clock.pause(now);
            }
            state.clock = Some(clock);
            // The sound of the run waits for the clock.
            self.control.changed.notify_all();
        }
        loop {
            if state.interrupted() {
                return None;
            }
            let now = MediaClock::now_ns();
            let idle = state.idle;
            let held = self.film().hold().is_some();
            // The first picture of a run is shown at once even when the film is held: a stop shows
            // the first frame and a film opened held shows where it stands. Only the next ones wait.
            if n == 0 && held && !idle {
                return Some(Due::At(now));
            }
            let clock = state.clock.as_mut()?;
            let wait = if idle || held {
                None
            } else {
                let due = clock.due(n);
                if now >= due {
                    let late = now - due;
                    if late <= period.saturating_mul(2) {
                        return Some(Due::At(due));
                    }
                    if let Some(dropping) = sound
                        && dropping.in_a_row < MAX_DROPPED_IN_A_ROW
                        && lock(&dropping.shared.queue).ahead_of(frames_at(now.saturating_sub(clock.at(0))))
                            >= PACKET_FRAMES as u64
                    {
                        return Some(Due::Drop);
                    }
                    // The decoder fell behind: go on from here instead of rushing.
                    clock.delay(late);
                    return Some(Due::At(now));
                }
                // The renderer's clock may have restarted, or the run was paused or delayed: the
                // picture is brought back to its phase while it waits, never while it is late,
                // so a decoder that cannot keep up is not pulled back and forth.
                if let Some(delta) = correction(clock.at(0), self.library.ticks.get(), period) {
                    clock.retime(delta);
                    // The sound follows the clock.
                    self.control.changed.notify_all();
                    continue;
                }
                Some(Duration::from_nanos(due - now))
            };
            state = match wait {
                Some(wait) => self.wait_near(state, wait),
                None => self.control.changed.wait(state).unwrap_or_else(PoisonError::into_inner),
            };
        }
    }

    /// The newest tick, when the frames of this clip sit on the grid of the ticks.
    fn grid(&self, period: u64) -> Option<bridge_platform::Tick> {
        self.library.ticks.get().filter(|tick| on_grid(period, tick.period_ns))
    }

    /// Waits for `wait`: on the condvar while the time is far away, and then by `thread::sleep`,
    /// which is precise ([`PRECISE_TAIL`]), with the lock released.
    fn wait_near<'a>(&'a self, state: MutexGuard<'a, State>, wait: Duration) -> MutexGuard<'a, State> {
        match wait_step(wait) {
            WaitStep::Condvar(part) => {
                self.control
                    .changed
                    .wait_timeout(state, part)
                    .unwrap_or_else(PoisonError::into_inner)
                    .0
            }
            WaitStep::Sleep(part) => {
                drop(state);
                thread::sleep(part);
                lock(&self.control.state)
            }
        }
    }

    /// Where in the file frame `n` of a run from `seek` is. `period` is how long `ffmpeg` takes
    /// to loop a film with its sound, when it is known: the length the file prints is off by
    /// milliseconds, which adds up over the loops.
    fn offset(&self, input: &ProbedInput, seek: Duration, n: u64, period: Option<Duration>) -> Duration {
        let played = self.key.fps.frame_time(n).as_nanos() * u128::from(self.key.rate_milli) / 1000;
        let offset = seek + Duration::from_nanos(u64::try_from(played).unwrap_or(u64::MAX));
        if !streams_loop(&self.key, seek) {
            return offset;
        }
        match period.or(input.duration).map(|duration| duration.as_nanos()) {
            Some(duration) if duration > 0 => {
                Duration::from_nanos(u64::try_from(offset.as_nanos() % duration).unwrap_or(0))
            }
            // Without a length there is no telling where the loop is.
            _ => Duration::ZERO,
        }
    }

    /// How long `ffmpeg` takes to loop this film with its sound, once it is measured.
    fn measured_period(&self) -> Option<Duration> {
        match lock(&self.library.periods).get(&self.key.sha256) {
            Some(PeriodState::Known(period)) => Some(*period),
            _ => None,
        }
    }

    /// Measures the loop period of this film in the background, unless it is known, failed, or
    /// measured by another session. Returns the period when it is known.
    fn period_or_measure(&self) -> Option<Duration> {
        let mut periods = lock(&self.library.periods);
        match periods.get(&self.key.sha256) {
            Some(PeriodState::Known(period)) => return Some(*period),
            Some(PeriodState::Failed | PeriodState::Measuring) => return None,
            None => {}
        }
        let library = Arc::clone(&self.library);
        let digest = self.key.sha256.clone();
        periods.insert(digest.clone(), PeriodState::Measuring);
        drop(periods);
        let measurement = Measurement::start(self.ffmpeg.clone(), &self.path, move |outcome| {
            let mut periods = lock(&library.periods);
            match outcome {
                Outcome::Measured(period) => {
                    periods.insert(digest, PeriodState::Known(period));
                }
                Outcome::Failed => {
                    tracing::warn!("the loop period of a film could not be measured, so it has no position");
                    periods.insert(digest, PeriodState::Failed);
                }
                // The session closed first: another one may try.
                Outcome::Cancelled => {
                    periods.remove(&digest);
                }
            }
        });
        *lock(&self.measurement) = Some(measurement);
        None
    }

    /// Where the sound of this film is in the film, for the packet at `pos` that starts at
    /// `start_ns`. `from_ns` is the first sound of the stretch the packet belongs to.
    fn film_run(&self, film: &FilmPlan, pos: u64, start_ns: u64, from_ns: u64) -> Option<FilmRun> {
        let period = if film.loops {
            let period = if pos >= MEASURE_AFTER_FRAMES {
                self.period_or_measure()
            } else {
                self.measured_period()
            };
            match period {
                Some(period) => Some(u64::try_from(period.as_nanos()).ok()?),
                // The first loop needs no period: nothing has come round yet. After it a loop
                // without a period has no position, because the file's own length is off.
                None if u128::from(nanos_of(pos)) < film.first_loop.as_nanos() => None,
                None => return None,
            }
        } else {
            None
        };
        Some(FilmRun {
            start_ns: start_ns.checked_sub(nanos_of(pos))?,
            seek_ns: u64::try_from(film.seek.as_nanos()).ok()?,
            period_ns: period,
            from_ns,
            to_ns: start_ns.saturating_add(nanos_of(PACKET_FRAMES as u64)),
        })
    }

    /// Says that the sound is not a stretch of the film any more.
    fn clear_film(&self) {
        if let Some(out) = lock(&self.sound_out).as_ref() {
            out.sink.film_clock().clear();
        }
    }

    /// Publishes picture `n` of a run, unless it is the first one and the sink shows it already.
    fn show(&self, output: OutputStream, alpha: bool, data: Vec<u8>, due: u64, n: u64) {
        let covered = n == 0
            && self.covered.swap(false, Ordering::AcqRel)
            && self.film().hold() == Some(FilmHold::Paused)
            && self.sink.has_frame();
        if covered {
            self.sink.set_status(LiveStatus::Live);
        } else {
            self.publish(output, alpha, data, due);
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

impl SoundShared {
    /// Whether at least `frames` of sound are here.
    fn holds(&self, frames: u64) -> bool {
        lock(&self.queue).ahead_of(0) >= frames
    }
}

/// What a late picture is judged against: the sound of the run.
struct Dropping<'a> {
    shared: &'a SoundShared,
    /// Pictures dropped just before this one.
    in_a_row: u32,
}

/// What a run says about where its sound is in the film.
struct FilmPlan {
    /// Where in the file the run started.
    seek: Duration,
    /// `ffmpeg` loops the film itself: the position wraps at the period.
    loops: bool,
    /// How much of the run is surely the first loop, by the length the file prints.
    first_loop: Duration,
}

/// Clears the film clock of a session when the thread that plays its sound ends, however it ends.
struct ClearOnExit<'a>(&'a Player);

impl Drop for ClearOnExit<'_> {
    fn drop(&mut self) {
        self.0.clear_film();
    }
}

/// What the run of a decode with sound needs besides the pipe.
struct SoundDecode<'a> {
    input: &'a ProbedInput,
    seek: Duration,
    output: OutputStream,
    alpha: bool,
    /// Bytes of one picture.
    length: usize,
    /// The format of the sound the stream carries: 48 kHz, mono or stereo.
    format: AudioFormat,
}

impl Player {
    /// One run of `ffmpeg` that writes picture and sound into one AVI stream.
    ///
    /// Three threads share it. The reader (`video-read`) cuts the pipe into pictures, in a queue of
    /// [`PICTURE_QUEUE`], and sound, in a queue of 20 s. This one shows the pictures as they come
    /// due, like a decode without sound. The sound thread (`video-sound`) writes the sound in
    /// packets of 10 ms into the mixer's ring, by the same clock. Neither of them ever waits for
    /// the other: a full queue holds only the reader, and the pipe holds `ffmpeg`.
    fn decode_with_sound(
        &self,
        decode: &SoundDecode<'_>,
        stdout: ChildStdout,
        tail: &Arc<Mutex<VecDeque<String>>>,
        position: &mut Position,
        finish: impl FnOnce(u64, bool) -> Run,
    ) -> Run {
        let shared = SoundShared {
            queue: Mutex::new(SoundQueue::new(decode.format.channels)),
            ended: AtomicBool::new(false),
            broken: AtomicBool::new(false),
        };
        let (pictures, queued) = mpsc::sync_channel::<Vec<u8>>(PICTURE_QUEUE);
        // The canvas ignores trim and rate, so it is told a position only for a film that plays
        // as it is in the file.
        let film =
            (self.key.rate_milli == 1000 && self.key.start_ms == 0 && self.key.end_ms.is_none()).then(|| FilmPlan {
                seek: decode.seek,
                loops: streams_loop(&self.key, decode.seek),
                first_loop: decode.input.duration.map_or(Duration::ZERO, |length| {
                    length.saturating_sub(decode.seek + LENGTH_MARGIN)
                }),
            });
        let mut panicked = false;
        let frames = thread::scope(|scope| {
            let shared = &shared;
            let length = decode.length;
            let reader = thread::Builder::new()
                .name("video-read".to_owned())
                .spawn_scoped(scope, move || read_stream(stdout, length, &pictures, shared, tail));
            let sound = thread::Builder::new()
                .name("video-sound".to_owned())
                .spawn_scoped(scope, || self.play_sound(shared, decode.format, film.as_ref()));
            let frames = if reader.is_ok() && sound.is_ok() {
                self.show_pictures(decode, &queued, shared, position)
            } else {
                panicked = true;
                0
            };
            // The pictures are over: the stream ended, or the run must end, and then `ffmpeg`
            // goes, which frees the reader from the pipe.
            {
                let mut state = lock(&self.control.state);
                if state.interrupted() || panicked || shared.broken.load(Ordering::Acquire) {
                    state.kill();
                }
            }
            drop(queued);
            for thread in [reader, sound] {
                match thread {
                    Ok(thread) => panicked |= thread.join().is_err(),
                    Err(error) => lock(tail).push_back(format!("cannot start a thread: {error}")),
                }
            }
            frames
        });
        if panicked {
            lock(tail).push_back("a thread of the decode failed".to_owned());
        }
        let interrupted = lock(&self.control.state).interrupted();
        let broken = shared.broken.load(Ordering::Acquire);
        let run = finish(frames, interrupted || panicked || broken);
        // `ffmpeg` may have exited well before the stream was found to be wrong.
        if broken && matches!(run, Run::Ended { .. }) {
            return Run::Failed(lock(tail).iter().cloned().collect::<Vec<_>>().join("\n"));
        }
        run
    }

    /// Shows the pictures of `queued` as they come due. Returns the pictures that went by.
    fn show_pictures(
        &self,
        decode: &SoundDecode<'_>,
        queued: &mpsc::Receiver<Vec<u8>>,
        shared: &SoundShared,
        position: &mut Position,
    ) -> u64 {
        let mut ready: VecDeque<Vec<u8>> = VecDeque::new();
        // The run starts with a picture and, so that the sound has something to play from the
        // first packet, 60 ms of sound, or [`START_FRAMES`] pictures, or the end of the file.
        let Ok(first) = queued.recv() else {
            return 0;
        };
        ready.push_back(first);
        // One lock after the other, never both: the sound thread takes them in the other order.
        while ready.len() < START_FRAMES && !self.interrupted() && !shared.holds(START_SOUND_FRAMES) {
            match queued.recv_timeout(Duration::from_millis(2)) {
                Ok(picture) => ready.push_back(picture),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => break,
            }
        }
        let (mut frames, mut dropped) = (0_u64, 0_u32);
        while self.wait_while_idle() {
            let Some(data) = ready.pop_front().or_else(|| queued.recv().ok()) else {
                break;
            };
            let judge = Dropping {
                shared,
                in_a_row: dropped,
            };
            let Some(due) = self.wait_due(frames, Some(&judge)) else {
                break;
            };
            match due {
                Due::At(due) => {
                    dropped = 0;
                    self.show(decode.output, decode.alpha, data, due, frames);
                }
                Due::Drop => dropped += 1,
            }
            position.offset = self.offset(decode.input, decode.seek, frames, self.measured_period());
            self.save(*position);
            frames += 1;
        }
        frames
    }

    /// Plays the sound of the run into the mixer's ring: a packet of 10 ms when it is over on the
    /// clock of the run, stamped with the time of its first sample.
    ///
    /// A packet whose sound has not come is silence, and what comes late is dropped, so the
    /// picture is never held for the sound. The thread ends when the run is interrupted, or when
    /// the stream is read to its end and all its sound played.
    ///
    /// With a `film` plan the thread also says where in the film the sound is, with every packet,
    /// and clears it when the sound ends, in a pause, a restart or the end of the run.
    fn play_sound(&self, shared: &SoundShared, format: AudioFormat, film: Option<&FilmPlan>) {
        let _clear = ClearOnExit(self);
        let mut packet = vec![0.0_f32; PACKET_FRAMES * usize::from(format.channels)];
        // The first sound of the stretch that has no pause, restart or skip in it.
        let mut from_ns = 0;
        let mut pos = 0_u64;
        let mut seen: Option<u32> = None;
        let mut first = true;
        // Nothing is playing before the first packet, so a pause then has nothing to end.
        let mut ended = true;
        loop {
            match self.next_packet(shared, pos, ended) {
                Next::Packet(ready) => {
                    let mut start = ready.start_ns;
                    let mut jumped = seen.is_some_and(|shifts| shifts != ready.shifts) || (first && self.has_ring());
                    seen = Some(ready.shifts);
                    first = false;
                    let begins = std::mem::replace(&mut ended, false);
                    if ready.late_ns > MAX_LATE_NS {
                        // This thread was starved: go on from where the clock is, never in a burst.
                        let skipped = frames_at(ready.late_ns);
                        pos += skipped;
                        start += nanos_of(skipped);
                        jumped = true;
                    }
                    lock(&shared.queue).take(pos, PACKET_FRAMES, &mut packet);
                    // A step in the sound is a new stretch: what was heard before it is not on
                    // this line.
                    if begins || jumped {
                        from_ns = start;
                        if film.is_some() {
                            self.clear_film();
                        }
                    }
                    let run = film.and_then(|film| self.film_run(film, pos, start, from_ns));
                    self.write_sound(format, &packet, start, jumped, run);
                    pos += PACKET_FRAMES as u64;
                }
                // The clock paused: the sound ends here, and goes on from `pos` when it runs again.
                Next::Pause(start) => {
                    self.clear_film();
                    pos += self.end_sound(shared, format, pos, start);
                    ended = true;
                }
                // The run starts over: its sound ends the same way, and the next run marks the jump.
                Next::Restart(start) => {
                    self.clear_film();
                    if !ended && let Some(start) = start {
                        self.end_sound(shared, format, pos, start);
                    }
                    break;
                }
                Next::End => break,
            }
        }
    }

    /// Ends the sound without a step: the packet at `pos` fades to zero, and silence follows, so
    /// the end of the sound never sits in the ring, where the compensator could cut it. Returns the
    /// frames of sound that the faded packet used up. `start_ns` is the time of the packet.
    fn end_sound(&self, shared: &SoundShared, format: AudioFormat, pos: u64, start_ns: u64) -> u64 {
        let mut packet = vec![0.0_f32; PACKET_FRAMES * usize::from(format.channels)];
        lock(&shared.queue).take(pos, PACKET_FRAMES, &mut packet);
        fade_out(&mut packet, usize::from(format.channels));
        self.write_sound(format, &packet, start_ns, false, None);
        packet.fill(0.0);
        for index in 1..=TAIL_SILENCE_PACKETS {
            let at = start_ns + nanos_of(index * PACKET_FRAMES as u64);
            self.write_sound(format, &packet, at, false, None);
        }
        PACKET_FRAMES as u64
    }

    /// Whether the run must end.
    fn interrupted(&self) -> bool {
        lock(&self.control.state).interrupted()
    }

    /// Whether a ring from an earlier run is open: this run goes on in it.
    fn has_ring(&self) -> bool {
        lock(&self.sound_out).is_some()
    }

    /// Waits until the packet at `pos` is over on the clock of the run. A paused clock waits, and
    /// says so once (`ended` is whether the sound has ended already); the run ends when it is
    /// interrupted, or when the stream is read and the sound at `pos` is gone.
    fn next_packet(&self, shared: &SoundShared, pos: u64, ended: bool) -> Next {
        let mut state = lock(&self.control.state);
        loop {
            if state.interrupted() {
                let start = state.clock.as_ref().map(|clock| clock.at(nanos_of(pos)));
                return if state.stop { Next::End } else { Next::Restart(start) };
            }
            if shared.ended.load(Ordering::Acquire) && lock(&shared.queue).end() <= pos {
                return Next::End;
            }
            let now = MediaClock::now_ns();
            let wait = match state.clock.as_ref() {
                Some(clock) if clock.paused() && !ended => return Next::Pause(clock.at(nanos_of(pos))),
                Some(clock) if !clock.paused() => {
                    let over = clock.at(nanos_of(pos + PACKET_FRAMES as u64));
                    if now >= over {
                        return Next::Packet(ReadyPacket {
                            start_ns: clock.at(nanos_of(pos)),
                            shifts: clock.shifts(),
                            late_ns: now - over,
                        });
                    }
                    Some(Duration::from_nanos(over - now).min(LOOK_EVERY))
                }
                _ => None,
            };
            state = match wait {
                // A packet is over within 10 ms: sleep to it precisely.
                Some(wait) => self.wait_near(state, wait),
                None => {
                    self.control
                        .changed
                        .wait_timeout(state, LOOK_EVERY)
                        .unwrap_or_else(PoisonError::into_inner)
                        .0
                }
            };
        }
    }

    /// Writes one packet into the ring of the sink the audio session registered for this key. The
    /// packet is dropped when there is none: the picture plays without a mixer channel to take
    /// the sound. A sink that was registered again gets a ring of its own.
    ///
    /// `film` says where in the film this packet is, when it is a plain stretch of one.
    fn write_sound(&self, format: AudioFormat, samples: &[f32], start_ns: u64, jumped: bool, film: Option<FilmRun>) {
        let target = self.sounds.as_ref().and_then(|sounds| sounds.target(&self.key));
        let mut out = lock(&self.sound_out);
        let Some(target) = target else {
            if let Some(old) = out.take() {
                old.sink.film_clock().clear();
            }
            return;
        };
        if out
            .as_ref()
            .is_none_or(|out| out.generation != target.generation || out.writer.format() != format)
        {
            // A sink that is left has no run that nobody ends.
            if let Some(old) = out.as_ref() {
                old.sink.film_clock().clear();
            }
            *out = Some(SoundOut {
                generation: target.generation,
                writer: target.sink.start(format),
                sink: target.sink,
                announced: false,
            });
        }
        let Some(out) = out.as_mut() else {
            return;
        };
        if jumped {
            out.writer.mark_discontinuity();
        }
        out.writer.write(samples, Some(start_ns));
        if let Some(run) = film {
            out.sink.film_clock().set(run);
        }
        if !out.announced {
            out.announced = true;
            out.sink.set_status(LiveStatus::Live);
        }
    }
}

/// What the thread that plays the sound does next.
enum Next {
    /// A packet is over on the clock.
    Packet(ReadyPacket),
    /// The clock paused; the packet at the position would have started at this time.
    Pause(u64),
    /// The run starts over; the time of the packet at the position, when a clock ran.
    Restart(Option<u64>),
    /// The run is over: the stream played out, or the session closes.
    End,
}

/// Fades one packet of interleaved samples to zero: the last frame is silent.
fn fade_out(packet: &mut [f32], channels: usize) {
    let frames = packet.len() / channels.max(1);
    for (index, frame) in packet.chunks_exact_mut(channels.max(1)).enumerate() {
        // Counts frames and a gain below 1, far from the limits of an f32.
        #[expect(clippy::cast_precision_loss, reason = "a packet is 480 frames")]
        let gain = 1.0 - (index + 1) as f32 / frames as f32;
        for sample in frame {
            *sample *= gain;
        }
    }
}

/// A packet of sound that is over on the clock.
struct ReadyPacket {
    /// Time of its first sample.
    start_ns: u64,
    /// The clock's [`PlayClock::shifts`] now.
    shifts: u32,
    /// How long ago it was over.
    late_ns: u64,
}

/// Cuts the pipe of a decode with sound into pictures and sound, until the stream ends or nobody
/// takes pictures any more.
fn read_stream(
    stdout: ChildStdout,
    picture_len: usize,
    pictures: &mpsc::SyncSender<Vec<u8>>,
    shared: &SoundShared,
    tail: &Mutex<VecDeque<String>>,
) {
    let mut stream = AviReader::new(BufReader::with_capacity(64 * 1024, stdout), picture_len);
    loop {
        match stream.next_chunk() {
            Ok(Some(Chunk::Picture(data))) => {
                // Waits while the queue is full. The receiver is gone when the run ends.
                if pictures.send(data).is_err() {
                    break;
                }
            }
            Ok(Some(Chunk::Sound(bytes))) => lock(&shared.queue).push(&bytes),
            Ok(None) => break,
            Err(error) => {
                let mut tail = lock(tail);
                if tail.len() == TAIL_LINES {
                    tail.pop_front();
                }
                tail.push_back(error.to_string());
                shared.broken.store(true, Ordering::Release);
                break;
            }
        }
    }
    shared.ended.store(true, Ordering::Release);
}

/// How a decode that never described its output ended. `ffmpeg` 8 fails when a stream of the output
/// got nothing, which is how a start after the last picture ends: the film then goes on from its
/// start. A file that is really broken fails there too.
fn without_output(run: Run, seek: Duration) -> Run {
    match run {
        Run::Failed(message) if !seek.is_zero() => {
            tracing::debug!(?seek, %message, "nothing to show after the seek");
            Run::Ended { frames: 0 }
        }
        run => run,
    }
}

/// Keeps the last lines of `ffmpeg`'s errors and sends the description of its output: the picture,
/// and with `sound` the sound stream that follows it.
fn read_errors(stderr: ChildStderr, tail: &Mutex<VecDeque<String>>, output: &mpsc::SyncSender<Described>, sound: bool) {
    let mut reader = BufReader::new(stderr);
    let mut line = Vec::new();
    let mut in_output = false;
    let mut sent = false;
    let mut picture = None;
    while matches!(reader.read_until(b'\n', &mut line), Ok(1..)) {
        let text = String::from_utf8_lossy(&line).trim_end().to_owned();
        line.clear();
        in_output |= text.starts_with("Output #0");
        if in_output && !sent {
            if picture.is_none() {
                picture = parse_output_stream(&text);
            }
            let channels = if sound { parse_output_sound(&text) } else { None };
            if let Some(stream) = picture
                && (!sound || channels.is_some())
            {
                // The receiver is gone when the run already ended.
                let _ = output.send(Described {
                    output: stream,
                    channels,
                });
                sent = true;
            }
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
    use bridge_project::Rate;

    use super::*;

    struct Nothing;

    impl SessionFactory for Nothing {
        fn open(&self, _: &SessionKey, _: LiveSink) -> Result<Box<dyn Session>, LiveError> {
            Err(failure(source_error_code::UNSUPPORTED, "nothing"))
        }
    }

    fn film_key() -> VideoKey {
        VideoKey {
            sha256: "ab".repeat(32),
            start_ms: 0,
            end_ms: None,
            looping: false,
            rate_milli: 1000,
            fps: Rate::from_fps(30.0),
            restart_on_activate: false,
            autoplay: true,
            sound: true,
            preview: false,
        }
    }

    /// A film enters Program at the same place with the scene preview as without it.
    #[test]
    fn the_preview_copy_reads_the_place_of_the_film_and_never_writes_it() {
        let videos = VideoSessions::new(None, PathBuf::new(), Box::new(Nothing), Arc::default());
        let library = &videos.library;
        let at = |seconds| Position {
            offset: Duration::from_secs(seconds),
            ended: false,
        };
        let preview = film_key().for_preview();
        assert!(library.position(&preview).is_none());
        library.remember(&preview, Some(at(9)));
        assert!(library.position(&film_key()).is_none());

        library.remember(&film_key(), Some(at(3)));
        let offset = |key: &VideoKey| library.position(key).map(|position| position.offset);
        assert_eq!(offset(&preview), Some(Duration::from_secs(3)));
        library.remember(&preview, Some(at(9)));
        library.remember(&preview, None);
        assert_eq!(offset(&film_key()), Some(Duration::from_secs(3)));
    }

    #[test]
    #[expect(clippy::float_cmp, reason = "the fade must end at exactly zero")]
    fn a_packet_fades_to_exactly_zero_in_every_channel() {
        let mut packet = vec![1.0_f32; 480 * 2];
        fade_out(&mut packet, 2);
        assert_eq!(packet[479 * 2], 0.0);
        assert_eq!(packet[479 * 2 + 1], 0.0);
        assert!(packet.as_chunks::<2>().0.iter().all(|frame| frame[0] == frame[1]));
        assert!(packet.windows(2).all(|pair| pair[0] >= pair[1]));
        assert!((packet[0] - (1.0 - 1.0 / 480.0)).abs() < 1e-6, "starts at full level");
    }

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

    #[test]
    fn a_far_wait_is_the_condvars_and_the_last_part_is_slept() {
        let ms = Duration::from_millis;
        assert_eq!(wait_step(ms(100)), WaitStep::Condvar(ms(80)));
        assert_eq!(wait_step(ms(21)), WaitStep::Condvar(ms(1)));
        // Within the tail: the sleep is the whole wait, so it ends at the time and not a timer tick after.
        assert_eq!(wait_step(ms(20)), WaitStep::Sleep(ms(20)));
        assert_eq!(wait_step(ms(5)), WaitStep::Sleep(ms(5)));
        assert_eq!(wait_step(Duration::ZERO), WaitStep::Sleep(Duration::ZERO));
        // The condvar part leaves the whole tail for the sleep, whatever a coarse timer adds to it
        // up to 15.6 ms.
        assert!(PRECISE_TAIL >= Duration::from_micros(15_600));
    }
}
