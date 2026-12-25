//! One `ffmpeg` run: spawn, watch progress and stderr, stop.

use std::collections::VecDeque;
use std::io;
use std::net::Ipv4Addr;
use std::path::Path;
use std::process::{ExitStatus, Stdio};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use bridge_contract::{ErrorCode, ErrorPayload};
use serde_json::{Map, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpSocket};
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::{mpsc, oneshot, watch};

use bridge_audio::{PROGRAM_RESERVE_FRAMES, PcmBus, PcmRead, PcmSubscription, SAMPLE_RATE, samples_for_tick};
use bridge_project::Rate;
use bridge_render::{Frame, FrameSubscription};
use tokio::task::JoinHandle;

use crate::args::{EncoderJob, Input, build_args, redacted_args};
use crate::avsync::{PictureQueue, align_shift};
use crate::child_guard;
use crate::classify::{FailureReason, classify};
use crate::progress::{EncoderProgress, ProgressParser};
use crate::target::Destination;

/// Lines of stderr kept for the error details.
const STDERR_TAIL: usize = 30;
/// How long to wait for the last stderr lines after the process ended.
const STDERR_DRAIN: Duration = Duration::from_millis(500);
/// Ticks of audio the writer may queue for the socket: about 1 s at 30 fps. It covers the frames
/// before `ffmpeg` connects.
const PCM_QUEUE_TICKS: usize = 32;
/// How long the pump may take to write the queue out after the writer stopped.
const PCM_DRAIN: Duration = Duration::from_millis(500);
/// The longest packet in which `ffmpeg` reads the PCM input: a tenth of a second of samples,
/// rounded down to a power of two (4096 at 48 kHz, 85 ms; measured with version 9.1, version 6.1
/// reads 512). It has no option for this.
const PCM_PACKET_FRAMES: usize = 1 << (SAMPLE_RATE / 10).ilog2();
/// Send buffer of the audio socket, in bytes.
const PCM_SEND_BUFFER: u32 = 64 * 1024;
/// Frames of the program mix the bus holds at most, and so the most a skip can discard.
const BUS_MAX_FRAMES: usize = SAMPLE_RATE as usize;

/// Program audio the frame writer sent to `ffmpeg` in this run. Counted only while the publication
/// is up.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AudioTelemetry {
    /// Silence the writer sent because the mix was late.
    pub filled_frames: u64,
    /// Mix frames thrown away because the bus held more than the reserve allows.
    pub dropped_frames: u64,
    /// Frames waiting in the bus after the last tick: how far the stream's audio is behind the mix.
    pub queued_frames: u64,
}

/// What the running encoder reports to the stats sampler.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Telemetry {
    /// `ffmpeg` process id while one runs.
    pub pid: Option<u32>,
    /// Encoder of the running process.
    pub encoder: Option<String>,
    /// Last `-progress` block of the running process.
    pub progress: Option<EncoderProgress>,
    /// Ticks the frame writer skipped because `ffmpeg` did not take frames fast enough.
    /// `None` without a frame writer (test pattern).
    pub skipped_frames: Option<u64>,
    /// `None` without PCM (test pattern, `anullsrc`).
    pub audio: Option<AudioTelemetry>,
}

/// How a run ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RunEnd {
    /// It ended on its own, or failed to start, and a [`RunEvent::Failed`] told why.
    Reported,
    /// It was asked to stop. `clean` is false when `ffmpeg` had to be killed after the grace
    /// period, or exited with an error: for a recording that means the file may lack its trailer.
    Stopped { clean: bool },
}

/// Limits for one run.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Timing {
    pub(crate) connect_timeout: Duration,
    pub(crate) stop_grace: Duration,
    /// How long `ffmpeg` may take to open the PCM input after the first frame went out.
    pub(crate) pcm_accept: Duration,
}

/// What a Program Output run reads.
pub(crate) struct ProgramFeed {
    pub(crate) frames: FrameSubscription,
    pub(crate) pcm: Option<PcmBus>,
}

/// How the task that owns the PCM socket ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PumpEnd {
    /// `ffmpeg` did not connect in time.
    NotConnected,
    /// The connection ended, or the queue did.
    Closed,
}

/// What a run tells the output.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum RunEvent {
    /// The publication is up.
    Live,
    /// The run ended without being asked to.
    Failed(ErrorPayload),
}

/// A `ffmpeg` command with the platform settings Bridge always wants.
pub(crate) fn ffmpeg_command(ffmpeg: &Path) -> Command {
    let mut command = Command::new(ffmpeg);
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    child_guard::prepare(&mut command);
    command
}

/// `output_failed` with the details Studio and the log read.
pub(crate) fn failure(
    reason: FailureReason,
    message: String,
    job: Option<&EncoderJob>,
    status: Option<ExitStatus>,
    stderr: Vec<String>,
) -> ErrorPayload {
    let mut details = Map::new();
    details.insert("reason".to_owned(), Value::from(reason.as_str()));
    if let Some(code) = status.and_then(|status| status.code()) {
        details.insert("exitCode".to_owned(), Value::from(code));
    }
    if let Some(job) = job {
        details.insert("encoder".to_owned(), Value::from(job.encoder.clone()));
        let place = match &job.destination {
            Destination::Rtmp(_) => Some("url"),
            Destination::File(_) => Some("file"),
            // A benchmark has no address and no file to tell.
            Destination::Discard => None,
        };
        if let Some(key) = place {
            details.insert(key.to_owned(), Value::from(job.destination.redacted()));
        }
    }
    if !stderr.is_empty() {
        details.insert("stderr".to_owned(), Value::from(stderr));
    }
    ErrorPayload {
        code: ErrorCode::OutputFailed,
        message,
        details: Some(details),
    }
}

