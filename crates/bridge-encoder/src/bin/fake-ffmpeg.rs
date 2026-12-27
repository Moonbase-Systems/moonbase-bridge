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
//! | `slowreport` | `slowread` and `report` |
//! | `slowaudio` | with `-i tcp://ADDR`: reads the audio at about half its speed |
//! | `noaudio` | with `-i tcp://ADDR`: never opens the audio input |
//! | `packets` | `report`, and takes the second frame only after 4096 frames of audio, as `ffmpeg` 8 does |
//!
//! ## Benchmark
//!
//! A run with `-f null` and `-i pipe:0` reads raw RGBA frames, as the benchmark of an encoder
//! does, and reports `frame=` every 250 ms. The encoder's name (`-c:v`) picks what it does:
//!
//! | Encoder | Behaviour |
//! | --- | --- |
//! | `fake-rate-N` | takes `N` frames a second |
//! | `fake-hang` | takes frames, but always reports `frame=0` |
//! | `libx264` | takes 200 frames a second |
//! | other | “Cannot load nvcuda.dll” on stderr, exit 1 |
//!
//! ## Recording
//!
//! A last argument `file:PATH` is a recording. Segments of `PATH` split on `/` and `\` pick the
//! scenario as above, so the folder's name decides. The file is made when the process starts and
//! grows with `total_size`; `q` or EOF ends it with a short trailer. Like `ffmpeg -n`, it prints
//! "already exists" and exits with status 0 when the file is there. More scenarios:
//!
//! | Segment | Behaviour |
//! | --- | --- |
//! | `nospace` | live for 300 ms, then “No space left on device” and exit 1 |
//! | `stuck` | live, ignores `q` and EOF |
//! | `nofile` | reports progress but never makes the file; ends cleanly |
//! | `lostfile` | live, but deletes the file when it ends, and exits 0 |
//! | `frozen` | live for 300 ms, then `total_size` stops while the blocks go on; ends on `q` and EOF |
//! | `silent` | live for 300 ms, then prints nothing at all and ignores `q` and EOF |
//!
//! A recording whose file name starts with `ok-` runs as `live`, whatever the folder says: a test
//! can make a second run in the same folder behave.
//!
//! `report` writes `fake-ffmpeg-{last segment}.report` into the temporary directory: the frames
//! read, the longest gap between two frames in milliseconds, and the black frames after the first
//! picture. With a PCM input it adds `audio_connected`, `audio_frames` (8-byte f32 stereo
//! frames), `audio_peak` and `audio_eof`.
//!
//! With `-f rawvideo … -s WxH … -i pipe:0` it reads raw RGBA frames from stdin instead of
//! waiting for `q`, reports the frames read as `frame=`, and ends cleanly on EOF. Like `ffmpeg`
//! it opens `-i tcp://ADDR` (f32le, 48 kHz, stereo) only after it has read the first frame.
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
//! | `empty=seek\|all` | a decode with `-ss`, or every decode, gets no picture: exit 1 without an output |
//!
//! | `sound` | the file has a sound track; with `-f avi … pipe:1` the picture and the sound come as an AVI |
//! | `sound-channels=1\|2` | channels of that sound, 1 by default |
//! | `sound-frames=N` | frames of sound of one decode, 1920 for every picture by default |
//! | `sound-lead=N` | the sound runs this many pictures ahead of the picture in the stream |
//! | `short-picture-at=N` | the picture `N` has one byte too few |
//! | `stall-at=K` `stall-ms=M` | before the picture `K` of the first decode, sleep `M` ms |
//!
//! Every run appends its arguments as one line to `FILE.log`.
//!
//! With `-f framecrc pipe:1` it measures the loop period of the sound (three loops of it, and one
//! more pass of the file as a second input), as `ffmpeg` prints it. Its arguments go to
//! `FILE.period.log`.
//!
//! | Word | Meaning |
//! | --- | --- |
//! | `period-samples=N` | ticks of 1/48000 between two loops, `sound-frames` by default |
//! | `period-skew=N` | the loops after the first are this many ticks late, as `Opus` has it |
//! | `period-fail=1` | the measurement exits with an error |
//! | `period-hang=1` | the measurement sleeps for ten minutes |
//!
//! The AVI of a decode with sound has a `JUNK` chunk of odd size, `LIST movi`, then pictures
//! (`00dc`) and sound (`01wb`, 1024 frames each, the last one shorter). The first byte of the
//! picture `n` of a decode is `n % 256`. Each sound frame has its position in the decode, counted
//! from 0 and going on over loops, as the value of every channel. It is a ramp, not a sound. The
//! sound is written for the first `sound-frames` frames of every loop. It writes as fast as the
//! pipe takes it, and `FILE.alive` holds the number of pictures written.
//!
//! With `-f f32le … pipe:1` it pretends to decode audio. `FILE` starts with `fake-audio`:
//!
//! | Word | Meaning |
//! | --- | --- |
//! | `channels=1\|2` | channels of the output, 2 by default |
//! | `samples=N` | frames of one decode, 48 000 by default; with `-stream_loop` they repeat |
//! | `level=X` | the constant value of every sample, 0.25 by default |
//! | `fail=1` | after the samples, an error on stderr and exit 1 |
//! | `hang=1` | describes its output, then writes nothing and rewrites `FILE.alive` every 20 ms |
//!
//! It writes as fast as the pipe takes it, as `ffmpeg` does.

