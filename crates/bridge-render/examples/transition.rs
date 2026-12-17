//! Plays fades between two scenes through the Program loop, as it runs on air, and measures them.
//!
//! No device and no window: the scenes hold a color, a shape, a picture, and a text box. One
//! switch a second, each a 500 ms fade. Every mixed frame is compared with what the fade must
//! draw, `held·(1−p) + new·p`, from reference frames of the two scenes. It prints the late
//! frames, the mixed frames of each fade, the largest pixel error, the share of frame intervals
//! within 2 ms of the period, and the private bytes and handles of the process at fade 5 and
//! after the last one. It exits non-zero when a limit is missed.
//!
//! `transition [seconds] [size] [fps]`: for example `transition 60 1080p 60`, `size` being
//! `720p`, `1080p`, `4k` or `WIDTHxHEIGHT`.

#![allow(
    clippy::print_stdout,
    clippy::print_stderr,
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss
)]

#[path = "../tests/common/mod.rs"]
mod common;

use std::process::ExitCode;
use std::sync::Arc;
use std::time::{Duration, Instant};

use bridge_contract::SceneId;
use bridge_render::{
    AssetDir, Compositor, Frame, FrameBus, Gpu, ProgramRenderer, Size, TextureStatus, fade_progress, layout,
};
use bridge_session::{LoadedProject, ProgramView};
use common::{IMAGE_ASSET, document_with, parse, picture, scene, set_image_asset, shape, store_png, transform};
use serde_json::{Value, json};
use tokio::sync::watch;

const FADE_MS: f64 = 500.0;
const FADE: &str = "00000000-0000-4000-8000-000000000020";
const SCENE_A: u32 = 2;
const SCENE_B: u32 = 3;
const TEXT_SOURCE: &str = "00000000-0000-4000-8000-000000000013";
/// Pixels compared: every `STRIDE`-th, a prime, so the samples fall on every column.
const STRIDE: usize = 97;

/// What a run must keep to (acceptance of stage 10).
const MAX_PIXEL_ERROR: u8 = 1;
const MIN_INTERVALS_IN_TIME: f64 = 0.99;
const INTERVAL_SLACK_MS: f64 = 2.0;
const MAX_MEMORY_GROWTH: u64 = 2 * 1024 * 1024;
/// Windows opens and closes a handle or two of its own (239 to 236 over 149 fades). A fade that
/// leaks one passes this within four fades.
const MAX_HANDLE_GROWTH: u64 = 3;

fn scene_id(number: u32) -> SceneId {
    SceneId::from(format!("00000000-0000-4000-8000-{number:012}").as_str())
}

fn text_box(id: u32, [x, y, width, height]: [f64; 4], text: &str, color: &str) -> Value {
    json!({
        "id": format!("00000000-0000-4000-8000-{id:012}"),
        "name": "Text",
        "parentGroupId": null,
        "transform": transform(x, y, width, height),
        "crop": { "left": 0, "right": 0, "top": 0, "bottom": 0 },
        "appearance": { "opacity": 1 },
        "effects": [],
        "visibility": true,
        "locked": false,
        "type": "text",
        "sourceId": TEXT_SOURCE,
        "settings": {
            "text": text, "fontFamily": "Roboto", "fontSize": height / 3.0, "fontWeight": 700,
            "fontStyle": "normal", "color": "#ffffff", "textAlign": "center", "verticalAlign": "middle",
            "lineHeight": 1.2, "letterSpacing": 0, "wrap": true, "overflow": "clip", "maxLines": null,
            "backgroundColor": color, "backgroundOpacity": 1, "padding": 8,
            "strokeColor": null, "strokeWidth": 0, "shadow": null,
            "underline": false, "strikethrough": false, "sizing": "fixed"
        }
    })
}

/// One scene: a color, a shape, a picture, and a text, placed in thirds of a `w` by `h` frame.
fn make_scene(number: u32, [w, h]: [f64; 2], color: &str, fill: &str, kind: &str, label: &str) -> Value {
    let elements = vec![
        shape(
            10 + number,
            [w / 12.0, h / 8.0, w / 3.0, h / 3.0],
            &json!({ "shapeType": kind, "fillColor": fill }),
        ),
        picture(20 + number, [w / 2.0, h / 8.0, w / 3.0, h / 3.0], "fill", 0.0, true),
        text_box(30 + number, [w / 12.0, h / 2.0, w * 5.0 / 6.0, h / 3.0], label, fill),
    ];
    let mut scene = scene(number, json!({ "kind": "color", "color": color }), elements, &[]);
    scene["settings"]["defaultTransitionId"] = json!(FADE);
    scene
}