/// Runs `ffmpeg` until it ends or `stop` fires.
///
/// Reports `Live` once, and `Failed` when the process ends on its own or does not connect in
/// time. A requested stop reports nothing and returns how the process ended.
pub(crate) async fn run(
    ffmpeg: &Path,
    mut job: EncoderJob,
    timing: Timing,
    events: mpsc::UnboundedSender<RunEvent>,
    stop: oneshot::Receiver<()>,
    telemetry: watch::Sender<Telemetry>,
    program: Option<ProgramFeed>,
) -> io::Result<RunEnd> {
    let (frames, pcm) = match program {
        Some(feed) => (Some(feed.frames), feed.pcm),
        None => (None, None),
    };
    // The socket is bound before `ffmpeg` starts, so its port is in the command line.
    let listener = if job.input == Input::RawPipe && pcm.is_some() {
        match bind_pcm_listener() {
            Ok(listener) => {
                job.pcm_port = listener.local_addr().ok().map(|address| address.port());
                Some(listener)
            }
            Err(error) => {
                let _ = events.send(RunEvent::Failed(failure(
                    FailureReason::SpawnFailed,
                    format!("cannot open the audio socket for ffmpeg: {error}"),
                    Some(&job),
                    None,
                    Vec::new(),
                )));
                return Ok(RunEnd::Reported);
            }
        }
    } else {
        None
    };
    let mut command = ffmpeg_command(ffmpeg);
    command
        .args(build_args(&job))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    tracing::info!(ffmpeg = %ffmpeg.display(), args = ?redacted_args(&job), "starting ffmpeg");

    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(error) => {
            let reason = if error.kind() == io::ErrorKind::NotFound {
                FailureReason::FfmpegMissing
            } else {
                FailureReason::SpawnFailed
            };
            let _ = events.send(RunEvent::Failed(failure(
                reason,
                format!("cannot start {}: {error}", ffmpeg.display()),
                Some(&job),
                None,
                Vec::new(),
            )));
            return Ok(RunEnd::Reported);
        }
    };
    child_guard::attach(&child);
    telemetry.send_replace(Telemetry {
        pid: child.id(),
        encoder: Some(job.encoder.clone()),
        progress: None,
        skipped_frames: frames.as_ref().map(|_| 0),
        audio: pcm.is_some().then(AudioTelemetry::default),
    });

    let (audio, pump) = start_audio(listener, pcm.as_ref(), &job, timing.pcm_accept);
    let writer = match (job.input, frames) {
        (Input::RawPipe, Some(frames)) => child.stdin.take().map(|stdin| {
            let writer = FrameWriter {
                stdin,
                frames,
                width: job.width,
                height: job.height,
                rate: job.rate,
                telemetry: telemetry.clone(),
                audio,
            };
            tokio::spawn(writer.run())
        }),
        _ => None,
    };
    let result = supervise(
        &mut child,
        &job,
        timing,
        &events,
        stop,
        &telemetry,
        Tasks { writer, pump },
    )
    .await;
    telemetry.send_replace(Telemetry::default());
    result
}

/// Starts the pump on the listener and subscribes to the bus: the audio half of the frame writer.
fn start_audio(
    listener: Option<TcpListener>,
    pcm: Option<&PcmBus>,
    job: &EncoderJob,
    accept: Duration,
) -> (Option<AudioOut>, Option<JoinHandle<PumpEnd>>) {
    let (Some(listener), Some(bus)) = (listener, pcm) else {
        return (None, None);
    };
    let (queue, queue_rx) = mpsc::channel::<Vec<u8>>(PCM_QUEUE_TICKS);
    let pump = tokio::spawn(pump(listener, queue_rx, accept));
    let subscription = bus.subscribe(PROGRAM_RESERVE_FRAMES, samples_for_tick(job.rate, 0));
    if subscription.is_none() {
        tracing::warn!("another run still reads the program mix; this run sends silence");
    }
    let out = AudioOut {
        pcm: subscription,
        queue,
        scratch: Vec::new(),
        rate: job.rate,
        counts: AudioTelemetry::default(),
        trimmed: 0,
        stalled: 0,
        ahead: ticks_ahead(job.rate),
    };
    (Some(out), Some(pump))
}

/// The tasks the run started next to the process.
struct Tasks {
    writer: Option<JoinHandle<()>>,
    pump: Option<JoinHandle<PumpEnd>>,
}

/// A listener on a free loopback port. Its accepted socket inherits a small send buffer: the
/// audio is 384 kB/s, so 64 kB is 170 ms, and a reader that stalls turns into skipped ticks soon
/// instead of after megabytes of queued sound.
fn bind_pcm_listener() -> io::Result<TcpListener> {
    let socket = TcpSocket::new_v4()?;
    socket.set_send_buffer_size(PCM_SEND_BUFFER)?;
    socket.bind((Ipv4Addr::LOCALHOST, 0).into())?;
    socket.listen(1)
}