#![allow(clippy::print_stdout, clippy::print_stderr)]

use std::io::{Read, Write};
use std::net::TcpStream;
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

const SCENARIOS: [&str; 18] = [
    "live",
    "slow",
    "refuse",
    "auth",
    "drop",
    "hang",
    "slowread",
    "report",
    "slowreport",
    "slowaudio",
    "noaudio",
    "packets",
    "nospace",
    "stuck",
    "nofile",
    "lostfile",
    "frozen",
    "silent",
];

/// What the audio thread saw of the PCM input.
#[derive(Default)]
struct AudioSeen {
    connected: AtomicBool,
    frames: AtomicU64,
    /// The peak sample as `f32` bits.
    peak: AtomicU32,
    eof: AtomicBool,
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|arg| arg == "-version") {
        println!("ffmpeg version fake-7.1 Copyright (c) the Moonbase tests");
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
        if args.iter().any(|arg| arg == "pipe:0")
            && let Some(frame_bytes) = frame_bytes(&args)
        {
            return bench(&codec, frame_bytes);
        }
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
        .split(['/', '\\'])
        .find(|segment| SCENARIOS.contains(segment))
        .unwrap_or("live");
    let scenario = if target
        .rsplit(['/', '\\'])
        .next()
        .is_some_and(|name| name.starts_with("ok-"))
    {
        "live"
    } else {
        scenario
    };
    let raw = args
        .iter()
        .any(|arg| arg == "pipe:0")
        .then(|| frame_bytes(&args))
        .flatten();
    let audio_addr = args
        .windows(2)
        .filter(|pair| pair[0] == "-i")
        .find_map(|pair| pair[1].strip_prefix("tcp://"))
        .map(str::to_owned);
    let file = target.strip_prefix("file:").map(str::to_owned);
    let no_overwrite = args.iter().any(|arg| arg == "-n");
    publish(
        scenario,
        &target,
        raw,
        audio_addr,
        file.map(|path| (path, no_overwrite)).as_ref(),
    )
}

/// The frames per second a benchmark of `codec` takes, or `None` when the encoder fails.
fn bench_rate(codec: &str) -> Option<f64> {
    match codec {
        "fake-hang" => Some(0.0),
        "libx264" => Some(200.0),
        other => other.strip_prefix("fake-rate-")?.parse().ok(),
    }
}

