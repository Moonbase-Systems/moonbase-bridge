//! How long a film that `ffmpeg` loops takes to come round.
//!
//! The length a file prints is not it: `ffmpeg` adds the length of the sound track as it decodes
//! it, which differs from the printed length by milliseconds up to a tenth of a second, and over
//! an hour of a 2 s loop a miss of 19 ms is 35 s. So the period is measured, once for each file,
//! on a copy of the first loops that `ffmpeg` makes with the same timestamps as a decode:
//! `-stream_loop 2` over the file, the sound decoded, the picture copied (the longest stream
//! counts in the length of a loop in newer `ffmpeg`), and the file once more as a second input,
//! which tells how many sound packets one loop holds.
//!
//! The period is the distance between the ends of the second and third loop. The first loop is
//! left out: `Opus` in `WebM` has its first packet cut by the decoder's pre-skip, and that moved
//! the second loop by half a millisecond, every time, in the files that were tried.

use std::ffi::OsString;
use std::io::{BufRead, Read};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use crate::child_guard;

/// How long the measurement may take before it is given up. A file that needs longer has no
/// period, and so no position.
const TIMEOUT: Duration = Duration::from_secs(60);
/// No film loops faster than this, or slower than a day.
const LONGEST: Duration = Duration::from_hours(24);
const SHORTEST: Duration = Duration::from_millis(10);
/// The text of the measurement is read to this size at most: a loop of every packet of a long film.
const MAX_OUTPUT: u64 = 1 << 28;

/// The arguments of the measurement of `path`.
pub(super) fn period_args(path: &Path) -> Vec<OsString> {
    let mut args: Vec<OsString> = [
        "-hide_banner",
        "-nostdin",
        "-nostats",
        "-loglevel",
        "error",
        "-stream_loop",
        "2",
        "-i",
    ]
    .map(OsString::from)
    .to_vec();
    args.push(path.into());
    args.push("-i".into());
    args.push(path.into());
    args.extend(
        [
            "-map",
            "0:V:0",
            "-c:v",
            "copy",
            "-map",
            "0:a:0",
            "-c:a",
            "pcm_f32le",
            "-map",
            "1:a:0",
            "-c:a",
            "pcm_f32le",
            "-f",
            "framecrc",
            "pipe:1",
        ]
        .map(OsString::from),
    );
    args
}

/// One sound packet: when it ends, in nanoseconds of the stream.
#[derive(Debug, Clone, Copy)]
struct Packet {
    end: i128,
}

/// The period, from the framecrc that [`period_args`] asks for. `None` when the text is not what
/// it should be: no two sound streams, loops that do not hold the same number of packets, or a
/// period that no film has. A wrong period is worse than none.
pub(super) fn parse_period(framecrc: impl BufRead) -> Option<Duration> {
    // The time base of each stream, as numerator and denominator, and whether it is sound.
    let mut bases: Vec<(usize, i128, i128)> = Vec::new();
    let mut audio: Vec<usize> = Vec::new();
    let mut packets: Vec<(usize, Vec<Packet>)> = Vec::new();
    for line in framecrc.lines() {
        let line = line.ok()?;
        if let Some(rest) = line.strip_prefix("#tb ") {
            let (stream, base) = rest.split_once(':')?;
            let (num, den) = base.trim().split_once('/')?;
            bases.push((
                stream.trim().parse().ok()?,
                num.trim().parse().ok()?,
                den.trim().parse().ok()?,
            ));
        } else if let Some(rest) = line.strip_prefix("#media_type ") {
            let (stream, kind) = rest.split_once(':')?;
            if kind.trim() == "audio" {
                audio.push(stream.trim().parse().ok()?);
            }
        } else if !line.starts_with('#') && !line.trim().is_empty() {
            let mut fields = line.split(',').map(str::trim);
            let stream: usize = fields.next()?.parse().ok()?;
            let _dts = fields.next()?;
            let pts: i128 = fields.next()?.parse().ok()?;
            let duration: i128 = fields.next()?.parse().ok()?;
            let &(_, num, den) = bases.iter().find(|(index, ..)| *index == stream)?;
            if den == 0 {
                return None;
            }
            let end = (pts + duration) * num * 1_000_000_000 / den;
            match packets.iter_mut().find(|(index, _)| *index == stream) {
                Some((_, list)) => list.push(Packet { end }),
                None => packets.push((stream, vec![Packet { end }])),
            }
        }
    }
    // The first sound stream is the one `ffmpeg` loops, the second is one loop.
    let [looped, once] = audio[..] else {
        return None;
    };
    let packets_of = |stream: usize| packets.iter().find(|(index, _)| *index == stream).map(|(_, list)| list);
    let (looped, once) = (packets_of(looped)?, packets_of(once)?);
    let (total, first) = (looped.len(), once.len());
    // Three loops: the first as the single pass, and two that have equal counts.
    let rest = total.checked_sub(first)?;
    if first == 0 || rest == 0 || rest % 2 != 0 {
        return None;
    }
    let each = rest / 2;
    let second = looped.get(first + each - 1)?.end;
    let third = looped.last()?.end;
    let period = u64::try_from(third - second).ok()?;
    let period = Duration::from_nanos(period);
    (SHORTEST..=LONGEST).contains(&period).then_some(period)
}