/// The pixels of a picture of `size` by `size`: a diagonal gradient.
fn gradient(size: u32) -> Vec<u8> {
    (0..size * size)
        .flat_map(|index| {
            let (x, y) = (index % size, index / size);
            [(x * 255 / size) as u8, (y * 255 / size) as u8, 128, 255]
        })
        .collect()
}

fn parse_size(text: &str) -> Option<(u32, u32)> {
    match text {
        "720p" => Some((1280, 720)),
        "1080p" => Some((1920, 1080)),
        "4k" => Some((3840, 2160)),
        _ => {
            let (w, h) = text.split_once('x')?;
            Some((w.parse().ok()?, h.parse().ok()?))
        }
    }
}

/// Private bytes and open handles of this process.
#[cfg(windows)]
#[expect(unsafe_code, reason = "Win32 process counters")]
fn process_counters() -> Option<(u64, u64)> {
    use windows::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS_EX};
    use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessHandleCount};

    // SAFETY: the pseudo handle of the current process is always valid, and `counters` is the
    // size `GetProcessMemoryInfo` is told.
    unsafe {
        let process = GetCurrentProcess();
        let mut counters = PROCESS_MEMORY_COUNTERS_EX {
            cb: size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32,
            ..PROCESS_MEMORY_COUNTERS_EX::default()
        };
        GetProcessMemoryInfo(process, std::ptr::from_mut(&mut counters).cast(), counters.cb).ok()?;
        let mut handles = 0;
        GetProcessHandleCount(process, &raw mut handles).ok()?;
        Some((counters.PrivateUsage as u64, u64::from(handles)))
    }
}

/// Anonymous memory and open files of this process.
#[cfg(not(windows))]
fn process_counters() -> Option<(u64, u64)> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    let kib: u64 = status
        .lines()
        .find_map(|line| line.strip_prefix("RssAnon:"))?
        .trim()
        .trim_end_matches("kB")
        .trim()
        .parse()
        .ok()?;
    let handles = std::fs::read_dir("/proc/self/fd").ok()?.count() as u64;
    Some((kib * 1024, handles))
}

/// The largest difference between two frames, over every `STRIDE`-th byte.
fn distance(a: &[u8], b: &[u8]) -> u8 {
    a.iter()
        .zip(b)
        .step_by(STRIDE)
        .map(|(a, b)| a.abs_diff(*b))
        .max()
        .unwrap_or(0)
}

/// The largest difference between `frame` and `held·(1−p) + new·p`.
fn mix_error(frame: &[u8], held: &[u8], new: &[u8], progress: f64) -> u8 {
    frame
        .iter()
        .zip(held)
        .zip(new)
        .step_by(STRIDE)
        .map(|((frame, held), new)| {
            let want = f64::from(*held) * (1.0 - progress) + f64::from(*new) * progress;
            (f64::from(*frame) - want).abs().round().min(255.0) as u8
        })
        .max()
        .unwrap_or(0)
}

/// What the fade being watched has shown so far.
struct Fading {
    first: u64,
    mixed: u32,
    worst: u8,
}

/// Everything the run measured.
#[derive(Default)]
struct Report {
    fades: u32,
    wrong_count: Vec<(u32, u32)>,
    worst: u8,
    intervals: Vec<f64>,
    at_fade_5: Option<(u64, u64)>,
    /// After the last fade, so at the same moment of a fade as `at_fade_5`.
    at_last_fade: Option<(u64, u64)>,
}

/// Frames to follow: the reference frames of both scenes and the fade that runs.
struct Watch {
    frames: [Vec<u8>; 2],
    period_ms: f64,
    expected: u32,
    /// The scene a switch moves to, an index into `frames`.
    target: usize,
    fading: Option<Fading>,
    last: Option<(u64, u64)>,
    report: Report,
}

