//! Video files decoded by the real `ffmpeg` and drawn by the renderer. Skipped without `ffmpeg`
//! on `PATH` (or without a GPU, unless `BRIDGE_REQUIRE_GPU` is set).

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};

use bridge_contract::ProjectBlob;
use bridge_encoder::{Rate, VideoSessions};
use bridge_platform::{
    AudioSink, FramePixels, LiveError, LiveSink, LiveStatus, Session, SessionFactory, SessionKey, SourceManager,
    TickHint, VideoKey, VisualSounds,
};
use bridge_project::Project;
use bridge_render::{Compositor, Frame, Gpu, Size, layout};
use serde_json::{Value, json};

struct NoDevices;

impl SessionFactory for NoDevices {
    fn open(&self, _: &SessionKey, _: LiveSink) -> Result<Box<dyn Session>, LiveError> {
        Err(LiveError {
            code: "unsupported",
            message: "no devices".to_owned(),
        })
    }
}

const VIDEO_ASSET: &str = "00000000-0000-4000-8000-000000000004";
const VIDEO_SOURCE: &str = "00000000-0000-4000-8000-000000000011";

/// Why a test does nothing.
#[expect(clippy::print_stderr, reason = "tells why the test did nothing")]
fn skip<T>(why: &str) -> Option<T> {
    eprintln!("skipping: {why}");
    None
}

fn gpu() -> Option<Gpu> {
    match Gpu::new() {
        Ok(gpu) => Some(gpu),
        Err(error) if std::env::var_os("BRIDGE_REQUIRE_GPU").is_none() => skip(&error.to_string()),
        Err(error) => panic!("BRIDGE_REQUIRE_GPU is set: {error}"),
    }
}

/// Writes a one second clip of one colour as the asset `sha256` into `dir`.
fn clip(ffmpeg: &Path, dir: &Path, sha256: &str, color: &str, size: &str, encode: &[&str]) -> Option<()> {
    let status = Command::new(ffmpeg)
        .args(["-hide_banner", "-loglevel", "error", "-y", "-f", "lavfi", "-i"])
        .arg(format!("color=c={color}:size={size}:rate=25:duration=1"))
        .args(encode)
        .arg(dir.join(sha256))
        .status()
        .expect("ffmpeg runs");
    if status.success() {
        Some(())
    } else {
        skip("this ffmpeg cannot make the test clip")
    }
}

/// A black 200x100 frame with one video element over all of it.
fn project(sha256: &str, looping: bool) -> Project {
    let mut document: Value = serde_json::from_str(include_str!(
        "../../bridge-project/tests/fixtures/studio/elements-all.json"
    ))
    .expect("json");
    let project = &mut document["project"];
    project["settings"]["outputProfile"]["width"] = json!(200);
    project["settings"]["outputProfile"]["height"] = json!(100);
    project["settings"]["outputProfile"]["frameRate"] = json!(30);
    let asset = project["assets"]
        .as_array_mut()
        .expect("assets")
        .iter_mut()
        .find(|asset| asset["id"] == VIDEO_ASSET)
        .expect("video asset");
    asset["location"] = json!({ "kind": "storageKey", "key": "video" });
    asset["metadata"]["sha256"] = json!(sha256);
    let mut element = project["scenes"]
        .as_array()
        .expect("scenes")
        .iter()
        .flat_map(|scene| scene["elements"].as_array().expect("elements"))
        .find(|element| element["type"] == "video")
        .expect("video element")
        .clone();
    assert_eq!(element["sourceId"], VIDEO_SOURCE);
    element["transform"]["width"] = json!(200);
    element["transform"]["height"] = json!(100);
    element["settings"]["fitMode"] = json!("fill");
    element["settings"]["loop"] = json!(looping);
    let scene = &mut project["scenes"][0];
    scene["background"] = json!({ "kind": "color", "color": "#000000" });
    scene["groups"] = json!([]);
    scene["elements"] = json!([element]);
    let Value::Object(map) = document else { unreachable!() };
    bridge_project::parse(&ProjectBlob(map)).expect("project").project
}

struct Bench {
    dir: tempfile::TempDir,
    ffmpeg: PathBuf,
    compositor: Compositor,
    manager: Arc<SourceManager>,
}