/// Owns the PCM socket: takes `ffmpeg`'s one connection and writes the queue to it.
///
/// `ffmpeg` opens its second input only after it has read the first video frame, so nothing may
/// wait for this connection before that frame is written. The queue lets the frame writer run on.
/// When the queue's sender is gone the socket is shut down, which is end of file for `ffmpeg`.
async fn pump(listener: TcpListener, mut queue: mpsc::Receiver<Vec<u8>>, accept: Duration) -> PumpEnd {
    let Ok(Ok((mut stream, _))) = tokio::time::timeout(accept, listener.accept()).await else {
        return PumpEnd::NotConnected;
    };
    // Exactly one connection is taken.
    drop(listener);
    if let Err(error) = stream.set_nodelay(true) {
        tracing::debug!(%error, "cannot set TCP_NODELAY on the audio socket");
    }
    while let Some(bytes) = queue.recv().await {
        if stream.write_all(&bytes).await.is_err() {
            return PumpEnd::Closed;
        }
    }
    let _ = stream.shutdown().await;
    PumpEnd::Closed
}

/// Waits for the pump to end, once. Pending when there is no pump.
async fn pump_end(pump: &mut Option<JoinHandle<PumpEnd>>) -> PumpEnd {
    let Some(handle) = pump.as_mut() else {
        return std::future::pending().await;
    };
    let end = handle.await.unwrap_or(PumpEnd::Closed);
    *pump = None;
    end
}

/// Logs the stderr of `ffmpeg` and keeps its last lines in `tail`.
fn spawn_stderr_reader(
    child: &mut Child,
    job: &EncoderJob,
    tail: &Arc<Mutex<VecDeque<String>>>,
) -> Option<JoinHandle<()>> {
    child.stderr.take().map(|stderr| {
        let tail = Arc::clone(tail);
        let destination = job.destination.clone();
        tokio::spawn(async move {
            let mut lines = BufReader::new(stderr).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let line = destination.redact_text(&line);
                tracing::debug!(target: "ffmpeg", "{line}");
                let mut tail = tail.lock().unwrap_or_else(PoisonError::into_inner);
                if tail.len() == STDERR_TAIL {
                    tail.pop_front();
                }
                tail.push_back(line);
            }
        })
    })
}

/// The `-progress` blocks `ffmpeg` writes to stdout.
fn spawn_progress_reader(child: &mut Child) -> mpsc::UnboundedReceiver<EncoderProgress> {
    let (blocks_tx, blocks) = mpsc::unbounded_channel();
    if let Some(stdout) = child.stdout.take() {
        tokio::spawn(async move {
            let mut lines = BufReader::new(stdout).lines();
            let mut parser = ProgressParser::default();
            while let Ok(Some(line)) = lines.next_line().await {
                if let Some(block) = parser.push(&line)
                    && blocks_tx.send(block).is_err()
                {
                    break;
                }
            }
        });
    }
    blocks
}

async fn supervise(
    child: &mut Child,
    job: &EncoderJob,
    timing: Timing,
    events: &mpsc::UnboundedSender<RunEvent>,
    mut stop: oneshot::Receiver<()>,
    telemetry: &watch::Sender<Telemetry>,
    tasks: Tasks,
) -> io::Result<RunEnd> {
    let Tasks { writer, mut pump } = tasks;
    let tail = Arc::new(Mutex::new(VecDeque::with_capacity(STDERR_TAIL)));
    let stderr_task = spawn_stderr_reader(child, job, &tail);
    let mut blocks = spawn_progress_reader(child);

    let mut stdin = child.stdin.take();
    let deadline = tokio::time::sleep(timing.connect_timeout);
    tokio::pin!(deadline);
    let mut live = false;

    loop {
        tokio::select! {
            _ = &mut stop => {
                if let Some(writer) = writer {
                    // `ffmpeg` reads frames from stdin: closing it is the end of the input.
                    // Dropping the writer drops the audio queue, so the pump drains it and shuts
                    // the socket down: end of input for the audio too.
                    writer.abort();
                    let _ = writer.await;
                    if let Some(mut pump) = pump.take()
                        && tokio::time::timeout(PCM_DRAIN, &mut pump).await.is_err()
                    {
                        pump.abort();
                    }
                    return finish(child, timing.stop_grace).await;
                }
                return graceful_stop(child, stdin.take(), timing.stop_grace).await;
            }
            status = child.wait() => {
                // Awaited, so the next run finds the audio bus free.
                stop_tasks(writer, pump.take()).await;
                let status = status.ok();
                if let Some(task) = stderr_task {
                    let _ = tokio::time::timeout(STDERR_DRAIN, task).await;
                }
                let stderr: Vec<String> = tail.lock().unwrap_or_else(PoisonError::into_inner).iter().cloned().collect();
                let reason = classify(&stderr);
                let what = match job.destination {
                    Destination::Rtmp(_) => "publication",
                    Destination::File(_) => "recording",
                    Destination::Discard => "benchmark",
                };
                let when = if live { format!("after the {what} was up") } else { format!("before the {what} was up") };
                let code = status.and_then(|status| status.code()).map_or_else(|| "a signal".to_owned(), |code| format!("code {code}"));
                tracing::warn!(reason = reason.as_str(), stderr = ?stderr, "ffmpeg exited with {code} {when}");
                let _ = events.send(RunEvent::Failed(failure(
                    reason,
                    format!("ffmpeg exited with {code} {when}"),
                    Some(job),
                    status,
                    stderr,
                )));
                return Ok(RunEnd::Reported);
            }
            Some(block) = blocks.recv() => {
                if !live && block.wrote_output() {
                    live = true;
                    tracing::info!(destination = %job.destination, encoder = %job.encoder, "output is up");
                    let _ = events.send(RunEvent::Live);
                }
                telemetry.send_modify(|telemetry| telemetry.progress = Some(block));
            }
            end = pump_end(&mut pump) => {
                if end == PumpEnd::NotConnected {
                    stop_tasks(writer, None).await;
                    let _ = child.kill().await;
                    let stderr: Vec<String> = tail.lock().unwrap_or_else(PoisonError::into_inner).iter().cloned().collect();
                    tracing::warn!(timeout = ?timing.pcm_accept, "ffmpeg did not open the audio input");
                    let _ = events.send(RunEvent::Failed(failure(
                        FailureReason::SpawnFailed,
                        format!("ffmpeg did not open Bridge's audio input within {:?}", timing.pcm_accept),
                        Some(job),
                        None,
                        stderr,
                    )));
                    return Ok(RunEnd::Reported);
                }
                // The connection closed. If `ffmpeg` died, the exit branch reports it.
            }
            () = &mut deadline, if !live => {
                stop_tasks(writer, pump.take()).await;
                tracing::warn!(timeout = ?timing.connect_timeout, "ffmpeg did not connect in time");
                let _ = child.kill().await;
                let stderr: Vec<String> = tail.lock().unwrap_or_else(PoisonError::into_inner).iter().cloned().collect();
                let _ = events.send(RunEvent::Failed(failure(
                    FailureReason::ConnectTimeout,
                    format!("no data reached the server within {:?}", timing.connect_timeout),
                    Some(job),
                    None,
                    stderr,
                )));
                return Ok(RunEnd::Reported);
            }
        }
    }
}

