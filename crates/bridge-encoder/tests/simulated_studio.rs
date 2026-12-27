//! Two cameras and two microphones of a simulated studio, played by a real `ffmpeg`, opened at
//! different moments and followed over two loops of the pack. Every picture and every sound says
//! in its own content which moment of the pack it is.
//!
//! Needs `ffmpeg` with `libx264` on `PATH`, so it is ignored:
//! `cargo nextest run -p bridge-encoder --run-ignored only -E 'test(/simulated/)' --no-capture`

use std::collections::HashSet;
use std::path::Path;
use std::process::Command;
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use bridge_encoder::{SimulatedCameras, locate};
use bridge_platform::{
    AudioKey, AudioSessionFactory, AudioSink, CameraRequest, FramePixels, LiveSink, LiveSource, MediaClock,
    NoAudioSessions, PACK_FILE, SessionFactory, SessionKey, SimulatedMicrophones, SimulatedStudio,
};

const SECONDS: u64 = 4;
const DURATION_NS: u64 = SECONDS * 1_000_000_000;
const FRAME_NS: u64 = 40_000_000;

struct NoCameras;

impl SessionFactory for NoCameras {
    fn open(
        &self,
        _: &SessionKey,
        _: LiveSink,
    ) -> Result<Box<dyn bridge_platform::Session>, bridge_platform::LiveError> {
        unreachable!("only simulated cameras are opened")
    }
}

/// The luma of picture `n` is `16 + n`, kept exactly by a lossless encode.
fn camera(ffmpeg: &Path, file: &Path) {
    let source = format!("color=black:s=64x36:r=25:d={SECONDS},format=yuv420p,geq=lum=16+N:cb=128:cr=128");
    let status = Command::new(ffmpeg)
        .args(["-hide_banner", "-loglevel", "error", "-f", "lavfi", "-i", &source])
        .args(["-c:v", "libx264", "-qp", "0", "-g", "25", "-pix_fmt", "yuv420p"])
        .arg(file)
        .status()
        .expect("ffmpeg runs");
    assert!(status.success());
}

/// Every sample holds the number of its 10 ms block.
fn microphone(file: &Path) {
    let frames = SECONDS * 48_000;
    let data: Vec<u8> = (0..frames)
        .flat_map(|frame| i16::try_from(frame / 480).expect("short").to_le_bytes())
        .collect();
    let mut wav = b"RIFF\0\0\0\0WAVEfmt \x10\0\0\0\x01\0\x01\0".to_vec();
    wav.extend(48_000_u32.to_le_bytes());
    wav.extend(96_000_u32.to_le_bytes());
    wav.extend(b"\x02\0\x10\0data");
    wav.extend(u32::try_from(data.len()).expect("small").to_le_bytes());
    wav.extend(data);
    std::fs::write(file, wav).expect("wav");
}

#[derive(Default)]
struct Seen {
    seqs: HashSet<u64>,
    /// How far the content of a picture is from the moment it is stamped with.
    content_error_ns: u64,
    /// How long after that moment it arrived.
    late_ns: u64,
    pictures: u64,
}

/// The distance of two places of the loop.
fn apart(a: u64, b: u64) -> u64 {
    let distance = a.abs_diff(b) % DURATION_NS;
    distance.min(DURATION_NS - distance)
}

fn look(studio: &SimulatedStudio, source: &LiveSource, seen: &mut Seen) {
    let Some(frame) = source.frames.borrow().clone() else {
        return;
    };
    if !seen.seqs.insert(frame.seq) {
        return;
    }
    let FramePixels::Cpu { data, .. } = &frame.pixels else {
        panic!("a picture in memory");
    };
    let content = u64::from(data[0] - 16) * FRAME_NS;
    let stamped = (frame.captured_ns - studio.start_ns()) % DURATION_NS;
    seen.content_error_ns = seen.content_error_ns.max(apart(content, stamped));
    seen.late_ns = seen.late_ns.max(MediaClock::now_ns().saturating_sub(frame.captured_ns));
    seen.pictures += 1;
}