/// How a measurement ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Outcome {
    /// The film comes round after this long.
    Measured(Duration),
    /// `ffmpeg` could not tell, or took too long. Trying again would end the same way.
    Failed,
    /// The measurement was stopped, because the session closed.
    Cancelled,
}

/// What the thread of a measurement and its owner share.
#[derive(Default)]
struct Shared {
    child: Mutex<Option<Child>>,
    /// The owner let go: the measurement ends at once, and nobody wants its result.
    cancelled: AtomicBool,
}

impl Shared {
    fn kill(&self) {
        if let Some(child) = self.child.lock().unwrap_or_else(PoisonError::into_inner).as_mut() {
            // It may have exited already.
            let _ = child.kill();
        }
    }
}

/// A measurement that runs in the background. Dropping it ends `ffmpeg` and waits for the thread.
pub(super) struct Measurement {
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
}

impl std::fmt::Debug for Measurement {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("Measurement").finish_non_exhaustive()
    }
}

impl Measurement {
    /// Starts `ffmpeg` on `path` in a thread of its own and calls `done` with the outcome, on that
    /// thread. Never waits for `ffmpeg`.
    pub(super) fn start(ffmpeg: PathBuf, path: &Path, done: impl FnOnce(Outcome) + Send + 'static) -> Self {
        let shared = Arc::new(Shared::default());
        let args = period_args(path);
        let thread = {
            let shared = Arc::clone(&shared);
            thread::Builder::new()
                .name("film-period".to_owned())
                .spawn(move || done(measure(&ffmpeg, &args, &shared)))
                .ok()
        };
        Self { shared, thread }
    }
}

impl Drop for Measurement {
    fn drop(&mut self) {
        self.shared.cancelled.store(true, Ordering::Release);
        self.shared.kill();
        if let Some(thread) = self.thread.take()
            && thread.join().is_err()
        {
            tracing::warn!("the film period thread panicked");
        }
    }
}

/// Runs the measurement to its end.
fn measure(ffmpeg: &Path, args: &[OsString], shared: &Arc<Shared>) -> Outcome {
    let mut command = Command::new(ffmpeg);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    child_guard::prepare_std(&mut command);
    // The film itself comes first: on Windows the measurement runs below normal priority (this
    // replaces the flags `prepare_std` set, so it sets its window flag again).
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;

        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        const BELOW_NORMAL_PRIORITY_CLASS: u32 = 0x0000_4000;
        command.creation_flags(CREATE_NO_WINDOW | BELOW_NORMAL_PRIORITY_CLASS);
    }
    let stdout = {
        // The lock is held across the spawn, so that a drop that comes in between finds the child.
        let mut slot = shared.child.lock().unwrap_or_else(PoisonError::into_inner);
        if shared.cancelled.load(Ordering::Acquire) {
            return Outcome::Cancelled;
        }
        let Ok(mut child) = command.spawn() else {
            return Outcome::Failed;
        };
        child_guard::attach_std(&child);
        let stdout = child.stdout.take();
        *slot = Some(child);
        stdout
    };
    let Some(stdout) = stdout else {
        shared.kill();
        return Outcome::Failed;
    };
    // The watchdog ends `ffmpeg` after [`TIMEOUT`], unless the reader is done first.
    let (finished, wait) = mpsc::channel::<()>();
    let watchdog = {
        let shared = Arc::clone(shared);
        thread::spawn(move || {
            if matches!(wait.recv_timeout(TIMEOUT), Err(RecvTimeoutError::Timeout)) {
                shared.kill();
            }
        })
    };
    let period = parse_period(std::io::BufReader::new(stdout.take(MAX_OUTPUT)));
    let _ = finished.send(());
    let _ = watchdog.join();
    // A pipe closed early may leave `ffmpeg` writing: it is not needed any more.
    shared.kill();
    let child = shared.child.lock().unwrap_or_else(PoisonError::into_inner).take();
    if let Some(mut child) = child {
        let _ = child.wait();
    }
    match period {
        Some(period) => Outcome::Measured(period),
        None if shared.cancelled.load(Ordering::Acquire) => Outcome::Cancelled,
        None => Outcome::Failed,
    }
}

