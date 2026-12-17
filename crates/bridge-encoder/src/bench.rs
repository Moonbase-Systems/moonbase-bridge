//! How many frames per second one encoder takes, measured with the stream's own `ffmpeg`
//! arguments (stage 10, the benchmark).
//!
//! Generated frames go to `ffmpeg` through the raw RGBA pipe as fast as it accepts them, and the
//! output is thrown away. The speed is the difference of two progress reports divided by the time
//! between them, after a warm-up. `ffmpeg`'s own `speed` is not used: it averages from the start.

use std::collections::VecDeque;
use std::io;
use std::path::Path;
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use bridge_project::Rate;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin};
use tokio::sync::watch;
use tokio::time::Instant;

use crate::args::{EncoderJob, Input, build_args};
use crate::process::ffmpeg_command;
use crate::progress::ProgressParser;
use crate::target::Destination;

/// Pictures in the ring. Eight at 1080p are 66 MB, more than a CPU cache holds, so the memory
/// traffic of a real stream is in the measurement.
const RING: usize = 8;
/// The rate the benchmark's job declares, and the one its keyframes follow.
const BENCH_FPS: f64 = 60.0;
/// Seconds between keyframes, as in a stream.
const KEYFRAME_SEC: f64 = 2.0;
/// Frames the encoder must have finished before the window may open.
const WARM_UP_FRAMES: u64 = 30;
/// How long a killed `ffmpeg` may take to disappear.
const REAP: Duration = Duration::from_secs(1);
/// Lines of stderr kept for the error text.
const STDERR_KEPT: usize = 8;
/// Longest error text, in characters.
const MESSAGE_MAX: usize = 400;

/// How long one run takes. The defaults are 1 s of warm-up, a 3 s window and an 8 s limit for the
/// whole run, start-up included.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BenchTiming {
    /// Time before the window opens. Frames of the start-up are not counted.
    pub warm_up: Duration,
    /// Length of the window the speed is read over.
    pub window: Duration,
    /// Limit for the run, from the spawn.
    pub timeout: Duration,
}

impl Default for BenchTiming {
    fn default() -> Self {
        Self {
            warm_up: Duration::from_secs(1),
            window: Duration::from_secs(3),
            timeout: Duration::from_secs(8),
        }
    }
}

/// Why a run gave no number.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BenchError {
    /// The cancel channel fired. The child is gone.
    Cancelled,
    /// The run did not finish in [`BenchTiming::timeout`]. The child is gone.
    TimedOut,
    /// `ffmpeg` did not start, ended early, or produced nothing. The text is the end of its stderr.
    Failed(String),
}

/// A ring of generated pictures, all of one size.
///
/// A moving pattern with a noise area over a quarter of the frame, from a fixed seed, so every run
/// of a size sees the same bytes. A still picture would flatter the encoder.
pub struct BenchFrames {
    width: u32,
    height: u32,
    frames: Vec<Vec<u8>>,
}

impl BenchFrames {
    /// The ring for `width` by `height`. Takes a while at large sizes: run it on a blocking thread.
    pub fn generate(width: u32, height: u32) -> Self {
        Self::generate_until(width, height, &AtomicBool::new(false)).unwrap_or(Self {
            width,
            height,
            frames: Vec::new(),
        })
    }

    /// Like [`Self::generate`], and stops between two pictures when `cancel` is set. `None` then,
    /// and what was made is freed.
    pub fn generate_until(width: u32, height: u32, cancel: &AtomicBool) -> Option<Self> {
        let mut noise = Xorshift(0x9E37_79B9_7F4A_7C15);
        let mut frames = Vec::with_capacity(RING);
        for index in 0..RING {
            if cancel.load(Ordering::Relaxed) {
                return None;
            }
            frames.push(picture(width, height, index, &mut noise));
        }
        Some(Self { width, height, frames })
    }

    /// Width in pixels.
    pub fn width(&self) -> u32 {
        self.width
    }

    /// Height in pixels.
    pub fn height(&self) -> u32 {
        self.height
    }

    /// The pictures, RGBA rows without padding.
    pub fn frames(&self) -> &[Vec<u8>] {
        &self.frames
    }

    /// Bytes the ring holds.
    pub fn bytes(&self) -> usize {
        self.frames.iter().map(Vec::len).sum()
    }
}

impl std::fmt::Debug for BenchFrames {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("BenchFrames")
            .field("width", &self.width)
            .field("height", &self.height)
            .field("frames", &self.frames.len())
            .finish()
    }
}

