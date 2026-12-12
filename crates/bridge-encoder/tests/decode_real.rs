//! Video files decoded by the real `ffmpeg` and drawn by the renderer. Skipped without `ffmpeg`
//! on `PATH` (or without a GPU, unless `BRIDGE_REQUIRE_GPU` is set).

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::AtomicU64;
use std::time::{Duration, Instant};

use bridge_contract::ProjectBlob;
use bridge_encoder::VideoSessions;
use bridge_platform::{LiveError, LiveSink, LiveStatus, Session, SessionFactory, SessionKey, SourceManager};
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
        Arc::new(AtomicU64::new(0)),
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
