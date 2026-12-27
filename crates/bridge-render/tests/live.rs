//! Screens from a live source: pixels, new frames, missing frames, resizes, and padded rows.

mod common;

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use bridge_contract::SourceError;
use bridge_platform::{
    BrowserKey, ColorInfo, ColorMatrix, ColorRange, FramePixels, LiveError, LiveSink, LiveStatus, PixelFormat, Plane,
    Session, SessionFactory, SessionKey, SourceManager, VideoFrame, VideoKey,
};
use bridge_project::{Project, Rate};
use bridge_render::{
    BrowserEngine, BrowserEngineSlot, Compositor, Frame, FrameBus, ProgramRenderer, Size, SourceEvent, layout,
};
use bridge_session::{LoadedProject, ProgramView};
use common::{HEIGHT, WIDTH, assert_pixel, document_with, gpu, parse, scene, transform};
use serde_json::{Value, json};
use tokio::sync::watch;

const SCREEN_SOURCE: &str = "00000000-0000-4000-8000-000000000007";

/// Blue, in BGRA byte order.
const BLUE: [u8; 4] = [255, 0, 0, 255];
/// Red, in BGRA byte order.
const RED: [u8; 4] = [0, 0, 255, 255];

/// Sessions that wait for the test to publish frames.
#[derive(Default)]
struct Sinks(Mutex<HashMap<SessionKey, LiveSink>>);

struct Factory(Arc<Sinks>);

struct Open;

impl Session for Open {}

impl SessionFactory for Factory {
    fn open(&self, key: &SessionKey, sink: LiveSink) -> Result<Box<dyn Session>, LiveError> {
        self.0.0.lock().expect("sinks").insert(key.clone(), sink);
        Ok(Box::new(Open))
    }
}

struct Bench {
    compositor: Compositor,
    manager: Arc<SourceManager>,
    sinks: Arc<Sinks>,
}

fn bench() -> Option<Bench> {
    let mut compositor = Compositor::new(gpu()?, Size::new(WIDTH, HEIGHT));
    let sinks = Arc::new(Sinks::default());
    let manager = Arc::new(SourceManager::manual(
        Box::new(Factory(Arc::clone(&sinks))),
        std::time::Duration::from_secs(10),
        std::time::Duration::from_secs(2),
    ));
    compositor.set_sources(Arc::clone(&manager));
    Some(Bench {
        compositor,
        manager,
        sinks,
    })
}

fn screen(id: u32, [x, y, width, height]: [f64; 4], fit: &str) -> Value {
    json!({
        "id": format!("00000000-0000-4000-8000-{id:012}"),
        "name": "Screen",
        "parentGroupId": null,
        "transform": transform(x, y, width, height),
        "crop": { "left": 0, "right": 0, "top": 0, "bottom": 0 },
        "appearance": { "opacity": 1 },
        "effects": [],
        "visibility": true,
        "locked": false,
        "type": "screen",
        "sourceId": SCREEN_SOURCE,
        "settings": { "fitMode": fit, "cornerRadius": 0, "maskSourceId": null, "showCursor": true }
    })
}

fn project_with_screen(fit: &str) -> Project {
    parse(document_with(vec![scene(
        2,
        json!({ "kind": "color", "color": "#000000" }),
        vec![screen(10, [0.0, 0.0, 200.0, 100.0], fit)],
        &[],
    )]))
}

fn key() -> SessionKey {
    SessionKey::Display {
        id: "display-1".to_owned(),
        cursor: true,
    }
}

impl Bench {
    /// Follows the scene, lets the manager open sessions, and follows it again.
    fn settle(&mut self, project: &Project) {
        self.compositor.update_live(project, project.scenes.first());
        self.manager.sweep(Instant::now());
    }

    fn sink(&self) -> LiveSink {
        self.sinks
            .0
            .lock()
            .expect("sinks")
            .get(&key())
            .expect("session is open")
            .clone()
    }

    fn render(&mut self, project: &Project) -> Frame {
        self.compositor.update_live(project, project.scenes.first());
        let size = Size::new(WIDTH, HEIGHT);
        let list = layout(project, &project.scenes[0], size, &self.compositor.media_sizes());
        self.compositor.render(&list).expect("frame")
    }
}

/// A BGRA frame of `width` pixels in one row, `stride` bytes per row.
fn frame(seq: u64, pixels: &[[u8; 4]], stride: usize) -> VideoFrame {
    let mut data = vec![0xAB; stride];
    for (index, pixel) in pixels.iter().enumerate() {
        data[index * 4..index * 4 + 4].copy_from_slice(pixel);
    }
    VideoFrame::bgra(seq, 0, u32::try_from(pixels.len()).expect("width"), 1, stride, data)
}

#[test]
fn a_frame_draws_with_the_right_colors() {
    let Some(mut bench) = bench() else { return };
    let project = project_with_screen("fill");
    bench.settle(&project);
    bench.sink().publish(frame(1, &[BLUE, RED], 8));
    let frame = bench.render(&project);
    // BGRA bytes are blue on the left and red on the right.
    assert_pixel(&frame, 20, 50, [0, 0, 255, 255]);
    assert_pixel(&frame, 180, 50, [255, 0, 0, 255]);
}