/// A small, fast, deterministic generator. Not for anything but test pictures.
struct Xorshift(u64);

impl Xorshift {
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }
}

/// Picture `index` of the ring: diagonal stripes that move by a step per picture, and noise in
/// the lower right quarter.
#[expect(clippy::cast_possible_truncation, reason = "bytes of a pattern")]
fn picture(width: u32, height: u32, index: usize, noise: &mut Xorshift) -> Vec<u8> {
    let (w, h) = (width as usize, height as usize);
    let mut data = vec![0_u8; w * h * 4];
    let step = index * 11;
    let (noise_x, noise_y) = (w / 2, h / 2);
    for (y, row) in data.chunks_exact_mut(w * 4).enumerate() {
        for (x, pixel) in row.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let stripe = (x + y + step * 3) as u8;
            pixel[0] = stripe;
            pixel[1] = (y + step) as u8;
            pixel[2] = ((x ^ y) + step * 5) as u8;
            pixel[3] = 255;
        }
        if y >= noise_y {
            for pixel in row[noise_x * 4..].as_chunks_mut::<4>().0 {
                let bits = noise.next();
                pixel.copy_from_slice(&[bits as u8, (bits >> 8) as u8, (bits >> 16) as u8, 255]);
            }
        }
    }
    data
}

/// Reads the speed from the progress reports: the frames and the time between two of them.
///
/// Nothing counts before the warm-up is over, and the window starts at the first report after it.
/// The speed is the frames of the window over the time between its first and last report, so
/// uneven report times do not matter.
#[derive(Debug)]
pub(crate) struct Window {
    warm_up: Duration,
    length: Duration,
    start: Option<(u64, Duration)>,
}

impl Window {
    pub(crate) fn new(timing: &BenchTiming) -> Self {
        Self {
            warm_up: timing.warm_up,
            length: timing.window,
            start: None,
        }
    }

    /// A report: `frame` frames done `at` after the spawn. The speed, once the window is full.
    #[expect(clippy::cast_precision_loss, reason = "frame counts are far below 2^52")]
    pub(crate) fn push(&mut self, frame: u64, at: Duration) -> Option<f64> {
        let Some((first, begun)) = self.start else {
            if at >= self.warm_up && frame >= WARM_UP_FRAMES {
                self.start = Some((frame, at));
            }
            return None;
        };
        let elapsed = at.checked_sub(begun)?;
        if elapsed < self.length || elapsed.is_zero() {
            return None;
        }
        Some(frame.saturating_sub(first) as f64 / elapsed.as_secs_f64())
    }
}

/// The job of a benchmark: the stream's arguments for 60 fps, with no destination.
fn job(encoder: &str, frames: &BenchFrames, bitrate_kbps: u32) -> EncoderJob {
    EncoderJob {
        input: Input::RawPipe,
        width: frames.width,
        height: frames.height,
        rate: Rate::from_fps(BENCH_FPS),
        encoder: encoder.to_owned(),
        video_bitrate_kbps: bitrate_kbps,
        keyframe_interval_sec: KEYFRAME_SEC,
        // A benchmark has no sound; these are never read.
        audio_bitrate_kbps: 0,
        sample_rate: 48_000,
        channels: 2,
        destination: Destination::Discard,
        pcm_port: None,
    }
}

/// Frames per second `encoder` takes at the size of `frames`, at `bitrate_kbps`.
///
/// `cancel` firing, or its sender going away, ends the run: the child is killed and has exited
/// when this returns, with [`BenchError::Cancelled`]. So does every other way out. The frames are
/// written as fast as `ffmpeg` takes them.
pub async fn encoder_fps(
    ffmpeg: &Path,
    encoder: &str,
    frames: Arc<BenchFrames>,
    bitrate_kbps: u32,
    timing: BenchTiming,
    mut cancel: watch::Receiver<bool>,
) -> Result<f64, BenchError> {
    if is_cancelled(&cancel) {
        return Err(BenchError::Cancelled);
    }
    if frames.frames.is_empty() {
        return Err(BenchError::Failed("there are no pictures to encode".to_owned()));
    }
    let args = build_args(&job(encoder, &frames, bitrate_kbps));
    let mut command = ffmpeg_command(ffmpeg);
    command
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let started = Instant::now();
    let mut child = command
        .spawn()
        .map_err(|error| BenchError::Failed(format!("cannot start {}: {error}", ffmpeg.display())))?;
    crate::child_guard::attach(&child);
    let result = measure(&mut child, &frames, &timing, started, &mut cancel).await;
    reap(&mut child).await;
    result
}