#[cfg(test)]
mod tests {
    use std::fmt::Write as _;

    use super::*;

    /// The framecrc of `ffmpeg` for a film whose sound has `packet` ticks in a packet at 48 kHz
    /// and whose loops are `period` ticks apart. The loops after the first are `skew`
    /// ticks late, as `Opus` has it. The streams are the picture, the looped sound and the single one.
    fn framecrc(packets: usize, packet: i64, period: i64, skew: i64) -> String {
        framecrc_with(packets, packet, period, skew, false)
    }

    /// With `clamped`, the picture's timestamps never move on: `ffmpeg` does that to a copied picture
    /// that is longer than the loop, whose loops overlap.
    fn framecrc_with(packets: usize, packet: i64, period: i64, skew: i64, clamped: bool) -> String {
        let mut text = String::from("#format: frame checksums\n#version: 2\n");
        for (index, kind, base) in [
            (0, "video", "1/12800"),
            (1, "audio", "1/48000"),
            (2, "audio", "1/48000"),
        ] {
            let _ = write!(text, "#tb {index}: {base}\n#media_type {index}: {kind}\n");
        }
        let packet_line = |stream: i64, pts: i64| format!("{stream}, {pts}, {pts}, {packet}, 4096, 0x0\n");
        for loop_number in 0..3_i64 {
            for index in 0..i64::try_from(packets).unwrap() {
                let pts = index * packet + loop_number * period + if loop_number > 0 { skew } else { 0 };
                text += &packet_line(1, pts);
                if loop_number == 0 {
                    text += &packet_line(2, pts);
                }
                let picture = if clamped { 7 } else { pts };
                let _ = writeln!(text, "0, {picture}, {picture}, 512, 100, 0x0");
            }
        }
        text
    }

    fn parse(text: &str) -> Option<Duration> {
        parse_period(text.as_bytes())
    }

    #[test]
    fn the_period_is_the_distance_between_the_second_and_the_third_loop() {
        // 88 packets of 1024, and a loop that is 2043.356 ms: more than the sound, less than a packet more.
        let text = framecrc(87, 1024, 98_081, 0);
        let period = parse(&text).expect("period");
        assert!(period.abs_diff(Duration::from_nanos(2_043_354_166)) < Duration::from_micros(1));
    }

    #[test]
    fn a_first_loop_that_is_off_does_not_count() {
        let exact = framecrc(100, 960, 96_384, 0);
        let skewed = framecrc(100, 960, 96_384, 24);
        assert_eq!(parse(&exact), Some(Duration::from_millis(2008)));
        assert_eq!(
            parse(&skewed),
            parse(&exact),
            "the later loops are 24 ticks late: the first to second is wrong, the second to third is not"
        );
    }

    #[test]
    fn the_picture_does_not_take_part() {
        assert_eq!(
            parse(&framecrc_with(75, 960, 72_384, 0, true)),
            Some(Duration::from_millis(1508))
        );
    }

    #[test]
    fn a_text_that_is_not_three_loops_has_no_period() {
        assert_eq!(parse(""), None);
        assert_eq!(parse("#tb 0: 1/48000\n#media_type 0: audio\n"), None);
        let text = framecrc(10, 960, 9_600, 0);
        // A packet more in the single pass than in the loops.
        let extra = format!("{text}2, 99999, 99999, 960, 4096, 0x0\n");
        assert_eq!(parse(&extra), None, "the loops do not split in two");
        // Not a time base.
        assert_eq!(parse(&text.replace("#tb 1: 1/48000", "#tb 1: 1/0")), None);
        // A loop of nothing.
        assert_eq!(parse(&framecrc(10, 960, 0, 0)), None);
    }

    #[test]
    fn the_command_reads_the_file_twice_and_loops_one() {
        let args = period_args(Path::new("/clips/a"));
        let line = args
            .iter()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect::<Vec<_>>()
            .join(" ");
        assert_eq!(
            line,
            "-hide_banner -nostdin -nostats -loglevel error -stream_loop 2 -i /clips/a -i /clips/a \
             -map 0:V:0 -c:v copy -map 0:a:0 -c:a pcm_f32le -map 1:a:0 -c:a pcm_f32le -f framecrc pipe:1"
        );
    }