#[test]
fn a_new_frame_replaces_the_texture() {
    let Some(mut bench) = bench() else { return };
    let project = project_with_screen("fill");
    bench.settle(&project);
    bench.sink().publish(frame(1, &[BLUE, BLUE], 8));
    assert_pixel(&bench.render(&project), 20, 50, [0, 0, 255, 255]);
    bench.sink().publish(frame(2, &[RED, RED], 8));
    assert_pixel(&bench.render(&project), 20, 50, [255, 0, 0, 255]);
}

#[test]
fn no_frame_is_an_empty_element() {
    let Some(mut bench) = bench() else { return };
    let project = project_with_screen("fill");
    bench.settle(&project);
    // Before the first frame.
    assert_pixel(&bench.render(&project), 100, 50, [0, 0, 0, 255]);
    bench.sink().publish(frame(1, &[RED, RED], 8));
    assert_pixel(&bench.render(&project), 100, 50, [255, 0, 0, 255]);
    // The device goes away: nothing is drawn, not the last picture.
    let sink = bench.sink();
    sink.clear_frame();
    sink.set_status(LiveStatus::Failed(LiveError {
        code: "device_lost",
        message: "unplugged".to_owned(),
    }));
    assert_pixel(&bench.render(&project), 100, 50, [0, 0, 0, 255]);
}

#[test]
fn a_frame_of_another_size_makes_a_new_texture() {
    let Some(mut bench) = bench() else { return };
    let project = project_with_screen("fill");
    bench.settle(&project);
    bench.sink().publish(frame(1, &[BLUE, BLUE], 8));
    assert_pixel(&bench.render(&project), 100, 50, [0, 0, 255, 255]);
    // Four pixels now: blue, blue, red, red. `fill` stretches the new size over the box.
    bench.sink().publish(frame(2, &[BLUE, BLUE, RED, RED], 16));
    let frame = bench.render(&project);
    assert_pixel(&frame, 20, 50, [0, 0, 255, 255]);
    assert_pixel(&frame, 180, 50, [255, 0, 0, 255]);
}

#[test]
fn rows_padded_beyond_the_pixels_are_read_with_their_stride() {
    let Some(mut bench) = bench() else { return };
    let project = project_with_screen("fill");
    bench.settle(&project);
    // Two pixels in a 64-byte row; the padding holds 0xAB bytes that must not show.
    let mut data = vec![0xAB; 64 * 2];
    for row in 0..2 {
        data[row * 64..row * 64 + 4].copy_from_slice(&BLUE);
        data[row * 64 + 4..row * 64 + 8].copy_from_slice(&RED);
    }
    bench.sink().publish(VideoFrame::bgra(1, 0, 2, 2, 64, data));
    let frame = bench.render(&project);
    assert_pixel(&frame, 20, 50, [0, 0, 255, 255]);
    assert_pixel(&frame, 180, 50, [255, 0, 0, 255]);
}

#[test]
fn contain_keeps_the_aspect_of_the_frame() {
    let Some(mut bench) = bench() else { return };
    // A 1:1 frame in a 2:1 box: a square in the middle, black bars either side.
    let project = project_with_screen("contain");
    bench.settle(&project);
    let data = [RED; 4].concat();
    bench.sink().publish(VideoFrame::bgra(1, 0, 2, 2, 8, data));
    let frame = bench.render(&project);
    assert_pixel(&frame, 100, 50, [255, 0, 0, 255]);
    assert_pixel(&frame, 10, 50, [0, 0, 0, 255]);
}

#[test]
fn a_frame_whose_bytes_are_too_short_is_ignored() {
    let Some(mut bench) = bench() else { return };
    let project = project_with_screen("fill");
    bench.settle(&project);
    bench.sink().publish(frame(1, &[RED, RED], 8));
    assert_pixel(&bench.render(&project), 100, 50, [255, 0, 0, 255]);
    bench.sink().publish(VideoFrame::bgra(2, 0, 2, 2, 8, vec![0; 8]));
    // The broken frame changes nothing: the last good picture stays.
    assert_pixel(&bench.render(&project), 100, 50, [255, 0, 0, 255]);
}

#[test]
fn leaving_the_scene_releases_the_session_after_the_linger_time() {
    let Some(mut bench) = bench() else { return };
    let project = project_with_screen("fill");
    bench.settle(&project);
    assert_eq!(bench.manager.sessions().len(), 1);
    // A scene without the screen: the subscription is released, the session lingers.
    bench.compositor.update_live(&project, None);
    bench.manager.sweep(Instant::now() + std::time::Duration::from_secs(5));
    assert_eq!(bench.manager.sessions().len(), 1);
    bench.manager.sweep(Instant::now() + std::time::Duration::from_secs(11));
    assert_eq!(bench.manager.sessions().len(), 0);
}

// ---- Fault injection (D12): sources that stop, fail, and come back ----

#[test]
fn a_source_that_stops_keeps_its_last_picture() {
    let Some(mut bench) = bench() else { return };
    let project = project_with_screen("fill");
    bench.settle(&project);
    bench.sink().publish(frame(1, &[RED, RED], 8));
    assert_pixel(&bench.render(&project), 100, 50, [255, 0, 0, 255]);
    // A still screen or a stalled device sends nothing new: the picture stays, no error.
    for _ in 0..3 {
        assert_pixel(&bench.render(&project), 100, 50, [255, 0, 0, 255]);
    }
    assert_eq!(bench.sink().status(), LiveStatus::Live);
}