fn is_cancelled(cancel: &watch::Receiver<bool>) -> bool {
    *cancel.borrow() || cancel.has_changed().is_err()
}

/// Resolves when the run is cancelled, or the sender is gone.
async fn cancelled(cancel: &mut watch::Receiver<bool>) {
    loop {
        if *cancel.borrow_and_update() {
            return;
        }
        if cancel.changed().await.is_err() {
            return;
        }
    }
}

/// Writes the ring round and round until the pipe breaks.
async fn feed(mut stdin: ChildStdin, frames: Arc<BenchFrames>) -> io::Error {
    let mut index = 0;
    loop {
        if let Err(error) = stdin.write_all(&frames.frames[index % frames.frames.len()]).await {
            return error;
        }
        index += 1;
    }
}

/// Kills the child and waits until it is gone, for at most [`REAP`].
async fn reap(child: &mut Child) {
    let _ = child.start_kill();
    let _ = tokio::time::timeout(REAP, child.wait()).await;
}

async fn measure(
    child: &mut Child,
    frames: &Arc<BenchFrames>,
    timing: &BenchTiming,
    started: Instant,
    cancel: &mut watch::Receiver<bool>,
) -> Result<f64, BenchError> {
    let (Some(stdin), Some(stdout), Some(stderr)) = (child.stdin.take(), child.stdout.take(), child.stderr.take())
    else {
        return Err(BenchError::Failed("ffmpeg has no pipes".to_owned()));
    };
    let mut lines = BufReader::new(stdout).lines();
    let mut errors = BufReader::new(stderr).lines();
    let mut tail: VecDeque<String> = VecDeque::new();
    let mut parser = ProgressParser::default();
    let mut window = Window::new(timing);
    let writer = feed(stdin, Arc::clone(frames));
    tokio::pin!(writer);
    let deadline = tokio::time::sleep_until(started + timing.timeout);
    tokio::pin!(deadline);
    let (mut writing, mut out_open, mut err_open) = (true, true, true);
    let mut write_error: Option<io::Error> = None;

    while out_open || err_open {
        tokio::select! {
            () = cancelled(cancel) => return Err(BenchError::Cancelled),
            () = &mut deadline => return Err(BenchError::TimedOut),
            error = &mut writer, if writing => {
                writing = false;
                write_error = Some(error);
            }
            line = lines.next_line(), if out_open => match line {
                Ok(Some(line)) => {
                    if let Some(block) = parser.push(&line)
                        && let Some(frame) = block.frame
                        && let Some(fps) = window.push(frame, started.elapsed())
                    {
                        return if fps.is_finite() && fps > 0.0 {
                            Ok(fps)
                        } else {
                            Err(BenchError::Failed("the encoder produced no frames".to_owned()))
                        };
                    }
                }
                _ => out_open = false,
            },
            line = errors.next_line(), if err_open => match line {
                Ok(Some(line)) => {
                    if !line.trim().is_empty() {
                        if tail.len() == STDERR_KEPT {
                            tail.pop_front();
                        }
                        tail.push_back(line);
                    }
                }
                _ => err_open = false,
            },
        }
    }
    // Both pipes are closed: the process ended before the window was full.
    let status = tokio::time::timeout(REAP, child.wait()).await.ok().and_then(Result::ok);
    Err(BenchError::Failed(failure_text(&tail, status, write_error.as_ref())))
}

/// The end of stderr, or what else is known, as one line.
fn failure_text(
    tail: &VecDeque<String>,
    status: Option<std::process::ExitStatus>,
    write_error: Option<&io::Error>,
) -> String {
    let mut text = tail.iter().map(|line| line.trim()).collect::<Vec<_>>().join(" | ");
    if text.is_empty() {
        let code = status.and_then(|status| status.code());
        text = match (code, write_error) {
            (Some(code), _) => format!("ffmpeg exited with code {code} before it finished"),
            (None, Some(error)) => format!("ffmpeg closed its input: {error}"),
            (None, None) => "ffmpeg ended before it finished".to_owned(),
        };
    }
    text.chars().take(MESSAGE_MAX).collect()
}

#[cfg(test)]
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    clippy::cast_sign_loss,
    reason = "numbers of a test"
)]
mod tests {
    use std::time::Duration;

    use pretty_assertions::assert_eq;

    use super::*;

    fn at(millis: u64) -> Duration {
        Duration::from_millis(millis)
    }

    fn timing() -> BenchTiming {
        BenchTiming::default()
    }