/// A benchmark run: takes frames at the encoder's rate and reports them every 250 ms, until
/// stdin ends or the process is killed.
fn bench(codec: &str, frame_bytes: usize) -> ExitCode {
    let Some(rate) = bench_rate(codec) else {
        thread::sleep(Duration::from_millis(50));
        eprintln!("[{codec} @ 0x1] Cannot load nvcuda.dll");
        return ExitCode::FAILURE;
    };
    let frames = Arc::new(AtomicU64::new(0));
    let done = Arc::new(AtomicBool::new(false));
    {
        let (frames, done) = (Arc::clone(&frames), Arc::clone(&done));
        thread::spawn(move || {
            let mut buffer = vec![0_u8; frame_bytes];
            let mut stdin = std::io::stdin().lock();
            let started = Instant::now();
            let mut taken = 0_u64;
            while stdin.read_exact(&mut buffer).is_ok() {
                taken += 1;
                if rate > 0.0 {
                    // Frame `taken` is done at `taken / rate` seconds: a fixed pace, which catches
                    // up after a late wake-up.
                    #[expect(clippy::cast_precision_loss, reason = "a test tool")]
                    let due = started + Duration::from_secs_f64(taken as f64 / rate);
                    if let Some(wait) = due.checked_duration_since(Instant::now()) {
                        thread::sleep(wait);
                    }
                    frames.store(taken, Ordering::SeqCst);
                }
            }
            done.store(true, Ordering::SeqCst);
        });
    }
    let mut stdout = std::io::stdout();
    loop {
        let finished = done.load(Ordering::SeqCst);
        let frame = frames.load(Ordering::SeqCst);
        let end = if finished { "end" } else { "continue" };
        let _ = write!(stdout, "frame={frame}\nfps=0.00\nspeed=N/A\nprogress={end}\n");
        let _ = stdout.flush();
        if finished {
            return ExitCode::SUCCESS;
        }
        thread::sleep(Duration::from_millis(250));
    }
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
    if args.windows(2).any(|pair| pair[0] == "-f" && pair[1] == "framecrc") {
        return measure_period(args, file, &video);
    }
    if let Ok(mut log) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(format!("{file}.log"))
    {
        let _ = writeln!(log, "{}", args.join(" "));
    }
    if args.windows(2).any(|pair| pair[0] == "-f" && pair[1] == "f32le") {
        return decode_audio(args, file, &video);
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
        if video.split_whitespace().any(|word| word == "sound") {
            eprintln!("  Stream #0:1: Audio: opus, 48000 Hz, stereo, fltp");
        }
        eprintln!("At least one output file must be specified");
        return ExitCode::FAILURE;
    }
    let seeks = args.iter().any(|arg| arg == "-ss");
    if value("empty=").is_some_and(|which| which == "all" || (which == "seek" && seeks)) {
        eprintln!(
            "[out#0/avi @ 0x1] Nothing was written into output file, because at least one of its streams received no packets."
        );
        eprintln!("Conversion failed!");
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
    let looping = args.iter().any(|arg| arg == "-stream_loop");
    if args.windows(2).any(|pair| pair[0] == "-f" && pair[1] == "avi") {
        let picture = Picture {
            pixels,
            width,
            height,
            frame: &frame,
        };
        return decode_avi(file, &video, &picture, frames, looping);
    }
    eprintln!("Output #0, rawvideo, to 'pipe:1':");
    eprintln!("  Stream #0:0: Video: rawvideo (RAW), {pixels}, {width}x{height} [SAR 1:1], q=2-31, 30 fps");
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

/// A picture the fake decodes to.
struct Picture<'a> {
    /// The pixel format and its colour tags, as `ffmpeg` prints them.
    pixels: &'a str,
    width: usize,
    height: usize,
    frame: &'a [u8],
}

/// One chunk of an AVI: the name, the size, the data, and a padding byte for an odd size.
fn avi_chunk(name: [u8; 4], data: &[u8]) -> Vec<u8> {
    let mut chunk = name.to_vec();
    chunk.extend(u32::try_from(data.len()).unwrap_or(u32::MAX).to_le_bytes());
    chunk.extend(data);
    if data.len() % 2 == 1 {
        chunk.push(0);
    }
    chunk
}

/// The writer of the AVI of a decode with sound.
struct AviOut<'a> {
    out: std::io::StdoutLock<'a>,
    has_sound: bool,
    channels: usize,
    /// Frames of sound in one loop.
    sound_frames: usize,
    /// Frames of the loop written, and the loops finished before it.
    in_loop: usize,
    loops: usize,
}

impl AviOut<'_> {
    fn write(&mut self, bytes: &[u8]) -> bool {
        self.out.write_all(bytes).and_then(|()| self.out.flush()).is_ok()
    }

    /// Sound of the loop up to the frame `upto`, in chunks of 1024.
    #[expect(clippy::cast_precision_loss, reason = "a position the test reads back is below 2^24")]
    fn sound_to(&mut self, upto: usize) -> bool {
        let upto = upto.min(self.sound_frames);
        while self.has_sound && self.in_loop < upto {
            let count = 1024.min(upto - self.in_loop);
            let mut data = Vec::with_capacity(count * self.channels * 4);
            for at in 0..count {
                let position = (self.loops * self.sound_frames + self.in_loop + at) as f32;
                for _ in 0..self.channels {
                    data.extend(position.to_le_bytes());
                }
            }
            self.in_loop += count;
            if !self.write(&avi_chunk(*b"01wb", &data)) {
                return false;
            }
        }
        true
    }
}