/// Ends the frame writer and waits for it, and aborts the pump, so the sockets and the bus
/// subscription are gone when this returns.
async fn stop_tasks(writer: Option<JoinHandle<()>>, pump: Option<JoinHandle<PumpEnd>>) {
    if let Some(writer) = writer {
        writer.abort();
        let _ = writer.await;
    }
    if let Some(pump) = pump {
        pump.abort();
    }
}

/// Asks `ffmpeg` to finish with `q`, then kills it after `grace`.
async fn graceful_stop(child: &mut Child, stdin: Option<ChildStdin>, grace: Duration) -> io::Result<RunEnd> {
    if let Some(mut stdin) = stdin {
        let _ = stdin.write_all(b"q\n").await;
        let _ = stdin.flush().await;
    }
    finish(child, grace).await
}

/// Waits `grace` for `ffmpeg` to finish, then kills it. The end is clean only when it finished
/// by itself with a success status: the muxer then wrote its trailer.
async fn finish(child: &mut Child, grace: Duration) -> io::Result<RunEnd> {
    if let Ok(status) = tokio::time::timeout(grace, child.wait()).await {
        let status = status.ok();
        tracing::info!(?status, "ffmpeg stopped");
        return Ok(RunEnd::Stopped {
            clean: status.is_some_and(|status| status.success()),
        });
    }
    tracing::warn!(?grace, "ffmpeg did not finish, killing it");
    child.kill().await?;
    Ok(RunEnd::Stopped { clean: false })
}

/// Feeds Program frames to `ffmpeg` on the stream clock (D6).
///
/// The writer's clock is the only clock of the stream: `ffmpeg` gets one frame per tick and
/// counts timestamps from frames. When the renderer has nothing new, the last frame goes again.
/// When `ffmpeg` does not take frames in time, the writer skips ticks instead of queueing them.
struct FrameWriter {
    stdin: ChildStdin,
    frames: FrameSubscription,
    width: u32,
    height: u32,
    rate: Rate,
    telemetry: watch::Sender<Telemetry>,
    audio: Option<AudioOut>,
}

/// The audio half of the frame writer: reads the mix for each frame and queues it for the pump.
struct AudioOut {
    /// `None` when another stream holds the bus: the stream then carries silence.
    pcm: Option<PcmSubscription>,
    queue: mpsc::Sender<Vec<u8>>,
    scratch: Vec<f32>,
    rate: Rate,
    counts: AudioTelemetry,
    /// Frames `prepare` threw away since the last send.
    trimmed: usize,
    /// Ticks in a row that sent silence because the bus was short.
    stalled: u32,
    /// The sound of this many first frames is silence and goes before the first frame.
    ahead: u64,
}

/// The ticks whose sound is at least one packet of `ffmpeg` ([`PCM_PACKET_FRAMES`]).
fn ticks_ahead(rate: Rate) -> u64 {
    let (mut ticks, mut frames) = (0, 0);
    while frames < PCM_PACKET_FRAMES {
        frames += samples_for_tick(rate, ticks);
        ticks += 1;
    }
    ticks
}

/// After this many ticks of silence in a row the sound has no time the picture can follow.
const MAX_STALLED_TICKS: u32 = 6;

impl AudioOut {
    /// Queues the sound of the first `ahead` frames as silence, before any frame. `ffmpeg` 8 and 9
    /// take no more pictures until the first packet of sound is there, and the writer sends the
    /// sound of a tick only after the picture before it, so each would wait for the other. `send`
    /// leaves the sound of those frames out, so the samples still follow the frames exactly and the
    /// sound stays where it was against the picture.
    async fn send_ahead(&mut self) -> Result<(), ()> {
        let frames: usize = (0..self.ahead).map(|tick| samples_for_tick(self.rate, tick)).sum();
        self.queue
            .send(vec![0; frames * 2 * size_of::<f32>()])
            .await
            .map_err(drop)
    }

