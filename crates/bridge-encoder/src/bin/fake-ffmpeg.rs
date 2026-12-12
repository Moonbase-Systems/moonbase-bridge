//! Stand-in for `ffmpeg` in tests. Not shipped.
//!
//! It answers `-version`, `-encoders`, and probe encodes (only `libx264` works). Otherwise it
//! pretends to publish to the last argument. A path segment of that address picks the scenario:
//!
//! | Segment | Behaviour |
//! | --- | --- |
//! | `live` (default) | progress every 100 ms with growing `total_size`, ends on `q` |
//! | `slow` | progress with `total_size=0` until `q` or kill |
//! | `refuse` | “Connection refused” on stderr, exit 1 |
//! | `auth` | “Authentication failed” on stderr, exit 1 |
//! | `drop` | live for 300 ms, then “Broken pipe” and exit 1 |
//! | `hang` | live, ignores `q` |
//! | `slowread` | with `-i pipe:0`: takes one frame per 100 ms |
//! | `report` | with `-i pipe:0`: on EOF writes what it saw of the stream to a file |
//!
//! `report` writes `fake-ffmpeg-{last segment}.report` into the temporary directory: the frames
//! read, the longest gap between two frames in milliseconds, and the black frames after the first
//! picture.
//!
//! With `-f rawvideo … -s WxH … -i pipe:0` it reads raw RGBA frames from stdin instead of
//! waiting for `q`, reports the frames read as `frame=`, and ends cleanly on EOF.
//!
//! ## Decoding
//!
//! `-i FILE` alone, and `-i FILE … -f rawvideo pipe:1`, pretend to read a video. The text of
//! `FILE` is the video, for example `fake-video 64x36 frames=10 color=red`:
//!
//! | Word | Meaning |
//! | --- | --- |
//! | `WxH` | size of the picture |
//! | `frames=N` | frames of one decode, at 25 per second for the length |
//! | `color=C` | `red`, `green`, or `blue` |
//! | `alpha` | a `WebM` with an alpha channel, half transparent |
//! | `crash-after=N` | after `N` frames, an error on stderr and exit 1 |
//!
//! Every run appends its arguments as one line to `FILE.log`.

#![allow(clippy::print_stdout, clippy::print_stderr)]

use std::io::{Read, Write};
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant};

const SCENARIOS: [&str; 8] = ["live", "slow", "refuse", "auth", "drop", "hang", "slowread", "report"];

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|arg| arg == "-version") {
        println!("ffmpeg version fake-7.1 Copyright (c) the MoonBase tests");
        return ExitCode::SUCCESS;
    }
    if args.iter().any(|arg| arg == "-encoders") {
        println!("Encoders:\n V..... = Video\n ------");
        for name in ["libx264", "h264_nvenc", "h264_qsv", "h264_amf", "h264_vaapi"] {
            println!(" V....D {name:<20} {name}");
        }
        println!(" A....D aac                  AAC");
        return ExitCode::SUCCESS;
    }
    let codec = args
        .iter()
        .position(|arg| arg == "-c:v")
        .and_then(|index| args.get(index + 1))
        .cloned()
        .unwrap_or_default();
    if args.windows(2).any(|pair| pair[0] == "-f" && pair[1] == "null") {
        if codec == "libx264" {
            return ExitCode::SUCCESS;
        }
        eprintln!("[{codec} @ 0x1] Cannot load nvcuda.dll");
        return ExitCode::FAILURE;
    }

    if let Some(file) = decode_input(&args) {
        return decode(&args, &file);
    }

    let target = args.last().cloned().unwrap_or_default();
    let scenario = target
        .split('/')
        .find(|segment| SCENARIOS.contains(segment))
        .unwrap_or("live");
    let raw = args
        .iter()
        .any(|arg| arg == "pipe:0")
        .then(|| frame_bytes(&args))
        .flatten();
    publish(scenario, &target, raw)
}

/// The file of a probe (`-i FILE` last) or of a decode (`pipe:1` last).
fn decode_input(args: &[String]) -> Option<String> {
    let index = args.iter().position(|arg| arg == "-i")?;
    let file = args.get(index + 1)?;
    let probe = index + 2 == args.len();
    let decode = args.last().is_some_and(|arg| arg == "pipe:1");
    (probe || decode).then(|| file.clone())
}