    /// Reports at `step` ms from 0, at `rate` frames a second, after `slow` ms of nothing.
    fn run(window: &mut Window, rate: f64, step: u64, slow: u64, until: u64) -> Option<f64> {
        let mut now = 0;
        while now <= until {
            let frame = (now.saturating_sub(slow) as f64 / 1000.0 * rate) as u64;
            if let Some(fps) = window.push(frame, at(now)) {
                return Some(fps);
            }
            now += step;
        }
        None
    }

    #[test]
    fn the_window_ignores_the_warm_up() {
        // Fast for the first second (a burst into a full pipe), 50 fps after it. Counting from the
        // start would read about 100.
        let mut window = Window::new(&timing());
        let mut frames = 0.0;
        let mut found = None;
        for tick in 0..40_u64 {
            let now = tick * 250;
            frames += if now <= 1000 { 100.0 / 4.0 * 2.0 } else { 50.0 / 4.0 };
            if let Some(fps) = window.push(frames as u64, at(now)) {
                found = Some(fps);
                break;
            }
        }
        let fps = found.expect("a window");
        assert!((fps - 50.0).abs() < 1.0, "{fps}");
    }

    #[test]
    fn a_slow_start_does_not_change_the_result() {
        let quick = run(&mut Window::new(&timing()), 80.0, 250, 0, 20_000).expect("quick");
        let slow = run(&mut Window::new(&timing()), 80.0, 250, 900, 20_000).expect("slow");
        assert!((quick - 80.0).abs() < 1.0, "{quick}");
        assert!((slow - 80.0).abs() < 1.0, "{slow}");
    }

    #[test]
    fn uneven_report_times_do_not_matter() {
        let even = run(&mut Window::new(&timing()), 120.0, 250, 0, 20_000).expect("even");
        let mut window = Window::new(&timing());
        let mut found = None;
        let mut now = 0_u64;
        let mut turn = 0;
        while found.is_none() && now < 20_000 {
            let frame = (now as f64 / 1000.0 * 120.0) as u64;
            found = window.push(frame, at(now));
            now += [90, 410, 250, 330, 170][turn % 5];
            turn += 1;
        }
        let uneven = found.expect("uneven");
        assert!((even - 120.0).abs() < 1.0, "{even}");
        assert!((uneven - 120.0).abs() < 2.0, "{uneven}");
    }

    #[test]
    fn the_window_waits_for_the_time_and_for_the_frames() {
        let mut window = Window::new(&timing());
        // Past the warm-up in time, but under 30 frames: not open yet.
        assert_eq!(window.push(10, at(1500)), None);
        assert_eq!(window.push(29, at(2000)), None);
        // Opens here, at frame 40.
        assert_eq!(window.push(40, at(2250)), None);
        assert_eq!(window.push(100, at(5000)), None, "2.75 s of a 3 s window");
        let fps = window.push(140, at(5250)).expect("full");
        assert!((fps - 100.0 / 3.0).abs() < 0.01, "{fps}");
    }

    #[test]
    fn the_ring_is_the_same_every_time_and_neighbours_differ() {
        let first = BenchFrames::generate(64, 36);
        let second = BenchFrames::generate(64, 36);
        assert_eq!(first.frames(), second.frames());
        assert_eq!(first.frames().len(), RING);
        for pair in first.frames().windows(2) {
            assert_ne!(pair[0], pair[1]);
        }
        assert_eq!(first.bytes(), 64 * 36 * 4 * RING);
        assert!(first.frames().iter().all(|frame| frame.len() == 64 * 36 * 4));
    }

    #[test]
    fn a_quarter_of_the_frame_is_noise() {
        let frames = BenchFrames::generate(64, 36);
        let (w, h) = (64, 36);
        // The pattern is a function of the position; the noise is not. Count the pixels that are
        // not on the pattern's formula in the first picture.
        let frame = &frames.frames()[0];
        let off = (0..h)
            .flat_map(|y| (0..w).map(move |x| (x, y)))
            .filter(|&(x, y)| {
                let at = (y * w + x) * 4;
                let stripe = (x + y) as u8;
                frame[at] != stripe || frame[at + 1] != y as u8 || frame[at + 2] != ((x ^ y) as u8)
            })
            .count();
        let share = off as f64 / (w * h) as f64;
        assert!((0.23..=0.26).contains(&share), "{share}");
    }

    #[test]
    fn a_cancelled_generation_gives_nothing() {
        let cancel = AtomicBool::new(true);
        assert!(BenchFrames::generate_until(64, 36, &cancel).is_none());
    }
}