    /// Queues the audio of frame number `written`: `samples_for_tick(rate, written)` frames, so the
    /// samples sent always equal `floor(frames * 48000 * den / num)` however many ticks were
    /// skipped. Counts silence and drops only while `count` is set (the publication is up). Waits
    /// when `ffmpeg` does not read the audio, which turns into skipped ticks. `Err` when the pump
    /// is gone. `late` is how long after its due time the tick runs. The mix of the first `ahead`
    /// frames is read and thrown away: their sound went out in [`send_ahead`](Self::send_ahead).
    async fn send(&mut self, written: u64, late: Duration, count: bool) -> Result<(), ()> {
        let samples = samples_for_tick(self.rate, written) * 2;
        if self.scratch.len() < samples {
            self.scratch.resize(samples, 0.0);
        }
        let out = &mut self.scratch[..samples];
        let read = if let Some(subscription) = self.pcm.as_mut() {
            subscription.read_late(out, audio_frames(late))
        } else {
            out.fill(0.0);
            PcmRead {
                filled: samples / 2,
                dropped: 0,
            }
        };
        self.stalled = if read.filled > 0 {
            self.stalled.saturating_add(1)
        } else {
            0
        };
        let trimmed = std::mem::take(&mut self.trimmed);
        if count {
            self.counts.filled_frames += read.filled as u64;
            self.counts.dropped_frames += (read.dropped + trimmed) as u64;
        }
        self.counts.queued_frames = self
            .pcm
            .as_ref()
            .map_or(0, |subscription| subscription.available_frames() as u64);
        if written < self.ahead {
            return Ok(());
        }
        let bytes = pcm_bytes(&self.scratch[..samples]);
        self.queue.send(bytes).await.map_err(drop)
    }

    /// The first step of a tick: throws away the surplus of the bus, so that the time is that of
    /// the audio this tick sends. Returns the media clock time at which the next sample was
    /// captured. `None` when the picture cannot follow the sound: no audio, no mixer running, no
    /// block yet, or the bus has been short for [`MAX_STALLED_TICKS`] ticks.
    fn prepare(&mut self, written: u64, late: Duration) -> Option<u64> {
        let frames = samples_for_tick(self.rate, written);
        let pcm = self.pcm.as_mut()?;
        self.trimmed += pcm.trim(frames, audio_frames(late));
        if !pcm.mixer_running() || (!pcm.can_fill(frames) && self.stalled >= MAX_STALLED_TICKS) {
            return None;
        }
        pcm.next_capture_ns()
    }

    /// Before the stream is live: shifts the sound by less than a frame so that a frame lands on
    /// its time, and returns the new time. Only while the bus can fill the tick: a short bus is
    /// silence, and nothing is shifted for it.
    fn align(&mut self, written: u64, drawn_ns: u64, audio_ns: u64, period_ns: u64) -> u64 {
        let frames = samples_for_tick(self.rate, written);
        let Some(pcm) = self.pcm.as_mut().filter(|pcm| pcm.can_fill(frames)) else {
            return audio_ns;
        };
        let slack = pcm.reserve_frames().saturating_sub(PROGRAM_RESERVE_FRAMES);
        let shift = align_shift(drawn_ns, audio_ns, slack, period_ns);
        if shift == 0 {
            return audio_ns;
        }
        pcm.shift(shift);
        pcm.next_capture_ns().unwrap_or(audio_ns)
    }

    /// How much later than the picture the sound is, for the tick that sends `frame` with the
    /// sample captured at `audio_ns`. Positive: the sound is late. The picture is taken to show
    /// its time at the middle of its period, so a frame sampled at `drawn_ns` and a sample
    /// captured half a period earlier belong together. `None` without audio or a stamp.
    fn av_offset(&self, written: u64, frame: &Frame, audio_ns: u64) -> Option<AvOffset> {
        let pcm = self.pcm.as_ref()?;
        if frame.drawn_ns == 0 {
            return None;
        }
        let half_period_ns = i128::try_from(self.rate.frame_time(1).as_nanos() / 2).ok()?;
        let offset_ns = i128::from(frame.drawn_ns) - half_period_ns - i128::from(audio_ns);
        Some(AvOffset {
            offset_ns: i64::try_from(offset_ns).ok()?,
            reserve_frames: pcm
                .available_frames()
                .saturating_sub(samples_for_tick(self.rate, written)),
            path_frames: pcm.latency_frames(),
        })
    }

    /// Throws away `frames` of the mix: the audio of ticks the writer skipped. Counts nothing.
    fn discard(&mut self, frames: usize) {
        if let Some(subscription) = self.pcm.as_mut() {
            subscription.skip(frames);
        }
    }
}

/// What [`AudioOut::av_offset`] found, for the log.
struct AvOffset {
    offset_ns: i64,
    /// Audio left in the bus after this tick's read.
    reserve_frames: usize,
    /// From a sample's capture to the bus.
    path_frames: usize,
}

/// Milliseconds with a tenth, for the log.
#[expect(clippy::cast_precision_loss, reason = "a log value")]
fn tenths_of_ms(ns: i64) -> String {
    format!("{:+.1}", ns as f64 / 1e6)
}

/// Milliseconds of `frames` at 48 kHz, for the log.
#[expect(clippy::cast_precision_loss, reason = "a log value")]
fn frames_ms(frames: usize) -> String {
    format!("{:.1}", frames as f64 * 1000.0 / f64::from(SAMPLE_RATE))
}