/// The decode of `FILE` as the AVI of a decode with sound. See the table at the top.
fn decode_avi(file: &str, video: &str, picture: &Picture<'_>, frames: u32, looping: bool) -> ExitCode {
    let value = |name: &str| -> Option<usize> {
        video
            .split_whitespace()
            .find_map(|word| word.strip_prefix(name))
            .and_then(|count| count.parse().ok())
    };
    let channels = value("sound-channels=").unwrap_or(1);
    let lead = value("sound-lead=").unwrap_or(0);
    let stall = value("stall-at=").zip(value("stall-ms="));
    let short = value("short-picture-at=");
    let has_sound = video.split_whitespace().any(|word| word == "sound");
    eprintln!("Output #0, avi, to 'pipe:1':");
    eprintln!(
        "  Stream #0:0: Video: rawvideo (NV12 / 0x3231564E), {}, {}x{} [SAR 1:1], q=2-31, 30 fps, 30 tbn",
        picture.pixels, picture.width, picture.height
    );
    if has_sound {
        let layout = if channels == 1 { "mono" } else { "stereo" };
        eprintln!("  Stream #0:1: Audio: pcm_f32le ([3][0][0][0] / 0x0003), 48000 Hz, {layout}, flt, 1536 kb/s");
    }
    let mut avi = AviOut {
        out: std::io::stdout().lock(),
        has_sound,
        channels,
        sound_frames: value("sound-frames=").unwrap_or(frames as usize * 1920),
        in_loop: 0,
        loops: 0,
    };
    let mut head = b"RIFF".to_vec();
    head.extend(u32::MAX.to_le_bytes());
    head.extend(b"AVI ");
    head.extend(avi_chunk(*b"JUNK", &[0; 3]));
    head.extend(b"LIST");
    head.extend(u32::MAX.to_le_bytes());
    head.extend(b"movi");
    if !avi.write(&head) {
        return ExitCode::FAILURE;
    }
    let mut pictures = 0_u64;
    loop {
        for n in 0..frames as usize {
            if avi.loops == 0
                && let Some((at, ms)) = stall
                && at == n
            {
                thread::sleep(Duration::from_millis(ms as u64));
            }
            // The sound is ahead of the picture by `lead` pictures.
            if !avi.sound_to((n + 1 + lead) * 1920) {
                return ExitCode::FAILURE;
            }
            let mut data = picture.frame.to_vec();
            data[0] = u8::try_from(n % 256).unwrap_or(0);
            if short == Some(n) {
                data.pop();
            }
            if !avi.write(&avi_chunk(*b"00dc", &data)) {
                return ExitCode::FAILURE;
            }
            pictures += 1;
            let _ = std::fs::write(format!("{file}.alive"), pictures.to_string());
        }
        // The rest of the sound of the loop.
        if !avi.sound_to(usize::MAX) {
            return ExitCode::FAILURE;
        }
        avi.loops += 1;
        avi.in_loop = 0;
        if !looping {
            return ExitCode::SUCCESS;
        }
    }
}