fn bench() -> Option<Bench> {
    let Some(ffmpeg) = bridge_encoder::locate(None) else {
        return skip("no ffmpeg on PATH");
    };
    let mut compositor = Compositor::new(gpu()?, Size::new(200.0, 100.0));
    let dir = tempfile::tempdir().expect("dir");
    let sessions = VideoSessions::new(
        Some(ffmpeg.clone()),
        dir.path().to_owned(),
        Box::new(NoDevices),
        Arc::new(TickHint::new()),
    );
    let manager = Arc::new(SourceManager::manual(
        Box::new(sessions),
        Duration::from_secs(10),
        Duration::from_secs(2),
    ));
    compositor.set_sources(Arc::clone(&manager));
    Some(Bench {
        dir,
        ffmpeg,
        compositor,
        manager,
    })
}

impl Bench {
    fn render(&mut self, project: &Project) -> Frame {
        self.compositor.update_live(project, project.scenes.first());
        self.manager.sweep(Instant::now());
        let size = Size::new(200.0, 100.0);
        let list = layout(project, &project.scenes[0], size, &self.compositor.media_sizes());
        self.compositor.render(&list).expect("frame")
    }

    /// Draws until the middle of the picture is near `want`.
    fn expect_colour(&mut self, project: &Project, want: [u8; 4]) {
        let until = Instant::now() + Duration::from_secs(10);
        loop {
            let got = self.render(project).pixel(100, 50);
            if got.iter().zip(want).all(|(got, want)| got.abs_diff(want) <= 4) {
                return;
            }
            let failed = self.manager.sessions().iter().find_map(|(_, source)| {
                let status = source.status.borrow().clone();
                match status {
                    LiveStatus::Failed(error) => Some(error.message),
                    LiveStatus::Starting | LiveStatus::Live => None,
                }
            });
            assert!(Instant::now() < until, "pixel is {got:?}, want {want:?}; {failed:?}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn frames_seen(&self) -> u64 {
        self.manager
            .sessions()
            .first()
            .and_then(|(_, source)| source.frames.borrow().as_ref().map(|frame| frame.seq))
            .unwrap_or(0)
    }
}

const H264: &[&str] = &["-c:v", "libx264", "-pix_fmt", "yuv420p", "-f", "mp4"];

#[test]
fn an_h264_file_is_drawn_and_its_last_frame_comes_back() {
    let Some(mut bench) = bench() else { return };
    let digest = "a".repeat(64);
    if clip(&bench.ffmpeg, bench.dir.path(), &digest, "red", "64x36", H264).is_none() {
        return;
    }
    let project = project(&digest, false);
    bench.expect_colour(&project, [255, 0, 0, 255]);
    // To its end: one second, and it stays.
    std::thread::sleep(Duration::from_millis(1500));
    let last = bench.frames_seen();
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(bench.frames_seen(), last, "a video without loop stops");
    bench.expect_colour(&project, [255, 0, 0, 255]);

    // Off Program past the linger time, then back: the decoder closed, the picture is the last.
    bench.compositor.update_live(&project, None);
    bench.manager.sweep(Instant::now() + Duration::from_secs(11));
    assert!(bench.manager.sessions().is_empty());
    bench.expect_colour(&project, [255, 0, 0, 255]);
}

#[test]
fn a_looping_file_plays_past_its_end() {
    let Some(mut bench) = bench() else { return };
    let digest = "b".repeat(64);
    if clip(&bench.ffmpeg, bench.dir.path(), &digest, "blue", "64x36", H264).is_none() {
        return;
    }
    let project = project(&digest, true);
    bench.expect_colour(&project, [0, 0, 255, 255]);
    std::thread::sleep(Duration::from_millis(1300));
    let seen = bench.frames_seen();
    std::thread::sleep(Duration::from_millis(300));
    assert!(bench.frames_seen() > seen, "the loop stopped");
}

#[test]
fn a_webm_file_keeps_its_alpha() {
    let Some(mut bench) = bench() else { return };
    let digest = "c".repeat(64);
    // Half transparent green, with an odd size.
    let encode = [
        "-vf",
        "format=yuva420p,colorchannelmixer=aa=0.5",
        "-c:v",
        "libvpx-vp9",
        "-pix_fmt",
        "yuva420p",
        "-f",
        "webm",
    ];
    if clip(&bench.ffmpeg, bench.dir.path(), &digest, "0x00ff00", "63x35", &encode).is_none() {
        return;
    }
    let project = project(&digest, true);
    bench.expect_colour(&project, [0, 128, 0, 255]);
}

#[test]
fn an_odd_sized_file_without_alpha_is_drawn() {
    let Some(mut bench) = bench() else { return };
    let digest = "d".repeat(64);
    let encode = ["-c:v", "libvpx-vp9", "-pix_fmt", "yuv420p", "-f", "webm"];
    if clip(&bench.ffmpeg, bench.dir.path(), &digest, "0x00ff00", "63x35", &encode).is_none() {
        return;
    }
    let project = project(&digest, true);
    bench.expect_colour(&project, [0, 255, 0, 255]);
}

// --- Sound ---------------------------------------------------------------------------------

/// The major version of `ffmpeg`, `None` for a build that does not say (a git build).
fn major_version(ffmpeg: &Path) -> Option<u32> {
    let output = Command::new(ffmpeg).arg("-version").output().ok()?;
    let text = String::from_utf8_lossy(&output.stdout).into_owned();
    let version = text.lines().next()?.split_whitespace().nth(2)?.to_owned();
    version.split('.').next()?.trim_start_matches('n').parse().ok()
}

/// A 0.6 s clip, 64x36 at 30 fps, with a white picture and a 1 kHz beep in its first 0.2 s and
/// black and silence after. The sound track is `sound_seconds` long.
fn flash_and_beep(ffmpeg: &Path, dir: &Path, sha256: &str, sound_seconds: f64) -> Option<()> {
    let status = Command::new(ffmpeg)
        .args(["-hide_banner", "-loglevel", "error", "-y", "-f", "lavfi", "-i"])
        .arg("color=c=black:s=64x36:r=30:d=0.6,drawbox=x=0:y=0:w=iw:h=ih:color=white:t=fill:enable='lt(t,0.2)'")
        .args(["-f", "lavfi", "-i"])
        .arg(format!(
            "sine=f=1000:r=48000:d={sound_seconds},volume=volume=0:enable='gte(t,0.2)'"
        ))
        .args(["-c:v", "libx264", "-pix_fmt", "yuv420p", "-c:a", "aac", "-f", "mp4"])
        .arg(dir.join(sha256))
        .status()
        .expect("ffmpeg runs");
    if status.success() {
        Some(())
    } else {
        skip("this ffmpeg cannot make the test clip")
    }
}

#[expect(clippy::cast_precision_loss, reason = "times of some seconds in ns")]
/// For each loop, the time in ms from the white picture to the beep, over `loops` loops of the
/// clip played by the real `ffmpeg` and the real sound path.
fn flash_to_beep(ffmpeg: &Path, sound_seconds: f64, loops: usize) -> Option<Vec<f64>> {
    let dir = tempfile::tempdir().expect("dir");
    let digest = "b".repeat(64);
    flash_and_beep(ffmpeg, dir.path(), &digest, sound_seconds)?;
    let sounds = VisualSounds::default();
    let sessions = VideoSessions::new(
        Some(ffmpeg.to_owned()),
        dir.path().to_owned(),
        Box::new(NoDevices),
        Arc::new(TickHint::new()),
    )
    .with_sounds(sounds.clone());
    let manager = SourceManager::manual(Box::new(sessions), Duration::from_secs(10), Duration::from_secs(2));
    let key = VideoKey {
        sha256: digest,
        start_ms: 0,
        end_ms: None,
        looping: true,
        rate_milli: 1000,
        fps: Rate::from_fps(30.0),
        restart_on_activate: false,
        autoplay: true,
        sound: true,
        preview: false,
    };
    let (sink, live) = AudioSink::new();
    let _attachment = sounds.attach(SessionKey::Video(key.clone()), sink);
    let video = manager.acquire(SessionKey::Video(key));
    manager.sweep(Instant::now());
    let source = video.source();

    // Rising edges of the picture: the time of the first frame that is white after a black one.
    let (mut flashes, mut was_white, mut last_seq) = (Vec::new(), false, 0);
    let mut reader = None;
    let mut samples: Vec<f32> = Vec::new();
    let mut buffer = vec![0.0; 4800];
    let mut origin = None;
    let until = Instant::now() + Duration::from_secs(40);
    while flashes.len() < loops && Instant::now() < until {
        if let Some(frame) = source.frames.borrow().clone()
            && frame.seq > last_seq
        {
            last_seq = frame.seq;
            if let FramePixels::Cpu { data, .. } = &frame.pixels {
                let white = data[0] > 128;
                if white && !was_white {
                    flashes.push(frame.captured_ns);
                }
                was_white = white;
            }
        }
        if reader.is_none() {
            reader = live.take_reader();
        }
        if let Some(reader) = reader.as_mut() {
            loop {
                let frames = reader.read(&mut buffer);
                if frames == 0 {
                    break;
                }
                samples.extend_from_slice(&buffer[..frames]);
            }
            if origin.is_none() && reader.written_frames() > 0 {
                // The time of the first sample: the end of the newest packet, less what was written.
                let written = reader.written_frames();
                if let Some(end) = reader.last_packet_end_ns()
                    && reader.written_frames() == written
                {
                    origin = Some(end.saturating_sub(written * 1_000_000_000 / 48_000));
                }
            }
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    drop(video);
    let origin = origin?;
    // Onsets of the beep: the first frame above the threshold after at least 50 ms below it.
    let (mut onsets, mut quiet) = (Vec::new(), 4800_usize);
    for (at, sample) in samples.iter().enumerate() {
        if sample.abs() > 0.03 {
            if quiet >= 2400 {
                onsets.push(origin + at as u64 * 1_000_000_000 / 48_000);
            }
            quiet = 0;
        } else {
            quiet += 1;
        }
    }
    // The loops of the sound that is shown are paired with the flashes in order.
    let pairs: Vec<f64> = flashes
        .iter()
        .zip(&onsets)
        .map(|(flash, onset)| (*onset as f64 - *flash as f64) / 1e6)
        .collect();
    Some(pairs)
}

#[test]
#[expect(
    clippy::cast_precision_loss,
    reason = "times of some seconds in ns and a count of ten"
)]
fn flash_and_beep_stay_together_over_ten_loops_when_the_tracks_are_equal() {
    let Some(ffmpeg) = bridge_encoder::locate(None) else {
        let _: Option<()> = skip("no ffmpeg on PATH");
        return;
    };
    let Some(pairs) = flash_to_beep(&ffmpeg, 0.6, 10) else {
        return;
    };
    eprintln!("flash to beep, ms: {pairs:.1?}");
    assert!(pairs.len() >= 8, "only {} beeps matched a flash", pairs.len());
    // The plan's limit is 40 ms, with no growth from the first loops to the last.
    assert!(pairs.iter().all(|pair| pair.abs() <= 40.0), "{pairs:?}");
    let third = pairs.len() / 3;
    let mean = |part: &[f64]| part.iter().sum::<f64>() / part.len() as f64;
    let drift = mean(&pairs[pairs.len() - third..]) - mean(&pairs[..third]);
    assert!(
        drift.abs() <= 16.0,
        "the beep moved {drift} ms against the flash: {pairs:?}"
    );
}

#[test]
fn flash_and_beep_stay_together_when_the_sound_is_shorter_than_the_picture() {
    let Some(ffmpeg) = bridge_encoder::locate(None) else {
        let _: Option<()> = skip("no ffmpeg on PATH");
        return;
    };
    // Looping a file whose tracks differ in length drifts on ffmpeg before 8 (the sound of the
    // second loop is cut), so this runs only where the fix is.
    let Some(major) = major_version(&ffmpeg).filter(|major| *major >= 8) else {
        eprintln!("skipping: uneven tracks loop together only on ffmpeg 8 or later");
        return;
    };
    let Some(pairs) = flash_to_beep(&ffmpeg, 0.5, 10) else {
        return;
    };
    eprintln!("ffmpeg {major}, flash to beep, ms: {pairs:.1?}");
    assert!(pairs.len() >= 8, "only {} beeps matched a flash", pairs.len());
    assert!(pairs.iter().all(|pair| pair.abs() <= 40.0), "{pairs:?}");
}