/// How often the offset between picture and sound is logged once the publication is up.
const AV_LOG_EVERY: Duration = Duration::from_secs(60);

/// Frames of the mix that `time` covers, at most what the bus can hold.
fn audio_frames(time: Duration) -> usize {
    let frames = time.as_nanos() * u128::from(SAMPLE_RATE) / 1_000_000_000;
    usize::try_from(frames).unwrap_or(BUS_MAX_FRAMES).min(BUS_MAX_FRAMES)
}

/// Audio frames of the ticks `from..to`, at most what the bus can hold.
fn skipped_audio_frames(rate: Rate, from: u64, to: u64) -> usize {
    let mut frames = 0;
    for tick in from..to {
        frames += samples_for_tick(rate, tick);
        if frames >= BUS_MAX_FRAMES {
            return BUS_MAX_FRAMES;
        }
    }
    frames
}

/// Interleaved `f32` samples as little-endian bytes, the format of the `f32le` input.
fn pcm_bytes(samples: &[f32]) -> Vec<u8> {
    samples.iter().flat_map(|sample| sample.to_le_bytes()).collect()
}

impl FrameWriter {
    async fn run(mut self) {
        let black = black_frame(self.width, self.height);
        let period_ns = u64::try_from(self.rate.frame_time(1).as_nanos()).unwrap_or(u64::MAX);
        // Every frame the renderer makes goes into the queue as it comes, not once per tick, so
        // none is missed or sent twice when the renderer's phase sits on the tick.
        let mut queue = PictureQueue::new(period_ns);
        let mut start = tokio::time::Instant::now();
        let mut tick: u64 = 0;
        let mut skipped: u64 = 0;
        // Frames written to `ffmpeg`: its video timestamps count these, so the audio does too.
        let mut written: u64 = 0;
        let mut mismatch_logged = false;
        let mut next_av_log: Option<tokio::time::Instant> = None;
        let mut watching = true;
        self.take_frames(&mut queue, &mut mismatch_logged);
        if let Some(audio) = self.audio.as_mut()
            && audio.send_ahead().await.is_err()
        {
            return;
        }
        loop {
            let deadline = start + self.rate.frame_time(tick);
            loop {
                tokio::select! {
                    () = tokio::time::sleep_until(deadline) => break,
                    open = self.frames.changed(), if watching => watching = open,
                }
                self.take_frames(&mut queue, &mut mismatch_logged);
            }
            self.take_frames(&mut queue, &mut mismatch_logged);
            // The audio of a frame goes first. It only reaches the queue here, so `ffmpeg`
            // opening its audio input late cannot hold the first frame back.
            let live = self.live();
            let late = tokio::time::Instant::now().saturating_duration_since(deadline);
            // Cut the surplus of the sound, then ask when it was captured, then choose the frame.
            let mut audio_ns = None;
            if let Some(audio) = self.audio.as_mut() {
                audio_ns = audio.prepare(written, late);
                if !live
                    && let (Some(ns), Some(newest)) = (audio_ns, queue.newest())
                    && newest.drawn_ns != 0
                {
                    audio_ns = Some(audio.align(written, newest.drawn_ns, ns, period_ns));
                }
            }
            let chosen = queue.choose(audio_ns);
            let bytes = chosen.as_ref().map_or(black.as_slice(), |frame| frame.data.as_slice());
            if let Some(audio) = self.audio.as_mut() {
                let now = tokio::time::Instant::now();
                if live
                    && next_av_log.is_none_or(|at| now >= at)
                    && let (Some(frame), Some(ns)) = (chosen.as_ref(), audio_ns)
                    && let Some(offset) = audio.av_offset(written, frame, ns)
                {
                    tracing::info!(
                        offset_ms = tenths_of_ms(offset.offset_ns),
                        reserve_ms = frames_ms(offset.reserve_frames),
                        path_ms = frames_ms(offset.path_frames),
                        held = queue.len(),
                        "av offset: positive means the sound is late"
                    );
                    next_av_log = Some(now + AV_LOG_EVERY);
                }
                if audio.send(written, late, live).await.is_err() {
                    return;
                }
                let counts = audio.counts;
                self.telemetry.send_modify(|telemetry| telemetry.audio = Some(counts));
            }
            if self.stdin.write_all(bytes).await.is_err() {
                // `ffmpeg` is gone; the supervisor reports why.
                return;
            }
            written += 1;

            let now = tokio::time::Instant::now();
            let current = self.rate.frame_at(now.duration_since(start));
            if current <= tick + 1 {
                tick += 1;
            } else if self.live() {
                skipped += current - (tick + 1);
                if let Some(audio) = self.audio.as_mut() {
                    audio.discard(skipped_audio_frames(self.rate, tick + 1, current));
                }
                tick = current;
                self.telemetry
                    .send_modify(|telemetry| telemetry.skipped_frames = Some(skipped));
            } else {
                // Before the publication is up, `ffmpeg` is still opening the encoder and the
                // connection. That wait is not a skip: move the clock instead.
                tick += 1;
                start = now.checked_sub(self.rate.frame_time(tick)).unwrap_or(now);
            }
        }
    }