/// The measurement of the loop period of `FILE`: the framecrc of three loops of its sound, as
/// `ffmpeg` writes it, and the sound of one loop as a second stream. See the table at the top.
/// Its arguments go to `FILE.period.log`, not to `FILE.log`, which only decodes write.
fn measure_period(args: &[String], file: &str, video: &str) -> ExitCode {
    use std::fmt::Write as _;

    if let Ok(mut log) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(format!("{file}.period.log"))
    {
        let _ = writeln!(log, "{}", args.join(" "));
    }
    let word = |name: &str| video.split_whitespace().find_map(|word| word.strip_prefix(name));
    let number = |name: &str| word(name).and_then(|count| count.parse::<usize>().ok());
    if video.split_whitespace().any(|word| word == "period-hang=1") {
        thread::sleep(Duration::from_secs(600));
    }
    if !video.starts_with("fake-video")
        || !video.split_whitespace().any(|word| word == "sound")
        || video.split_whitespace().any(|word| word == "period-fail=1")
    {
        eprintln!("{file}: Stream map '0:a:0' matches no streams");
        return ExitCode::FAILURE;
    }
    let frames = number("frames=").unwrap_or(10);
    let sound_frames = number("sound-frames=").unwrap_or(frames * 1920);
    // The distance of the loops, in ticks of 1/48000, and how late the loops after the first are.
    let period = number("period-samples=").unwrap_or(sound_frames);
    let skew = number("period-skew=").unwrap_or(0);
    let mut out = String::from("#format: frame checksums\n#version: 2\n#hash: CRC32\n");
    for (index, kind, base) in [(0, "video", "1/25"), (1, "audio", "1/48000"), (2, "audio", "1/48000")] {
        let _ = write!(out, "#tb {index}: {base}\n#media_type {index}: {kind}\n");
    }
    for loop_number in 0..3 {
        let mut at = 0;
        while at < sound_frames {
            let length = 1024.min(sound_frames - at);
            let pts = loop_number * period + at + if loop_number > 0 { skew } else { 0 };
            let _ = writeln!(out, "1, {pts}, {pts}, {length}, {}, 0x0", length * 4);
            if loop_number == 0 {
                let _ = writeln!(out, "2, {pts}, {pts}, {length}, {}, 0x0", length * 4);
            }
            at += length;
        }
    }
    let mut stdout = std::io::stdout().lock();
    if stdout.write_all(out.as_bytes()).and_then(|()| stdout.flush()).is_err() {
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}

/// The audio decode of `FILE`, whose text is `video`.
fn decode_audio(args: &[String], file: &str, video: &str) -> ExitCode {
    let value = |name: &str| video.split_whitespace().find_map(|word| word.strip_prefix(name));
    if !video.starts_with("fake-audio") {
        eprintln!("{file}: Invalid data found when processing input");
        return ExitCode::FAILURE;
    }
    let channels: usize = value("channels=").and_then(|count| count.parse().ok()).unwrap_or(2);
    let samples: usize = value("samples=").and_then(|count| count.parse().ok()).unwrap_or(48_000);
    let level: f32 = value("level=").and_then(|level| level.parse().ok()).unwrap_or(0.25);
    let layout = if channels == 1 { "mono" } else { "stereo" };
    eprintln!("Input #0, wav, from '{file}':");
    eprintln!("  Stream #0:0: Audio: pcm_s16le ([1][0][0][0] / 0x0001), 44100 Hz, {layout}, s16, 705 kb/s");
    eprintln!("Output #0, f32le, to 'pipe:1':");
    eprintln!("  Stream #0:0: Audio: pcm_f32le, 48000 Hz, {layout}, flt, 1536 kb/s");
    if video.split_whitespace().any(|word| word == "hang=1") {
        let mut beats = 0_u64;
        loop {
            beats += 1;
            let _ = std::fs::write(format!("{file}.alive"), beats.to_string());
            thread::sleep(Duration::from_millis(20));
        }
    }
    let looping = args.iter().any(|arg| arg == "-stream_loop");
    let block = vec![level.to_le_bytes(); 480 * channels].concat();
    let mut stdout = std::io::stdout().lock();
    let mut left = samples;
    while looping || left > 0 {
        if left == 0 {
            left = samples;
            if samples == 0 {
                break;
            }
        }
        let frames = left.min(480);
        if stdout
            .write_all(&block[..frames * channels * 4])
            .and_then(|()| stdout.flush())
            .is_err()
        {
            return ExitCode::FAILURE;
        }
        left -= frames;
    }
    if video.split_whitespace().any(|word| word == "fail=1") {
        eprintln!("[wav @ 0x1] Invalid data found when processing input");
        return ExitCode::FAILURE;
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
/// `first` is signalled after the first frame: `ffmpeg` opens its other inputs only then. The second
/// frame waits for `first_packet` frames of audio.
#[expect(clippy::too_many_arguments, reason = "a test tool")]
fn read_frames(
    frame_bytes: usize,
    slow: bool,
    report: Option<&std::path::Path>,
    frames: &AtomicU64,
    quit: &AtomicBool,
    first: &mpsc::Sender<()>,
    audio: &AudioSeen,
    wait_for_audio: bool,
    first_packet: u64,
) {
    let mut buffer = vec![0_u8; frame_bytes];
    let mut stdin = std::io::stdin().lock();
    let mut seen = Seen::default();
    while stdin.read_exact(&mut buffer).is_ok() {
        if frames.fetch_add(1, Ordering::SeqCst) == 0 {
            let _ = first.send(());
            while audio.frames.load(Ordering::SeqCst) < first_packet {
                thread::sleep(Duration::from_millis(1));
            }
        }
        seen.frame(&buffer);
        if slow {
            thread::sleep(Duration::from_millis(100));
        }
    }
    if let Some(path) = report {
        if wait_for_audio {
            let until = Instant::now() + Duration::from_secs(1);
            while !audio.eof.load(Ordering::SeqCst) && Instant::now() < until {
                thread::sleep(Duration::from_millis(5));
            }
        }
        let text = format!(
            "frames={}\nmax_gap_ms={}\nblack_after_picture={}\naudio_connected={}\naudio_frames={}\naudio_peak={:.6}\naudio_eof={}\n",
            frames.load(Ordering::SeqCst),
            seen.max_gap.as_millis(),
            seen.black_after_picture,
            u8::from(audio.connected.load(Ordering::SeqCst)),
            audio.frames.load(Ordering::SeqCst),
            f32::from_bits(audio.peak.load(Ordering::SeqCst)),
            u8::from(audio.eof.load(Ordering::SeqCst)),
        );
        if let Err(error) = std::fs::write(path, text) {
            eprintln!("cannot write the report: {error}");
        }
    }
    quit.store(true, Ordering::SeqCst);
}

/// Connects to the PCM listener after the first frame and reads f32le stereo frames until EOF.
/// `slowaudio` reads about half as fast as the audio plays; `noaudio` never connects.
fn read_audio(scenario: &str, addr: &str, first: &mpsc::Receiver<()>, audio: &AudioSeen, quit: &AtomicBool) {
    if first.recv().is_err() || scenario == "noaudio" {
        return;
    }
    let Ok(mut stream) = TcpStream::connect(addr) else {
        return;
    };
    audio.connected.store(true, Ordering::SeqCst);
    let slow = scenario == "slowaudio";
    let mut buffer = [0_u8; 8192];
    // Bytes of a frame that arrived split across two reads.
    let mut rest: Vec<u8> = Vec::new();
    let mut peak = 0.0_f32;
    while !quit.load(Ordering::SeqCst) {
        match stream.read(&mut buffer) {
            Ok(0) | Err(_) => break,
            Ok(count) => {
                rest.extend_from_slice(&buffer[..count]);
                let whole = rest.len() / 8 * 8;
                for sample in rest[..whole].as_chunks::<4>().0 {
                    let value = f32::from_le_bytes(*sample);
                    peak = peak.max(value.abs());
                }
                audio.frames.fetch_add((whole / 8) as u64, Ordering::SeqCst);
                audio.peak.store(peak.to_bits(), Ordering::SeqCst);
                rest.drain(..whole);
            }
        }
        if slow {
            // 1024 frames of audio per 43 ms of reading.
            thread::sleep(Duration::from_millis(43));
        }
    }
    audio.eof.store(true, Ordering::SeqCst);
}

/// The recording file of a run: its path, and whether an existing file is refused (`-n`).
type Recording = (String, bool);

/// Makes the recording file. `Err` is the exit code of a process that could not.
fn open_recording(scenario: &str, (path, no_overwrite): &Recording) -> Result<Option<std::fs::File>, ExitCode> {
    if scenario == "nofile" {
        return Ok(None);
    }
    let mut options = std::fs::OpenOptions::new();
    options.write(true);
    if *no_overwrite {
        options.create_new(true);
    } else {
        options.create(true).truncate(true);
    }
    match options.open(path) {
        Ok(file) => Ok(Some(file)),
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            // `ffmpeg` 6 exits with status 0 here.
            eprintln!("File '{path}' already exists. Exiting.");
            Err(ExitCode::SUCCESS)
        }
        Err(error) => {
            eprintln!("[out#0/matroska @ 0x1] Error opening output {path}: {error}");
            Err(ExitCode::FAILURE)
        }
    }
}

/// The scenarios that fail before anything is published.
fn refused(scenario: &str, target: &str) -> Option<ExitCode> {
    match scenario {
        "refuse" => {
            thread::sleep(Duration::from_millis(50));
            eprintln!("[tcp @ 0x1] Connection to tcp://fake:1935 failed: Connection refused");
            eprintln!("[out#0/flv @ 0x1] Error opening output {target}: Connection refused");
            Some(ExitCode::FAILURE)
        }
        "auth" => {
            thread::sleep(Duration::from_millis(50));
            eprintln!("[rtmp @ 0x1] Server error: Authentication failed");
            Some(ExitCode::FAILURE)
        }
        _ => None,
    }
}

/// What the muxer does at the end: writes the trailer, or (`lostfile`) loses the file.
fn end_recording(scenario: &str, file: &mut std::fs::File, path: &str) {
    if scenario == "lostfile" {
        let _ = std::fs::remove_file(path);
    } else {
        let _ = file.write_all(b"TRAILER");
    }
}

/// The muxer writes `bytes` more.
fn grow_recording(file: &mut std::fs::File, bytes: u64) {
    let _ = file.write_all(&vec![0x1a; usize::try_from(bytes).unwrap_or(0)]);
}

fn publish(
    scenario: &str,
    target: &str,
    raw: Option<usize>,
    audio_addr: Option<String>,
    recording: Option<&Recording>,
) -> ExitCode {
    if let Some(code) = refused(scenario, target) {
        return code;
    }

    let mut file = None;
    if let Some(recording) = recording {
        match open_recording(scenario, recording) {
            Ok(opened) => file = opened,
            Err(code) => return code,
        }
    }
    let mut written: u64 = 0;
    let quit = Arc::new(AtomicBool::new(false));
    let read = Arc::new(AtomicU64::new(0));
    if let Some(frame_bytes) = raw {
        let quit = Arc::clone(&quit);
        let read = Arc::clone(&read);
        let slow = scenario == "slowread" || scenario == "slowreport";
        let report = ["report", "slowreport", "packets"].contains(&scenario).then(|| {
            let name = target.rsplit('/').next().unwrap_or_default();
            std::env::temp_dir().join(format!("fake-ffmpeg-{name}.report"))
        });
        let seen = Arc::new(AudioSeen::default());
        let (first_tx, first_rx) = mpsc::channel();
        let wait_for_audio = audio_addr.is_some() && scenario != "noaudio";
        let first_packet = if scenario == "packets" { 4096 } else { 0 };
        if let Some(addr) = audio_addr {
            let (quit, seen, scenario) = (Arc::clone(&quit), Arc::clone(&seen), scenario.to_owned());
            thread::spawn(move || read_audio(&scenario, &addr, &first_rx, &seen, &quit));
        }
        thread::spawn(move || {
            read_frames(
                frame_bytes,
                slow,
                report.as_deref(),
                &read,
                &quit,
                &first_tx,
                &seen,
                wait_for_audio,
                first_packet,
            );
        });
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
    let mut frozen_size: Option<u64> = None;
    loop {
        if quit.load(Ordering::SeqCst) && scenario != "stuck" && scenario != "silent" {
            if let (Some(file), Some((path, _))) = (file.as_mut(), recording) {
                end_recording(scenario, file, path);
            }
            let _ = writeln!(stdout, "frame={frame}\nprogress=end");
            return ExitCode::SUCCESS;
        }
        if scenario == "drop" && started.elapsed() > Duration::from_millis(300) {
            eprintln!("[flv @ 0x1] Failed to write packet: Broken pipe");
            return ExitCode::FAILURE;
        }
        if scenario == "nospace" && started.elapsed() > Duration::from_millis(300) {
            eprintln!("[out#0/matroska @ 0x1] Error submitting a packet to the muxer: No space left on device");
            return ExitCode::FAILURE;
        }
        frame = if raw.is_some() {
            read.load(Ordering::SeqCst)
        } else {
            frame + 3
        };
        let mut size = if scenario == "slow" { 0 } else { frame * 18_000 };
        if scenario == "frozen" && started.elapsed() > Duration::from_millis(300) {
            // The disk takes nothing more: the size stays where it was.
            size = *frozen_size.get_or_insert(size);
        }
        if scenario == "silent" && started.elapsed() > Duration::from_millis(300) {
            thread::sleep(Duration::from_millis(100));
            continue;
        }
        if let Some(file) = file.as_mut()
            && size > written
        {
            grow_recording(file, size - written);
            written = size;
        }
        let _ = write!(
            stdout,
            "frame={frame}\nfps=30.00\nbitrate=4480.0kbits/s\ntotal_size={size}\ndrop_frames=0\nspeed=1.00x\nprogress=continue\n"
        );
        let _ = stdout.flush();
        thread::sleep(Duration::from_millis(100));
    }
}