#[test]
fn a_source_that_fails_is_empty_and_draws_again_after_reopen() {
    let Some(mut bench) = bench() else { return };
    let project = project_with_screen("fill");
    bench.settle(&project);
    bench.sink().publish(frame(1, &[RED, RED], 8));
    assert_pixel(&bench.render(&project), 100, 50, [255, 0, 0, 255]);
    let sink = bench.sink();
    sink.clear_frame();
    sink.set_status(LiveStatus::Failed(LiveError {
        code: "device_lost",
        message: "the capture GPU was reset".to_owned(),
    }));
    let now = Instant::now();
    bench.manager.sweep(now);
    assert_pixel(&bench.render(&project), 100, 50, [0, 0, 0, 255]);
    // The manager opens the session again after its retry delay, with the same consumers.
    bench.manager.sweep(now + std::time::Duration::from_secs(3));
    bench.sink().publish(frame(1, &[BLUE, BLUE], 8));
    assert_pixel(&bench.render(&project), 100, 50, [0, 0, 255, 255]);
}

#[test]
fn a_shared_frame_the_renderer_cannot_import_falls_back_to_memory() {
    use bridge_platform::{ColorInfo, FramePixels, NtHandle, SharedFrame, SlotGuard};

    let Some(mut bench) = bench() else { return };
    let project = project_with_screen("fill");
    bench.settle(&project);
    bench.sink().publish(frame(1, &[RED, RED], 8));
    assert_pixel(&bench.render(&project), 100, 50, [255, 0, 0, 255]);
    // A GPU frame whose texture cannot be opened (a bad handle here; a lost device for real).
    let guard = Arc::new(SlotGuard::default());
    bench.sink().publish(VideoFrame {
        seq: 2,
        captured_ns: 0,
        width: 2,
        height: 1,
        color: ColorInfo::RGB,
        pixels: FramePixels::Gpu(SharedFrame {
            texture_id: u64::MAX,
            texture: Arc::new(NtHandle(0)),
            fence_id: u64::MAX,
            fence: Arc::new(NtHandle(0)),
            fence_value: 1,
            slot: 0,
            guard: Arc::clone(&guard),
        }),
    });
    // The last picture stays, the slot is free again, and capture is told to use memory.
    assert_pixel(&bench.render(&project), 100, 50, [255, 0, 0, 255]);
    assert!(bench.sink().gpu_failed());
    assert!(!guard.in_use[0].load(std::sync::atomic::Ordering::Acquire));
    bench.sink().publish(frame(3, &[BLUE, BLUE], 8));
    assert_pixel(&bench.render(&project), 100, 50, [0, 0, 255, 255]);
}

// ---- Cameras: NV12 on the GPU, the mirror, and one session per device ----

const CAMERA_SOURCE: &str = "00000000-0000-4000-8000-000000000005";

fn camera_element(id: u32, [x, y, width, height]: [f64; 4], mirror: bool) -> Value {
    json!({
        "id": format!("00000000-0000-4000-8000-{id:012}"),
        "name": "Camera",
        "parentGroupId": null,
        "transform": transform(x, y, width, height),
        "crop": { "left": 0, "right": 0, "top": 0, "bottom": 0 },
        "appearance": { "opacity": 1 },
        "effects": [],
        "visibility": true,
        "locked": false,
        "type": "camera",
        "sourceId": CAMERA_SOURCE,
        "settings": { "fitMode": "fill", "cornerRadius": 0, "maskSourceId": null, "mirror": mirror, "preferredAspectRatio": null }
    })
}

fn project_with_cameras(elements: Vec<Value>) -> Project {
    parse(document_with(vec![scene(
        2,
        json!({ "kind": "color", "color": "#000000" }),
        elements,
        &[],
    )]))
}

impl Bench {
    /// The sink of the camera session, whatever request it was opened with.
    fn camera_sink(&self) -> LiveSink {
        self.sinks
            .0
            .lock()
            .expect("sinks")
            .iter()
            .find(|(key, _)| matches!(key, SessionKey::Camera { .. }))
            .expect("a camera session is open")
            .1
            .clone()
    }

    fn camera_keys(&self) -> Vec<SessionKey> {
        self.sinks
            .0
            .lock()
            .expect("sinks")
            .keys()
            .filter(|key| matches!(key, SessionKey::Camera { .. }))
            .cloned()
            .collect()
    }
}

/// Four pixels by two: red on the left half and blue on the right, NV12, BT.709, limited range.
fn colour_bars(seq: u64) -> VideoFrame {
    let color = bridge_platform::ColorInfo {
        matrix: bridge_platform::ColorMatrix::Bt709,
        range: bridge_platform::ColorRange::Limited,
    };
    // Luma of red then blue, twice; one chroma row: Cb and Cr of red, then of blue.
    let data = vec![63, 63, 32, 32, 63, 63, 32, 32, 102, 240, 240, 118];
    VideoFrame::nv12(seq, 0, (4, 2), color, 4, 8, data)
}