    /// Puts the frames the renderer made since the last call into the queue.
    fn take_frames(&mut self, queue: &mut PictureQueue, mismatch_logged: &mut bool) {
        let mismatch = queue_frames(&mut self.frames, queue, (self.width, self.height));
        if let Some(size) = mismatch
            && !*mismatch_logged
        {
            // The profile changed after `stream.start`; the stream keeps its size.
            tracing::warn!(
                frame = ?size,
                stream = ?(self.width, self.height),
                "Program frame size differs from the stream, repeating the last frame"
            );
            *mismatch_logged = true;
        }
    }

    fn live(&self) -> bool {
        self.telemetry
            .borrow()
            .progress
            .as_ref()
            .is_some_and(EncoderProgress::wrote_output)
    }
}

/// Queues every frame published since the last call that has the size `stream`, in order. Returns
/// the size of one that does not.
fn queue_frames(frames: &mut FrameSubscription, queue: &mut PictureQueue, stream: (u32, u32)) -> Option<(u32, u32)> {
    let mut mismatch = None;
    for frame in frames.take_new() {
        let size = (frame.width, frame.height);
        if size == stream {
            queue.push(frame);
        } else {
            mismatch = Some(size);
        }
    }
    mismatch
}

/// Opaque black, for the ticks before the renderer's first frame.
fn black_frame(width: u32, height: u32) -> Vec<u8> {
    [0, 0, 0, 255].repeat(width as usize * height as usize)
}

#[cfg(test)]
mod tests {
    use tokio::io::AsyncReadExt;
    use tokio::net::TcpStream;

    use super::*;

    fn ntsc() -> Rate {
        Rate { num: 30_000, den: 1001 }
    }