    /// The loops as they are heard: a 50 ms click at the start of the sound of a film, whose
    /// sound is shorter or longer than its picture, in `MP4` with AAC and in `WebM` with Opus.
    /// The measured period must be the time between two clicks of the real decode, to a
    /// millisecond, and that is not the length the file prints. Skipped without `ffmpeg`, or
    /// when it cannot make the clip.
    #[test]
    fn the_period_is_what_the_decode_of_the_loop_plays() {
        use std::process::Command;

        use bridge_platform::VideoKey;
        use bridge_project::Rate;

        use crate::decode::{AviReader, Chunk, decode_args_for};

        let Some(ffmpeg) = crate::locate(None) else {
            return;
        };
        let dir = tempfile::tempdir().expect("dir");
        let clips = [
            ("short.mp4", "2", "1.9", ["-c:v", "libx264", "-c:a", "aac"]),
            ("long.mp4", "2", "2.3", ["-c:v", "libx264", "-c:a", "aac"]),
            ("same.webm", "2", "2", ["-c:v", "libvpx-vp9", "-c:a", "libopus"]),
            ("short.webm", "2", "1.5", ["-c:v", "libvpx-vp9", "-c:a", "libopus"]),
            ("long.webm", "2", "2.4", ["-c:v", "libvpx-vp9", "-c:a", "libopus"]),
        ];
        for (name, picture, sound, codecs) in clips {
            let path = dir.path().join(name);
            let made = Command::new(&ffmpeg)
                .args(["-hide_banner", "-loglevel", "error", "-y", "-f", "lavfi", "-i"])
                .arg(format!("testsrc=size=160x90:rate=25:duration={picture}"))
                .args(["-f", "lavfi", "-i"])
                .arg(format!(
                    "aevalsrc='if(lt(t,0.05),0.8*sin(2*PI*1000*t),0)':s=44100:d={sound}"
                ))
                .args(codecs)
                .arg(&path)
                .status()
                .expect("ffmpeg runs");
            if !made.success() {
                continue;
            }
            let (sender, received) = mpsc::channel();
            let measurement = Measurement::start(ffmpeg.clone(), &path, move |outcome| {
                let _ = sender.send(outcome);
            });
            let Outcome::Measured(period) = received.recv_timeout(Duration::from_secs(30)).expect("an outcome") else {
                panic!("{name}: no period");
            };
            drop(measurement);

            let key = VideoKey {
                sha256: "0".repeat(64),
                start_ms: 0,
                end_ms: None,
                looping: true,
                rate_milli: 1000,
                fps: Rate::from_fps(25.0),
                restart_on_activate: false,
                autoplay: true,
                sound: true,
                preview: false,
            };
            let mut args = decode_args_for(&path, &key, Duration::ZERO, false, None, true);
            args.pop();
            args.extend(["-t", "30", "pipe:1"].map(OsString::from));
            let mut child = Command::new(&ffmpeg)
                .args(&args)
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()
                .expect("ffmpeg runs");
            let mut avi = AviReader::new(
                std::io::BufReader::new(child.stdout.take().expect("pipe")),
                160 * 90 * 3 / 2,
            );
            let mut heard: Vec<f32> = Vec::new();
            while let Ok(Some(chunk)) = avi.next_chunk() {
                if let Chunk::Sound(bytes) = chunk {
                    heard.extend(
                        bytes
                            .as_chunks::<4>()
                            .0
                            .iter()
                            .map(|sample| f32::from_le_bytes(*sample)),
                    );
                }
            }
            let _ = child.wait();
            // The sound is mono: one value for every frame.
            let mut onsets: Vec<usize> = Vec::new();
            for (at, sample) in heard.iter().enumerate() {
                if sample.abs() > 0.3 && onsets.last().is_none_or(|last| at - last > 24_000) {
                    onsets.push(at);
                }
            }
            assert!(onsets.len() >= 8, "{name}: {} clicks", onsets.len());
            // The first click is the start of the file, not a turn of the loop: with Opus the
            // clicks of the later loops sit about 23 ms after the line of the first.
            onsets.remove(0);
            let turns = u32::try_from(onsets.len() - 1).expect("turns");
            #[expect(clippy::cast_precision_loss, reason = "a few hundred thousand frames")]
            let heard_period = (onsets[onsets.len() - 1] - onsets[0]) as f64 / 48.0 / f64::from(turns);
            let measured = period.as_secs_f64() * 1000.0;
            assert!(
                (heard_period - measured).abs() < 1.0,
                "{name}: the loop is heard every {heard_period} ms, the measurement says {measured} ms"
            );
        }
    }
}