#[test]
fn an_nv12_camera_frame_draws_with_the_right_colors() {
    let Some(mut bench) = bench() else { return };
    let project = project_with_cameras(vec![camera_element(10, [0.0, 0.0, 200.0, 100.0], false)]);
    bench.settle(&project);
    bench.camera_sink().publish(colour_bars(1));
    let frame = bench.render(&project);
    assert_pixel(&frame, 20, 50, [255, 0, 0, 255]);
    assert_pixel(&frame, 180, 50, [0, 0, 255, 255]);
}

#[test]
fn a_mirrored_camera_swaps_left_and_right() {
    let Some(mut bench) = bench() else { return };
    let project = project_with_cameras(vec![camera_element(10, [0.0, 0.0, 200.0, 100.0], true)]);
    bench.settle(&project);
    bench.camera_sink().publish(colour_bars(1));
    let frame = bench.render(&project);
    assert_pixel(&frame, 20, 50, [0, 0, 255, 255]);
    assert_pixel(&frame, 180, 50, [255, 0, 0, 255]);
}

#[test]
fn a_new_nv12_frame_replaces_the_picture_and_a_new_size_makes_new_textures() {
    let Some(mut bench) = bench() else { return };
    let project = project_with_cameras(vec![camera_element(10, [0.0, 0.0, 200.0, 100.0], false)]);
    bench.settle(&project);
    bench.camera_sink().publish(colour_bars(1));
    assert_pixel(&bench.render(&project), 20, 50, [255, 0, 0, 255]);
    // Black and white over the same size: the converter writes again.
    let color = bridge_platform::ColorInfo {
        matrix: bridge_platform::ColorMatrix::Bt709,
        range: bridge_platform::ColorRange::Full,
    };
    bench.camera_sink().publish(VideoFrame::nv12(
        2,
        0,
        (4, 2),
        color,
        4,
        8,
        vec![255; 8].into_iter().chain([128; 4]).collect(),
    ));
    assert_pixel(&bench.render(&project), 20, 50, [255, 255, 255, 255]);
    // Another size: two pixels by two.
    bench
        .camera_sink()
        .publish(VideoFrame::nv12(3, 0, (2, 2), color, 2, 4, vec![0, 0, 0, 0, 128, 128]));
    assert_pixel(&bench.render(&project), 100, 50, [0, 0, 0, 255]);
}

#[test]
fn two_cameras_elements_of_one_device_share_one_session_with_the_largest_request() {
    let Some(mut bench) = bench() else { return };
    let project = project_with_cameras(vec![
        camera_element(10, [0.0, 0.0, 100.0, 100.0], false),
        camera_element(11, [100.0, 0.0, 100.0, 100.0], false),
    ]);
    bench.settle(&project);
    assert_eq!(bench.camera_keys().len(), 1);
}

#[test]
fn a_camera_without_a_frame_is_empty() {
    let Some(mut bench) = bench() else { return };
    let project = project_with_cameras(vec![camera_element(10, [0.0, 0.0, 200.0, 100.0], false)]);
    bench.settle(&project);
    assert_pixel(&bench.render(&project), 100, 50, [0, 0, 0, 255]);
}

#[test]
fn the_shader_matches_the_cpu_conversion_for_both_matrices_and_ranges() {
    let Some(mut bench) = bench() else { return };
    // Eight bars of two pixels, as Y, Cb, Cr. Limited black and white, saturated colors, and
    // values that only the full range or the other matrix map differently.
    let bars: [(u8, u8, u8); 8] = [
        (16, 128, 128),
        (235, 128, 128),
        (81, 90, 240),
        (145, 54, 34),
        (41, 240, 110),
        (170, 166, 16),
        (106, 16, 166),
        (128, 100, 150),
    ];
    let project = project_with_cameras(vec![camera_element(10, [0.0, 0.0, 160.0, 100.0], false)]);
    bench.settle(&project);
    for matrix in [bridge_platform::ColorMatrix::Bt601, bridge_platform::ColorMatrix::Bt709] {
        for range in [bridge_platform::ColorRange::Limited, bridge_platform::ColorRange::Full] {
            let color = bridge_platform::ColorInfo { matrix, range };
            let mut data: Vec<u8> = bars.iter().flat_map(|(y, ..)| [*y, *y]).collect();
            data.extend(vec![0; 16]); // The second luma row.
            for index in 0..16 {
                data[16 + index] = data[index];
            }
            for (_, cb, cr) in bars {
                data.extend([cb, cr]);
            }
            let seq = 100 + matrix as u64 * 2 + range as u64;
            bench
                .camera_sink()
                .publish(VideoFrame::nv12(seq, 0, (16, 2), color, 16, 32, data));
            let frame = bench.render(&project);
            for (index, (y, cb, cr)) in bars.into_iter().enumerate() {
                let [r, g, b] = color.yuv_to_rgb(y, cb, cr);
                let x = u32::try_from(index).expect("bar") * 20 + 10;
                assert_pixel(&frame, x, 50, [r, g, b, 255]);
            }
        }
    }
}