    /// A child that runs `script` in `sh`, with a pipe for stdin.
    #[cfg(unix)]
    fn shell(script: &str) -> Child {
        Command::new("sh")
            .args(["-c", script])
            .stdin(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .expect("sh")
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_stop_is_clean_only_when_ffmpeg_finishes_by_itself_with_success() {
        let grace = Duration::from_secs(10);
        assert_eq!(
            finish(&mut shell("exit 0"), grace).await.expect("end"),
            RunEnd::Stopped { clean: true }
        );
        assert_eq!(
            finish(&mut shell("exit 3"), grace).await.expect("end"),
            RunEnd::Stopped { clean: false }
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn ffmpeg_that_ignores_the_stop_is_killed_and_the_end_is_not_clean() {
        let mut child = shell("exec sleep 30");
        let started = std::time::Instant::now();
        let end = finish(&mut child, Duration::from_millis(100)).await.expect("end");
        assert_eq!(end, RunEnd::Stopped { clean: false });
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "it was killed after the grace"
        );
        assert!(child.try_wait().expect("status").is_some(), "the process is gone");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn q_on_stdin_ends_a_run_that_answers_it() {
        let grace = Duration::from_secs(10);
        for (script, clean) in [("read line; exit 0", true), ("read line; exit 1", false)] {
            let mut child = shell(script);
            let stdin = child.stdin.take();
            let end = graceful_stop(&mut child, stdin, grace).await.expect("end");
            assert_eq!(end, RunEnd::Stopped { clean }, "{script}");
        }
    }

    #[cfg(unix)]
    async fn run_to_the_end(ffmpeg: &str) -> (RunEnd, Vec<RunEvent>) {
        let job = EncoderJob {
            input: Input::TestPattern,
            width: 320,
            height: 180,
            rate: ntsc(),
            encoder: "libx264".to_owned(),
            video_bitrate_kbps: 1000,
            keyframe_interval_sec: 2.0,
            audio_bitrate_kbps: 128,
            sample_rate: 48_000,
            channels: 2,
            destination: Destination::Rtmp(crate::target::Target::new("rtmp://127.0.0.1:1/live", "key")),
            pcm_port: None,
        };
        let timing = Timing {
            connect_timeout: Duration::from_secs(5),
            stop_grace: Duration::from_secs(1),
            pcm_accept: Duration::from_secs(1),
        };
        let (events_tx, mut events) = mpsc::unbounded_channel();
        let (_stop, stop_rx) = oneshot::channel();
        let end = run(
            Path::new(ffmpeg),
            job,
            timing,
            events_tx,
            stop_rx,
            watch::channel(Telemetry::default()).0,
            None,
        )
        .await
        .expect("run");
        let mut reported = Vec::new();
        while let Ok(event) = events.try_recv() {
            reported.push(event);
        }
        (end, reported)
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_run_that_ends_on_its_own_or_cannot_start_is_reported() {
        for ffmpeg in ["/bin/false", "/nonexistent/ffmpeg"] {
            let (end, events) = run_to_the_end(ffmpeg).await;
            assert_eq!(end, RunEnd::Reported, "{ffmpeg}");
            assert!(
                matches!(events.as_slice(), [RunEvent::Failed(_)]),
                "{ffmpeg}: {events:?}"
            );
        }
    }

    #[test]
    fn a_failed_run_names_its_destination_without_the_key() {
        let job = |destination| EncoderJob {
            input: Input::RawPipe,
            width: 1280,
            height: 720,
            rate: ntsc(),
            encoder: "libx264".to_owned(),
            video_bitrate_kbps: 4500,
            keyframe_interval_sec: 2.0,
            audio_bitrate_kbps: 160,
            sample_rate: 48_000,
            channels: 2,
            destination,
            pcm_port: None,
        };
        let details = |destination| {
            let job = job(destination);
            let payload = failure(FailureReason::Exited, "gone".to_owned(), Some(&job), None, Vec::new());
            payload.details.expect("details")
        };
        let stream = details(Destination::Rtmp(crate::target::Target::new(
            "rtmp://a/live",
            "secret-key",
        )));
        assert_eq!(stream["url"], "rtmp://a/live/****");
        assert!(!stream.contains_key("file"));
        let file = details(Destination::file(Path::new("/v/Wywiad z Żółwiem.mkv")).expect("utf-8"));
        assert_eq!(file["file"], "/v/Wywiad z Żółwiem.mkv");
        assert!(!file.contains_key("url"));
    }

    #[tokio::test]
    async fn the_pump_takes_one_connection_and_closes_it_at_the_end() {
        let listener = bind_pcm_listener().expect("listener");
        let port = listener.local_addr().expect("address").port();
        let (queue, rx) = mpsc::channel(8);
        let pump = tokio::spawn(pump(listener, rx, Duration::from_secs(5)));
        let mut client = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).await.expect("connect");
        for _ in 0..3 {
            queue.send(vec![7; 12_800]).await.expect("queue");
        }
        drop(queue);
        let mut received = Vec::new();
        client.read_to_end(&mut received).await.expect("read");
        assert_eq!(received.len(), 38_400);
        assert!(
            TcpStream::connect((Ipv4Addr::LOCALHOST, port)).await.is_err(),
            "the listener is gone after the first connection"
        );
        assert_eq!(pump.await.expect("pump"), PumpEnd::Closed);
    }

    #[tokio::test]
    async fn the_pump_gives_up_without_a_connection() {
        let listener = bind_pcm_listener().expect("listener");
        let (_queue, rx) = mpsc::channel(8);
        let started = tokio::time::Instant::now();
        let end = pump(listener, rx, Duration::from_millis(100)).await;
        assert_eq!(end, PumpEnd::NotConnected);
        assert!(started.elapsed() < Duration::from_millis(300));
    }

    #[test]
    fn two_frames_published_at_once_are_both_sent() {
        const PERIOD_NS: u64 = 33_333_333;
        let frame = |number: u64, width: u32| {
            Arc::new(Frame {
                seq: number,
                width,
                height: 1,
                drawn_ns: 1_000_000_000 + number * PERIOD_NS,
                data: vec![0; width as usize * 4],
            })
        };
        let bus = bridge_render::FrameBus::new();
        let mut frames = bus.subscribe();
        let mut queue = PictureQueue::new(PERIOD_NS);
        let mut sent = Vec::new();
        for number in 0..40 {
            // The GPU gives the frames back in pairs: the writer wakes once for two.
            bus.publish(Some(frame(number, 2)));
            if number % 2 == 0 {
                continue;
            }
            assert_eq!(queue_frames(&mut frames, &mut queue, (2, 1)), None);
            // The sound of two ticks, two frames old.
            for tick in [number - 1, number] {
                let audio_ns = (1_000_000_000 + tick * PERIOD_NS) - 2 * PERIOD_NS - PERIOD_NS / 2;
                sent.push(queue.choose(Some(audio_ns)).expect("frame").seq);
            }
        }
        // The first frame waits for its sound, then every frame goes once.
        assert_eq!(sent[2..], (0..38).collect::<Vec<u64>>());

        // A frame of another size stays out and is reported; the one after it still goes in.
        let held = queue.len();
        bus.publish(Some(frame(40, 4)));
        bus.publish(Some(frame(41, 2)));
        assert_eq!(queue_frames(&mut frames, &mut queue, (2, 1)), Some((4, 1)));
        assert_eq!(queue.len(), held + 1);
        assert_eq!(queue.newest().map(|frame| frame.seq), Some(41));
    }

    #[test]
    fn the_sound_ahead_covers_one_packet_and_not_a_tick_more() {
        assert_eq!(PCM_PACKET_FRAMES, 4096);
        for (rate, ticks) in [
            (Rate { num: 24, den: 1 }, 3),
            (ntsc(), 3),
            (Rate { num: 30, den: 1 }, 3),
            (Rate { num: 50, den: 1 }, 5),
            (Rate { num: 60, den: 1 }, 6),
        ] {
            let sound = |ticks: u64| (0..ticks).map(|tick| samples_for_tick(rate, tick)).sum::<usize>();
            assert_eq!(ticks_ahead(rate), ticks, "{rate:?}");
            assert!(sound(ticks) >= PCM_PACKET_FRAMES && sound(ticks - 1) < PCM_PACKET_FRAMES);
        }
    }

    #[test]
    fn skipped_audio_follows_the_ticks() {
        assert_eq!(skipped_audio_frames(Rate { num: 30, den: 1 }, 10, 13), 4800);
        assert_eq!(skipped_audio_frames(ntsc(), 0, 3), 4804);
        assert_eq!(skipped_audio_frames(Rate { num: 30, den: 1 }, 0, 1000), 48_000);
    }

    #[test]
    fn audio_follows_the_frames_written_not_the_ticks() {
        let rate = ntsc();
        let written: u64 = 10_000;
        // Every 7th tick is skipped, so frame `w` is sent on tick `w + w / 6 + 1`.
        let by_frames: usize = (0..written).map(|frame| samples_for_tick(rate, frame)).sum();
        let by_ticks: usize = (0..written)
            .map(|frame| samples_for_tick(rate, frame + frame / 6 + 1))
            .sum();
        assert_eq!(by_frames, 16_016_000);
        assert_ne!(by_ticks, by_frames, "indexing by tick would drift");
    }
}