fn decode(args: &[String], file: &str) -> ExitCode {
    let video = std::fs::read_to_string(file).unwrap_or_default();
    if let Ok(mut log) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(format!("{file}.log"))
    {
        let _ = writeln!(log, "{}", args.join(" "));
    }
    let value = |name: &str| video.split_whitespace().find_map(|word| word.strip_prefix(name));
    let size = video
        .split_whitespace()
        .find_map(|word| word.split_once('x'))
        .and_then(|(width, height)| Some((width.parse::<usize>().ok()?, height.parse::<usize>().ok()?)));
    let Some((width, height)) = size.filter(|_| video.starts_with("fake-video")) else {
        eprintln!("{file}: Invalid data found when processing input");
        return ExitCode::FAILURE;
    };
    let frames: u32 = value("frames=").and_then(|count| count.parse().ok()).unwrap_or(10);
    let crash_after: Option<u32> = value("crash-after=").and_then(|count| count.parse().ok());
    let alpha = video.split_whitespace().any(|word| word == "alpha");
    if !args.iter().any(|arg| arg == "pipe:1") {
        let length = f64::from(frames) / 25.0;
        eprintln!("Input #0, matroska,webm, from '{file}':");
        eprintln!("  Duration: 00:00:{length:05.2}, start: 0.000000, bitrate: 1 kb/s");
        eprintln!("  Stream #0:0: Video: vp9 (Profile 0), yuv420p(tv, progressive), {width}x{height}, 25 fps");
        if alpha {
            eprintln!("    Metadata:\n      alpha_mode      : 1");
        }
        eprintln!("At least one output file must be specified");
        return ExitCode::FAILURE;
    }
    // BT.709 limited range for NV12.
    let (nv12, bgra) = match value("color=") {
        Some("green") => ([173, 42, 26], [0, 255, 0]),
        Some("blue") => ([32, 240, 118], [255, 0, 0]),
        _ => ([63, 102, 240], [0, 0, 255]),
    };
    let bgra_wanted = args.windows(2).any(|pair| pair[0] == "-pix_fmt" && pair[1] == "bgra");
    let (pixels, frame) = if bgra_wanted {
        let pixel = [bgra[0], bgra[1], bgra[2], if alpha { 128 } else { 255 }];
        (
            "bgra(pc, gbr/unknown/unknown, progressive)",
            pixel.repeat(width * height),
        )
    } else {
        let mut frame = vec![nv12[0]; width * height];
        frame.extend([nv12[1], nv12[2]].repeat(width.div_ceil(2) * height.div_ceil(2)));
        ("nv12(tv, bt709, progressive)", frame)
    };
    eprintln!("Output #0, rawvideo, to 'pipe:1':");
    eprintln!("  Stream #0:0: Video: rawvideo (RAW), {pixels}, {width}x{height} [SAR 1:1], q=2-31, 30 fps");
    let looping = args.iter().any(|arg| arg == "-stream_loop");
    let mut stdout = std::io::stdout().lock();
    let mut written = 0;
    while looping || written < frames {
        if crash_after == Some(written) {
            eprintln!("[matroska @ 0x1] Invalid data found when processing input");
            return ExitCode::FAILURE;
        }
        if stdout.write_all(&frame).and_then(|()| stdout.flush()).is_err() {
            return ExitCode::FAILURE;
        }
        written += 1;
    }
    ExitCode::SUCCESS
}

/// Bytes per raw RGBA frame from `-s WxH`.
fn frame_bytes(args: &[String]) -> Option<usize> {
    let size = args
        .iter()
        .position(|arg| arg == "-s")
        .and_then(|index| args.get(index + 1))?;
    let (width, height) = size.split_once('x')?;
    Some(width.parse::<usize>().ok()? * height.parse::<usize>().ok()? * 4)
}

/// What `report` saw of the stream.
#[derive(Default)]
struct Seen {
    last: Option<Instant>,
    max_gap: Duration,
    picture: bool,
    black_after_picture: u64,
}