impl Watch {
    fn see(&mut self, frame: &Frame) {
        if let Some((seq, drawn)) = self.last
            && frame.seq == seq + 1
        {
            self.report.intervals.push((frame.drawn_ns - drawn) as f64 / 1e6);
        }
        self.last = Some((frame.seq, frame.drawn_ns));

        let (held, new) = (&self.frames[1 - self.target], &self.frames[self.target]);
        if distance(&frame.data, new) <= MAX_PIXEL_ERROR {
            if let Some(fading) = self.fading.take() {
                self.report.fades += 1;
                self.report.worst = self.report.worst.max(fading.worst);
                if fading.mixed != self.expected || frame.seq != fading.first + u64::from(fading.mixed) {
                    self.report.wrong_count.push((self.report.fades, fading.mixed));
                }
                let counters = process_counters();
                if self.report.fades == 5 {
                    self.report.at_fade_5 = counters;
                }
                self.report.at_last_fade = counters;
            }
            return;
        }
        if self.fading.is_none() && distance(&frame.data, held) <= MAX_PIXEL_ERROR {
            return;
        }
        let fading = self.fading.get_or_insert(Fading {
            first: frame.seq,
            mixed: 0,
            worst: 0,
        });
        let elapsed = (frame.seq - fading.first + 1) as f64 * self.period_ms;
        let progress = fade_progress(elapsed, FADE_MS, bridge_project::FadeCurve::Linear);
        fading.worst = fading.worst.max(mix_error(&frame.data, held, new, progress));
        fading.mixed += 1;
    }
}

fn main() -> ExitCode {
    match run() {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(error) => {
            eprintln!("transition: {error}");
            ExitCode::FAILURE
        }
    }
}

/// The two scenes at `width` by `height` and `fps`, with the picture stored in `dir`.
fn project(dir: &std::path::Path, (width, height): (u32, u32), fps: f64) -> Arc<LoadedProject> {
    let dims = [f64::from(width), f64::from(height)];
    let sha = store_png(dir, 64, 64, &gradient(64));
    let mut document = document_with(vec![
        make_scene(SCENE_A, dims, "#1e293b", "#e11d48", "rectangle", "A"),
        make_scene(SCENE_B, dims, "#f59e0b", "#2563eb", "ellipse", "B"),
    ]);
    set_image_asset(&mut document, &sha, 64, 64);
    let project = &mut document["project"];
    project["settings"]["outputProfile"]["width"] = json!(width);
    project["settings"]["outputProfile"]["height"] = json!(height);
    project["settings"]["outputProfile"]["frameRate"] = json!(fps);
    project["transitions"] = json!([{ "id": FADE, "durationMs": FADE_MS, "easing": "linear", "type": "fade", "settings": { "curve": "linear" } }]);
    Arc::new(LoadedProject {
        revision: 1,
        project: parse(document),
        issues: Vec::new(),
    })
}

/// Draws each scene alone with a compositor of its own, the picture loaded.
fn reference_frames(
    loaded: &LoadedProject,
    size: Size,
    assets: AssetDir,
) -> Result<[Vec<u8>; 2], Box<dyn std::error::Error>> {
    let mut compositor = Compositor::new(Gpu::new()?, size);
    compositor.set_assets(assets);
    let asset = loaded
        .project
        .asset(&IMAGE_ASSET.into())
        .ok_or("the picture asset is gone")?;
    let until = Instant::now() + Duration::from_secs(10);
    loop {
        compositor.update_textures(1);
        match compositor.texture_status(asset) {
            TextureStatus::Loading if Instant::now() < until => std::thread::sleep(Duration::from_millis(5)),
            TextureStatus::Loading => return Err("the picture did not load".into()),
            _ => break,
        }
    }
    let mut draw = |index: usize| -> Result<Vec<u8>, Box<dyn std::error::Error>> {
        let list = layout(
            &loaded.project,
            &loaded.project.scenes[index],
            size,
            &compositor.media_sizes(),
        );
        Ok(compositor.render(&list)?.data)
    };
    let frames = [draw(0)?, draw(1)?];
    if distance(&frames[0], &frames[1]) < 64 {
        return Err("the two scenes look alike".into());
    }
    Ok(frames)
}