/// The screen source pointed at a window, as Studio saves a window pick.
fn project_with_window(title: Option<&str>) -> Project {
    let mut document = document_with(vec![scene(
        2,
        json!({ "kind": "color", "color": "#000000" }),
        vec![screen(10, [0.0, 0.0, 200.0, 100.0], "fill")],
        &[],
    )]);
    let sources = document["project"]["sources"].as_array_mut().expect("sources");
    let source = sources
        .iter_mut()
        .find(|source| source["id"] == SCREEN_SOURCE)
        .expect("screen source");
    source["displayId"] = json!("window:chrome.exe:Chrome_WidgetWin_1:0x1A2B3C");
    source["settings"] = match title {
        Some(title) => json!({ "captureTarget": "window", "windowTitle": title }),
        None => json!({ "captureTarget": "window" }),
    };
    parse(document)
}

#[test]
fn a_window_source_asks_for_a_window_session_with_its_title() {
    let Some(mut bench) = bench() else { return };
    bench.settle(&project_with_window(Some("Docs")));
    let keys: Vec<SessionKey> = bench.sinks.0.lock().expect("sinks").keys().cloned().collect();
    assert_eq!(
        keys,
        vec![SessionKey::Window {
            id: "window:chrome.exe:Chrome_WidgetWin_1:0x1A2B3C".to_owned(),
            title: Some("Docs".to_owned()),
            cursor: true,
        }]
    );
}

const VIDEO_SOURCE: &str = "00000000-0000-4000-8000-000000000011";
const VIDEO_ASSET: &str = "00000000-0000-4000-8000-000000000004";

/// A scene with one video element over the whole frame. `stored` gives the fixture's video asset
/// a file in the cache; without it the asset keeps its remote address.
fn project_with_video(stored: bool, settings: &Value) -> Project {
    let mut element = screen(10, [0.0, 0.0, 200.0, 100.0], "fill");
    element["type"] = json!("video");
    element["sourceId"] = json!(VIDEO_SOURCE);
    element["settings"] = json!({
        "fitMode": "fill", "cornerRadius": 0, "maskSourceId": null, "loop": false, "autoplay": true,
        "restartOnSceneActivate": false, "playbackRate": 1, "muted": false, "volume": 1,
        "startTime": 0, "endTime": null
    });
    for (name, value) in settings.as_object().expect("settings") {
        element["settings"][name] = value.clone();
    }
    let mut document = document_with(vec![scene(
        2,
        json!({ "kind": "color", "color": "#000000" }),
        vec![element],
        &[],
    )]);
    if stored {
        let asset = document["project"]["assets"]
            .as_array_mut()
            .expect("assets")
            .iter_mut()
            .find(|asset| asset["id"] == VIDEO_ASSET)
            .expect("video asset");
        asset["location"] = json!({ "kind": "storageKey", "key": "video" });
        asset["metadata"]["sha256"] = json!("a".repeat(64));
    }
    parse(document)
}

/// The key of the only session the sinks know.
fn only_key(sinks: &Sinks) -> SessionKey {
    let sinks = sinks.0.lock().expect("sinks");
    assert_eq!(sinks.len(), 1);
    sinks.keys().next().expect("key").clone()
}

#[test]
fn a_video_element_draws_the_frames_of_its_session() {
    let Some(mut bench) = bench() else { return };
    let settings = json!({ "playbackRate": 9, "startTime": 1.5, "endTime": 1.0, "loop": true });
    let project = project_with_video(true, &settings);
    bench.settle(&project);
    let key = only_key(&bench.sinks);
    assert_eq!(
        key,
        SessionKey::Video(VideoKey {
            sha256: "a".repeat(64),
            start_ms: 1500,
            // An end before the start is no end.
            end_ms: None,
            // The element decides, not the source (which loops).
            looping: true,
            rate_milli: 4000,
            fps: Rate::from_fps(30.0),
            restart_on_activate: false,
            autoplay: true,
            sound: false,
            preview: false,
        })
    );
    // Red as a decoder writes it: NV12, BT.709, limited range.
    let mut data = vec![63; 16];
    data.extend([102, 240].repeat(4));
    let sink = bench.sinks.0.lock().expect("sinks")[&key].clone();
    sink.publish(VideoFrame {
        seq: 1,
        captured_ns: 0,
        width: 4,
        height: 4,
        color: ColorInfo {
            matrix: ColorMatrix::Bt709,
            range: ColorRange::Limited,
        },
        pixels: FramePixels::Cpu {
            format: PixelFormat::Nv12,
            data,
            planes: vec![Plane { offset: 0, stride: 4 }, Plane { offset: 16, stride: 4 }],
        },
    });
    assert_pixel(&bench.render(&project), 100, 50, [255, 0, 0, 255]);
}

/// The first `source.error` of the Program loop for `project`, after `fail` had the sinks.
fn first_error(project: Project, fail: impl FnOnce(&Sinks)) -> Option<SourceError> {
    first_error_on(bench()?, project, fail)
}