impl Seen {
    fn frame(&mut self, data: &[u8]) {
        let now = Instant::now();
        if let Some(last) = self.last.replace(now) {
            self.max_gap = self.max_gap.max(now - last);
        }
        if data.starts_with(&[0, 0, 0, 255]) {
            self.black_after_picture += u64::from(self.picture);
        } else {
            self.picture = true;
        }
    }
}

/// Reads frames until EOF, counting them. With `report`, writes what it saw there at the end.
fn read_frames(
    frame_bytes: usize,
    slow: bool,
    report: Option<&std::path::Path>,
    frames: &AtomicU64,
    quit: &AtomicBool,
) {
    let mut buffer = vec![0_u8; frame_bytes];
    let mut stdin = std::io::stdin().lock();
    let mut seen = Seen::default();
    while stdin.read_exact(&mut buffer).is_ok() {
        frames.fetch_add(1, Ordering::SeqCst);
        seen.frame(&buffer);
        if slow {
            thread::sleep(Duration::from_millis(100));
        }
    }
    if let Some(path) = report {
        let text = format!(
            "frames={}\nmax_gap_ms={}\nblack_after_picture={}\n",
            frames.load(Ordering::SeqCst),
            seen.max_gap.as_millis(),
            seen.black_after_picture,
        );
        if let Err(error) = std::fs::write(path, text) {
            eprintln!("cannot write the report: {error}");
        }
    }
    quit.store(true, Ordering::SeqCst);
}

fn publish(scenario: &str, target: &str, raw: Option<usize>) -> ExitCode {
    match scenario {
        "refuse" => {
            thread::sleep(Duration::from_millis(50));
            eprintln!("[tcp @ 0x1] Connection to tcp://fake:1935 failed: Connection refused");
            eprintln!("[out#0/flv @ 0x1] Error opening output {target}: Connection refused");
            return ExitCode::FAILURE;
        }
        "auth" => {
            thread::sleep(Duration::from_millis(50));
            eprintln!("[rtmp @ 0x1] Server error: Authentication failed");
            return ExitCode::FAILURE;
        }
        _ => {}
    }

    let quit = Arc::new(AtomicBool::new(false));
    let read = Arc::new(AtomicU64::new(0));
    if let Some(frame_bytes) = raw {
        let quit = Arc::clone(&quit);
        let read = Arc::clone(&read);
        let slow = scenario == "slowread";
        let report = (scenario == "report").then(|| {
            let name = target.rsplit('/').next().unwrap_or_default();
            std::env::temp_dir().join(format!("fake-ffmpeg-{name}.report"))
        });
        thread::spawn(move || read_frames(frame_bytes, slow, report.as_deref(), &read, &quit));
    } else if scenario != "hang" {
        let quit = Arc::clone(&quit);
        thread::spawn(move || {
            let mut byte = [0_u8; 1];
            while let Ok(1) = std::io::stdin().read(&mut byte) {
                if byte[0] == b'q' {
                    quit.store(true, Ordering::SeqCst);
                    return;
                }
            }
        });
    }

    let started = Instant::now();
    let mut frame: u64 = 0;
    let mut stdout = std::io::stdout();
    loop {
        if quit.load(Ordering::SeqCst) {
            let _ = writeln!(stdout, "frame={frame}\nprogress=end");
            return ExitCode::SUCCESS;
        }
        if scenario == "drop" && started.elapsed() > Duration::from_millis(300) {
            eprintln!("[flv @ 0x1] Failed to write packet: Broken pipe");
            return ExitCode::FAILURE;
        }
        frame = if raw.is_some() {
            read.load(Ordering::SeqCst)
        } else {
            frame + 3
        };
        let size = if scenario == "slow" { 0 } else { frame * 18_000 };
        let _ = write!(
            stdout,
            "frame={frame}\nfps=30.00\nbitrate=4480.0kbits/s\ntotal_size={size}\ndrop_frames=0\nspeed=1.00x\nprogress=continue\n"
        );
        let _ = stdout.flush();
        thread::sleep(Duration::from_millis(100));
    }
}