fn run() -> Result<bool, Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let seconds: u64 = args.next().map_or(Ok(10), |text| text.parse())?;
    let (width, height) = args
        .next()
        .map_or(Some((1920, 1080)), |text| parse_size(&text))
        .ok_or("size is 720p, 1080p, 4k or WIDTHxHEIGHT")?;
    let fps: f64 = args.next().map_or(Ok(60.0), |text| text.parse())?;
    let size = Size::new(f64::from(width), f64::from(height));

    let dir = tempfile::tempdir()?;
    let loaded = project(dir.path(), (width, height), fps);
    let (_arrivals, arrivals) = watch::channel(0_u64);
    let assets = || AssetDir {
        dir: dir.path().to_owned(),
        arrivals: arrivals.clone(),
    };
    let frames = reference_frames(&loaded, size, assets())?;

    let gpu = Gpu::new()?;
    let adapter = format!("{} ({})", gpu.info().adapter, gpu.info().backend);
    let mut compositor = Compositor::new(gpu, size);
    compositor.set_assets(assets());
    let view = |number: u32| ProgramView {
        project: Some(Arc::clone(&loaded)),
        scene_id: Some(scene_id(number)),
    };
    let (view_tx, view_rx) = watch::channel(view(SCENE_A));
    let bus = FrameBus::new();
    let renderer = ProgramRenderer::spawn(compositor, view_rx, bus.clone())?;
    let mut subscription = bus.subscribe();

    let period_ms = 1000.0 / fps;
    let mut watch = Watch {
        frames,
        period_ms,
        expected: ((FADE_MS / period_ms) - 1e-6).ceil() as u32 - 1,
        target: 1,
        fading: None,
        last: None,
        report: Report::default(),
    };
    // The picture loads on its own time: nothing starts before a frame shows scene A whole.
    let until = Instant::now() + Duration::from_secs(10);
    while subscription
        .latest()
        .is_none_or(|frame| distance(&frame.data, &watch.frames[0]) > MAX_PIXEL_ERROR)
    {
        if Instant::now() > until {
            return Err("scene A never drew as the reference does".into());
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    drop(subscription.take_new());
    // One switch a second, to scene B and back, the last one so that its fade ends before the
    // time is up.
    let start = Instant::now();
    let mut switches = 0_u64;
    let mut late_before = None;
    while start.elapsed() < Duration::from_secs(seconds) {
        if start.elapsed() >= Duration::from_secs(switches + 1) {
            late_before.get_or_insert_with(|| renderer.stats().late_frames());
            switches += 1;
            watch.target = usize::from(switches % 2 == 1);
            view_tx.send_replace(view(if watch.target == 1 { SCENE_B } else { SCENE_A }));
        }
        for frame in subscription.take_new() {
            watch.see(&frame);
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    let late = renderer.stats().late_frames() - late_before.unwrap_or(0);
    drop(renderer);
    Ok(finish(&adapter, (width, height, fps), late, &watch))
}

/// Prints the numbers and says whether every limit held.
fn finish(adapter: &str, (width, height, fps): (u32, u32, f64), late: u64, watch: &Watch) -> bool {
    let report = &watch.report;
    let in_time = report
        .intervals
        .iter()
        .filter(|interval| (*interval - watch.period_ms).abs() <= INTERVAL_SLACK_MS)
        .count() as f64
        / report.intervals.len().max(1) as f64;
    println!(
        "{width}x{height} at {fps} fps on {adapter}: {} fades, {} mixed frames each expected, {late} late frames",
        report.fades, watch.expected
    );
    println!(
        "largest pixel error {} (limit {MAX_PIXEL_ERROR}), {:.2} % of {} intervals within {INTERVAL_SLACK_MS} ms of {:.2} ms",
        report.worst,
        in_time * 100.0,
        report.intervals.len(),
        watch.period_ms
    );
    let mut ok = true;
    let mut fail = |why: String| {
        println!("FAIL: {why}");
        ok = false;
    };
    if report.fades == 0 {
        fail("no fade was seen".to_owned());
    }
    if late > 0 {
        fail(format!("{late} late frames"));
    }
    for (number, mixed) in &report.wrong_count {
        fail(format!(
            "fade {number} had {mixed} mixed frames, want {}",
            watch.expected
        ));
    }
    if report.worst > MAX_PIXEL_ERROR {
        fail(format!("pixel error {} above {MAX_PIXEL_ERROR}", report.worst));
    }
    if in_time < MIN_INTERVALS_IN_TIME {
        fail(format!("{:.2} % of the intervals in time", in_time * 100.0));
    }
    match (report.at_fade_5, report.at_last_fade) {
        (Some((memory_5, handles_5)), Some((memory, handles))) => {
            println!(
                "private bytes {memory_5} at fade 5, {memory} after the last fade; handles {handles_5} and {handles}"
            );
            if memory > memory_5 + MAX_MEMORY_GROWTH {
                fail(format!("private bytes grew by {} bytes", memory - memory_5));
            }
            if handles > handles_5 + MAX_HANDLE_GROWTH {
                fail(format!("handles went from {handles_5} to {handles}"));
            }
        }
        _ => println!("private bytes and handles: not measured (run longer than 5 fades)"),
    }
    ok
}