#[test]
#[ignore = "needs ffmpeg"]
fn simulated_cameras_and_microphones_advance_together() {
    let ffmpeg = locate(None).expect("ffmpeg");
    let dir = tempfile::tempdir().expect("dir");
    for name in ["a", "b"] {
        camera(&ffmpeg, &dir.path().join(format!("{name}.mp4")));
        microphone(&dir.path().join(format!("{name}.wav")));
    }
    let pack = serde_json::json!({
        "schema": 1, "durationSeconds": SECONDS, "fps": 25,
        "cameras": [ { "file": "a.mp4", "width": 64, "height": 36 }, { "file": "b.mp4", "width": 64, "height": 36 } ],
        "microphones": [ { "file": "a.wav" }, { "file": "b.wav" } ],
    });
    std::fs::write(dir.path().join(PACK_FILE), pack.to_string()).expect("pack");
    let studio = Arc::new(SimulatedStudio::load(dir.path()).expect("pack"));
    let cameras = SimulatedCameras::new(Arc::clone(&studio), ffmpeg, Box::new(NoCameras));
    let microphones = SimulatedMicrophones::new(Arc::clone(&studio), Box::new(NoAudioSessions));

    let open = |name: &str| {
        let (sink, source) = LiveSink::new();
        let key = SessionKey::Camera {
            id: format!("sim:{name}.mp4"),
            request: CameraRequest {
                width: 1280,
                height: 720,
                frame_rate: 30,
            },
        };
        let camera = cameras.open(&key, sink).expect("camera");
        let (sink, live) = AudioSink::new();
        let key = AudioKey::Input {
            endpoint: format!("sim:{name}.wav"),
        };
        let microphone = microphones.open(&key, sink).expect("microphone");
        let reader = live.take_reader().expect("reader");
        (camera, source, microphone, reader)
    };

    thread::sleep(Duration::from_millis(700));
    let mut first = open("a");
    let mut second = None;
    let mut seen = [Seen::default(), Seen::default()];
    let mut sound_error_ns = 0;
    let mut alignment_ns = 0;
    let begin = MediaClock::now_ns();
    while MediaClock::now_ns() - begin < 2 * DURATION_NS + 1_000_000_000 {
        // The second pair joins in the middle of the first round.
        if second.is_none() && MediaClock::now_ns() - begin > 1_700_000_000 {
            second = Some(open("b"));
        }
        for (pair, seen) in [Some(&mut first), second.as_mut()].into_iter().zip(&mut seen) {
            let Some((_, source, _, reader)) = pair else {
                continue;
            };
            look(&studio, source, seen);
            let mut samples = vec![0.0; reader.available_frames()];
            let frames = reader.read(&mut samples);
            if frames > 0 {
                #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "from an i16")]
                let block = (samples[frames - 1] * 32768.0) as u64;
                let end = reader.last_packet_end_ns().expect("stamped") - studio.start_ns();
                let error = apart((block + 1) * 10_000_000, end % DURATION_NS);
                sound_error_ns = sound_error_ns.max(error);
                alignment_ns = alignment_ns.max(error + seen.content_error_ns);
            }
        }
        thread::sleep(Duration::from_millis(2));
    }
    let second = second.expect("opened");
    for (index, seen) in seen.iter().enumerate() {
        println!(
            "camera {index}: {} pictures, content off by at most {} ms, arrived at most {} ms late",
            seen.pictures,
            seen.content_error_ns / 1_000_000,
            seen.late_ns / 1_000_000
        );
    }
    println!(
        "sound off by at most {} us; picture against sound at most {} ms",
        sound_error_ns / 1000,
        alignment_ns / 1_000_000
    );
    // 9 s for the first camera and 7.3 s for the second, at 25 a second.
    assert!(seen[0].pictures > 200 && seen[1].pictures > 150);
    assert!(seen.iter().all(|seen| seen.content_error_ns < FRAME_NS));
    assert!(seen.iter().all(|seen| seen.late_ns < 100_000_000));
    assert!(alignment_ns < 100_000_000);
    drop((first, second));
}