/// [`first_error`] on a bench the test made.
fn first_error_on(bench: Bench, project: Project, fail: impl FnOnce(&Sinks)) -> Option<SourceError> {
    let scene = project.scenes[0].id.clone();
    let loaded = Arc::new(LoadedProject {
        revision: 1,
        project,
        issues: Vec::new(),
    });
    let (_view, receiver) = watch::channel(ProgramView {
        project: Some(loaded),
        scene_id: Some(scene),
    });
    let bus = FrameBus::new();
    let (events, mut errors) = tokio::sync::mpsc::unbounded_channel();
    let _renderer =
        ProgramRenderer::spawn_with_events(bench.compositor, receiver, bus.clone(), Some(events)).expect("thread");
    let _subscription = bus.subscribe();
    let until = Instant::now() + Duration::from_secs(5);
    let mut fail = Some(fail);
    loop {
        if let Ok(event) = errors.try_recv() {
            let SourceEvent::Error(error) = event else {
                panic!("expected an error, got {event:?}")
            };
            return Some(error);
        }
        bench.manager.sweep(Instant::now());
        if !bench.sinks.0.lock().expect("sinks").is_empty()
            && let Some(fail) = fail.take()
        {
            fail(&bench.sinks);
        }
        assert!(Instant::now() < until, "no error came");
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn a_video_that_does_not_decode_is_reported_on_its_source() {
    let project = project_with_video(true, &json!({}));
    let Some(error) = first_error(project, |sinks| {
        for sink in sinks.0.lock().expect("sinks").values() {
            sink.set_status(LiveStatus::Failed(LiveError {
                code: "decode_failed",
                message: "broken".to_owned(),
            }));
        }
    }) else {
        return;
    };
    assert_eq!(error.code, "decode_failed");
    assert_eq!(error.source_id.as_ref(), VIDEO_SOURCE);
    assert_eq!(error.asset_id.as_deref(), Some(VIDEO_ASSET));
}

#[test]
fn a_video_at_a_remote_address_is_unsupported() {
    let project = project_with_video(false, &json!({}));
    let Some(error) = first_error(project, |_| panic!("no session for a remote file")) else {
        return;
    };
    assert_eq!(error.code, "unsupported");
    assert_eq!(error.source_id.as_ref(), VIDEO_SOURCE);
}

const ANIMATION_SOURCE: &str = "00000000-0000-4000-8000-000000000022";

/// A scene with one animation element, 200x100 over the whole frame, on the fixture's animation
/// source with this `mediaKind` and `playbackMode`. `stored` gives the video asset a file in the
/// cache.
fn project_with_animation(media_kind: &str, playback_mode: &str, stored: bool) -> Project {
    let mut element = screen(10, [0.0, 0.0, 200.0, 100.0], "fill");
    element["type"] = json!("animation");
    element["sourceId"] = json!(ANIMATION_SOURCE);
    element["settings"] = json!({});
    let mut document = document_with(vec![scene(
        2,
        json!({ "kind": "color", "color": "#000000" }),
        vec![element],
        &[],
    )]);
    let source = document["project"]["sources"]
        .as_array_mut()
        .expect("sources")
        .iter_mut()
        .find(|source| source["id"] == ANIMATION_SOURCE)
        .expect("animation source");
    source["mediaKind"] = json!(media_kind);
    source["playbackMode"] = json!(playback_mode);
    source["assetId"] = json!(VIDEO_ASSET);
    if stored {
        let asset = document["project"]["assets"]
            .as_array_mut()
            .expect("assets")
            .iter_mut()
            .find(|asset| asset["id"] == VIDEO_ASSET)
            .expect("video asset");
        asset["location"] = json!({ "kind": "storageKey", "key": "video" });
        asset["metadata"]["sha256"] = json!("a".repeat(64));
    }
    parse(document)
}

fn animation_key(looping: bool) -> SessionKey {
    SessionKey::Video(VideoKey {
        sha256: "a".repeat(64),
        start_ms: 0,
        end_ms: None,
        looping,
        rate_milli: 1000,
        fps: Rate::from_fps(30.0),
        restart_on_activate: false,
        autoplay: true,
        sound: false,
        preview: false,
    })
}

#[test]
fn an_animation_video_plays_through_the_video_decoder() {
    for (mode, looping) in [("once", false), ("loop", true)] {
        let Some(mut bench) = bench() else { return };
        let project = project_with_animation("video", mode, true);
        bench.settle(&project);
        let key = only_key(&bench.sinks);
        assert_eq!(key, animation_key(looping));
        // Red as a decoder writes it: NV12, BT.709, limited range.
        let mut data = vec![63; 16];
        data.extend([102, 240].repeat(4));
        let sink = bench.sinks.0.lock().expect("sinks")[&key].clone();
        sink.publish(VideoFrame {
            seq: 1,
            captured_ns: 0,
            width: 4,
            height: 4,
            color: ColorInfo {
                matrix: ColorMatrix::Bt709,
                range: ColorRange::Limited,
            },
            pixels: FramePixels::Cpu {
                format: PixelFormat::Nv12,
                data,
                planes: vec![Plane { offset: 0, stride: 4 }, Plane { offset: 16, stride: 4 }],
            },
        });
        // Contained: a 100x100 square in the middle of the 200x100 box.
        let frame = bench.render(&project);
        assert_pixel(&frame, 100, 50, [255, 0, 0, 255]);
        assert_pixel(&frame, 20, 50, [0, 0, 0, 255]);
    }
}

/// Red as a decoder writes it: NV12, BT.709, limited range.
fn red_video_frame(seq: u64) -> VideoFrame {
    let mut data = vec![63; 16];
    data.extend([102, 240].repeat(4));
    VideoFrame {
        seq,
        captured_ns: 0,
        width: 4,
        height: 4,
        color: ColorInfo {
            matrix: ColorMatrix::Bt709,
            range: ColorRange::Limited,
        },
        pixels: FramePixels::Cpu {
            format: PixelFormat::Nv12,
            data,
            planes: vec![Plane { offset: 0, stride: 4 }, Plane { offset: 16, stride: 4 }],
        },
    }
}

#[test]
fn turning_the_sound_on_keeps_the_picture() {
    let Some(mut bench) = bench() else { return };
    let silent = project_with_animation("video", "loop", true);
    bench.settle(&silent);
    let silent_key = only_key(&bench.sinks);
    let sink = bench.sinks.0.lock().expect("sinks")[&silent_key].clone();
    sink.publish(red_video_frame(1));
    assert_pixel(&bench.render(&silent), 100, 50, [255, 0, 0, 255]);

    // A channel of the mixer lists the source: the key has sound, so the element is another
    // session of the same film.
    let mut loud = silent.clone();
    loud.audio_mixer.channels[0]
        .source_ids
        .push(bridge_contract::SourceId::from(ANIMATION_SOURCE));
    // The manager thread has not opened the new session. The picture must not go in between.
    let frame = bench.render(&loud);
    assert_eq!(
        bench.sinks.0.lock().expect("sinks").len(),
        1,
        "no new session was opened yet"
    );
    assert_pixel(&frame, 100, 50, [255, 0, 0, 255]);
    bench.manager.sweep(Instant::now());
    assert_eq!(bench.sinks.0.lock().expect("sinks").len(), 2, "the new session opened");
    assert_pixel(&bench.render(&loud), 100, 50, [255, 0, 0, 255]);
}

#[test]
fn an_animation_video_that_does_not_decode_is_reported_on_its_source() {
    let project = project_with_animation("video", "once", true);
    let Some(error) = first_error(project, |sinks| {
        for sink in sinks.0.lock().expect("sinks").values() {
            sink.set_status(LiveStatus::Failed(LiveError {
                code: "decode_failed",
                message: "broken".to_owned(),
            }));
        }
    }) else {
        return;
    };
    assert_eq!(error.code, "decode_failed");
    assert_eq!(error.source_id.as_ref(), ANIMATION_SOURCE);
    assert_eq!(error.asset_id.as_deref(), Some(VIDEO_ASSET));
}

#[test]
fn a_gif_animation_asks_for_no_session() {
    let Some(mut bench) = bench() else { return };
    bench.settle(&project_with_animation("gif", "loop", true));
    assert!(bench.sinks.0.lock().expect("sinks").is_empty());
}

const BROWSER_SOURCE: &str = "00000000-0000-4000-8000-000000000017";
const SECOND_BROWSER_SOURCE: &str = "00000000-0000-4000-8000-000000000117";
const BRIDGE_PORT: u16 = 9473;
/// Half red, premultiplied, in BGRA byte order.
const HALF_RED: [u8; 4] = [0, 0, 128, 128];

fn engine_slot() -> BrowserEngineSlot {
    Arc::new(
        BrowserEngine {
            bridge_port: BRIDGE_PORT,
        }
        .into(),
    )
}

/// A bench whose Bridge has a browser engine.
fn bench_with_engine() -> Option<Bench> {
    let mut bench = bench()?;
    bench.compositor.set_browser_engine(engine_slot());
    Some(bench)
}

fn browser_element(id: u32, source: &str, [x, y, width, height]: [f64; 4], visible: bool) -> Value {
    let mut element = screen(id, [x, y, width, height], "fill");
    element["type"] = json!("browser");
    element["sourceId"] = json!(source);
    element["settings"] = json!({});
    element["visibility"] = json!(visible);
    element
}

/// A project of one scene on `background` with these elements. The browser source is `url` and
/// `width` by `height`, and a second one is the same page.
fn project_with_browsers(background: &str, url: &str, [width, height]: [f64; 2], elements: Vec<Value>) -> Project {
    let mut document = document_with(vec![scene(
        2,
        json!({ "kind": "color", "color": background }),
        elements,
        &[],
    )]);
    let sources = document["project"]["sources"].as_array_mut().expect("sources");
    let first = sources
        .iter_mut()
        .find(|source| source["id"] == BROWSER_SOURCE)
        .expect("browser source");
    first["url"] = json!(url);
    first["width"] = json!(width);
    first["height"] = json!(height);
    let mut second = first.clone();
    second["id"] = json!(SECOND_BROWSER_SOURCE);
    second["name"] = json!("Chat again");
    sources.push(second);
    parse(document)
}

fn browser_key(project: &Project) -> SessionKey {
    let bridge_project::SourceKind::Browser(source) = &project.source(&BROWSER_SOURCE.into()).expect("source").kind
    else {
        panic!("not a browser");
    };
    SessionKey::Browser(
        BrowserKey::new(source, (200, 100), BRIDGE_PORT)
            .expect("an address")
            .expect("a key"),
    )
}

/// A page of `pixels.len()` columns and two rows, every row the same.
fn page_frame(seq: u64, pixels: &[[u8; 4]]) -> VideoFrame {
    let row: Vec<u8> = pixels.concat();
    let data = [row.clone(), row].concat();
    VideoFrame::bgra(
        seq,
        0,
        u32::try_from(pixels.len()).expect("width"),
        2,
        pixels.len() * 4,
        data,
    )
}

impl Bench {
    fn sink_of(&self, key: &SessionKey) -> LiveSink {
        self.sinks
            .0
            .lock()
            .expect("sinks")
            .get(key)
            .expect("session is open")
            .clone()
    }
}

#[test]
fn a_browser_page_is_drawn_over_the_scene() {
    let Some(mut bench) = bench_with_engine() else { return };
    let project = project_with_browsers(
        "#ffffff",
        "https://example.com/overlay",
        [200.0, 100.0],
        vec![browser_element(10, BROWSER_SOURCE, [0.0, 0.0, 200.0, 100.0], true)],
    );
    bench.settle(&project);
    let key = browser_key(&project);
    bench.sink_of(&key).publish(page_frame(1, &[HALF_RED, HALF_RED]));
    let frame = bench.render(&project);
    // Premultiplied half red over white: 255, 127, 127.
    assert_pixel(&frame, 100, 50, [255, 127, 127, 255]);
}

#[test]
fn a_cropped_page_matches_studio() {
    let Some(mut bench) = bench_with_engine() else { return };
    // Studio's `browserCropPlacement` spec: a box of 150 by 100 over a page of 200 by 100 with a
    // quarter cropped from the left has scale 1 and tx -50. The page is blue on its left half and
    // red on its right half, so the box starts 50 pixels into the blue and the red begins 50
    // pixels inside the box.
    let project = project_with_browsers(
        "#000000",
        "https://example.com/overlay",
        [200.0, 100.0],
        vec![{
            let mut element = browser_element(10, BROWSER_SOURCE, [0.0, 0.0, 150.0, 100.0], true);
            element["crop"]["left"] = json!(0.25);
            element
        }],
    );
    bench.settle(&project);
    bench
        .sink_of(&browser_key(&project))
        .publish(page_frame(1, &[BLUE, BLUE, RED, RED]));
    let frame = bench.render(&project);
    assert_pixel(&frame, 10, 50, [0, 0, 255, 255]);
    assert_pixel(&frame, 100, 50, [255, 0, 0, 255]);
    assert_pixel(&frame, 140, 50, [255, 0, 0, 255]);
    assert_pixel(&frame, 175, 50, [0, 0, 0, 255]);

    // Its second case: a page of 100 by 100 in a box of 200 by 100 is centred, scale 1, tx 50.
    let square = project_with_browsers(
        "#000000",
        "https://example.com/overlay",
        [100.0, 100.0],
        vec![browser_element(10, BROWSER_SOURCE, [0.0, 0.0, 200.0, 100.0], true)],
    );
    let mut bench = bench_with_engine().expect("gpu");
    bench.settle(&square);
    bench
        .sink_of(&browser_key(&square))
        .publish(VideoFrame::bgra(1, 0, 2, 2, 8, [RED; 4].concat()));
    let frame = bench.render(&square);
    assert_pixel(&frame, 100, 50, [255, 0, 0, 255]);
    assert_pixel(&frame, 40, 50, [0, 0, 0, 255]);
    assert_pixel(&frame, 160, 50, [0, 0, 0, 255]);
}

#[test]
fn a_hidden_browser_opens_no_page() {
    let Some(mut bench) = bench_with_engine() else { return };
    let project = project_with_browsers(
        "#000000",
        "https://example.com/overlay",
        [200.0, 100.0],
        vec![browser_element(10, BROWSER_SOURCE, [0.0, 0.0, 200.0, 100.0], false)],
    );
    bench.settle(&project);
    bench.settle(&project);
    assert!(bench.sinks.0.lock().expect("sinks").is_empty());
}

#[test]
fn two_elements_share_one_page() {
    let Some(mut bench) = bench_with_engine() else { return };
    // Two sources with the same page, one element each: one page.
    let project = project_with_browsers(
        "#000000",
        "https://example.com/overlay",
        [200.0, 100.0],
        vec![
            browser_element(10, BROWSER_SOURCE, [0.0, 0.0, 100.0, 100.0], true),
            browser_element(11, SECOND_BROWSER_SOURCE, [100.0, 0.0, 100.0, 100.0], true),
        ],
    );
    bench.settle(&project);
    assert_eq!(
        bench.sinks.0.lock().expect("sinks").len(),
        1,
        "one page for two sources"
    );
    bench
        .sink_of(&browser_key(&project))
        .publish(page_frame(1, &[RED, RED]));
    let frame = bench.render(&project);
    assert_pixel(&frame, 50, 50, [255, 0, 0, 255]);
    assert_pixel(&frame, 150, 50, [255, 0, 0, 255]);
}

#[test]
fn a_browser_without_an_engine_is_unsupported() {
    let project = project_with_browsers(
        "#000000",
        "https://example.com/overlay",
        [200.0, 100.0],
        vec![browser_element(10, BROWSER_SOURCE, [0.0, 0.0, 200.0, 100.0], true)],
    );
    let Some(bench) = bench() else { return };
    let sinks = Arc::clone(&bench.sinks);
    let Some(error) = first_error_on(bench, project, |_| panic!("no session for a browser without an engine")) else {
        return;
    };
    assert_eq!(error.code, "unsupported");
    assert_eq!(error.source_id.as_ref(), BROWSER_SOURCE);
    // The factory's `open` was never called, so there is nothing to retry.
    assert!(sinks.0.lock().expect("sinks").is_empty());
}
