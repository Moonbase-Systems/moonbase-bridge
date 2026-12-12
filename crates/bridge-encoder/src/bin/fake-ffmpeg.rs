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
